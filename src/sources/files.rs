//! File change events with byte deltas, from the OS file watcher (FSEvents, inotify, ...).
//!
//! Watchers report *that* a file changed, not by how much. We stat each changed path and diff
//! against the last size we saw, which turns events into bytes landing in (or leaving) a place.

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc::{SyncSender, TrySendError},
    time::Instant,
};

use anyhow::Context;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher, event::ModifyKind};

use super::Signal;

/// Upper bound on remembered file sizes, so watching a huge tree cannot grow memory without limit.
/// When full the cache is cleared; the cost is a few changes reported with an unknown (zero) delta.
const SIZE_CACHE_CAPACITY: usize = 250_000;

/// What happened to a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChangeKind {
    Created,
    Modified,
    Renamed,
    Removed,
}

impl ChangeKind {
    /// A short fixed-width label for display.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Created => "create",
            Self::Modified => "write",
            Self::Renamed => "move",
            Self::Removed => "delete",
        }
    }

    /// Maps a watcher event to the change it represents, or `None` for events that move no data
    /// (reads, metadata-only changes, unknown kinds).
    #[must_use]
    pub fn from_event(kind: &EventKind) -> Option<Self> {
        match kind {
            EventKind::Create(_) => Some(Self::Created),
            EventKind::Modify(ModifyKind::Name(_)) => Some(Self::Renamed),
            EventKind::Modify(ModifyKind::Metadata(_)) => None,
            EventKind::Modify(_) => Some(Self::Modified),
            EventKind::Remove(_) => Some(Self::Removed),
            _ => None,
        }
    }
}

/// One observed change to one path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub path: PathBuf,
    pub kind: ChangeKind,
    /// Bytes the path gained (positive) or lost (negative); zero when unknown or unchanged.
    pub delta: i64,
    pub at: Instant,
}

/// What a stat of a changed path found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// A regular file of this many bytes.
    File(u64),
    /// Something without a meaningful size (directory, symlink) or a path we may not stat.
    Other,
    /// Nothing is there any more.
    Missing,
}

impl Probe {
    /// Stats `path` without following symlinks.
    #[must_use]
    pub fn of(path: &Path) -> Self {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => Self::File(meta.len()),
            Ok(_) => Self::Other,
            Err(err) if err.kind() == io::ErrorKind::NotFound => Self::Missing,
            Err(_) => Self::Other,
        }
    }
}

/// Remembers file sizes so successive events can be turned into byte deltas.
#[derive(Debug)]
pub struct SizeCache {
    sizes: HashMap<PathBuf, u64>,
    capacity: usize,
}

impl SizeCache {
    /// Creates an empty cache that holds at most `capacity` paths.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            sizes: HashMap::new(),
            capacity,
        }
    }

    /// Records what is at `path` now and returns how many bytes were written (+) or freed (-).
    ///
    /// - A new file counts in full. A write to a file we have never seen has an unknown previous
    ///   size, so it reports zero and sets the baseline for the next write.
    /// - A rename writes no bytes. The path it leaves reports zero. The path it arrives at frees
    ///   whatever file it replaced. So an editor's atomic save (write a temp file, rename it over
    ///   the target) reads as N bytes written plus M freed, which is what happened on disk.
    pub fn observe(&mut self, path: &Path, kind: ChangeKind, probe: Probe) -> i64 {
        match (probe, kind) {
            (Probe::File(size), ChangeKind::Renamed) => {
                -self.remember(path, size).map_or(0, to_signed)
            }
            (Probe::File(size), _) => match self.remember(path, size) {
                Some(previous) => to_signed(size) - to_signed(previous),
                None if kind == ChangeKind::Created => to_signed(size),
                None => 0,
            },
            (Probe::Missing, ChangeKind::Renamed) => {
                self.sizes.remove(path);
                0
            }
            (Probe::Missing, _) => self
                .sizes
                .remove(path)
                .map_or(0, |previous| -to_signed(previous)),
            (Probe::Other, _) => 0,
        }
    }

    /// Stores the size now at `path`, returning the one stored before.
    fn remember(&mut self, path: &Path, size: u64) -> Option<u64> {
        if self.sizes.len() >= self.capacity && !self.sizes.contains_key(path) {
            self.sizes.clear();
        }
        self.sizes.insert(path.to_path_buf(), size)
    }

    /// Number of paths whose size is remembered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.sizes.len()
    }

    /// Whether no sizes are remembered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sizes.is_empty()
    }
}

fn to_signed(size: u64) -> i64 {
    i64::try_from(size).unwrap_or(i64::MAX)
}

/// Turns one watcher event into the changes it describes, stamping byte deltas from `cache`.
#[must_use]
pub fn changes_from(event: &Event, cache: &mut SizeCache) -> Vec<FileChange> {
    let Some(kind) = ChangeKind::from_event(&event.kind) else {
        return Vec::new();
    };
    let at = Instant::now();
    event
        .paths
        .iter()
        .map(|path| FileChange {
            path: path.clone(),
            kind,
            delta: cache.observe(path, kind, Probe::of(path)),
            at,
        })
        .collect()
}

