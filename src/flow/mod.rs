//! The flow model: smoothed throughput per process, per directory, and (when tracing) per
//! process-to-directory link, plus recent history.

mod bucket;

pub use bucket::{bucket_for, bucket_within};

use std::{
    collections::{HashMap, HashSet, VecDeque, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::{
    rate::Ewma,
    sources::{
        files::FileChange,
        processes::ProcessSample,
        trace::{TraceBatch, TraceStats},
    },
};
use bucket::path_id;

/// Deepest directory grouping the user can pick.
pub const MAX_DEPTH: usize = 8;

/// How quickly process and link rates react; shorter is twitchier.
const PROCESS_TAU: Duration = Duration::from_millis(1500);
/// How quickly directory rates react. File events are burstier than process counters.
const PATH_TAU: Duration = Duration::from_secs(2);
/// Throughput samples kept for the sparkline.
const HISTORY_LEN: usize = 240;
/// File changes kept for the live log.
const RECENT_LEN: usize = 200;
/// Idle entries are dropped after this long, so the view follows what is happening now.
const IDLE_PRUNE_AFTER: Duration = Duration::from_secs(15);
/// Below this smoothed rate (bytes or events per second) an entry counts as idle.
const IDLE_EPSILON: f64 = 0.5;
/// Bytes one sizeless event counts as when ranking directories, so busy churn still surfaces.
const EVENT_WEIGHT_BYTES: f64 = 4096.0;

/// Where process and directory I/O numbers come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoSource {
    /// Physical disk I/O counters per process; directories from file-change events.
    Disk,
    /// Every file read and write traced by the kernel (root), linking processes to files.
    Trace,
}

/// System-wide throughput in bytes per second.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Throughput {
    pub read: f64,
    pub write: f64,
}

/// A process as the UI sees it: smoothed rates in bytes per second.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessView {
    /// Stable identifier: the pid when sampling, a hash of the name when tracing.
    pub id: u64,
    pub name: String,
    pub read: f64,
    pub write: f64,
}

impl ProcessView {
    /// Combined read and write rate.
    #[must_use]
    pub fn total(&self) -> f64 {
        self.read + self.write
    }
}

/// A directory as the UI sees it, with rates in bytes (or events) per second.
#[derive(Debug, Clone, PartialEq)]
pub struct PathView {
    /// Stable identifier for the directory, for keying animation lanes.
    pub id: u64,
    /// The directory, relative to the watched root.
    pub dir: PathBuf,
    /// Bytes landing in files, from size changes.
    pub grow: f64,
    /// Bytes freed by deletes and truncation, from size changes.
    pub shrink: f64,
    /// File-change events.
    pub events: f64,
    /// Bytes read from files here (trace mode).
    pub read: f64,
    /// Bytes written to files here (trace mode).
    pub write: f64,
}

impl PathView {
    /// Ranking score: bytes moved, with each event counted as a small write.
    #[must_use]
    pub fn activity(&self) -> f64 {
        self.grow + self.shrink + self.events * EVENT_WEIGHT_BYTES + self.read + self.write
    }
}

/// Traffic between one process and one directory (trace mode).
#[derive(Debug, Clone, PartialEq)]
pub struct LinkView {
    /// Stable identifier for this process-directory pair.
    pub id: u64,
    /// The [`ProcessView::id`] at one end.
    pub process: u64,
    /// The [`PathView::id`] at the other end.
    pub path: u64,
    pub read: f64,
    pub write: f64,
}

/// Something with a smoothed read and write rate, fed one sample per batch.
trait ReadWrite {
    fn read_write_mut(&mut self) -> (&mut Ewma, &mut Ewma);
    fn mark_active(&mut self, now: Instant);

    fn update(&mut self, (read, write): (f64, f64), dt: Duration, now: Instant) {
        let (r, w) = self.read_write_mut();
        r.update(read, dt);
        w.update(write, dt);
        if read + write > 0.0 {
            self.mark_active(now);
        }
    }
}

#[derive(Debug)]
struct ProcessFlow {
    name: String,
    read: Ewma,
    write: Ewma,
    last_active: Instant,
}

impl ProcessFlow {
    fn new(name: &str, now: Instant) -> Self {
        Self {
            name: name.to_owned(),
            read: Ewma::new(PROCESS_TAU),
            write: Ewma::new(PROCESS_TAU),
            last_active: now,
        }
    }

    fn total(&self) -> f64 {
        self.read.value() + self.write.value()
    }
}

impl ReadWrite for ProcessFlow {
    fn read_write_mut(&mut self) -> (&mut Ewma, &mut Ewma) {
        (&mut self.read, &mut self.write)
    }
    fn mark_active(&mut self, now: Instant) {
        self.last_active = now;
    }
}

