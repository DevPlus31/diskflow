//! Terminal rendering.

mod flow_labels;
mod flow_view;
mod header;
mod panels;
mod theme;

use ratatui::{
    Frame,
    layout::{Constraint, Layout},
};

use crate::app::App;

/// Draws the whole screen: header, flow view, throughput history, and the live change log.
///
/// Takes `&mut App` because the flow view reports back how many nodes fit, which decides
/// which lanes animate.
pub fn draw(frame: &mut Frame, app: &mut App) {
    let [header, flow, bottom] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(10),
        Constraint::Length(10),
    ])
    .areas(frame.area());
    header::render(frame, header, app);
    flow_view::render(frame, flow, app);

    let [throughput, changes] =
        Layout::horizontal([Constraint::Percentage(36), Constraint::Percentage(64)]).areas(bottom);
    panels::render_throughput(frame, throughput, app.model());
    panels::render_changes(frame, changes, app.model());
}
