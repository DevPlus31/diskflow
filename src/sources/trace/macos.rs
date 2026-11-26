//! macOS backend: runs `fs_usage` and parses its output.

use std::{
    io::{BufRead, BufReader, Read},
    process::{Child, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex, mpsc::SyncSender},
};

use anyhow::{Context, bail};

use super::{
    parse::{FdTable, parse_line},
    session::Aggregate,
    session::spawn_thread,
};
use crate::sources::Signal;

/// A running `fs_usage`. Dropping it stops the trace.
#[derive(Debug)]
pub(super) struct FsUsage {
    child: Child,
}

impl Drop for FsUsage {
    fn drop(&mut self) {
        // Best effort: the process may already have exited, and Drop must not fail.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Starts `fs_usage` for every process except `excluded`, feeding `aggregate`.
pub(super) fn spawn(
    aggregate: &Arc<Mutex<Aggregate>>,
    excluded: &[u32],
    errors: SyncSender<Signal>,
) -> anyhow::Result<FsUsage> {
    if !running_as_root()? {
        bail!("--trace needs root to read kernel traces: run it with sudo");
    }
    let mut child = Command::new("fs_usage")
        .args(fs_usage_args(excluded))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting fs_usage")?;
    let stdout = child.stdout.take().context("capturing fs_usage output")?;
    let stderr = child.stderr.take().context("capturing fs_usage errors")?;

    spawn_thread("trace-reader", {
        let aggregate = Arc::clone(aggregate);
        move || read_trace(stdout, &aggregate)
    })?;
    spawn_thread("trace-errors", move || forward_errors(stderr, &errors))?;
    Ok(FsUsage { child })
}

/// Whether this process runs as root, which `fs_usage` requires.
fn running_as_root() -> anyhow::Result<bool> {
    let output = Command::new("id")
        .arg("-u")
        .output()
        .context("running `id -u`")?;
    Ok(String::from_utf8_lossy(&output.stdout).trim() == "0")
}

/// Arguments for `fs_usage`: wide output, file-system calls only, minus `exclude`.
fn fs_usage_args(exclude: &[u32]) -> Vec<String> {
    let fixed = ["-w", "-f", "filesys", "-e"].map(str::to_owned);
    fixed
        .into_iter()
        .chain(exclude.iter().map(u32::to_string))
        .collect()
}

fn read_trace(stdout: ChildStdout, aggregate: &Mutex<Aggregate>) {
    let mut reader = BufReader::new(stdout);
    let mut table = FdTable::new();
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        // Paths are not guaranteed to be UTF-8; a lossy copy still parses.
        let line = String::from_utf8_lossy(&buffer);
        let parsed = parse_line(&line);
        let recognised = parsed.is_some();
        let io = parsed.and_then(|line| table.apply(line));

        let mut aggregate = aggregate.lock().expect("trace aggregate lock poisoned");
        aggregate.count(recognised);
        if let Some(io) = io {
            aggregate.add(io);
        }
    }
    aggregate
        .lock()
        .expect("trace aggregate lock poisoned")
        .finish();
}

fn forward_errors(stderr: impl Read, tx: &SyncSender<Signal>) {
    for line in BufReader::new(stderr).lines() {
        let Ok(line) = line else { return };
        if !line.trim().is_empty() && tx.send(Signal::Error(format!("fs_usage: {line}"))).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_usage_excludes_every_given_pid() {
        assert_eq!(
            fs_usage_args(&[10, 20]),
            ["-w", "-f", "filesys", "-e", "10", "20"]
        );
    }
}
