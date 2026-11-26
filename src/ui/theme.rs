//! Colours and styles. Each flow kind has one colour, used everywhere it appears.
//!
//! Named ANSI colours rather than RGB, so the palette follows the user's terminal theme and
//! works in terminals without true-colour support.

use ratatui::style::{Color, Modifier, Style};

/// Bytes read from disk.
pub const READ: Color = Color::LightCyan;
/// Bytes written to disk, and bytes landing in files.
pub const WRITE: Color = Color::LightRed;
/// Bytes freed by deletes and truncation.
pub const SHRINK: Color = Color::Yellow;
/// Changes that moved no measurable bytes.
pub const TOUCH: Color = Color::Magenta;
/// Lane guides, separators, and secondary text.
pub const DIM: Color = Color::DarkGray;
/// The disk node and the app name.
pub const ACCENT: Color = Color::LightGreen;

pub fn dim() -> Style {
    Style::new().fg(DIM)
}

pub fn fg(color: Color) -> Style {
    Style::new().fg(color)
}

pub fn title() -> Style {
    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
}
