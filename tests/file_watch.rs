//! The real OS file watcher turns file writes into byte deltas.

use std::{
    fs,
    sync::mpsc,
    time::{Duration, Instant},
};

use diskflow::sources::{Signal, files};

/// FSEvents batches events, so allow generous time for delivery.
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(10);

#[test]
fn writing_a_file_reports_its_bytes() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    // Same canonical form as the app uses (no `\\?\` prefix on Windows).
    let root = dunce::canonicalize(dir.path())?;
    let (tx, rx) = mpsc::sync_channel(1024);
    let _watcher = files::watch(&root, tx)?;
    // Give the watcher a moment to start, so the write is not missed.
    std::thread::sleep(Duration::from_millis(300));

    let file = root.join("payload.bin");
    fs::write(&file, vec![7_u8; 50_000])?;

    let deadline = Instant::now() + DELIVERY_TIMEOUT;
    let mut landed = 0_i64;
    while Instant::now() < deadline && landed < 50_000 {
        let Ok(signal) = rx.recv_timeout(Duration::from_millis(200)) else {
            continue;
        };
        match signal {
            Signal::File(change) if change.path == file => landed += change.delta,
            Signal::Error(message) => anyhow::bail!("watcher error: {message}"),
            _ => {}
        }
    }
    assert_eq!(landed, 50_000, "bytes attributed to {}", file.display());
    Ok(())
}
