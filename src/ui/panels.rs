//! Bottom panels: throughput history and the live change log.

use std::time::Instant;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Color,
    text::{Line, Span},
    widgets::{Block, Paragraph, Sparkline},
};

use super::theme;
use crate::{
    flow::{FlowModel, IoSource},
    format,
};

/// Sparklines of system-wide read and write throughput.
pub fn render_throughput(frame: &mut Frame, area: Rect, model: &FlowModel) {
    let title = match model.source() {
        IoSource::Disk if cfg!(windows) => " process I/O ",
        IoSource::Disk => " disk throughput ",
        IoSource::Trace => " file I/O (traced) ",
    };
    let block = Block::bordered().border_style(theme::dim()).title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [read_area, write_area] =
        Layout::vertical([Constraint::Fill(1), Constraint::Fill(1)]).areas(inner);
    let width = usize::from(inner.width);
    let history = model.history();
    let recent = history.iter().skip(history.len().saturating_sub(width));
    let read: Vec<u64> = recent.clone().map(|t| t.read as u64).collect();
    let write: Vec<u64> = recent.map(|t| t.write as u64).collect();

    render_series(frame, read_area, "◂ read ", &read, theme::READ);
    render_series(frame, write_area, "▸ write", &write, theme::WRITE);
}

fn render_series(frame: &mut Frame, area: Rect, name: &str, data: &[u64], color: Color) {
    let [label_area, chart_area] =
        Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
    let now = data.last().copied().unwrap_or(0);
    let peak = data.iter().copied().max().unwrap_or(0);
    let label = Line::from(vec![
        Span::styled(
            format!("{name} {}", format::rate(now as f64)),
            theme::fg(color),
        ),
        Span::styled(
            format!("  peak {}", format::rate(peak as f64)),
            theme::dim(),
        ),
    ]);
    frame.render_widget(Paragraph::new(label), label_area);
    frame.render_widget(
        Sparkline::default().data(data).style(theme::fg(color)),
        chart_area,
    );
}

/// The most recent file changes, newest first, with their byte deltas.
pub fn render_changes(frame: &mut Frame, area: Rect, model: &FlowModel) {
    let block = Block::bordered()
        .border_style(theme::dim())
        .title(" live file changes ");
    let inner = block.inner(area);
    let now = Instant::now();
    let path_width = usize::from(inner.width).saturating_sub(24);

    let lines: Vec<Line> = model
        .recent()
        .take(usize::from(inner.height))
        .map(|change| {
            let color = match change.delta.signum() {
                1 => theme::WRITE,
                -1 => theme::SHRINK,
                _ => theme::TOUCH,
            };
            let relative = change
                .path
                .strip_prefix(model.root())
                .unwrap_or(&change.path);
            Line::from(vec![
                Span::styled(
                    format!(
                        "{:>4} ",
                        format::ago(now.saturating_duration_since(change.at))
                    ),
                    theme::dim(),
                ),
                Span::styled(
                    format!("{:>11} ", format::signed_bytes(change.delta)),
                    theme::fg(color),
                ),
                Span::styled(format!("{:<7}", change.kind.label()), theme::dim()),
                Span::raw(format::truncate_left(
                    &relative.display().to_string(),
                    path_width,
                )),
            ])
        })
        .collect();

    let body = if lines.is_empty() {
        Paragraph::new(Line::styled(
            "Waiting for file changes… save, copy or delete something under the watched folder.",
            theme::dim(),
        ))
    } else {
        Paragraph::new(lines)
    };
    frame.render_widget(body.block(block), area);
}