#[derive(Debug)]
struct PathFlow {
    id: u64,
    grow: Ewma,
    shrink: Ewma,
    events: Ewma,
    read: Ewma,
    write: Ewma,
    last_change: Instant,
}

impl PathFlow {
    fn new(dir: &Path, now: Instant) -> Self {
        Self {
            id: path_id(dir),
            grow: Ewma::new(PATH_TAU),
            shrink: Ewma::new(PATH_TAU),
            events: Ewma::new(PATH_TAU),
            read: Ewma::new(PROCESS_TAU),
            write: Ewma::new(PROCESS_TAU),
            last_change: now,
        }
    }

    fn view(&self, dir: &Path) -> PathView {
        PathView {
            id: self.id,
            dir: dir.to_path_buf(),
            grow: self.grow.value(),
            shrink: self.shrink.value(),
            events: self.events.value(),
            read: self.read.value(),
            write: self.write.value(),
        }
    }
}

impl ReadWrite for PathFlow {
    fn read_write_mut(&mut self) -> (&mut Ewma, &mut Ewma) {
        (&mut self.read, &mut self.write)
    }
    fn mark_active(&mut self, now: Instant) {
        self.last_change = now;
    }
}

#[derive(Debug)]
struct LinkFlow {
    id: u64,
    read: Ewma,
    write: Ewma,
    last_active: Instant,
}

impl LinkFlow {
    fn new(key: &LinkKey, now: Instant) -> Self {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        Self {
            id: hasher.finish(),
            read: Ewma::new(PROCESS_TAU),
            write: Ewma::new(PROCESS_TAU),
            last_active: now,
        }
    }

    fn total(&self) -> f64 {
        self.read.value() + self.write.value()
    }
}

impl ReadWrite for LinkFlow {
    fn read_write_mut(&mut self) -> (&mut Ewma, &mut Ewma) {
        (&mut self.read, &mut self.write)
    }
    fn mark_active(&mut self, now: Instant) {
        self.last_active = now;
    }
}

/// A process (by id) and a directory (relative to the root).
type LinkKey = (u64, PathBuf);

/// Changes to one directory not yet folded into its rates.
#[derive(Debug, Default, Clone, Copy)]
struct Pending {
    grow: u64,
    shrink: u64,
    events: u32,
}

/// Everything the UI shows, updated from file changes and process or trace samples.
#[derive(Debug)]
pub struct FlowModel {
    root: PathBuf,
    depth: usize,
    source: IoSource,
    processes: HashMap<u64, ProcessFlow>,
    paths: HashMap<PathBuf, PathFlow>,
    links: HashMap<LinkKey, LinkFlow>,
    pending: HashMap<PathBuf, Pending>,
    totals: Throughput,
    history: VecDeque<Throughput>,
    recent: VecDeque<FileChange>,
    trace_stats: TraceStats,
    last_tick: Instant,
}

impl FlowModel {
    /// Creates an empty model for changes under `root`, grouped `depth` directories deep.
    ///
    /// `depth` is clamped to `1..=MAX_DEPTH`.
    #[must_use]
    pub fn new(root: PathBuf, depth: usize, source: IoSource, now: Instant) -> Self {
        Self {
            root,
            depth: depth.clamp(1, MAX_DEPTH),
            source,
            processes: HashMap::new(),
            paths: HashMap::new(),
            links: HashMap::new(),
            pending: HashMap::new(),
            totals: Throughput::default(),
            history: VecDeque::with_capacity(HISTORY_LEN),
            recent: VecDeque::with_capacity(RECENT_LEN),
            trace_stats: TraceStats::default(),
            last_tick: now,
        }
    }

    /// The watched directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// How many directory levels below the root changes are grouped by.
    #[must_use]
    pub fn depth(&self) -> usize {
        self.depth
    }

    /// Where the I/O numbers come from.
    #[must_use]
    pub fn source(&self) -> IoSource {
        self.source
    }

    /// Running counts of trace output, for showing that tracing works.
    #[must_use]
    pub fn trace_stats(&self) -> TraceStats {
        self.trace_stats
    }

    /// Regroups by a new depth (clamped to `1..=MAX_DEPTH`).
    ///
    /// Directory and link rates restart from zero, since old groups do not map onto new ones.
    pub fn set_depth(&mut self, depth: usize) {
        let depth = depth.clamp(1, MAX_DEPTH);
        if depth != self.depth {
            self.depth = depth;
            self.paths.clear();
            self.links.clear();
            self.pending.clear();
        }
    }

