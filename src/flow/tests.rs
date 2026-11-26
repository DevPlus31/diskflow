//! Unit tests for the flow model.

use super::*;
use crate::sources::{
    files::ChangeKind,
    processes::ProcessIo,
    trace::{TraceBatch, TraceFlow, TraceStats},
};

const SECOND: Duration = Duration::from_secs(1);

fn root() -> PathBuf {
    PathBuf::from("/home/me/project")
}

fn change(rel: &str, delta: i64, at: Instant) -> FileChange {
    FileChange {
        path: root().join(rel),
        kind: ChangeKind::Modified,
        delta,
        at,
    }
}

fn sample(processes: &[(u32, &str, u64, u64)]) -> ProcessSample {
    ProcessSample {
        elapsed: SECOND,
        processes: processes
            .iter()
            .map(|&(pid, name, read_bytes, written_bytes)| ProcessIo {
                pid,
                name: name.to_owned(),
                read_bytes,
                written_bytes,
            })
            .collect(),
    }
}

#[test]
fn bucket_groups_by_parent_directory_cut_to_depth() {
    let cases = [
        ("src/ui/view.rs", 1, "src"),
        ("src/ui/view.rs", 2, "src/ui"),
        ("src/ui/view.rs", 5, "src/ui"),
        ("README.md", 2, "."),
        ("a/b/c/d/e.txt", 3, "a/b/c"),
        ("", 2, "."),
    ];
    for (rel, depth, want) in cases {
        assert_eq!(
            bucket_for(&root(), &root().join(rel), depth),
            PathBuf::from(want),
            "{rel}"
        );
    }
}

#[test]
fn bucket_keeps_paths_outside_the_root_recognisable() {
    let bucket = bucket_for(&root(), Path::new("/elsewhere/x/file"), 2);
    assert_eq!(bucket, PathBuf::from("/elsewhere"));
}

#[test]
fn file_changes_appear_after_a_tick_ranked_by_activity() {
    let start = Instant::now();
    let mut model = FlowModel::new(root(), 1, IoSource::Disk, start);
    model.record_file_change(change("target/debug/app", 5_000_000, start));
    model.record_file_change(change("src/main.rs", 200, start));
    assert!(
        model.top_paths(10).is_empty(),
        "changes must wait for a tick"
    );

    model.tick(start + SECOND);
    let top = model.top_paths(10);
    let dirs: Vec<&Path> = top.iter().map(|v| v.dir.as_path()).collect();
    assert_eq!(dirs, [Path::new("target"), Path::new("src")]);
    assert!(top[0].grow > 0.0 && top[0].shrink == 0.0);
    assert!(model.landing_rate() > 0.0);
}

#[test]
fn deletions_count_as_bytes_leaving() {
    let start = Instant::now();
    let mut model = FlowModel::new(root(), 1, IoSource::Disk, start);
    model.record_file_change(change("tmp/big.iso", -1_000_000, start));
    model.tick(start + SECOND);
    let top = model.top_paths(1);
    assert!(top[0].shrink > 0.0 && top[0].grow == 0.0, "{top:?}");
}

#[test]
fn idle_directories_decay_then_disappear() {
    let start = Instant::now();
    let mut model = FlowModel::new(root(), 1, IoSource::Disk, start);
    model.record_file_change(change("logs/app.log", 10_000, start));
    model.tick(start + SECOND);
    let busy = model.top_paths(1)[0].grow;

    model.tick(start + SECOND * 3);
    assert!(
        model.top_paths(1)[0].grow < busy,
        "rate should decay without new changes"
    );

    model.tick(start + SECOND * 60);
    assert!(
        model.top_paths(10).is_empty(),
        "idle directories should be pruned"
    );
}

