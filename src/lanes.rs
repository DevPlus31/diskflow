//! Which particle lanes exist for the current model, and how fast each emits.

use std::collections::HashMap;

use crate::{
    flow::{FlowModel, IoSource, LinkView, PathView, ProcessView},
    particles::{FlowKind, Lane, LaneKey, NodeId, event_spawn_rate, spawn_rate},
};

/// Below this combined byte rate a directory's changes are drawn as sizeless "touches".
const TOUCH_THRESHOLD_BPS: f64 = 64.0;

/// The lanes for the `processes` busiest processes and `paths` busiest directories.
#[must_use]
pub fn lanes(model: &FlowModel, processes: usize, paths: usize) -> Vec<Lane> {
    let processes = model.top_processes(processes);
    let paths = model.top_paths(paths);
    match model.source() {
        IoSource::Disk => disk_lanes(&processes, &paths),
        IoSource::Trace => {
            let links = model.links_between(&processes, &paths);
            trace_lanes(&processes, &paths, &links)
        }
    }
}

fn lane(node: NodeId, kind: FlowKind, per_second: f64) -> Lane {
    Lane {
        key: LaneKey { node, kind },
        per_second,
    }
}

/// Processes and directories each flow to and from the disk; nothing links them directly.
fn disk_lanes(processes: &[ProcessView], paths: &[PathView]) -> Vec<Lane> {
    let process_lanes = processes.iter().flat_map(|p| {
        let node = NodeId::Process(p.id);
        [
            lane(node, FlowKind::Read, spawn_rate(p.read)),
            lane(node, FlowKind::Write, spawn_rate(p.write)),
        ]
    });
    let path_lanes = paths.iter().flat_map(|p| {
        let node = NodeId::Path(p.id);
        let touch = if p.grow + p.shrink < TOUCH_THRESHOLD_BPS {
            event_spawn_rate(p.events)
        } else {
            0.0
        };
        [
            lane(node, FlowKind::Grow, spawn_rate(p.grow)),
            lane(node, FlowKind::Shrink, spawn_rate(p.shrink)),
            lane(node, FlowKind::Touch, touch),
        ]
    });
    process_lanes.chain(path_lanes).collect()
}

/// Traced traffic between visible endpoints runs on link lanes, process to directory. Each
/// endpoint's own lane carries only the rest: traffic to files outside the view or unknown.
fn trace_lanes(processes: &[ProcessView], paths: &[PathView], links: &[LinkView]) -> Vec<Lane> {
    let mut linked_process: HashMap<u64, (f64, f64)> = HashMap::new();
    let mut linked_path: HashMap<u64, (f64, f64)> = HashMap::new();
    for link in links {
        for slot in [
            linked_process.entry(link.process).or_default(),
            linked_path.entry(link.path).or_default(),
        ] {
            slot.0 += link.read;
            slot.1 += link.write;
        }
    }
    let rest = |total: f64, linked: f64| spawn_rate((total - linked).max(0.0));

    let process_lanes = processes.iter().flat_map(|p| {
        let node = NodeId::Process(p.id);
        let (read, write) = linked_process.get(&p.id).copied().unwrap_or_default();
        [
            lane(node, FlowKind::Read, rest(p.read, read)),
            lane(node, FlowKind::Write, rest(p.write, write)),
        ]
    });
    let path_lanes = paths.iter().flat_map(|p| {
        let node = NodeId::Path(p.id);
        let (read, write) = linked_path.get(&p.id).copied().unwrap_or_default();
        [
            lane(node, FlowKind::Fetch, rest(p.read, read)),
            lane(node, FlowKind::Grow, rest(p.write, write)),
            lane(node, FlowKind::Shrink, spawn_rate(p.shrink)),
        ]
    });
    let link_lanes = links.iter().flat_map(|l| {
        let node = NodeId::Link(l.id);
        [
            lane(node, FlowKind::Read, spawn_rate(l.read)),
            lane(node, FlowKind::Write, spawn_rate(l.write)),
        ]
    });
    process_lanes.chain(path_lanes).chain(link_lanes).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn process(id: u64, read: f64, write: f64) -> ProcessView {
        ProcessView {
            id,
            name: format!("p{id}"),
            read,
            write,
        }
    }

    fn path(id: u64, read: f64, write: f64) -> PathView {
        PathView {
            id,
            dir: PathBuf::from(format!("d{id}")),
            grow: 0.0,
            shrink: 0.0,
            events: 0.0,
            read,
            write,
        }
    }

    fn rate(lanes: &[Lane], node: NodeId, kind: FlowKind) -> f64 {
        lanes
            .iter()
            .find(|l| l.key == LaneKey { node, kind })
            .map_or(f64::NAN, |l| l.per_second)
    }

    #[test]
    fn linked_traffic_moves_off_endpoint_lanes_onto_the_link() {
        let processes = [process(1, 0.0, 1_000_000.0)];
        let paths = [path(9, 0.0, 1_000_000.0)];
        let links = [LinkView {
            id: 5,
            process: 1,
            path: 9,
            read: 0.0,
            write: 1_000_000.0,
        }];
        let lanes = trace_lanes(&processes, &paths, &links);

        assert!(rate(&lanes, NodeId::Link(5), FlowKind::Write) > 0.0);
        assert_eq!(
            rate(&lanes, NodeId::Process(1), FlowKind::Write),
            0.0,
            "all of it is linked"
        );
        assert_eq!(
            rate(&lanes, NodeId::Path(9), FlowKind::Grow),
            0.0,
            "all of it is linked"
        );
    }

    #[test]
    fn unlinked_traffic_stays_on_endpoint_lanes() {
        let processes = [process(1, 500_000.0, 0.0)];
        let paths = [path(9, 0.0, 0.0)];
        let lanes = trace_lanes(&processes, &paths, &[]);
        assert!(rate(&lanes, NodeId::Process(1), FlowKind::Read) > 0.0);
        assert!(lanes.iter().all(|l| !matches!(l.key.node, NodeId::Link(_))));
    }

    #[test]
    fn disk_mode_has_no_links() {
        let lanes = disk_lanes(&[process(1, 10.0, 10_000.0)], &[path(2, 0.0, 0.0)]);
        assert!(lanes.iter().all(|l| !matches!(l.key.node, NodeId::Link(_))));
        assert!(rate(&lanes, NodeId::Process(1), FlowKind::Write) > 0.0);
    }
}
