//! The full screen renders the live data it is given.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use diskflow::{
    app::App,
    flow::{FlowModel, IoSource},
    sources::{
        Signal,
        files::{ChangeKind, FileChange},
        processes::{ProcessIo, ProcessSample},
        trace::{TraceBatch, TraceFlow, TraceStats},
    },
    ui,
};
use ratatui::{Terminal, backend::TestBackend};

/// A folder label as the flow view prints it, with this platform's separator.
fn folder(parts: &[&str]) -> String {
    let dir: PathBuf = parts.iter().collect();
    format!("{}{}", dir.display(), std::path::MAIN_SEPARATOR)
}

fn screen_text(terminal: &Terminal<TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    let width = usize::from(buffer.area.width);
    let cells: Vec<&str> = buffer.content().iter().map(|cell| cell.symbol()).collect();
    cells
        .chunks(width)
        .map(|row| row.concat())
        .collect::<Vec<_>>()
        .join("\n")
}

fn busy_app() -> App {
    let root = PathBuf::from("/work/project");
    let start = Instant::now();
    let mut app = App::new(FlowModel::new(root.clone(), 2, IoSource::Disk, start));
    app.handle(
        Signal::Processes(ProcessSample {
            elapsed: Duration::from_secs(1),
            processes: vec![ProcessIo {
                pid: 900,
                name: "rustc".to_owned(),
                read_bytes: 2 << 20,
                written_bytes: 12 << 20,
            }],
        }),
        start,
    );
    app.handle(
        Signal::File(FileChange {
            path: root.join("target/debug/diskflow"),
            kind: ChangeKind::Created,
            delta: 12 << 20,
            at: start,
        }),
        start,
    );
    app.tick(start + Duration::from_millis(500));
    app.animate(Duration::from_secs(1));
    app
}

#[test]
fn renders_processes_disk_and_destinations() -> anyhow::Result<()> {
    let mut terminal = Terminal::new(TestBackend::new(140, 40))?;
    let mut app = busy_app();
    terminal.draw(|frame| ui::draw(frame, &mut app))?;
    let screen = screen_text(&terminal);

    let center = if cfg!(windows) { "I/O" } else { "DISK" };
    let target = folder(&["target", "debug"]);
    for expected in ["DiskFlow", "rustc", center, &target, "+12.0 MiB", "create"] {
        assert!(
            screen.contains(expected),
            "missing {expected:?} in:\n{screen}"
        );
    }
    Ok(())
}

#[test]
fn small_terminals_get_a_hint_instead_of_a_garbled_view() -> anyhow::Result<()> {
    let mut terminal = Terminal::new(TestBackend::new(60, 30))?;
    let mut app = busy_app();
    terminal.draw(|frame| ui::draw(frame, &mut app))?;
    assert!(screen_text(&terminal).contains("Enlarge the terminal"));
    Ok(())
}

fn traced_app() -> App {
    let root = PathBuf::from("/work/project");
    let start = Instant::now();
    let mut app = App::new(FlowModel::new(root.clone(), 2, IoSource::Trace, start));
    let flow = |process: &str, rel: Option<&str>, read: u64, write: u64| TraceFlow {
        process: process.to_owned(),
        path: rel.map(|rel| root.join(rel)),
        read,
        write,
    };
    app.handle(
        Signal::Trace(TraceBatch {
            elapsed: Duration::from_secs(1),
            flows: vec![
                flow("rustc", Some("target/debug/diskflow"), 0, 12 << 20),
                flow("rustc", Some("src/ui/flow_view.rs"), 40 << 10, 0),
                flow("nvim", Some("src/ui/flow_view.rs"), 0, 6 << 10),
                flow(
                    "Google Chrome",
                    Some("/Users/me/Library/x"),
                    3 << 20,
                    1 << 20,
                ),
                flow("Spotlight", None, 900 << 10, 0),
            ],
            stats: TraceStats {
                lines: 48_210,
                recognised: 31_877,
            },
        }),
        start,
    );
    for _ in 0..30 {
        app.animate(Duration::from_millis(33));
    }
    app
}

#[test]
fn trace_mode_renders_links_and_trace_status() -> anyhow::Result<()> {
    let mut terminal = Terminal::new(TestBackend::new(150, 40))?;
    let mut app = traced_app();
    terminal.draw(|frame| ui::draw(frame, &mut app))?;
    let screen = screen_text(&terminal);
    if std::env::var_os("DISKFLOW_PRINT_SCREEN").is_some() {
        println!("{screen}");
    }

    let records = if cfg!(windows) { "events" } else { "lines" };
    let status = format!("traced 48K {records}, 66% used");
    let (target, src) = (folder(&["target", "debug"]), folder(&["src", "ui"]));
    for expected in [
        "TRACE",
        "FILESYSTEM",
        &status,
        "file I/O (traced)",
        "rustc",
        "nvim",
        "Google Chrome",
        &target,
        &src,
    ] {
        assert!(
            screen.contains(expected),
            "missing {expected:?} in:\n{screen}"
        );
    }
    assert!(
        !screen.contains("Library"),
        "paths outside the root are not shown:\n{screen}"
    );
    Ok(())
}
