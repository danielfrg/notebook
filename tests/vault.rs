//! What the recordings do not reach of the code that writes: that a note is replaced as a
//! whole or not at all, that nothing is left behind when a write fails, that two writers cannot
//! both win, and that nothing is followed out of the vault.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use app::vault::{Error, Vault, revision};

/// A fresh directory for one test.
fn directory(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("vault-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    dir
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();

    names
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn a_save_replaces_the_note_as_a_whole_and_leaves_nothing_else() {
    let dir = directory("replace");
    let vault = Vault::open("notes", &dir, false).unwrap();
    std::fs::write(dir.join("Note.md"), "old\n").unwrap();
    std::fs::set_permissions(dir.join("Note.md"), std::fs::Permissions::from_mode(0o640)).unwrap();
    let before = std::fs::metadata(dir.join("Note.md")).unwrap();

    let note = vault
        .write("Note.md", "new text\r\nno end", &revision(b"old\n"))
        .unwrap();

    assert_eq!(std::fs::read(dir.join("Note.md")).unwrap(), b"new text\r\nno end");
    assert_eq!(note.revision, revision(b"new text\r\nno end"));
    assert_eq!(note.size, 16);
    let after = std::fs::metadata(dir.join("Note.md")).unwrap();
    assert_ne!(
        before.ino(),
        after.ino(),
        "the note is a new file, renamed over the old one"
    );
    assert_eq!(
        mode(&dir.join("Note.md")),
        0o640,
        "with the permission bits of the old one"
    );
    assert_eq!(names(&dir), ["Note.md"], "and no temp file is left");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_save_without_edits_touches_nothing() {
    let dir = directory("untouched");
    let vault = Vault::open("notes", &dir, false).unwrap();
    std::fs::write(dir.join("Note.md"), "same\n").unwrap();
    let before = std::fs::metadata(dir.join("Note.md")).unwrap();

    vault.write("Note.md", "same\n", &revision(b"same\n")).unwrap();

    let after = std::fs::metadata(dir.join("Note.md")).unwrap();
    assert_eq!(before.ino(), after.ino());
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_save_that_fails_leaves_the_note_as_it_was_and_no_temp_file() {
    let dir = directory("failed");
    let vault = Vault::open("notes", &dir, false).unwrap();
    std::fs::create_dir(dir.join("Folder")).unwrap();
    std::fs::write(dir.join("Folder/Note.md"), "kept\n").unwrap();
    // The temp file cannot be made in a folder that cannot be written.
    std::fs::set_permissions(dir.join("Folder"), std::fs::Permissions::from_mode(0o555)).unwrap();

    let failed = vault.write("Folder/Note.md", "lost\n", &revision(b"kept\n"));

    std::fs::set_permissions(dir.join("Folder"), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(failed, Err(Error::Failed(_))), "{failed:?}");
    assert_eq!(std::fs::read(dir.join("Folder/Note.md")).unwrap(), b"kept\n");
    assert_eq!(names(&dir.join("Folder")), ["Note.md"]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_note_with_the_longest_name_still_has_room_for_its_temp_file() {
    let dir = directory("temp");
    let vault = Vault::open("notes", &dir, false).unwrap();
    // A note whose name is as long as a name may be still has room for its temp file.
    let name = format!("{}.md", "n".repeat(252));
    std::fs::write(dir.join(&name), "old\n").unwrap();

    vault.write(&name, "new\n", &revision(b"old\n")).unwrap();

    assert_eq!(std::fs::read(dir.join(&name)).unwrap(), b"new\n");
    assert_eq!(names(&dir), [name]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn of_two_writers_with_the_same_revision_only_one_wins() {
    let dir = directory("writers");
    let vault = Arc::new(Vault::open("notes", &dir, false).unwrap());
    std::fs::write(dir.join("Note.md"), "start\n").unwrap();
    let loaded = revision(b"start\n");

    let writers: Vec<_> = (0..8)
        .map(|writer| {
            let (vault, loaded) = (vault.clone(), loaded.clone());
            std::thread::spawn(move || vault.write("Note.md", &format!("writer {writer}\n"), &loaded))
        })
        .collect();
    let results: Vec<_> = writers.into_iter().map(|writer| writer.join().unwrap()).collect();

    let won: Vec<_> = results.iter().filter_map(|result| result.as_ref().ok()).collect();
    assert_eq!(won.len(), 1, "{results:?}");
    let on_disk = std::fs::read_to_string(dir.join("Note.md")).unwrap();
    assert_eq!(on_disk, won[0].content);
    for lost in results.iter().filter_map(|result| result.as_ref().err()) {
        assert!(
            matches!(lost, Error::Conflict { current } if *current == revision(on_disk.as_bytes())),
            "{lost:?}"
        );
    }
    assert_eq!(names(&dir), ["Note.md"]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn of_two_creations_of_one_note_only_one_wins() {
    let dir = directory("creators");
    let vault = Arc::new(Vault::open("notes", &dir, false).unwrap());

    let creators: Vec<_> = (0..8)
        .map(|creator| {
            let vault = vault.clone();
            std::thread::spawn(move || vault.create("Folder/Note.md", &format!("creator {creator}\n")))
        })
        .collect();
    let results: Vec<_> = creators.into_iter().map(|creator| creator.join().unwrap()).collect();

    let won: Vec<_> = results.iter().filter_map(|result| result.as_ref().ok()).collect();
    assert_eq!(won.len(), 1);
    assert_eq!(
        std::fs::read_to_string(dir.join("Folder/Note.md")).unwrap(),
        won[0].content
    );
    assert!(
        results
            .iter()
            .filter_map(|result| result.as_ref().err())
            .all(|error| matches!(error, Error::Exists))
    );
    assert_eq!(mode(&dir.join("Folder/Note.md")), 0o644);
    assert_eq!(mode(&dir.join("Folder")), 0o755);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_read_only_vault_changes_nothing() {
    let dir = directory("readonly");
    std::fs::write(dir.join("Note.md"), "kept\n").unwrap();
    let vault = Vault::open("notes", &dir, true).unwrap();

    assert!(matches!(
        vault.write("Note.md", "x", &revision(b"kept\n")),
        Err(Error::ReadOnly)
    ));
    assert!(matches!(vault.create("New.md", "x"), Err(Error::ReadOnly)));
    assert!(matches!(vault.mkdir("Folder"), Err(Error::ReadOnly)));
    assert!(matches!(vault.rename("Note.md", "Other.md"), Err(Error::ReadOnly)));
    assert!(matches!(vault.trash("Note.md"), Err(Error::ReadOnly)));
    // What is wrong with a request is said after that: a read-only vault says nothing more.
    assert!(matches!(vault.create("../Escape.md", "x"), Err(Error::ReadOnly)));

    assert_eq!(vault.read("Note.md").unwrap().content, "kept\n");
    assert_eq!(names(&dir), ["Note.md"]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn nothing_is_followed_out_of_the_vault() {
    let base = directory("outside");
    let (dir, outside) = (base.join("vault"), base.join("outside"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("Secret.md"), "outside\n").unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("Link")).unwrap();
    std::os::unix::fs::symlink(outside.join("Secret.md"), dir.join("Secret.md")).unwrap();
    std::os::unix::fs::symlink("../outside", dir.join("Relative")).unwrap();
    let vault = Vault::open("notes", &dir, false).unwrap();

    for path in ["Link/Secret.md", "Secret.md", "Relative/Secret.md"] {
        assert!(matches!(vault.read(path), Err(Error::InvalidPath)), "read {path}");
        assert!(
            matches!(vault.write(path, "x", &revision(b"outside\n")), Err(Error::InvalidPath)),
            "write {path}"
        );
        assert!(matches!(vault.trash(path), Err(Error::InvalidPath)), "trash {path}");
        assert!(
            matches!(vault.rename(path, "Mine.md"), Err(Error::InvalidPath)),
            "move {path}"
        );
    }
    vault.create("Mine.md", "mine\n").unwrap();
    for path in ["Link/New.md", "Relative/New.md"] {
        assert!(
            matches!(vault.create(path, "x"), Err(Error::InvalidPath)),
            "create {path}"
        );
        assert!(matches!(vault.mkdir(path), Err(Error::InvalidPath)), "mkdir {path}");
        assert!(
            matches!(vault.rename("Mine.md", path), Err(Error::InvalidPath)),
            "move to {path}"
        );
    }
    for path in [
        "../outside/Secret.md",
        "/etc/hosts",
        "Link/../Secret.md",
        "a/../../outside/Secret.md",
    ] {
        assert!(matches!(vault.read(path), Err(Error::InvalidPath)), "read {path}");
        assert!(
            matches!(vault.create(path, "x"), Err(Error::InvalidPath)),
            "create {path}"
        );
    }

    // Nothing of what is outside is listed or searched, and it is as it was.
    let list = vault.list().unwrap();
    assert_eq!(list.notes.len(), 1, "{list:?}");
    assert!(list.folders.is_empty(), "{list:?}");
    assert!(
        vault
            .search("outside", &app::vault::SearchOptions::default())
            .unwrap()
            .is_empty()
    );
    assert_eq!(std::fs::read(outside.join("Secret.md")).unwrap(), b"outside\n");
    assert_eq!(names(&outside), ["Secret.md"]);
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn a_pipe_named_like_a_note_is_never_opened() {
    let dir = directory("pipe");
    let made = std::process::Command::new("mkfifo").arg(dir.join("Pipe.md")).status();
    if !made.is_ok_and(|status| status.success()) {
        // No way to make one here.
        std::fs::remove_dir_all(dir).unwrap();
        return;
    }
    std::fs::write(dir.join("Note.md"), "pipe dreams\n").unwrap();
    let vault = Vault::open("notes", &dir, false).unwrap();

    // Opening a pipe would wait for a writer that never comes.
    assert!(matches!(vault.read("Pipe.md"), Err(Error::NotNote)));
    assert!(matches!(vault.trash("Pipe.md"), Err(Error::InvalidPath)));
    let listed: Vec<String> = vault.list().unwrap().notes.into_iter().map(|note| note.path).collect();
    assert_eq!(listed, ["Note.md"]);
    let found = vault.search("pipe", &app::vault::SearchOptions::default()).unwrap();
    assert_eq!(found.len(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}
