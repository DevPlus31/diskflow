//! Top bar: what is watched, current totals, and key hints.

use std::path::Path;

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};

use super::theme;
use crate::{
    app::{App, Mode},
    flow::IoSource,
    format,
    sources::trace::TraceStats,
};

/// What a trace record is called: `fs_usage` prints lines; ETW delivers events.
const RECORDS: &str = if cfg!(windows) { "events" } else { "lines" };
/// Trace records read with none recognised before the header warns that parsing is failing.
const UNRECOGNISED_WARNING_AFTER: u64 = 2000;

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let model = app.model();
    let totals = model.totals();
    let separator = || Span::styled("  │  ", theme::dim());
    let badge = |text: &'static str, bg: Color| {
        Span::styled(
            text,
            Style::new()
                .fg(Color::Black)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        )
    };
    let (read_label, write_label) = match model.source() {
        IoSource::Disk => ("◂ read", "▸ write"),
        IoSource::Trace => ("◂ file reads", "▸ file writes"),
    };

    let mut spans = vec![Span::styled("DiskFlow", theme::title())];
    if model.source() == IoSource::Trace {
        spans.extend([Span::raw(" "), badge(" TRACE ", theme::ACCENT)]);
    }
    spans.extend([
        separator(),
        Span::raw(display_root(model.root())),
        Span::styled(format!("  depth {}", model.depth()), theme::dim()),
        separator(),
        Span::styled(
            format!("{read_label} {}", format::rate(totals.read)),
            theme::fg(theme::READ),
        ),
        Span::raw("   "),
        Span::styled(
            format!("{write_label} {}", format::rate(totals.write)),
            theme::fg(theme::WRITE),
        ),
        separator(),
    ]);
    spans.push(match model.source() {
        IoSource::Disk => Span::styled(
            format!("landing in files {}", format::rate(model.landing_rate())),
            theme::fg(theme::WRITE),
        ),
        IoSource::Trace => trace_status(model.trace_stats()),
    });
    if app.mode() == Mode::Paused {
        spans.extend([separator(), badge(" PAUSED ", theme::SHRINK)]);
    }

    let mut block = Block::bordered().border_style(theme::dim()).title_bottom(
        Line::from(" p pause · +/- group depth · q quit ")
            .style(theme::dim())
            .right_aligned(),
    );
    if let Some(error) = app.last_error() {
        block = block.title_bottom(Line::from(format!(" {error} ")).style(theme::fg(Color::Red)));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)).block(block), area);
}

/// How much `fs_usage` output has been read and understood, so a format mismatch is visible.
fn trace_status(stats: TraceStats) -> Span<'static> {
    if stats.lines >= UNRECOGNISED_WARNING_AFTER && stats.recognised == 0 {
        return Span::styled(
            format!(
                "trace output not recognised ({} {RECORDS})",
                count(stats.lines)
            ),
            theme::fg(Color::Red),
        );
    }
    let used = (stats.recognised * 100)
        .checked_div(stats.lines)
        .unwrap_or(0);
    Span::styled(
        format!("traced {} {RECORDS}, {used}% used", count(stats.lines)),
        theme::dim(),
    )
}

/// A count in at most five characters: `950`, `48K`, `1.3M`.
fn count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{}K", n / 1_000),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// Shows the root with the home directory abbreviated to `~`.
fn display_root(root: &Path) -> String {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from);
    match home
        .as_deref()
        .and_then(|home| root.strip_prefix(home).ok())
    {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => root.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_stay_short() {
        assert_eq!(count(950), "950");
        assert_eq!(count(48_210), "48K");
        assert_eq!(count(1_330_915), "1.3M");
    }

    #[test]
    fn trace_status_reports_share_used() {
        let status = trace_status(TraceStats {
            lines: 1_330_915,
            recognised: 559_313,
        });
        assert_eq!(status.content, format!("traced 1.3M {RECORDS}, 42% used"));
    }
}