    /// Queues a file change; it shows in directory rates on the next [`tick`](Self::tick).
    pub fn record_file_change(&mut self, change: FileChange) {
        let dir = bucket_for(&self.root, &change.path, self.depth);
        let pending = self.pending.entry(dir).or_default();
        pending.events = pending.events.saturating_add(1);
        if change.delta > 0 {
            pending.grow = pending.grow.saturating_add(change.delta.unsigned_abs());
        } else if change.delta < 0 {
            pending.shrink = pending.shrink.saturating_add(change.delta.unsigned_abs());
        }
        if self.recent.len() == RECENT_LEN {
            self.recent.pop_back();
        }
        self.recent.push_front(change);
    }

    /// Folds a process I/O reading into per-process rates and the throughput history.
    pub fn record_process_sample(&mut self, sample: &ProcessSample, now: Instant) {
        let dt = sample.elapsed;
        if dt.is_zero() {
            return;
        }
        let secs = dt.as_secs_f64();
        let mut rates = HashMap::with_capacity(sample.processes.len());
        for io in &sample.processes {
            let id = u64::from(io.pid);
            let flow = self
                .processes
                .entry(id)
                .or_insert_with(|| ProcessFlow::new(&io.name, now));
            if flow.name != io.name {
                // The pid was reused by a different program, which must not inherit its rates.
                *flow = ProcessFlow::new(&io.name, now);
            }
            let rate = (io.read_bytes as f64 / secs, io.written_bytes as f64 / secs);
            rates.insert(id, rate);
        }
        self.totals = sum(rates.values());
        // Every sampled pid was inserted above, so `make` never runs.
        fold(&mut self.processes, rates, dt, now, |_| {
            ProcessFlow::new("", now)
        });
        self.push_history();
    }

    /// Folds a trace batch into process, directory, and link rates and the throughput history.
    pub fn record_trace(&mut self, batch: &TraceBatch, now: Instant) {
        self.trace_stats = batch.stats;
        let dt = batch.elapsed;
        if dt.is_zero() {
            return;
        }
        let secs = dt.as_secs_f64();
        let mut processes: HashMap<u64, (f64, f64)> = HashMap::new();
        let mut paths: HashMap<PathBuf, (f64, f64)> = HashMap::new();
        let mut links: HashMap<LinkKey, (f64, f64)> = HashMap::new();
        let add = |slot: &mut (f64, f64), read: f64, write: f64| {
            slot.0 += read;
            slot.1 += write;
        };

        for flow in &batch.flows {
            let id = name_id(&flow.process);
            self.processes
                .entry(id)
                .or_insert_with(|| ProcessFlow::new(&flow.process, now));
            let (read, write) = (flow.read as f64 / secs, flow.write as f64 / secs);
            add(processes.entry(id).or_default(), read, write);
            let dir = flow
                .path
                .as_deref()
                .and_then(|path| bucket_within(&self.root, path, self.depth));
            if let Some(dir) = dir {
                add(links.entry((id, dir.clone())).or_default(), read, write);
                add(paths.entry(dir).or_default(), read, write);
            }
        }

        self.totals = sum(processes.values());
        // Every traced process was inserted above, so `make` never runs for processes.
        fold(&mut self.processes, processes, dt, now, |_| {
            ProcessFlow::new("", now)
        });
        fold(&mut self.paths, paths, dt, now, |dir| {
            PathFlow::new(dir, now)
        });
        fold(&mut self.links, links, dt, now, |key| {
            LinkFlow::new(key, now)
        });
        self.push_history();
    }

    fn push_history(&mut self) {
        if self.history.len() == HISTORY_LEN {
            self.history.pop_front();
        }
        self.history.push_back(self.totals);
    }

    /// Restarts the tick clock after a pause, so the paused time is not averaged into rates.
    pub fn resume(&mut self, now: Instant) {
        self.last_tick = now;
    }

    /// Folds queued file changes into directory rates and drops entries that went idle.
    pub fn tick(&mut self, now: Instant) {
        let dt = now.saturating_duration_since(self.last_tick);
        if dt.is_zero() {
            return;
        }
        self.last_tick = now;
        let secs = dt.as_secs_f64();
        let mut pending = std::mem::take(&mut self.pending);

        for (dir, flow) in &mut self.paths {
            apply_pending(flow, pending.remove(dir).unwrap_or_default(), dt, secs, now);
        }
        for (dir, changes) in pending {
            let mut flow = PathFlow::new(&dir, now);
            apply_pending(&mut flow, changes, dt, secs, now);
            self.paths.insert(dir, flow);
        }
        self.prune(now);
    }

