//! The notes as search sees them: a snapshot in memory, and nowhere else.

use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use cap_std::fs::Dir;

use super::fold::fold;
use super::frontmatter::{BYTE_ORDER_MARK, tags};
use super::list::{Visitor, WalkedFile};
use super::notes::modified;
use super::paths::{is_note, title};
use super::time::Moment;
use super::{Filter, MAX_NOTE_BYTES, Result, Vault, failed};

/// How long after the end of a refresh the next search refreshes again. It is measured from the
/// end, not from the start, so that a refresh that takes seconds on a big vault is not followed
/// at once by another.
const SNAPSHOT_MAX_AGE: Duration = Duration::from_secs(2);

/// What the snapshot knows about a note. An entry never changes once it is made, so a search
/// can go on with it while a refresh replaces it.
#[derive(Debug, Default)]
pub(super) struct NoteEntry {
    pub size: u64,
    pub modified: Moment,
    /// A note that cannot be opened (over 2 MiB, or not UTF-8). It is kept, with its size and
    /// time, so that it is not read again and again, and is left out of every result.
    pub skipped: bool,

    /// The file name without `.md`.
    pub title: String,
    pub folded_title: String,
    /// The path without `.md`, folded.
    pub folded_path: String,
    /// The text by lines, as written: what a snippet shows.
    pub lines: Vec<String>,
    /// Each line folded: what a search matches on.
    pub folded: Vec<String>,
    pub tags: Vec<String>,
}

impl NoteEntry {
    /// The entry of the note at `path`, which has this text.
    pub fn of(path: &str, text: &str) -> Self {
        let lines = split_lines(text.strip_prefix(BYTE_ORDER_MARK).unwrap_or(text));

        Self {
            title: title(path).to_owned(),
            folded_title: fold(title(path)),
            folded_path: fold(path.strip_suffix(".md").unwrap_or(path)),
            folded: lines.iter().map(|line| fold(line)).collect(),
            lines,
            tags: tags(text),
            ..Self::default()
        }
    }
}

/// Splits text into lines as the editor does, so that a line has the same number in a result as
/// in the editor: LF, CRLF and a bare CR each end one. The last line is what follows the last
/// break, and is empty if the text ends with one.
pub fn split_lines(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\n' => {
                lines.push(text[start..index].to_owned());
                start = index + 1;
            }
            b'\r' => {
                lines.push(text[start..index].to_owned());
                if bytes.get(index + 1) == Some(&b'\n') {
                    index += 1;
                }
                start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    lines.push(text[start..].to_owned());

    lines
}

pub(super) type Entries = Arc<HashMap<String, Arc<NoteEntry>>>;

/// The snapshot of the notes that search and the note lists work on. A refresh walks the vault
/// and reads only the notes whose size or modification time is not what the snapshot has, so
/// one that finds nothing changed costs a look at each note.
#[derive(Default)]
pub(super) struct SearchCache {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// When the last refresh finished, by the clock of the vault; nothing before the first.
    at: Option<SystemTime>,
    entries: Entries,
}

impl Vault {
    /// The notes of the vault as the last refresh saw them. If there has been none, or two
    /// seconds have passed since the last one ended, it refreshes first. The refresh is done by
    /// one caller at a time, so a crowd of searches makes one walk and not many. If the refresh
    /// fails the old snapshot stays as it was.
    pub(super) fn snapshot(&self) -> Result<Entries> {
        let mut state = self
            .search
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A clock that was set back counts as old, rather than as young for as long as it takes
        // to catch up.
        let fresh = state
            .at
            .is_some_and(|at| self.now().duration_since(at).is_ok_and(|age| age < SNAPSHOT_MAX_AGE));
        if !fresh {
            let entries = self.refresh(&state.entries)?;
            state.entries = Arc::new(entries);
            state.at = Some(self.now());
        }

        Ok(state.entries.clone())
    }

    /// Walks the vault and returns its notes, taking the ones whose size and time are what
    /// `old` has from `old` and reading the others.
    fn refresh(&self, old: &HashMap<String, Arc<NoteEntry>>) -> Result<HashMap<String, Arc<NoteEntry>>> {
        struct Refresh<'a> {
            old: &'a HashMap<String, Arc<NoteEntry>>,
            entries: HashMap<String, Arc<NoteEntry>>,
        }

        impl Visitor for Refresh<'_> {
            fn files(&mut self, folder: &Dir, files: Vec<WalkedFile>) -> Result<()> {
                let mut changed = Vec::new();
                for file in files {
                    if !is_note(&file.path) {
                        continue;
                    }
                    let known = self
                        .old
                        .get(&file.path)
                        .filter(|entry| entry.size == file.info.len() && entry.modified == modified(&file.info));
                    match known {
                        Some(entry) => {
                            self.entries.insert(file.path, entry.clone());
                        }
                        None => changed.push(file),
                    }
                }
                for (file, loaded) in changed.iter().zip(load_notes(folder, &changed)) {
                    if let Some(entry) = loaded? {
                        self.entries.insert(file.path.clone(), Arc::new(entry));
                    }
                }

                Ok(())
            }
        }

        let mut refresh = Refresh {
            old,
            entries: HashMap::with_capacity(old.len()),
        };
        self.walk(&mut refresh)?;

        Ok(refresh.entries)
    }
}

