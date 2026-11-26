//! Per-process disk I/O, sampled on a background thread.
//!
//! These counters are physical disk reads and writes as the kernel accounts them, so page-cache
//! hits do not show up. Without elevated privileges most systems only expose them for the
//! current user's processes.

use std::{
    sync::mpsc::SyncSender,
    thread,
    time::{Duration, Instant},
};

use anyhow::Context;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

use super::Signal;

/// Disk I/O one process did since the previous sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessIo {
    pub pid: u32,
    pub name: String,
    pub read_bytes: u64,
    pub written_bytes: u64,
}

/// One reading of every process that did disk I/O during `elapsed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessSample {
    pub elapsed: Duration,
    /// Only processes with non-zero I/O; absent ones were idle.
    pub processes: Vec<ProcessIo>,
}

/// Samples all processes every `interval` and sends each reading to `tx`.
///
/// The thread exits on its own once the receiving end of `tx` is dropped.
///
/// # Errors
///
/// Fails if process information is unavailable or the sampling thread cannot be spawned.
pub fn spawn_sampler(
    interval: Duration,
    tx: SyncSender<Signal>,
) -> anyhow::Result<thread::JoinHandle<()>> {
    let system = System::new().context("reading process information")?;
    thread::Builder::new()
        .name("process-sampler".to_owned())
        .spawn(move || sample_forever(system, interval, &tx))
        .context("spawning the process sampler thread")
}

fn sample_forever(mut system: System, interval: Duration, tx: &SyncSender<Signal>) {
    let refresh = ProcessRefreshKind::nothing().with_disk_usage();
    // The first refresh only establishes the baseline the next deltas are measured from.
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh);
    let mut last = Instant::now();
    loop {
        thread::sleep(interval);
        system.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh);
        let now = Instant::now();
        let sample = ProcessSample {
            elapsed: now.duration_since(last),
            processes: active_processes(&system),
        };
        last = now;
        if tx.send(Signal::Processes(sample)).is_err() {
            return;
        }
    }
}

fn active_processes(system: &System) -> Vec<ProcessIo> {
    system
        .processes()
        .iter()
        .filter_map(|(pid, process)| {
            let usage = process.disk_usage();
            (usage.read_bytes > 0 || usage.written_bytes > 0).then(|| ProcessIo {
                pid: pid.as_u32(),
                name: process.name().to_string_lossy().into_owned(),
                read_bytes: usage.read_bytes,
                written_bytes: usage.written_bytes,
            })
        })
        .collect()
}
