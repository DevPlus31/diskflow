//! Kernel-traced file I/O (requires root or Administrator): which process read or wrote how many
//! bytes of which file.
//!
//! Each platform has a backend that turns its kernel trace into [`TraceIo`]s:
//! - macOS: the `fs_usage` tool (see `macos`, with line parsing in [`parse`]);
//! - Windows: the `Microsoft-Windows-Kernel-File` ETW provider (see `windows`, with event
//!   handling in [`kernel_file`]).
//!
//! The shared `session` part accumulates those and a flusher thread sends them to the UI as a
//! [`TraceBatch`] every [`FLUSH_EVERY`]. Platforms without a backend compile only the types.

pub mod kernel_file;
#[cfg(target_os = "macos")]
mod macos;
pub mod parse;
#[cfg(any(target_os = "macos", windows))]
mod session;
#[cfg(windows)]
mod windows;

use std::{path::PathBuf, sync::mpsc::SyncSender, time::Duration};

use super::Signal;

/// How often aggregated I/O is sent to the UI.
pub const FLUSH_EVERY: Duration = Duration::from_millis(250);

/// Bytes one process moved to or from one file during a batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceFlow {
    pub process: String,
    /// `None` for handles whose file is unknown (opened before tracing, pipes, sockets).
    pub path: Option<PathBuf>,
    pub read: u64,
    pub write: u64,
}

/// Running counts of trace output, to show that parsing works.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TraceStats {
    /// Trace records received: `fs_usage` lines on macOS, ETW events on Windows.
    pub lines: u64,
    /// Records recognised as an open, close, read or write.
    pub recognised: u64,
}

/// Everything traced since the previous batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceBatch {
    pub elapsed: Duration,
    pub flows: Vec<TraceFlow>,
    pub stats: TraceStats,
}

/// A running kernel trace. Dropping it stops the trace.
#[derive(Debug)]
pub struct Tracer {
    #[cfg(any(target_os = "macos", windows))]
    _backend: session::Backend,
}

/// Starts tracing every process's file I/O and sends a [`TraceBatch`] to `tx` periodically.
///
/// Our own process and its ancestors are excluded: under `sudo`, the `sudo` processes and the
/// terminal relay every frame we draw, which would otherwise show up as traffic caused by
/// watching.
///
/// # Errors
///
/// Fails without root or Administrator rights, or when the platform trace cannot be started.
#[cfg(any(target_os = "macos", windows))]
pub fn spawn(tx: SyncSender<Signal>) -> anyhow::Result<Tracer> {
    session::spawn(tx).map(|backend| Tracer { _backend: backend })
}

/// Starts tracing every process's file I/O.
///
/// # Errors
///
/// Always: there is no trace backend for this platform.
#[cfg(not(any(target_os = "macos", windows)))]
pub fn spawn(_tx: SyncSender<Signal>) -> anyhow::Result<Tracer> {
    anyhow::bail!("--trace is available on macOS (fs_usage) and Windows (ETW) only")
}