#[test]
fn processes_rank_by_combined_throughput_and_idle_ones_decay() {
    let start = Instant::now();
    let mut model = FlowModel::new(root(), 2, IoSource::Disk, start);
    model.record_process_sample(
        &sample(&[(1, "cargo", 0, 8_000_000), (2, "mds", 50_000, 0)]),
        start,
    );
    let top = model.top_processes(5);
    assert_eq!(top.iter().map(|p| p.id).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(
        model.totals(),
        Throughput {
            read: 50_000.0,
            write: 8_000_000.0
        }
    );

    let busy = top[0].write;
    model.record_process_sample(&sample(&[(2, "mds", 50_000, 0)]), start + SECOND);
    let cargo = model.top_processes(5).into_iter().find(|p| p.id == 1);
    assert!(
        cargo.is_some_and(|p| p.write < busy),
        "idle process should decay"
    );
    assert_eq!(model.history().len(), 2);
}

#[test]
fn reused_pid_takes_the_new_name() {
    let start = Instant::now();
    let mut model = FlowModel::new(root(), 2, IoSource::Disk, start);
    model.record_process_sample(&sample(&[(7, "old", 1000, 0)]), start);
    model.record_process_sample(&sample(&[(7, "new", 1000, 0)]), start + SECOND);
    let reused = &model.top_processes(1)[0];
    assert_eq!(reused.name, "new");
    // A fresh average after one sample is well below a two-sample one.
    let mut fresh = FlowModel::new(root(), 2, IoSource::Disk, start);
    fresh.record_process_sample(&sample(&[(7, "new", 1000, 0)]), start);
    assert_eq!(
        reused.read,
        fresh.top_processes(1)[0].read,
        "rates must not carry over"
    );
}

#[test]
fn samples_drained_together_still_decay_idle_processes() {
    let start = Instant::now();
    let mut model = FlowModel::new(root(), 2, IoSource::Disk, start);
    // Two samples handled in one loop iteration share the same `now`.
    model.record_process_sample(&sample(&[(1, "a", 0, 100_000)]), start);
    let busy = model.top_processes(1)[0].write;
    model.record_process_sample(&sample(&[(2, "b", 0, 10)]), start);
    let a = model.top_processes(5).into_iter().find(|p| p.id == 1);
    assert!(a.is_some_and(|p| p.write < busy), "idle process must decay");
}

#[test]
fn resuming_does_not_average_in_the_paused_time() {
    let start = Instant::now();
    let mut model = FlowModel::new(root(), 1, IoSource::Disk, start);
    let after_pause = start + SECOND * 60;
    model.resume(after_pause);
    model.record_file_change(change("logs/app.log", 10_000, after_pause));
    model.tick(after_pause + SECOND);
    let rate = model.top_paths(1)[0].grow;
    assert!(rate > 1000.0, "rate {rate} was diluted by the pause");
}

#[test]
fn top_lists_respect_the_limit() {
    let start = Instant::now();
    let mut model = FlowModel::new(root(), 1, IoSource::Disk, start);
    let procs: Vec<(u32, &str, u64, u64)> = (1..=20).map(|pid| (pid, "p", 1000, 0)).collect();
    model.record_process_sample(&sample(&procs), start);
    assert_eq!(model.top_processes(5).len(), 5);
}

#[test]
fn changing_depth_regroups_from_scratch() {
    let start = Instant::now();
    let mut model = FlowModel::new(root(), 1, IoSource::Disk, start);
    model.record_file_change(change("src/ui/a.rs", 100, start));
    model.tick(start + SECOND);
    model.set_depth(2);
    assert_eq!(model.depth(), 2);
    assert!(model.top_paths(10).is_empty());

    model.record_file_change(change("src/ui/a.rs", 100, start));
    model.tick(start + SECOND * 2);
    assert_eq!(model.top_paths(1)[0].dir, PathBuf::from("src/ui"));
    model.set_depth(99);
    assert_eq!(model.depth(), MAX_DEPTH);
}

#[test]
fn recent_log_is_newest_first_and_bounded() {
    let start = Instant::now();
    let mut model = FlowModel::new(root(), 1, IoSource::Disk, start);
    for i in 0..(RECENT_LEN as i64 + 50) {
        model.record_file_change(change("f", i, start));
    }
    assert_eq!(model.recent().count(), RECENT_LEN);
    assert_eq!(
        model.recent().next().map(|c| c.delta),
        Some(RECENT_LEN as i64 + 49)
    );
}

fn trace(flows: &[(&str, Option<&str>, u64, u64)]) -> TraceBatch {
    TraceBatch {
        elapsed: SECOND,
        flows: flows
            .iter()
            .map(|&(process, path, read, write)| TraceFlow {
                process: process.to_owned(),
                path: path.map(|rel| root().join(rel)),
                read,
                write,
            })
            .collect(),
        stats: TraceStats {
            lines: 10,
            recognised: 8,
        },
    }
}

#[test]
fn bucket_within_rejects_paths_outside_the_root() {
    assert_eq!(
        bucket_within(&root(), &root().join("src/a.rs"), 1),
        Some(PathBuf::from("src"))
    );
    assert_eq!(bucket_within(&root(), Path::new("/etc/hosts"), 1), None);
    assert_eq!(
        bucket_within(&root(), Path::new("/home/me/project-old/x"), 1),
        None
    );
}

#[test]
fn trace_links_processes_to_the_folders_they_touch() {
    let start = Instant::now();
    let mut model = FlowModel::new(root(), 1, IoSource::Trace, start);
    model.record_trace(
        &trace(&[
            ("rustc", Some("target/debug/app"), 0, 4_000_000),
            ("rustc", Some("src/main.rs"), 20_000, 0),
            ("vim", Some("src/main.rs"), 0, 3_000),
        ]),
        start,
    );
    assert_eq!(
        model.trace_stats(),
        TraceStats {
            lines: 10,
            recognised: 8
        }
    );
    assert_eq!(
        model.totals(),
        Throughput {
            read: 20_000.0,
            write: 4_003_000.0
        }
    );

    let processes = model.top_processes(5);
    let paths = model.top_paths(5);
    let names: Vec<&str> = processes.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["rustc", "vim"]);
    let src = paths
        .iter()
        .find(|p| p.dir == Path::new("src"))
        .expect("src is shown");
    assert_eq!(
        (src.read, src.write),
        (20_000.0 * expected_gain(), 3_000.0 * expected_gain())
    );

    let links = model.links_between(&processes, &paths);
    assert_eq!(links.len(), 3, "{links:?}");
    let rustc = processes[0].id;
    let into_target = links
        .iter()
        .find(|l| l.process == rustc && l.write > 0.0)
        .expect("rustc writes somewhere");
    let target = paths
        .iter()
        .find(|p| p.id == into_target.path)
        .expect("link ends at a shown path");
    assert_eq!(target.dir, Path::new("target"));
}

