//! What a vault shows: its notes, images and folders.

use std::io;

use cap_std::fs::{Dir, Metadata};
use sha2::{Digest, Sha256};

use super::notes::modified;
use super::paths::{is_asset, is_clean, is_note};
use super::time::Moment;
use super::{Error, Result, Vault, failed, same_entry};

/// A note or an image in a vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub modified: Moment,
}

/// Everything a vault shows. Paths are slash-separated, relative to the vault and sorted by
/// byte order, and every one is valid for the API. That does not make every note readable: one
/// over 2 MiB or not UTF-8 is listed and refused when it is opened.
#[derive(Debug, Clone, Default)]
pub struct Listing {
    pub notes: Vec<Entry>,
    pub assets: Vec<Entry>,
    pub folders: Vec<String>,
    /// Stable while the listing is unchanged, and different when a note, image or folder is
    /// added, removed, renamed or modified (size or modification time).
    pub fingerprint: String,
}

/// A note or an image that a walk found.
pub(super) struct WalkedFile {
    /// Slash-separated and relative to the vault.
    pub path: String,
    /// The last element of the path: what its folder calls it.
    pub name: String,
    pub info: Metadata,
}

pub(super) trait Visitor {
    /// A folder, by its path.
    fn folder(&mut self, _path: &str) {}

    /// The notes and images of one folder, in name order, with the folder they are in, which
    /// can be used to read them.
    fn files(&mut self, folder: &Dir, files: Vec<WalkedFile>) -> Result<()>;
}

impl Vault {
    /// Walks the vault and lists the regular files that are notes or images, and the folders,
    /// even empty ones. Hidden names, other names that are not valid paths and symlinks are
    /// never listed or followed, and nothing is listed beneath a skipped folder.
    pub fn list(&self) -> Result<Listing> {
        struct Collect(Listing);

        impl Visitor for Collect {
            fn folder(&mut self, path: &str) {
                self.0.folders.push(path.to_owned());
            }

            fn files(&mut self, _folder: &Dir, files: Vec<WalkedFile>) -> Result<()> {
                for file in files {
                    let entry = Entry {
                        size: file.info.len(),
                        modified: modified(&file.info),
                        path: file.path,
                    };
                    if is_note(&entry.path) {
                        self.0.notes.push(entry);
                    } else {
                        self.0.assets.push(entry);
                    }
                }

                Ok(())
            }
        }

        let mut collect = Collect(Listing::default());
        self.walk(&mut collect)?;
        let mut list = collect.0;
        list.notes.sort_by(|a, b| a.path.cmp(&b.path));
        list.assets.sort_by(|a, b| a.path.cmp(&b.path));
        list.folders.sort();
        list.fingerprint = list.fingerprint();

        Ok(list)
    }

    /// Finds what a listing lists, by walking the vault depth first with the names in each
    /// folder in byte order. Every folder is opened on its own and the files in it are looked
    /// at through it, and a folder is entered through its parent, so that nothing leaves the
    /// vault.
    ///
    /// What goes away while the walk is under way is skipped, and so is a folder that is
    /// replaced by something that is not a folder; a folder this process may not open is
    /// skipped but still listed. The vault directory itself must be readable.
    pub(super) fn walk(&self, visitor: &mut dyn Visitor) -> Result<()> {
        // A walk of a deleted vault directory would succeed with nothing in it.
        self.ping()?;

        walk_folder(&self.root, "", visitor)
    }
}

fn is_denied(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied
}

fn is_gone(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
}

