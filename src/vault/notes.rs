//! Reading and writing notes: the text of a file exactly as it is, replaced as a whole.

use std::io::{self, Read, Write};

use cap_std::fs::{Metadata, OpenOptions, OpenOptionsExt, Permissions, PermissionsExt};
use sha2::{Digest, Sha256};

use super::paths::{clip, is_clean, is_note, parent};
use super::time::Moment;
use super::{Error, MAX_NOTE_BYTES, Result, Vault, failed, is_missing, same_entry};

/// A note as it is on disk. `content` is the exact text of the file: line endings, a byte
/// order mark, trailing spaces and a missing final newline are all kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub path: String,
    pub content: String,
    pub revision: String,
    pub size: u64,
    pub modified: Moment,
}

/// The revision of a note with this content: the lowercase hex SHA-256 of its bytes.
pub fn revision(content: &[u8]) -> String {
    hex::encode(Sha256::digest(content))
}

impl Note {
    fn new(path: &str, content: String, modified: Moment) -> Self {
        Self {
            path: path.to_owned(),
            revision: revision(content.as_bytes()),
            size: content.len() as u64,
            content,
            modified,
        }
    }
}

/// That `path` is a valid path of a vault that names a note: the first thing reading, writing
/// and creating look at, before the disk.
pub fn check_note_path(path: &str) -> Result<()> {
    if !is_clean(path) {
        return Err(Error::InvalidPath);
    }
    if !is_note(path) {
        return Err(Error::NotNote);
    }

    Ok(())
}

/// How much of a note's name its temp file's name keeps. The temp name adds 14 bytes (two dots,
/// 8 hex digits and `.tmp`) and names are limited to 255 bytes, so a note with a long name
/// still has room for one.
const MAX_TEMP_BASE: usize = 200;

pub(super) fn modified(info: &Metadata) -> Moment {
    info.modified()
        .map(|time| Moment::from(time.into_std()))
        .unwrap_or_default()
}

fn mode(info: &Metadata) -> u32 {
    info.permissions().mode() & 0o777
}

impl Vault {
    /// The note at `path`: a regular `*.md` file of at most 2 MiB that is valid UTF-8, where
    /// neither it nor a folder on the way to it is hidden or a symlink.
    pub fn read(&self, path: &str) -> Result<Note> {
        self.read_note(path).map(|(note, _)| note)
    }

    /// The revision and modification time that reading the note would report, so that a note
    /// can be polled for changes without being sent.
    pub fn current_revision(&self, path: &str) -> Result<(String, Moment)> {
        self.read_note(path).map(|(note, _)| (note.revision, note.modified))
    }

    /// What writing and creating check before they look at the disk, in this order: that the
    /// vault takes writes, that `path` names a note, and that `content` is something a note may
    /// hold.
    pub fn check_write(&self, path: &str, content: &str) -> Result<()> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        check_note_path(path)?;
        if content.len() > MAX_NOTE_BYTES {
            return Err(Error::TooLarge);
        }