    fn prune(&mut self, now: Instant) {
        let fresh = |since: Instant| now.saturating_duration_since(since) < IDLE_PRUNE_AFTER;
        self.processes
            .retain(|_, flow| fresh(flow.last_active) || flow.total() > IDLE_EPSILON);
        self.paths.retain(|dir, flow| {
            fresh(flow.last_change) || flow.view(dir).activity() > IDLE_EPSILON
        });
        self.links
            .retain(|_, flow| fresh(flow.last_active) || flow.total() > IDLE_EPSILON);
    }

    /// The `n` busiest processes, busiest first. Idle processes are left out.
    #[must_use]
    pub fn top_processes(&self, n: usize) -> Vec<ProcessView> {
        let mut views: Vec<ProcessView> = self
            .processes
            .iter()
            .filter(|(_, flow)| flow.total() > IDLE_EPSILON)
            .map(|(&id, flow)| ProcessView {
                id,
                name: flow.name.clone(),
                read: flow.read.value(),
                write: flow.write.value(),
            })
            .collect();
        views.sort_by(|a, b| b.total().total_cmp(&a.total()).then(a.id.cmp(&b.id)));
        views.truncate(n);
        views
    }

    /// The `n` busiest directories, busiest first. Idle directories are left out.
    #[must_use]
    pub fn top_paths(&self, n: usize) -> Vec<PathView> {
        let mut views: Vec<PathView> = self
            .paths
            .iter()
            .map(|(dir, flow)| flow.view(dir))
            .filter(|view| view.activity() > IDLE_EPSILON)
            .collect();
        views.sort_by(|a, b| {
            b.activity()
                .total_cmp(&a.activity())
                .then(a.dir.cmp(&b.dir))
        });
        views.truncate(n);
        views
    }

    /// Active links whose process is among `processes` and whose directory is among `paths`.
    #[must_use]
    pub fn links_between(&self, processes: &[ProcessView], paths: &[PathView]) -> Vec<LinkView> {
        let process_ids: HashSet<u64> = processes.iter().map(|p| p.id).collect();
        let path_ids: HashSet<u64> = paths.iter().map(|p| p.id).collect();
        let mut views: Vec<LinkView> = self
            .links
            .iter()
            .filter(|(_, flow)| flow.total() > IDLE_EPSILON)
            .map(|((process, dir), flow)| LinkView {
                id: flow.id,
                process: *process,
                path: path_id(dir),
                read: flow.read.value(),
                write: flow.write.value(),
            })
            .filter(|link| process_ids.contains(&link.process) && path_ids.contains(&link.path))
            .collect();
        views.sort_by_key(|link| link.id);
        views
    }

    /// System-wide throughput from the latest sample.
    #[must_use]
    pub fn totals(&self) -> Throughput {
        self.totals
    }

    /// Bytes per second currently landing in files under the root, from size changes.
    #[must_use]
    pub fn landing_rate(&self) -> f64 {
        self.paths.values().map(|flow| flow.grow.value()).sum()
    }

    /// Throughput history, oldest first.
    #[must_use]
    pub fn history(&self) -> &VecDeque<Throughput> {
        &self.history
    }

    /// Recent file changes, newest first.
    pub fn recent(&self) -> impl Iterator<Item = &FileChange> {
        self.recent.iter()
    }
}

/// Updates every flow in `map` with its sample in `samples` (zero if absent, so idle entries
/// decay), creating flows for new keys with `make`.
fn fold<K: Eq + Hash, F: ReadWrite>(
    map: &mut HashMap<K, F>,
    mut samples: HashMap<K, (f64, f64)>,
    dt: Duration,
    now: Instant,
    make: impl Fn(&K) -> F,
) {
    for (key, flow) in map.iter_mut() {
        flow.update(samples.remove(key).unwrap_or_default(), dt, now);
    }
    for (key, sample) in samples {
        let mut flow = make(&key);
        flow.update(sample, dt, now);
        map.insert(key, flow);
    }
}

fn sum<'a>(rates: impl Iterator<Item = &'a (f64, f64)>) -> Throughput {
    rates.fold(Throughput::default(), |acc, (read, write)| Throughput {
        read: acc.read + read,
        write: acc.write + write,
    })
}

fn apply_pending(flow: &mut PathFlow, changes: Pending, dt: Duration, secs: f64, now: Instant) {
    flow.grow.update(changes.grow as f64 / secs, dt);
    flow.shrink.update(changes.shrink as f64 / secs, dt);
    flow.events.update(f64::from(changes.events) / secs, dt);
    if changes.events > 0 {
        flow.last_change = now;
    }
}

/// Process identity when tracing: `fs_usage` gives names, not pids.
fn name_id(name: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests;