#[test]
fn traced_io_outside_the_root_or_to_unknown_files_counts_only_for_the_process() {
    let start = Instant::now();
    let mut model = FlowModel::new(root(), 1, IoSource::Trace, start);
    let mut batch = trace(&[("chrome", None, 0, 9_000)]);
    batch.flows.push(TraceFlow {
        process: "chrome".to_owned(),
        path: Some(PathBuf::from("/Library/Caches/blob")),
        read: 5_000,
        write: 0,
    });
    model.record_trace(&batch, start);
    assert_eq!(model.top_processes(1)[0].name, "chrome");
    assert!(model.top_paths(5).is_empty());
    assert!(
        model
            .links_between(&model.top_processes(5), &model.top_paths(5))
            .is_empty()
    );
}

#[test]
fn links_are_limited_to_visible_endpoints_and_decay_when_idle() {
    let start = Instant::now();
    let mut model = FlowModel::new(root(), 1, IoSource::Trace, start);
    model.record_trace(&trace(&[("cc", Some("out/a.o"), 0, 100_000)]), start);
    let processes = model.top_processes(5);
    let paths = model.top_paths(5);
    assert!(model.links_between(&processes, &[]).is_empty());
    let busy = model.links_between(&processes, &paths)[0].write;

    model.record_trace(&trace(&[]), start + SECOND);
    let idle = model.links_between(&processes, &paths)[0].write;
    assert!(idle < busy, "link should decay: {idle} vs {busy}");

    // The tracer sends a batch every flush interval even when nothing happened.
    for second in 2..60 {
        model.record_trace(&trace(&[]), start + SECOND * second);
    }
    model.tick(start + SECOND * 60);
    assert!(
        model.links_between(&processes, &paths).is_empty(),
        "idle links are pruned"
    );
}

/// The fraction of a one-second sample an average reaches from zero, for exact comparisons.
fn expected_gain() -> f64 {
    let mut avg = Ewma::new(PROCESS_TAU);
    avg.update(1.0, SECOND);
    avg.value()
}
