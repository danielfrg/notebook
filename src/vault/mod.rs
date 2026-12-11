//! Everything that touches the files. A [`Vault`] is one directory of Markdown notes, opened as
//! a capability so that no operation can reach outside it.

mod cache;
mod casefold;
mod entries;
pub mod fold;
pub mod frontmatter;
pub mod glob;
mod list;
mod notes;
pub mod paths;
pub mod search;
pub mod time;
mod yaml;

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use cap_std::ambient_authority;
use cap_std::fs::{Dir, MetadataExt};

pub use cache::NoteMeta;
pub use glob::Filter;
pub use list::{Entry, Listing};
pub use notes::{Note, revision};
pub use search::{Hit, SearchOptions, Snippet};

/// The size limit of a note.
pub const MAX_NOTE_BYTES: usize = 2 << 20;

/// What a vault refuses, and why.
#[derive(Debug)]
pub enum Error {
    NotFound,
    Exists,
    InvalidPath,
    NotNote,
    TooLarge,
    ReadOnly,
    /// A write lost against another writer. `current` is the revision on disk now.
    Conflict {
        current: String,
    },
    EmptyQuery,
    /// Anything else. It can name the directory of the vault, so it is for the log and never
    /// for a client.
    Failed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotFound => "not found",
            Self::Exists => "already exists",
            Self::InvalidPath => "invalid path",
            Self::NotNote => "not a UTF-8 markdown note",
            Self::TooLarge => "note exceeds 2 MiB",
            Self::ReadOnly => "vault is read-only",
            Self::Conflict { .. } => "note changed on disk",
            Self::EmptyQuery => "empty query",
            Self::Failed(cause) => cause,
        })
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// An error about `path`, a path in the vault, and not about where the vault is on disk.
fn failed(operation: &str, path: &str, error: &io::Error) -> Error {
    Error::Failed(format!("{operation} {path}: {error}"))
}

/// Whether a file, or a folder on the way to it, is not there.
fn is_missing(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

/// The clock for trash names and for how old the search snapshot is. Tests replace it.
pub type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(SystemTime::now)
}

/// A vault name: a lowercase letter or digit, then up to 31 more, `_` and `-` included.
pub const NAME_PATTERN: &str = "^[a-z0-9][a-z0-9_-]{0,31}$";

pub fn is_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let plain = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();

    !bytes.is_empty()
        && bytes.len() <= 32
        && plain(&bytes[0])
        && bytes.iter().all(|byte| plain(byte) || *byte == b'_' || *byte == b'-')
}

/// One directory of notes. It is safe for concurrent use.
pub struct Vault {
    name: String,
    dir: PathBuf,
    root: Dir,
    read_only: bool,
    /// Serializes changes (writes, creations, moves, trashing), so checking and changing are
    /// one step.
    changes: Mutex<()>,
    search: cache::SearchCache,
    clock: Clock,
}

impl Vault {
    /// Opens the directory `dir`, which must exist, as a vault called `name`.
    pub fn open(name: &str, dir: &Path, read_only: bool) -> std::result::Result<Self, String> {
        Self::open_with_clock(name, dir, read_only, system_clock())
    }

    pub fn open_with_clock(name: &str, dir: &Path, read_only: bool, clock: Clock) -> std::result::Result<Self, String> {
        if !is_name(name) {
            return Err(format!("invalid vault name {name:?}: must match {NAME_PATTERN}"));
        }
        if dir.as_os_str().is_empty() {
            return Err(format!("vault {name:?} has no directory"));
        }
        let dir = std::path::absolute(dir).map_err(|error| format!("vault {name:?}: {error}"))?;
        let root = Dir::open_ambient_dir(&dir, ambient_authority())
            .map_err(|error| format!("vault {name:?}: open {}: {error}", dir.display()))?;

        Ok(Self {
            name: name.to_owned(),
            dir,
            root,
            read_only,
            changes: Mutex::new(()),
            search: cache::SearchCache::default(),
            clock,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn read_only(&self) -> bool {
        self.read_only
    }

    fn now(&self) -> SystemTime {
        (self.clock)()
    }

    /// Whether the vault directory is still the one that was opened. An open directory keeps
    /// working after it was deleted (it just looks empty) and after it was replaced or
    /// unmounted (it still is the old one), so this checks that the path leads to the same
    /// directory.
    pub fn ping(&self) -> Result<()> {
        let unavailable = |cause: String| Error::Failed(format!("vault {:?} unavailable: {cause}", self.name));
        let opened = self
            .root
            .dir_metadata()
            .map_err(|error| unavailable(error.to_string()))?;
        let current = std::fs::metadata(&self.dir)
            .map_err(|error| unavailable(format!("stat {}: {error}", self.dir.display())))?;
        if !same_file(&opened, &current) {
            return Err(unavailable("the directory was replaced".to_owned()));
        }

        Ok(())
    }
}

fn same_file(opened: &cap_std::fs::Metadata, current: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    opened.dev() == current.dev() && opened.ino() == current.ino()
}

fn same_entry(a: &cap_std::fs::Metadata, b: &cap_std::fs::Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

/// The vaults one instance serves, in configured order.
pub struct Registry {
    vaults: Vec<Arc<Vault>>,
    by_name: HashMap<String, Arc<Vault>>,
}

impl Registry {
    /// Groups vaults, which must be at least one, with names of their own.
    pub fn new(vaults: Vec<Vault>) -> std::result::Result<Self, String> {
        if vaults.is_empty() {
            return Err("at least one vault is required".to_owned());
        }
        let vaults: Vec<Arc<Vault>> = vaults.into_iter().map(Arc::new).collect();
        let mut by_name = HashMap::with_capacity(vaults.len());
        for vault in &vaults {
            if by_name.insert(vault.name.clone(), vault.clone()).is_some() {
                return Err(format!("duplicate vault name {:?}", vault.name));
            }
        }

        Ok(Self { vaults, by_name })
    }

    pub fn get(&self, name: &str) -> Option<Arc<Vault>> {
        self.by_name.get(name).cloned()
    }

    /// The vaults in configured order.
    pub fn all(&self) -> &[Arc<Vault>] {
        &self.vaults
    }
}
