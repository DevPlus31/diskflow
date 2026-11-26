use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use clap::Parser;
use crossterm::event::{self, Event, KeyEventKind};
use diskflow::{
    app::App,
    flow::{FlowModel, IoSource, MAX_DEPTH},
    sources::{
        Signal, files, processes,
        trace::{self, Tracer},
    },
    ui,
};
use ratatui::DefaultTerminal;

/// Target time between frames (about 30 fps).
const FRAME: Duration = Duration::from_millis(33);
/// Signals buffered between the sources and the UI; a file storm beyond this is dropped.
const CHANNEL_CAPACITY: usize = 65_536;
/// How often queued file changes are folded into directory rates.
const STATS_EVERY: Duration = Duration::from_millis(250);

/// Watch data move through your filesystem in real time.
///
/// Left: processes reading and writing the disk. Right: the folders under PATH where bytes are
/// landing or being freed. With --trace (macOS with sudo, or Windows as Administrator), each
/// process is linked to the exact files it reads and writes.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// Directory to watch for file changes.
    #[arg(default_value = ".")]
    path: PathBuf,

    /// How many directory levels below PATH to group changes by (1-8; +/- while running).
    #[arg(short, long, default_value_t = 2)]
    depth: usize,

    /// Process I/O sampling interval, in milliseconds (100-10000).
    #[arg(short, long, default_value_t = 500, value_parser = clap::value_parser!(u64).range(100..=10_000))]
    interval: u64,

    /// Trace every file read and write, linking processes to files. Uses fs_usage on macOS
    /// (run with sudo) and ETW on Windows (run in an Administrator terminal).
    #[arg(short, long)]
    trace: bool,
}

/// The background source of process I/O, kept alive for the whole run.
enum Feed {
    /// Unprivileged per-process disk counters.
    Sampler(JoinHandle<()>),
    /// Kernel tracing; stops when dropped.
    Tracer(
        // Platforms without a trace backend have an empty `Tracer`, which the lint ignores.
        #[cfg_attr(
            any(target_os = "macos", windows),
            expect(
                dead_code,
                reason = "held only so that dropping it stops the kernel trace"
            )
        )]
        Tracer,
    ),
}

impl Feed {
    /// A problem to show if the feed died without saying so itself.
    fn failure(&self) -> Option<&'static str> {
        match self {
            // The sampler only returns early if it panicked, since the receiver is still alive.
            Self::Sampler(handle) if handle.is_finished() => {
                Some("process sampler stopped: process I/O is no longer updating")
            }
            // The tracer reports its own exit through the channel.
            Self::Sampler(_) | Self::Tracer(_) => None,
        }
    }
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    if !(1..=MAX_DEPTH).contains(&cli.depth) {
        bail!(
            "--depth must be between 1 and {MAX_DEPTH}, got {}",
            cli.depth
        );
    }
    // Watchers report canonical paths (e.g. /private/var on macOS), so the root must match.
    // `dunce` keeps Windows paths as `C:\...` rather than the verbatim `\\?\C:\...` form.
    let root = dunce::canonicalize(&cli.path)
        .with_context(|| format!("cannot open {}", cli.path.display()))?;
    if !root.is_dir() {
        bail!("{} is not a directory", root.display());
    }

    let (tx, rx) = mpsc::sync_channel(CHANNEL_CAPACITY);
    let _watcher = files::watch(&root, tx.clone())?;
    let (feed, source) = if cli.trace {
        (Feed::Tracer(trace::spawn(tx)?), IoSource::Trace)
    } else {
        let interval = Duration::from_millis(cli.interval);
        (
            Feed::Sampler(processes::spawn_sampler(interval, tx)?),
            IoSource::Disk,
        )
    };

    let mut app = App::new(FlowModel::new(root, cli.depth, source, Instant::now()));
    let mut terminal = ratatui::init();
    let result = run(&mut terminal, &mut app, &rx, &feed);
    ratatui::restore();
    result
}

fn run(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    rx: &Receiver<Signal>,
    feed: &Feed,
) -> anyhow::Result<()> {
    let mut last_frame = Instant::now();
    let mut last_stats = last_frame;
    while !app.should_quit() {
        terminal
            .draw(|frame| ui::draw(frame, app))
            .context("drawing the screen")?;

        if event::poll(FRAME).context("polling terminal events")?
            && let Event::Key(key) = event::read().context("reading terminal events")?
            && key.kind == KeyEventKind::Press
        {
            app.on_key(key);
        }

        let now = Instant::now();
        for signal in rx.try_iter() {
            app.handle(signal, now);
        }
        if now.duration_since(last_stats) >= STATS_EVERY {
            if let Some(message) = feed.failure() {
                app.handle(Signal::Error(message.to_owned()), now);
            }
            app.tick(now);
            last_stats = now;
        }
        app.animate(now.duration_since(last_frame));
        last_frame = now;
    }
    Ok(())
}