/// Starts watching `root` recursively and sends each change to `tx`.
///
/// Watching stops when the returned watcher is dropped, so keep it alive.
///
/// When `tx` is full (a file storm such as a large checkout while the UI is busy), changes are
/// dropped rather than queued without limit, and the number dropped is reported as an error once
/// there is room again.
///
/// # Errors
///
/// Fails if the platform watcher cannot be created or cannot watch `root`.
pub fn watch(root: &Path, tx: SyncSender<Signal>) -> anyhow::Result<RecommendedWatcher> {
    let mut cache = SizeCache::new(SIZE_CACHE_CAPACITY);
    let mut dropped: u64 = 0;
    let mut watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
        let signals: Vec<Signal> = match result {
            Ok(event) => changes_from(&event, &mut cache)
                .into_iter()
                .map(Signal::File)
                .collect(),
            Err(err) => vec![Signal::Error(format!("file watcher: {err}"))],
        };
        for signal in signals {
            match tx.try_send(signal) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => dropped += 1,
                // The receiver is gone only when the app is shutting down.
                Err(TrySendError::Disconnected(_)) => return,
            }
        }
        if dropped > 0 {
            let notice = Signal::Error(format!("too many file changes: skipped {dropped}"));
            if tx.try_send(notice).is_ok() {
                dropped = 0;
            }
        }
    })
    .context("creating the file watcher")?;
    watcher
        .watch(root, RecursiveMode::Recursive)
        .with_context(|| format!("watching {}", root.display()))?;
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, CreateKind, DataChange, MetadataKind, RemoveKind, RenameMode};

    fn path(name: &str) -> PathBuf {
        PathBuf::from("/watched").join(name)
    }

    #[test]
    fn created_file_counts_in_full() {
        let mut cache = SizeCache::new(10);
        assert_eq!(
            cache.observe(&path("a"), ChangeKind::Created, Probe::File(100)),
            100
        );
    }

    #[test]
    fn writes_report_the_size_difference() {
        let mut cache = SizeCache::new(10);
        cache.observe(&path("a"), ChangeKind::Created, Probe::File(100));
        assert_eq!(
            cache.observe(&path("a"), ChangeKind::Modified, Probe::File(250)),
            150
        );
        assert_eq!(
            cache.observe(&path("a"), ChangeKind::Modified, Probe::File(50)),
            -200
        );
    }

    #[test]
    fn first_write_to_an_unseen_file_sets_a_baseline() {
        let mut cache = SizeCache::new(10);
        assert_eq!(
            cache.observe(&path("log"), ChangeKind::Modified, Probe::File(9000)),
            0
        );
        assert_eq!(
            cache.observe(&path("log"), ChangeKind::Modified, Probe::File(9100)),
            100
        );
    }

    #[test]
    fn removal_frees_the_last_known_size() {
        let mut cache = SizeCache::new(10);
        cache.observe(&path("a"), ChangeKind::Created, Probe::File(4096));
        assert_eq!(
            cache.observe(&path("a"), ChangeKind::Removed, Probe::Missing),
            -4096
        );
        assert!(cache.is_empty());
        assert_eq!(
            cache.observe(&path("ghost"), ChangeKind::Removed, Probe::Missing),
            0
        );
    }

    #[test]
    fn rename_writes_no_bytes() {
        let mut cache = SizeCache::new(10);
        cache.observe(&path("old"), ChangeKind::Created, Probe::File(700));
        assert_eq!(
            cache.observe(&path("old"), ChangeKind::Renamed, Probe::Missing),
            0
        );
        assert_eq!(
            cache.observe(&path("new"), ChangeKind::Renamed, Probe::File(700)),
            0
        );
        // The moved file is tracked under its new name.
        assert_eq!(
            cache.observe(&path("new"), ChangeKind::Modified, Probe::File(750)),
            50
        );
    }

    #[test]
    fn atomic_save_counts_bytes_written_and_freed_once() {
        let mut cache = SizeCache::new(10);
        cache.observe(&path("doc"), ChangeKind::Modified, Probe::File(0));
        cache.observe(&path("doc"), ChangeKind::Modified, Probe::File(1000));
        // The editor writes the new version to a temp file, then renames it over the original.
        let written = cache.observe(&path("doc.tmp"), ChangeKind::Created, Probe::File(1200));
        let away = cache.observe(&path("doc.tmp"), ChangeKind::Renamed, Probe::Missing);
        let replaced = cache.observe(&path("doc"), ChangeKind::Renamed, Probe::File(1200));
        assert_eq!((written, away, replaced), (1200, 0, -1000));
    }

    #[test]
    fn directories_carry_no_bytes() {
        let mut cache = SizeCache::new(10);
        assert_eq!(
            cache.observe(&path("dir"), ChangeKind::Created, Probe::Other),
            0
        );
        assert!(cache.is_empty());
    }

    #[test]
    fn cache_stays_within_capacity() {
        let mut cache = SizeCache::new(3);
        for i in 0..10 {
            cache.observe(&path(&i.to_string()), ChangeKind::Created, Probe::File(1));
            assert!(cache.len() <= 3, "len {} after {i}", cache.len());
        }
    }

    #[test]
    fn only_data_moving_events_are_kept() {
        let cases = [
            (
                EventKind::Create(CreateKind::File),
                Some(ChangeKind::Created),
            ),
            (
                EventKind::Modify(ModifyKind::Data(DataChange::Content)),
                Some(ChangeKind::Modified),
            ),
            (
                EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
                Some(ChangeKind::Renamed),
            ),
            (
                EventKind::Remove(RemoveKind::File),
                Some(ChangeKind::Removed),
            ),
            (
                EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)),
                None,
            ),
            (EventKind::Access(AccessKind::Any), None),
            (EventKind::Any, None),
        ];
        for (kind, want) in cases {
            assert_eq!(ChangeKind::from_event(&kind), want, "{kind:?}");
        }
    }

    #[test]
    fn probe_reads_real_files() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("data.bin");
        fs::write(&file, [0_u8; 321])?;
        assert_eq!(Probe::of(&file), Probe::File(321));
        assert_eq!(Probe::of(dir.path()), Probe::Other);
        assert_eq!(Probe::of(&dir.path().join("nope")), Probe::Missing);
        Ok(())
    }
}
