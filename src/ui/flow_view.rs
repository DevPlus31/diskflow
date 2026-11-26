//! The centrepiece: processes on the left, the disk (or filesystem) in the middle, directories on
//! the right, with particles streaming along the lanes between them. In trace mode, link lanes
//! carry particles all the way from a process to the directory it reads or writes.
//!
//! Canvas coordinates are set up one unit per terminal cell, so text and lanes line up exactly.

use std::collections::HashMap;

use ratatui::{
    Frame,
    layout::Rect,
    style::Color,
    symbols::Marker,
    text::Line,
    widgets::{
        Block, Paragraph,
        canvas::{Canvas, Points},
    },
};

use super::{flow_labels, theme};
use crate::{
    app::{App, Slots},
    flow::IoSource,
    particles::{Direction, FlowKind, NodeId, Particle, curve_point},
};

/// Width of a process label: 15-char name, then read and write columns of 7.
pub(super) const LEFT_LABEL_W: f64 = 30.0;
pub(super) const CENTER_W: f64 = 14.0;
pub(super) const CENTER_H: f64 = 4.0;
const MIN_WIDTH: u16 = 80;
const MIN_HEIGHT: u16 = 8;
const MAX_NODES: usize = 10;
/// Dots used to draw each faint lane guide.
const LANE_SAMPLES: usize = 48;
/// How far, in rows, particles may stray sideways from their lane.
const LANE_SPREAD: f64 = 0.35;

/// Which column a node sits in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

/// A lane's endpoints, always ordered left to right.
#[derive(Debug, Clone, Copy)]
struct LaneGeometry {
    side: Side,
    start: (f64, f64),
    end: (f64, f64),
}

impl LaneGeometry {
    /// Where a particle `progress` of the way along a `kind` lane is drawn.
    fn particle_at(&self, kind: FlowKind, progress: f64, offset: f64) -> (f64, f64) {
        let left_to_right = matches!(
            (self.side, kind.direction()),
            (Side::Left, Direction::TowardDisk) | (Side::Right, Direction::FromDisk)
        );
        let t = if left_to_right {
            progress
        } else {
            1.0 - progress
        };
        let (x, y) = curve_point(self.start, self.end, t);
        (x, y + offset * LANE_SPREAD)
    }
}

/// Where a particle on a link lane is drawn: a write runs from the process across its lane, through
/// the centre, and along the directory's lane; a read runs the same route backwards.
fn link_point(
    process: &LaneGeometry,
    path: &LaneGeometry,
    kind: FlowKind,
    progress: f64,
    offset: f64,
) -> (f64, f64) {
    let t = match kind {
        FlowKind::Read => 1.0 - progress,
        _ => progress,
    };
    let (lane, local) = if t < 0.5 {
        (process, t * 2.0)
    } else {
        (path, t * 2.0 - 1.0)
    };
    let (x, y) = curve_point(lane.start, lane.end, local);
    (x, y + offset * LANE_SPREAD)
}

/// Where everything goes for a canvas of a given size.
#[derive(Debug, Clone, Copy)]
pub(super) struct Geometry {
    pub(super) height: f64,
    pub(super) left_anchor: f64,
    pub(super) right_anchor: f64,
    pub(super) right_label_w: f64,
    pub(super) center_x: f64,
    pub(super) center_top_row: f64,
}

impl Geometry {
    fn new(width: u16, height: u16) -> Self {
        let (w, h) = (f64::from(width), f64::from(height));
        let right_label_w = (w * 0.3).clamp(20.0, 44.0).floor();
        // One blank column between each label and its node marker.
        let left_anchor = LEFT_LABEL_W + 1.0;
        let right_anchor = w - 3.0 - right_label_w;
        let center_x = ((left_anchor + right_anchor) / 2.0 - CENTER_W / 2.0).round();
        let center_top_row = ((h - CENTER_H) / 2.0).round();
        Self {
            height: h,
            left_anchor,
            right_anchor,
            right_label_w,
            center_x,
            center_top_row,
        }
    }

    /// Canvas y for a terminal row counted from the top.
    pub(super) fn y(&self, row: f64) -> f64 {
        self.height - 1.0 - row
    }

    /// Row of node `index` of `count`, spread evenly down the view.
    pub(super) fn node_row(&self, index: usize, count: usize) -> f64 {
        ((index as f64 + 0.5) * self.height / count as f64).floor()
    }

