//! Folders, moves, the trash and images.

use std::io;

use cap_std::fs::{DirBuilder, DirBuilderExt, Metadata};

use super::paths::{MAX_COMPONENT_BYTES, clip, is_asset, is_clean, is_note, parent};
use super::time::Moment;
use super::{Error, Result, Vault, failed, is_missing, same_entry};

/// The hidden folder that deleting moves entries into.
const TRASH: &str = ".trash";

/// Whether the file at `path`, which `info` describes, is one the app lists, and so one it may
/// move or delete: a folder, a regular note or a regular image. A file it does not list is not
/// its to touch.
fn is_entry(path: &str, info: &Metadata) -> bool {
    info.is_dir() || (info.is_file() && (is_note(path) || is_asset(path)))
}

/// An image opened for reading.
pub struct Asset {
    pub file: std::fs::File,
    pub size: u64,
    pub modified: Moment,
}

impl Vault {
    /// Creates the folder `path`, and the folders above it that do not exist yet. It changes
    /// nothing that is there: if anything is at `path`, or a file is where one of its folders
    /// would go, it already exists.
    pub fn mkdir(&self, path: &str) -> Result<()> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        if !is_clean(path) {
            return Err(Error::InvalidPath);
        }

        let _changing = self.changes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);

        match self.lstat_path(path) {
            Ok(_) => Err(Error::Exists),
            Err(Error::NotFound) => self.make_folders(path),
            Err(error) => Err(error),
        }
    }

    /// Renames the note, image or folder at `from` to `to`, and creates the folders above `to`
    /// that do not exist yet. A folder takes everything in it along. It never replaces
    /// anything: if anything is at `to`, even an empty folder, it already exists. A name that
    /// differs from `from` only in case is a rename, even on a filesystem that ignores case and
    /// so finds `from` at `to`.
    ///
    /// A note must stay a note and an image an image, because the app lists nothing else, and a
    /// folder cannot go into itself. Wikilinks that point at `from` are not rewritten.
    pub fn rename(&self, from: &str, to: &str) -> Result<()> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        if !is_clean(from) || !is_clean(to) {
            return Err(Error::InvalidPath);
        }

        // One change at a time: were two moves to find `to` free together, the second rename
        // would replace what the first put there.
        let _changing = self.changes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);

        let source = self.lstat_path(from)?;
        if !is_entry(from, &source) {
            return Err(Error::InvalidPath);
        }
        if source.is_dir() {
            if to.starts_with(&format!("{from}/")) {
                return Err(Error::InvalidPath);
            }
        } else if is_note(from) != is_note(to) || is_asset(from) != is_asset(to) {
            // Under another kind of name the app would not list it.
            return Err(Error::InvalidPath);
        }

        match self.lstat_path(to) {
            // Where the filesystem ignores case, the entry itself is found at a name that
            // differs from its own only in case, and renaming it there is just a rename. Any
            // other name that leads to the same file is a hard link: renaming does nothing for
            // those and reports success.
            Ok(target) => {
                if from == to || !equal_fold(from, to) || !same_entry(&source, &target) {
                    return Err(Error::Exists);
                }
            }
            Err(Error::NotFound) => {
                if let Some(folder) = parent(to) {
                    self.make_folders(folder)?;
                }
            }
            Err(error) => return Err(error),
        }

        self.rename_entry(from, to)
    }

    /// Moves the note, image or folder at `path` into the vault's hidden trash folder, as
    /// `.trash/<yyyymmdd-hhmmss>-<name>`. The time is the current UTC time and the name is the
    /// last element of `path`, so entries from different folders share the trash. When that
    /// name is taken, a number goes before the extension. Names are cut to fit the 255 bytes a
    /// name may have. Nothing already in the trash is ever replaced.
    pub fn trash(&self, path: &str) -> Result<()> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        if !is_clean(path) {
            return Err(Error::InvalidPath);
        }

        let _changing = self.changes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);

        let info = self.lstat_path(path)?;
        if !is_entry(path, &info) {
            return Err(Error::InvalidPath);
        }
        self.make_trash()?;
        let to = self.free_trash_path(path, info.is_dir())?;

        self.rename_entry(path, &to)
    }

    /// Opens the image at `path` for reading. It must be a regular file with an image
    /// extension, and neither it nor a folder on the way to it may be hidden or a symlink.
    pub fn open_asset(&self, path: &str) -> Result<Asset> {
        if !is_clean(path) || !is_asset(path) {
            return Err(Error::InvalidPath);
        }
        let info = self.lstat_path(path)?;
        // A named pipe must not be opened at all: that blocks until something writes to it.
        if !info.is_file() {
            return Err(Error::InvalidPath);
        }
        let file = match self.root.open(path) {
            Ok(file) => file,
            Err(error) if is_missing(&error) => return Err(Error::NotFound),
            Err(error) => return Err(failed("open", path, &error)),
        };
        let info = file.metadata().map_err(|error| failed("stat", path, &error))?;
        if !info.is_file() {
            return Err(Error::InvalidPath);
        }

        Ok(Asset {
            size: info.len(),
            modified: super::notes::modified(&info),
            file: file.into_std(),
        })
    }

    /// Creates the folder and the folders above it that are missing. A file where a folder has
    /// to go already exists.
    pub(super) fn make_folders(&self, folder: &str) -> Result<()> {
        let mut builder = DirBuilder::new();
        builder.recursive(true).mode(0o755);
        match self.root.create_dir_with(folder, &builder) {
            Ok(()) => Ok(()),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::NotADirectory
                ) =>
            {
                Err(Error::Exists)
            }
            Err(error) => Err(failed("mkdir", folder, &error)),
        }
    }

    /// Moves `from` to `to`, which the caller has found free. A folder that is not empty and
    /// has appeared at `to` since is refused by the system.
    fn rename_entry(&self, from: &str, to: &str) -> Result<()> {
        match self.root.rename(from, &self.root, to) {
            Ok(()) => Ok(()),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::DirectoryNotEmpty
                ) =>
            {
                Err(Error::Exists)
            }
            Err(error) if is_missing(&error) => Err(Error::NotFound),
            Err(error) => Err(failed("rename", &format!("{from} {to}"), &error)),
        }
    }

    /// Makes sure the vault has a trash folder. A symlink is no folder here: nothing may be
    /// moved through it.
    fn make_trash(&self) -> Result<()> {
        match self.root.symlink_metadata(TRASH) {
            Ok(info) if info.is_dir() => Ok(()),
            Ok(_) => Err(Error::Failed(format!("vault {:?}: {TRASH} is not a folder", self.name))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut builder = DirBuilder::new();
                builder.mode(0o755);
                match self.root.create_dir_with(TRASH, &builder) {
                    Ok(()) => Ok(()),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
                    Err(error) => Err(failed("mkdir", TRASH, &error)),
                }
            }
            Err(error) => Err(failed("lstat", TRASH, &error)),
        }
    }

    /// The path in the trash that the entry at `path` gets: the current UTC time, a dash and
    /// the entry's name, with a number before the extension when the first choice is taken.
    fn free_trash_path(&self, path: &str, is_dir: bool) -> Result<String> {
        let stamp = Moment::from(self.now()).trash_stamp();
        let name = path.rsplit('/').next().unwrap_or(path);
        // A folder's name has no extension, whatever dots it has.
        let dot = if is_dir { None } else { name.rfind('.') };
        let (stem, extension) = name.split_at(dot.unwrap_or(name.len()));
        for number in 1_u64.. {
            let suffix = if number > 1 {
                format!("-{number}")
            } else {
                String::new()
            };
            let room = MAX_COMPONENT_BYTES.saturating_sub(stamp.len() + 1 + suffix.len() + extension.len());
            let candidate = format!("{TRASH}/{stamp}-{}{suffix}{extension}", clip(stem, room));
            // Whatever is there, even a symlink, takes the name: only a free one is used.
            match self.root.symlink_metadata(&candidate) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(candidate),
                Err(error) => return Err(failed("lstat", &candidate, &error)),
            }
        }

        Err(Error::Failed("no free name in the trash".to_owned()))
    }
}

/// Whether two paths differ only in case, as Unicode's simple case folding sees it.
fn equal_fold(a: &str, b: &str) -> bool {
    let mut a = a.chars();
    let mut b = b.chars();
    loop {
        match (a.next(), b.next()) {
            (None, None) => return true,
            (Some(x), Some(y)) if x == y || simple_fold(x) == simple_fold(y) => {}
            _ => return false,
        }
    }
}

/// One spelling for every character of a case orbit.
fn simple_fold(c: char) -> char {
    let lower = super::paths::lower(c);
    // The capital of a small letter and the small letter of that capital close the orbits that
    // have a third member, such as `K`, `k` and the Kelvin sign.
    let upper = lower.to_uppercase().next().unwrap_or(lower);

    super::paths::lower(upper)
}