        Ok(())
    }

    /// Replaces the note at `path` with `content`, provided the note still has
    /// `expected_revision`, the revision the caller loaded. Otherwise nothing is written and
    /// the error is a conflict that names the revision on disk now. A note deleted since it was
    /// loaded is not found, and is not brought back. Content identical to what is on disk is
    /// not written: the note keeps its inode and modification time.
    ///
    /// The new text goes to a hidden temp file in the note's folder, is synced and renamed over
    /// the note, so a reader or a crash sees the old note or the new one, never a mix. The
    /// replacement has the old permission bits.
    pub fn write(&self, path: &str, content: &str, expected_revision: &str) -> Result<Note> {
        self.check_write(path, content)?;

        let _changing = self.changes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);

        let (current, permissions) = self.read_note(path)?;
        if current.revision != expected_revision {
            return Err(Error::Conflict {
                current: current.revision,
            });
        }
        // A save without edits touches nothing: replacing the note would show up as a
        // modification to everything that watches the folder.
        if content == current.content {
            return Ok(current);
        }
        let modified = self.replace_file(path, content, permissions)?;

        Ok(Note::new(path, content.to_owned(), modified))
    }

    /// Creates the note at `path` with `content`, and the folders above it that do not exist
    /// yet. It never replaces anything: if a file or folder is at `path`, or a note is where
    /// one of its folders would go, the note already exists.
    pub fn create(&self, path: &str, content: &str) -> Result<Note> {
        self.check_write(path, content)?;

        let _changing = self.changes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);

        // Anything found at the path is in the way, and a symlink anywhere on it is refused.
        match self.lstat_path(path) {
            Ok(_) => return Err(Error::Exists),
            Err(Error::NotFound) => {}
            Err(error) => return Err(error),
        }
        if let Some(folder) = parent(path) {
            self.make_folders(folder)?;
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true).mode(0o644);
        let mut file = match self.root.open_with(path, &options) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Err(Error::Exists),
            Err(error) => return Err(failed("open", path, &error)),
        };
        // Identifies the file this call made, to tell it from one that replaces it later.
        let created = file.metadata();
        let written = created
            .as_ref()
            .map_err(|error| io::Error::new(error.kind(), error.to_string()))
            .and_then(|_| write_and_sync(&mut file, content));
        drop(file);
        match written {
            Ok(info) => Ok(Note::new(path, content.to_owned(), modified(&info))),
            Err(error) => {
                // Take the half-written note back, unless something else has replaced it since.
                let ours = match (&created, self.root.symlink_metadata(path)) {
                    (Ok(created), Ok(current)) => same_entry(created, &current),
                    (Err(_), _) => true,
                    _ => false,
                };
                if ours {
                    let _ = self.root.remove_file(path);
                }
                Err(failed("write", path, &error))
            }
        }
    }

    /// Reads and checks the note at `path`. It also returns the permission bits of the file,
    /// for a write to hand on to the file that replaces it.
    fn read_note(&self, path: &str) -> Result<(Note, u32)> {
        check_note_path(path)?;
        let info = self.lstat_path(path)?;
        // Anything that is not a regular file is no note, and a named pipe must not be opened
        // at all: that blocks until something writes to it.
        if !info.is_file() {
            return Err(Error::NotNote);
        }
        let file = match self.root.open(path) {
            Ok(file) => file,
            Err(error) if is_missing(&error) => return Err(Error::NotFound),
            Err(error) => return Err(failed("open", path, &error)),
        };
        let info = file.metadata().map_err(|error| failed("stat", path, &error))?;
        if !info.is_file() {
            return Err(Error::NotNote);
        }
        if info.len() > MAX_NOTE_BYTES as u64 {
            return Err(Error::TooLarge);
        }
        // The limit is enforced again on what is read: the file may have grown.
        let mut data = Vec::with_capacity(info.len() as usize);
        file.take(MAX_NOTE_BYTES as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|error| failed("read", path, &error))?;
        if data.len() > MAX_NOTE_BYTES {
            return Err(Error::TooLarge);
        }
        let content = String::from_utf8(data).map_err(|_| Error::NotNote)?;

        Ok((Note::new(path, content, modified(&info)), mode(&info)))
    }

    /// Looks at every component of `path`, from the top, and returns what the last one is. The
    /// vault keeps everything inside it, but it does follow a symlink that stays inside, even
    /// in the middle of a path, so one look at the whole path would take a note in a symlinked
    /// folder for an ordinary note. A symlink at any level is an invalid path. A component that
    /// is missing, or is a file although the path goes on beneath it, is not found.
    pub(super) fn lstat_path(&self, path: &str) -> Result<Metadata> {
        let mut info = None;
        for (end, _) in path.match_indices('/').chain([(path.len(), "")]) {
            let found = match self.root.symlink_metadata(&path[..end]) {
                Ok(found) => found,
                Err(error) if is_missing(&error) => return Err(Error::NotFound),
                Err(error) => return Err(failed("lstat", &path[..end], &error)),
            };
            if found.is_symlink() {
                return Err(Error::InvalidPath);
            }
            info = Some(found);
        }

        info.ok_or(Error::InvalidPath)
    }

    /// Puts `content` at `path`, a regular file that exists, by writing a hidden temp file next
    /// to it, syncing it and renaming it over `path`. The temp file is called
    /// `.<name>.<8 hex digits>.tmp` and has exactly these permission bits, whatever the umask
    /// says. It is removed if anything fails.
    fn replace_file(&self, path: &str, content: &str, permissions: u32) -> Result<Moment> {
        let (folder, base) = match path.rfind('/') {
            Some(slash) => (&path[..=slash], &path[slash + 1..]),
            None => ("", path),
        };
        let temp = format!("{folder}.{}.{}.tmp", clip(base, MAX_TEMP_BASE), temp_suffix());

        // Never into a file that is already there under that name.
        let mut options = OpenOptions::new();
        options.write(true).create_new(true).mode(permissions);
        let mut file = self
            .root
            .open_with(&temp, &options)
            .map_err(|error| failed("open", &temp, &error))?;
        let replaced = (|| {
            let info = write_and_sync(&mut file, content)?;
            // The umask cleared bits of it.
            if mode(&info) != permissions {
                file.set_permissions(Permissions::from_std(std::os::unix::fs::PermissionsExt::from_mode(
                    permissions,
                )))?;
            }
            drop(file);
            self.root.rename(&temp, &self.root, path)?;

            Ok::<_, io::Error>(modified(&info))
        })();

        replaced.map_err(|error| {
            let _ = self.root.remove_file(&temp);
            failed("replace", path, &error)
        })
    }
}

/// The random part of a temp file's name, 8 hex digits.
fn temp_suffix() -> String {
    let mut random = [0_u8; 4];
    if getrandom::fill(&mut random).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.subsec_nanos());
        random = (nanos ^ std::process::id()).to_be_bytes();
    }

    hex::encode(random)
}

/// Writes `content` to the file and syncs it, and returns what the file is after the sync.
fn write_and_sync(file: &mut cap_std::fs::File, content: &str) -> io::Result<Metadata> {
    file.write_all(content.as_bytes())?;
    file.sync_all()?;

    file.metadata()
}