    /// Lanes fan into the centre box across its height instead of meeting at one point.
    fn center_row(&self, index: usize, count: usize) -> f64 {
        self.center_top_row + (index as f64 + 0.5) / count as f64 * (CENTER_H - 1.0)
    }

    fn lane(&self, side: Side, index: usize, count: usize) -> LaneGeometry {
        let node_y = self.y(self.node_row(index, count));
        let center_y = self.y(self.center_row(index, count));
        match side {
            Side::Left => LaneGeometry {
                side,
                start: (self.left_anchor + 1.0, node_y),
                end: (self.center_x - 1.0, center_y),
            },
            Side::Right => LaneGeometry {
                side,
                start: (self.center_x + CENTER_W, center_y),
                end: (self.right_anchor - 1.0, node_y),
            },
        }
    }
}

/// How many nodes fit on each side of a canvas this tall.
fn slots_for(height: u16) -> Slots {
    let fit = usize::from(height / 2).clamp(1, MAX_NODES);
    Slots {
        processes: fit,
        paths: fit,
    }
}

fn block(source: IoSource) -> Block<'static> {
    let legend = match source {
        IoSource::Disk => " ◂ read · ▸ write · ◂ freed · • touched ",
        IoSource::Trace => " traced: each dot runs from a process to the file it reads or writes ",
    };
    Block::bordered()
        .border_style(theme::dim())
        .title(Line::from(" who moves it ").left_aligned())
        .title(Line::from(legend).centered().style(theme::dim()))
        .title(Line::from(" where it lands ").right_aligned())
}

pub fn render(frame: &mut Frame, area: Rect, app: &mut App) {
    let block = block(app.model().source());
    let inner = block.inner(area);
    if inner.width < MIN_WIDTH || inner.height < MIN_HEIGHT {
        let hint =
            format!("Enlarge the terminal to see the flow (needs {MIN_WIDTH}×{MIN_HEIGHT}).");
        frame.render_widget(Paragraph::new(hint).style(theme::dim()).block(block), area);
        return;
    }

    let slots = slots_for(inner.height);
    app.set_slots(slots);
    let model = app.model();
    let processes = model.top_processes(slots.processes);
    let paths = model.top_paths(slots.paths);
    let geometry = Geometry::new(inner.width, inner.height);

    let lanes: HashMap<NodeId, LaneGeometry> = processes
        .iter()
        .enumerate()
        .map(|(i, p)| {
            (
                NodeId::Process(p.id),
                geometry.lane(Side::Left, i, processes.len()),
            )
        })
        .chain(paths.iter().enumerate().map(|(i, p)| {
            (
                NodeId::Path(p.id),
                geometry.lane(Side::Right, i, paths.len()),
            )
        }))
        .collect();
    let links: HashMap<u64, (LaneGeometry, LaneGeometry)> = model
        .links_between(&processes, &paths)
        .into_iter()
        .filter_map(|link| {
            let process = lanes.get(&NodeId::Process(link.process))?;
            let path = lanes.get(&NodeId::Path(link.path))?;
            Some((link.id, (*process, *path)))
        })
        .collect();
    let guides: Vec<(f64, f64)> = lanes
        .values()
        .flat_map(|lane| {
            (0..=LANE_SAMPLES)
                .map(move |s| curve_point(lane.start, lane.end, s as f64 / LANE_SAMPLES as f64))
        })
        .collect();
    let particles = particle_points(app.field().particles(), &lanes, &links);
    let labels = flow_labels::labels(&geometry, &processes, &paths, model);

    let canvas = Canvas::default()
        .block(block)
        .marker(Marker::Braille)
        .x_bounds([0.0, f64::from(inner.width) - 1.0])
        .y_bounds([0.0, f64::from(inner.height) - 1.0])
        .paint(move |ctx| {
            ctx.draw(&Points {
                coords: &guides,
                color: theme::DIM,
            });
            ctx.layer();
            for (color, coords) in &particles {
                ctx.draw(&Points {
                    coords,
                    color: *color,
                });
            }
            flow_labels::print(ctx, &labels);
        });
    frame.render_widget(canvas, area);
}