/// How many notes of one folder are read at the same time. What a read waits for is the open,
/// not the processor, and on a network share it is long.
const LOAD_WORKERS: usize = 8;

/// Reads the notes, which are in `folder`, a few at a time, and returns what each read gave in
/// the same order.
fn load_notes(folder: &Dir, files: &[WalkedFile]) -> Vec<Result<Option<NoteEntry>>> {
    if files.len() < 2 {
        return files.iter().map(|file| load_note(folder, file)).collect();
    }
    let next = AtomicUsize::new(0);
    let loaded: Vec<Mutex<Option<Result<Option<NoteEntry>>>>> = files.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..LOAD_WORKERS.min(files.len()) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(file) = files.get(index) else { break };
                    let result = load_note(folder, file);
                    if let Ok(mut slot) = loaded[index].lock() {
                        *slot = Some(result);
                    }
                }
            });
        }
    });

    loaded
        .into_iter()
        .map(|slot| slot.into_inner().ok().flatten().unwrap_or(Ok(None)))
        .collect()
}

/// Reads one note through its folder. A note that is to be skipped is nothing and no error: it
/// is gone, this process may not read it, or it is no regular file any more because it was
/// replaced since the walk by a folder or a link. That is not remembered, so the next refresh
/// tries again. A note that can be read but is not one is remembered. Any other error fails the
/// refresh: such a note must not vanish from the results while the listing still shows it.
fn load_note(folder: &Dir, walked: &WalkedFile) -> Result<Option<NoteEntry>> {
    let skipped = |size, modified| NoteEntry {
        size,
        modified,
        skipped: true,
        ..NoteEntry::default()
    };
    if walked.info.len() > MAX_NOTE_BYTES as u64 {
        return Ok(Some(skipped(walked.info.len(), modified(&walked.info))));
    }
    let unreadable = |error: std::io::Error| -> Result<Option<NoteEntry>> {
        use std::io::ErrorKind::{NotFound, PermissionDenied};

        if matches!(error.kind(), NotFound | PermissionDenied) {
            return Ok(None);
        }
        // Replaced since the walk by a link that leaves the vault, or by something else that
        // cannot be read like a note.
        match folder.symlink_metadata(&walked.name) {
            Err(gone) if matches!(gone.kind(), NotFound | PermissionDenied) => Ok(None),
            Ok(info) if !info.is_file() => Ok(None),
            _ => Err(failed("read", &walked.path, &error)),
        }
    };
    let file = match folder.open(&walked.name) {
        Ok(file) => file,
        Err(error) => return unreadable(error),
    };
    let info = match file.metadata() {
        Ok(info) => info,
        Err(error) => return unreadable(error),
    };
    // Replaced since the walk.
    if !info.is_file() {
        return Ok(None);
    }
    // The limit is enforced again on what is read: the note may have grown.
    let mut data = Vec::with_capacity(info.len() as usize);
    if let Err(error) = file.take(MAX_NOTE_BYTES as u64 + 1).read_to_end(&mut data) {
        return unreadable(error);
    }
    // The size and time of the open note go with what was read from it: if the note changed
    // since the walk, the next refresh sees that and reads it again.
    let (size, time) = (info.len(), modified(&info));
    if data.len() > MAX_NOTE_BYTES {
        return Ok(Some(skipped(size, time)));
    }
    let Ok(text) = String::from_utf8(data) else {
        return Ok(Some(skipped(size, time)));
    };

    Ok(Some(NoteEntry {
        size,
        modified: time,
        ..NoteEntry::of(&walked.path, &text)
    }))
}

/// What is known about a note without opening it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteMeta {
    pub path: String,
    pub title: String,
    pub size: u64,
    pub modified: Moment,
    pub tags: Vec<String>,
}

impl Vault {
    /// The notes of the vault that `visible` lets through (all of them without one), newest
    /// first, and by path among notes changed at the same time. It lists what search searches:
    /// the notes that can be opened, from the same snapshot, so it can be behind the vault as
    /// search can.
    pub fn notes(&self, visible: Option<&Filter>) -> Result<Vec<NoteMeta>> {
        let entries = self.snapshot()?;
        let mut notes: Vec<NoteMeta> = entries
            .iter()
            .filter(|(path, entry)| !entry.skipped && visible.is_none_or(|visible| visible(path)))
            .map(|(path, entry)| NoteMeta {
                path: path.clone(),
                title: entry.title.clone(),
                size: entry.size,
                modified: entry.modified,
                tags: entry.tags.clone(),
            })
            .collect();
        notes.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.path.cmp(&b.path)));

        Ok(notes)
    }
}