/// Walks the folder that `folder` is open on, which is at `folder_path`, or `""` for the vault
/// directory.
fn walk_folder(folder: &Dir, folder_path: &str, visitor: &mut dyn Visitor) -> Result<()> {
    let entries = folder
        .entries()
        .and_then(|entries| entries.collect::<io::Result<Vec<_>>>());
    let mut entries = match entries {
        Ok(entries) => entries,
        // A folder this process may not read must not make the rest of the vault unlistable.
        Err(error) if !folder_path.is_empty() && is_gone(&error) => return Ok(()),
        Err(error) if !folder_path.is_empty() && is_denied(&error) => {
            visitor.folder(folder_path);
            return Ok(());
        }
        Err(error) => {
            let path = if folder_path.is_empty() { "." } else { folder_path };
            return Err(failed("readdir", path, &error));
        }
    };
    if !folder_path.is_empty() {
        visitor.folder(folder_path);
    }
    entries.sort_by_key(cap_std::fs::DirEntry::file_name);

    let mut found = Vec::new();
    for entry in entries {
        // A name that is not text cannot be asked for, so it is not listed.
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let path = if folder_path.is_empty() {
            name.clone()
        } else {
            format!("{folder_path}/{name}")
        };
        // Hidden names, and names the API could not serve, are not listed, and neither is
        // anything beneath a folder that has one.
        if !is_clean(&path) {
            continue;
        }
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            enter(folder, &name, &path, visitor)?;
            continue;
        }
        if !is_note(&path) && !is_asset(&path) {
            continue;
        }
        let info = match folder.symlink_metadata(&name) {
            Ok(info) => info,
            // Removed since the folder was read, or in a folder that can be read but not
            // searched.
            Err(error) if is_gone(&error) || is_denied(&error) => continue,
            Err(error) => return Err(failed("lstat", &path, &error)),
        };
        // A symlink, pipe, socket or device.
        if !info.is_file() {
            continue;
        }
        found.push(WalkedFile { path, name, info });
    }
    if found.is_empty() {
        return Ok(());
    }

    visitor.files(folder, found)
}

/// Walks the folder called `name` in `parent`, which is at `path`.
fn enter(parent: &Dir, name: &str, path: &str, visitor: &mut dyn Visitor) -> Result<()> {
    let child = match parent.open_dir(name) {
        Ok(child) => child,
        // Removed since the parent was read.
        Err(error) if is_gone(&error) => return Ok(()),
        // It is there, but this process may not open it.
        Err(error) if is_denied(&error) => {
            visitor.folder(path);
            return Ok(());
        }
        Err(error) => {
            // A folder can be replaced, after the parent was read, by a file or by a link that
            // leaves the vault. It has gone away as a folder, like anything else that goes
            // away.
            return match parent.symlink_metadata(name) {
                Err(gone) if is_gone(&gone) => Ok(()),
                Ok(current) if !current.is_dir() => Ok(()),
                _ => Err(failed("open", path, &error)),
            };
        }
    };
    let opened = match child.dir_metadata() {
        Ok(opened) => opened,
        // It can be opened but not searched: nothing in it can be looked at.
        Err(error) if is_denied(&error) => {
            visitor.folder(path);
            return Ok(());
        }
        Err(error) => return Err(failed("stat", path, &error)),
    };
    // Opening follows a symlink that stays inside the vault, so a folder swapped for a link
    // since the parent was read would otherwise be walked, and the files of the folder it
    // points to listed under its name. It has to be the folder that the name leads to now.
    match parent.symlink_metadata(name) {
        Ok(current) if current.is_dir() && same_entry(&current, &opened) => walk_folder(&child, path, visitor),
        _ => Ok(()),
    }
}

impl Listing {
    /// The SHA-256 of the sorted lines `kind\0path\0size\0mtime\n`. Folders have size 0 and no
    /// time: a folder's own time changes whenever something in it is created or removed.
    fn fingerprint(&self) -> String {
        let mut lines = Vec::with_capacity(self.notes.len() + self.assets.len() + self.folders.len());
        for (kind, entries) in [("note", &self.notes), ("asset", &self.assets)] {
            for entry in entries {
                lines.push(format!(
                    "{kind}\0{}\0{}\0{}\n",
                    entry.path,
                    entry.size,
                    entry.modified.unix_nanos()
                ));
            }
        }
        for folder in &self.folders {
            lines.push(format!("folder\0{folder}\0{}\0\n", 0));
        }
        lines.sort();
        let mut hash = Sha256::new();
        for line in &lines {
            hash.update(line.as_bytes());
        }

        hex::encode(hash.finalize())
    }
}

impl From<Error> for io::Error {
    fn from(error: Error) -> Self {
        Self::other(error.to_string())
    }
}
