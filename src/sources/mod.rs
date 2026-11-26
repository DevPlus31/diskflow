//! Live data sources feeding the flow model over a channel.

pub mod files;
pub mod processes;
pub mod trace;

use files::FileChange;
use processes::ProcessSample;
use trace::TraceBatch;

/// One message from a background source to the UI thread.
#[derive(Debug)]
pub enum Signal {
    /// A file under the watched root changed.
    File(FileChange),
    /// A fresh reading of per-process disk I/O.
    Processes(ProcessSample),
    /// Kernel-traced file I/O since the previous batch (trace mode).
    Trace(TraceBatch),
    /// A source hit a recoverable problem worth showing to the user.
    Error(String),
}
