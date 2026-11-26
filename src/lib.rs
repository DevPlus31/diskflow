//! DiskFlow: watch data move through your filesystem in real time.
//!
//! Live sources feed one model:
//! - per-process disk I/O (who is moving bytes), sampled from the OS;
//! - file change events with size deltas (where those bytes land), from the OS file watcher;
//! - in trace mode (macOS, root), every file read and write via `fs_usage`, which links each
//!   process to the exact files it touches.
//!
//! The UI joins them through a central node and animates particles along each flow.

pub mod app;
pub mod flow;
pub mod format;
pub mod lanes;
pub mod particles;
pub mod rate;
pub mod sources;
pub mod ui;