/// Particle positions grouped by colour, ready to draw. Particles whose lane is not on screen
/// are skipped.
fn particle_points(
    particles: &[Particle],
    lanes: &HashMap<NodeId, LaneGeometry>,
    links: &HashMap<u64, (LaneGeometry, LaneGeometry)>,
) -> Vec<(Color, Vec<(f64, f64)>)> {
    let mut by_kind: HashMap<FlowKind, Vec<(f64, f64)>> = HashMap::new();
    for particle in particles {
        let (kind, progress, offset) = (particle.lane.kind, particle.progress, particle.offset);
        let point = match particle.lane.node {
            NodeId::Link(id) => links
                .get(&id)
                .map(|(process, path)| link_point(process, path, kind, progress, offset)),
            node => lanes
                .get(&node)
                .map(|lane| lane.particle_at(kind, progress, offset)),
        };
        if let Some(point) = point {
            by_kind.entry(kind).or_default().push(point);
        }
    }
    // Fixed draw order, so overlapping colours do not flicker between frames.
    [
        FlowKind::Touch,
        FlowKind::Shrink,
        FlowKind::Fetch,
        FlowKind::Read,
        FlowKind::Grow,
        FlowKind::Write,
    ]
    .into_iter()
    .filter_map(|kind| {
        by_kind
            .remove(&kind)
            .map(|points| (kind_color(kind), points))
    })
    .collect()
}

fn kind_color(kind: FlowKind) -> Color {
    match kind {
        FlowKind::Read | FlowKind::Fetch => theme::READ,
        FlowKind::Write | FlowKind::Grow => theme::WRITE,
        FlowKind::Shrink => theme::SHRINK,
        FlowKind::Touch => theme::TOUCH,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_keeps_columns_apart() {
        let g = Geometry::new(120, 30);
        assert!(g.left_anchor < g.center_x - 4.0, "{g:?}");
        assert!(g.center_x + CENTER_W < g.right_anchor - 4.0, "{g:?}");
        assert!(g.right_anchor + 2.0 + g.right_label_w <= 120.0, "{g:?}");
    }

    #[test]
    fn nodes_spread_within_the_view() {
        let g = Geometry::new(120, 20);
        let rows: Vec<f64> = (0..10).map(|i| g.node_row(i, 10)).collect();
        assert!(rows.windows(2).all(|w| w[0] < w[1]), "{rows:?}");
        assert!(rows.iter().all(|&r| (0.0..20.0).contains(&r)), "{rows:?}");
    }

    #[test]
    fn particles_travel_in_the_direction_data_moves() {
        let g = Geometry::new(120, 20);
        let left = g.lane(Side::Left, 0, 1);
        // A write leaves the process (left) and arrives at the centre.
        assert_eq!(left.particle_at(FlowKind::Write, 0.0, 0.0), left.start);
        assert_eq!(left.particle_at(FlowKind::Read, 0.0, 0.0), left.end);
        let right = g.lane(Side::Right, 0, 1);
        // Bytes landing leave the centre (left end of a right-hand lane) for the directory.
        assert_eq!(right.particle_at(FlowKind::Grow, 0.0, 0.0), right.start);
        assert_eq!(right.particle_at(FlowKind::Shrink, 0.0, 0.0), right.end);
        assert_eq!(right.particle_at(FlowKind::Fetch, 0.0, 0.0), right.end);
    }

    #[test]
    fn link_particles_cross_from_process_to_directory() {
        let g = Geometry::new(120, 20);
        let (process, path) = (g.lane(Side::Left, 0, 2), g.lane(Side::Right, 1, 2));
        let at = |kind, t| link_point(&process, &path, kind, t, 0.0);
        assert_eq!(
            at(FlowKind::Write, 0.0),
            process.start,
            "writes start at the process"
        );
        assert_eq!(
            at(FlowKind::Write, 0.75),
            curve_point(path.start, path.end, 0.5)
        );
        assert_eq!(
            at(FlowKind::Read, 0.0),
            path.end,
            "reads start at the directory"
        );
        assert_eq!(
            at(FlowKind::Read, 1.0),
            process.start,
            "and arrive at the process"
        );
    }

    #[test]
    fn slots_scale_with_height() {
        assert_eq!(slots_for(8).processes, 4);
        assert_eq!(slots_for(100).processes, MAX_NODES);
        assert_eq!(slots_for(1).processes, 1);
    }
}
