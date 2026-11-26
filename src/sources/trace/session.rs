//! The platform-independent half of a trace session: accumulating I/O, flushing batches to the
//! UI, and deciding which processes to leave out.

use std::{
    collections::HashMap,
    mem,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc::SyncSender},
    thread,
    time::Instant,
};

use anyhow::Context;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

use super::{
    FLUSH_EVERY, TraceBatch, TraceFlow, TraceStats,
    parse::{IoOp, TraceIo},
};
use crate::sources::Signal;

/// Most ancestors followed; a guard against a malformed process table.
const MAX_ANCESTRY: usize = 64;

/// The running platform backend.
#[cfg(target_os = "macos")]
pub(super) type Backend = super::macos::FsUsage;
#[cfg(windows)]
pub(super) type Backend = super::windows::EtwSession;

/// Starts the platform backend and the flusher that sends its batches to `tx`.
pub(super) fn spawn(tx: SyncSender<Signal>) -> anyhow::Result<Backend> {
    let aggregate = Arc::new(Mutex::new(Aggregate::new(Instant::now())));
    let excluded = excluded_pids();
    #[cfg(target_os = "macos")]
    let backend = super::macos::spawn(&aggregate, &excluded, tx.clone())?;
    #[cfg(windows)]
    let backend = super::windows::spawn(&aggregate, &excluded)?;
    spawn_thread("trace-flusher", move || flush_periodically(&aggregate, &tx))?;
    Ok(backend)
}

/// I/O accumulated between flushes, shared by a platform backend and the flusher thread.
#[derive(Debug)]
pub(super) struct Aggregate {
    flows: HashMap<(String, Option<PathBuf>), (u64, u64)>,
    stats: TraceStats,
    last_flush: Instant,
    finished: bool,
}

impl Aggregate {
    fn new(now: Instant) -> Self {
        Self {
            flows: HashMap::new(),
            stats: TraceStats::default(),
            last_flush: now,
            finished: false,
        }
    }

    /// Counts one trace record, and whether it was recognised.
    pub(super) fn count(&mut self, recognised: bool) {
        self.stats.lines += 1;
        if recognised {
            self.stats.recognised += 1;
        }
    }

    pub(super) fn add(&mut self, io: TraceIo) {
        let (read, write) = self.flows.entry((io.process, io.path)).or_default();
        match io.op {
            IoOp::Read => *read = read.saturating_add(io.bytes),
            IoOp::Write => *write = write.saturating_add(io.bytes),
        }
    }

    /// Marks the trace as ended; the flusher reports it after sending what is left.
    pub(super) fn finish(&mut self) {
        self.finished = true;
    }

    fn take_batch(&mut self, now: Instant) -> TraceBatch {
        let flows = mem::take(&mut self.flows)
            .into_iter()
            .map(|((process, path), (read, write))| TraceFlow {
                process,
                path,
                read,
                write,
            })
            .collect();
        let elapsed = now.saturating_duration_since(self.last_flush);
        self.last_flush = now;
        TraceBatch {
            elapsed,
            flows,
            stats: self.stats,
        }
    }
}

pub(super) fn spawn_thread(name: &str, body: impl FnOnce() + Send + 'static) -> anyhow::Result<()> {
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(body)
        .with_context(|| format!("spawning the {name} thread"))?;
    Ok(())
}

fn flush_periodically(aggregate: &Mutex<Aggregate>, tx: &SyncSender<Signal>) {
    loop {
        thread::sleep(FLUSH_EVERY);
        let (batch, finished) = {
            let mut aggregate = aggregate.lock().expect("trace aggregate lock poisoned");
            (aggregate.take_batch(Instant::now()), aggregate.finished)
        };
        if tx.send(Signal::Trace(batch)).is_err() {
            return;
        }
        if finished {
            let message = "the kernel trace stopped: file I/O is no longer traced".to_owned();
            let _ = tx.send(Signal::Error(message));
            return;
        }
    }
}

/// Process names whose ancestors are not excluded: they host every program the user starts,
/// so hiding them would hide real work (Explorer copying files, for one).
const SESSION_ROOTS: [&str; 7] = [
    "launchd",
    "explorer.exe",
    "svchost.exe",
    "services.exe",
    "wininit.exe",
    "winlogon.exe",
    "sihost.exe",
];

