//! Text in the flow view: node labels, empty-state hints, and the centre box.

use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
    widgets::canvas::Context,
};

use super::{
    flow_view::{CENTER_W, Geometry},
    theme,
};
use crate::{
    flow::{FlowModel, IoSource, PathView, ProcessView, Throughput},
    format,
};

/// Rates below this are shown as a dash rather than "0B".
const SHOWN_RATE_MIN: f64 = 1.0;

/// A piece of text at canvas coordinates.
pub(super) struct Label {
    x: f64,
    y: f64,
    line: Line<'static>,
}

pub(super) fn print(ctx: &mut Context, labels: &[Label]) {
    for label in labels {
        ctx.print(label.x, label.y, label.line.clone());
    }
}

pub(super) fn labels(
    geometry: &Geometry,
    processes: &[ProcessView],
    paths: &[PathView],
    model: &FlowModel,
) -> Vec<Label> {
    let source = model.source();
    let mut labels = Vec::new();
    let mid_y = geometry.y((geometry.height / 2.0).floor());
    let (no_processes, no_paths) = match source {
        IoSource::Disk => ("waiting for disk I/O…", "no file changes yet"),
        IoSource::Trace => (
            "waiting for traced file I/O…",
            "no traced I/O in this folder yet",
        ),
    };

    if processes.is_empty() {
        labels.push(Label {
            x: 1.0,
            y: mid_y,
            line: Line::styled(no_processes, theme::dim()),
        });
    }
    for (i, process) in processes.iter().enumerate() {
        let y = geometry.y(geometry.node_row(i, processes.len()));
        labels.push(Label {
            x: 0.0,
            y,
            line: process_label(process),
        });
        let color = if process.write >= process.read {
            theme::WRITE
        } else {
            theme::READ
        };
        labels.push(Label {
            x: geometry.left_anchor,
            y,
            line: Line::styled("●", theme::fg(color)),
        });
    }

    let label_x = geometry.right_anchor + 2.0;
    let label_w = geometry.right_label_w as usize;
    if paths.is_empty() {
        labels.push(Label {
            x: label_x,
            y: mid_y,
            line: Line::styled(no_paths, theme::dim()),
        });
    }
    for (i, path) in paths.iter().enumerate() {
        let y = geometry.y(geometry.node_row(i, paths.len()));
        let (marker, line) = path_label(path, label_w);
        labels.push(Label {
            x: geometry.right_anchor,
            y,
            line: marker,
        });
        labels.push(Label {
            x: label_x,
            y,
            line,
        });
    }

    labels.extend(center_labels(geometry, source, model.totals()));
    labels
}

fn rate_cell(glyph: &str, bytes_per_sec: f64, color: Color) -> Span<'static> {
    if bytes_per_sec < SHOWN_RATE_MIN {
        Span::styled(format!("{glyph}{:>6}", "-"), theme::dim())
    } else {
        Span::styled(
            format!("{glyph}{:>6}", format::compact(bytes_per_sec)),
            theme::fg(color),
        )
    }
}

fn process_label(process: &ProcessView) -> Line<'static> {
    Line::from(vec![
        Span::raw(format!("{:<14.14} ", process.name)),
        rate_cell("◂", process.read, theme::READ),
        Span::raw(" "),
        rate_cell("▸", process.write, theme::WRITE),
    ])
}

/// The node marker and the text label for a directory.
///
/// Traced reads and writes take precedence; otherwise the size-change summary is shown.
fn path_label(path: &PathView, width: usize) -> (Line<'static>, Line<'static>) {
    let (rates, color) = if path.read + path.write >= SHOWN_RATE_MIN {
        let color = if path.write >= path.read {
            theme::WRITE
        } else {
            theme::READ
        };
        let cells = vec![
            rate_cell("◂", path.read, theme::READ),
            Span::raw(" "),
            rate_cell("▸", path.write, theme::WRITE),
            Span::raw(" "),
        ];
        (cells, color)
    } else {
        let (glyph, amount, color) = if path.grow >= path.shrink && path.grow >= SHOWN_RATE_MIN {
            ("▸", format::compact(path.grow), theme::WRITE)
        } else if path.shrink >= SHOWN_RATE_MIN {
            ("◂", format::compact(path.shrink), theme::SHRINK)
        } else {
            ("•", format!("{:.1}/s", path.events), theme::TOUCH)
        };
        (
            vec![Span::styled(
                format!("{glyph}{amount:>6} "),
                theme::fg(color),
            )],
            color,
        )
    };
    let dir = format!("{}{}", path.dir.display(), std::path::MAIN_SEPARATOR);
    let used: usize = rates.iter().map(|span| span.content.chars().count()).sum();
    let mut spans = rates;
    spans.push(Span::raw(format::truncate_left(
        &dir,
        width.saturating_sub(used),
    )));
    (Line::styled("●", Style::new().fg(color)), Line::from(spans))
}

fn center_labels(geometry: &Geometry, source: IoSource, totals: Throughput) -> Vec<Label> {
    let inner = CENTER_W as usize - 2;
    let row = |text: String, color: Color| {
        Line::from(vec![
            Span::styled("│", theme::fg(theme::ACCENT)),
            Span::styled(format!("{text:<inner$}"), theme::fg(color)),
            Span::styled("│", theme::fg(theme::ACCENT)),
        ])
    };
    let rate = |glyph: &str, value: f64| format!(" {glyph} {}/s", format::compact(value));
    let title = match source {
        // Windows' per-process counters include network and device I/O, not only disk.
        IoSource::Disk if cfg!(windows) => "╭──── I/O ───╮",
        IoSource::Disk => "╭─── DISK ───╮",
        IoSource::Trace => "╭ FILESYSTEM ╮",
    };
    let lines = [
        Line::styled(title, theme::title()),
        row(rate("◂", totals.read), theme::READ),
        row(rate("▸", totals.write), theme::WRITE),
        Line::styled("╰────────────╯", theme::fg(theme::ACCENT)),
    ];
    lines
        .into_iter()
        .enumerate()
        .map(|(i, line)| Label {
            x: geometry.center_x,
            y: geometry.y(geometry.center_top_row + i as f64),
            line,
        })
        .collect()
}