/// This process and its ancestors (`sudo`, the shell, the terminal), stopping before a session
/// root such as `launchd` or `explorer.exe`.
fn excluded_pids() -> Vec<u32> {
    let me = std::process::id();
    let Ok(mut system) = System::new() else {
        return vec![me];
    };
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    ancestry(me, |pid| {
        let parent = system.process(Pid::from_u32(pid))?.parent()?;
        let name = system.process(parent)?.name().to_string_lossy();
        let is_root = SESSION_ROOTS
            .iter()
            .any(|root| name.eq_ignore_ascii_case(root));
        (!is_root).then_some(parent.as_u32())
    })
}

/// `start` followed by its parent, grandparent and so on, stopping at pid 1 or below (`launchd`,
/// `init`, Windows' System and Idle), at an unknown parent, or at a cycle.
fn ancestry(start: u32, parent_of: impl Fn(u32) -> Option<u32>) -> Vec<u32> {
    let mut chain = vec![start];
    while chain.len() < MAX_ANCESTRY {
        let Some(&last) = chain.last() else { break };
        match parent_of(last) {
            Some(parent) if parent > 1 && !chain.contains(&parent) => chain.push(parent),
            _ => break,
        }
    }
    chain
}

#[cfg(test)]
mod tests {
    use super::*;

    fn io(process: &str, path: Option<&str>, op: IoOp, bytes: u64) -> TraceIo {
        TraceIo {
            process: process.to_owned(),
            path: path.map(PathBuf::from),
            op,
            bytes,
        }
    }

    #[test]
    fn ancestry_climbs_to_just_below_launchd() {
        // diskflow 900 <- sudo monitor 800 <- sudo 700 <- zsh 600 <- Terminal 500 <- launchd 1
        let parents = HashMap::from([(900, 800), (800, 700), (700, 600), (600, 500), (500, 1)]);
        let chain = ancestry(900, |pid| parents.get(&pid).copied());
        assert_eq!(chain, [900, 800, 700, 600, 500]);
    }

    #[test]
    fn ancestry_stops_at_unknown_parents_and_cycles() {
        assert_eq!(ancestry(5, |_| None), [5]);
        let cycle = HashMap::from([(5, 6), (6, 5)]);
        assert_eq!(ancestry(5, |pid| cycle.get(&pid).copied()), [5, 6]);
    }

    #[cfg(unix)]
    #[test]
    fn the_real_parent_is_excluded() {
        let pids = excluded_pids();
        assert_eq!(pids.first(), Some(&std::process::id()));
        assert!(
            pids.contains(&std::os::unix::process::parent_id()),
            "{pids:?}"
        );
    }

    #[test]
    fn aggregate_sums_per_process_and_file_then_resets() {
        let start = Instant::now();
        let mut aggregate = Aggregate::new(start);
        for recognised in [true, true, true, true, false] {
            aggregate.count(recognised);
        }
        aggregate.add(io("cc", Some("/a.o"), IoOp::Write, 100));
        aggregate.add(io("cc", Some("/a.o"), IoOp::Write, 50));
        aggregate.add(io("cc", Some("/a.c"), IoOp::Read, 30));
        aggregate.add(io("cc", None, IoOp::Write, 7));

        let mut batch = aggregate.take_batch(start + FLUSH_EVERY);
        batch.flows.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(batch.elapsed, FLUSH_EVERY);
        assert_eq!(
            batch.stats,
            TraceStats {
                lines: 5,
                recognised: 4
            }
        );
        let summary: Vec<(Option<&str>, u64, u64)> = batch
            .flows
            .iter()
            .map(|f| (f.path.as_deref().and_then(|p| p.to_str()), f.read, f.write))
            .collect();
        assert_eq!(
            summary,
            [(None, 0, 7), (Some("/a.c"), 30, 0), (Some("/a.o"), 0, 150)]
        );

        assert!(
            aggregate
                .take_batch(start + FLUSH_EVERY * 2)
                .flows
                .is_empty()
        );
    }
}
