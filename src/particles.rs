//! A small particle system: dots travel along flow lanes, spawned in proportion to throughput.
//!
//! Particles know only their lane and how far along it they are. Where a lane is on screen is
//! decided at draw time, so layout changes (resizes, re-ranking) never disturb the simulation.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

/// Hard cap on live particles, so a flood of I/O cannot stall rendering.
const MAX_PARTICLES: usize = 3000;
/// Lane lengths per second a particle travels, before jitter.
const BASE_SPEED: f64 = 0.45;
/// Extra random speed, so particles spread out instead of moving as a block.
const SPEED_JITTER: f64 = 0.35;
/// Spawn credit a lane may bank while the particle cap is hit, so it does not burst afterwards.
const MAX_CREDIT: f64 = 4.0;
/// Byte rates below this spawn nothing.
const MIN_VISIBLE_BPS: f64 = 64.0;
/// `log2` of the byte rate where spawning starts from zero.
const LOG2_FLOOR: f64 = 5.0;
/// Particles per second added for each doubling of the byte rate.
const PARTICLES_PER_DOUBLING: f64 = 1.6;
/// Ceiling on particles per second for sizeless file events.
const MAX_EVENT_RATE: f64 = 20.0;

/// What a lane connects to the disk, or, for links, what it connects through the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeId {
    Process(u64),
    Path(u64),
    /// A traced process-to-directory link, drawn across both halves of the view.
    Link(u64),
}

impl NodeId {
    /// How many lane lengths a particle travels: links span both halves of the view.
    fn span(self) -> f64 {
        match self {
            Self::Link(_) => 2.0,
            Self::Process(_) | Self::Path(_) => 1.0,
        }
    }
}

/// What a lane carries, which also fixes its direction and colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FlowKind {
    /// Disk to process.
    Read,
    /// Process to disk.
    Write,
    /// Disk to directory: bytes landing in files.
    Grow,
    /// Directory to disk: bytes freed by deletes and truncation.
    Shrink,
    /// Disk to directory: changes with no size difference (overwrites, creates of empty files).
    Touch,
    /// Directory to disk: bytes read from files (trace mode).
    Fetch,
}

impl FlowKind {
    /// Where particles on this lane travel.
    #[must_use]
    pub fn direction(self) -> Direction {
        match self {
            Self::Write | Self::Shrink | Self::Fetch => Direction::TowardDisk,
            Self::Read | Self::Grow | Self::Touch => Direction::FromDisk,
        }
    }
}

/// Which way along a lane particles move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    TowardDisk,
    FromDisk,
}

/// Identifies one lane: a node and the kind of flow between it and the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LaneKey {
    pub node: NodeId,
    pub kind: FlowKind,
}

/// A lane that should exist this frame, and how many particles per second it emits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lane {
    pub key: LaneKey,
    pub per_second: f64,
}

/// One dot in flight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Particle {
    pub lane: LaneKey,
    /// How far along the lane, from 0 (source) to 1 (destination).
    pub progress: f64,
    /// Sideways offset in `-1..=1`, so a busy lane reads as a stream rather than a line.
    pub offset: f64,
    speed: f64,
}

/// All particles in flight, plus per-lane spawn bookkeeping.
#[derive(Debug, Clone)]
pub struct ParticleField {
    particles: Vec<Particle>,
    credit: HashMap<LaneKey, f64>,
    rng: XorShift,
}

impl ParticleField {
    /// Creates an empty field; `seed` makes the jitter reproducible.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self {
            particles: Vec::new(),
            credit: HashMap::new(),
            rng: XorShift::new(seed),
        }
    }

    /// Particles currently in flight.
    #[must_use]
    pub fn particles(&self) -> &[Particle] {
        &self.particles
    }

    /// Advances every particle by `dt`, retires finished ones and those whose lane is gone,
    /// then spawns new ones on each of `lanes` at its rate.
    pub fn step(&mut self, dt: Duration, lanes: &[Lane]) {
        let secs = dt.as_secs_f64();
        let live: HashSet<LaneKey> = lanes.iter().map(|lane| lane.key).collect();
        self.particles.retain_mut(|particle| {
            particle.progress += particle.speed * secs;
            particle.progress < 1.0 && live.contains(&particle.lane)
        });
        self.credit.retain(|key, _| live.contains(key));

        for lane in lanes {
            let credit = self.credit.entry(lane.key).or_insert(0.0);
            *credit = (*credit + lane.per_second * secs).min(MAX_CREDIT);
            while *credit >= 1.0 && self.particles.len() < MAX_PARTICLES {
                *credit -= 1.0;
                // Longer lanes advance proportionally slower, so every dot moves at one pace.
                let speed =
                    (BASE_SPEED + self.rng.next_unit() * SPEED_JITTER) / lane.key.node.span();
                self.particles.push(Particle {
                    lane: lane.key,
                    // Stagger starts within this frame's travel so spawns do not clump.
                    progress: self.rng.next_unit() * speed * secs,
                    offset: self.rng.next_unit() * 2.0 - 1.0,
                    speed,
                });
            }
        }
    }
}

/// Particles per second for a byte rate.
///
/// Logarithmic, so a trickle of 1 KiB/s and a flood of 1 GiB/s are both visible yet distinct;
/// the exact numbers are always in the labels.
#[must_use]
pub fn spawn_rate(bytes_per_sec: f64) -> f64 {
    if bytes_per_sec < MIN_VISIBLE_BPS {
        return 0.0;
    }
    (bytes_per_sec.log2() - LOG2_FLOOR) * PARTICLES_PER_DOUBLING
}

/// Particles per second for a rate of sizeless file events.
#[must_use]
pub fn event_spawn_rate(events_per_sec: f64) -> f64 {
    (events_per_sec * 2.0).clamp(0.0, MAX_EVENT_RATE)
}

/// A point on the S-shaped curve from `from` to `to` at `t` in `0..=1`, as in a Sankey diagram.
///
/// It is a cubic Bézier whose control points sit halfway across horizontally, so lanes leave and
/// arrive level and bend in the middle.
#[must_use]
pub fn curve_point(from: (f64, f64), to: (f64, f64), t: f64) -> (f64, f64) {
    let t = t.clamp(0.0, 1.0);
    let mid_x = (from.0 + to.0) / 2.0;
    let (c1, c2) = ((mid_x, from.1), (mid_x, to.1));
    let u = 1.0 - t;
    let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    (
        a * from.0 + b * c1.0 + c * c2.0 + d * to.0,
        a * from.1 + b * c1.1 + c * c2.1 + d * to.1,
    )
}

/// Marsaglia's xorshift64: plenty for visual jitter, and keeps the crate dependency-free here.
#[derive(Debug, Clone)]
struct XorShift(u64);

impl XorShift {
    fn new(seed: u64) -> Self {
        // Zero is the one state xorshift never leaves.
        Self(seed.max(1))
    }

    /// A uniform value in `0..1`.
    fn next_unit(&mut self) -> f64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 11) as f64 / (1_u64 << 53) as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_millis(50);

    fn lane(pid: u64, per_second: f64) -> Lane {
        Lane {
            key: LaneKey {
                node: NodeId::Process(pid),
                kind: FlowKind::Write,
            },
            per_second,
        }
    }

    #[test]
    fn spawn_rate_grows_with_throughput_but_stays_bounded() {
        assert_eq!(spawn_rate(0.0), 0.0);
        assert_eq!(spawn_rate(10.0), 0.0);
        let rates: Vec<f64> = [1e2, 1e3, 1e6, 1e9].into_iter().map(spawn_rate).collect();
        assert!(rates.windows(2).all(|w| w[0] < w[1]), "{rates:?}");
        assert!(
            rates[3] < 60.0,
            "1 GB/s should not flood the screen: {}",
            rates[3]
        );
    }

    #[test]
    fn event_rate_is_capped() {
        assert_eq!(event_spawn_rate(0.0), 0.0);
        assert_eq!(event_spawn_rate(1e6), MAX_EVENT_RATE);
    }

    #[test]
    fn lanes_emit_about_their_rate() {
        let mut field = ParticleField::new(7);
        let lanes = [lane(1, 10.0)];
        // 1 s of frames: particles live ~1.25-2.2 s, so none retire yet.
        for _ in 0..20 {
            field.step(FRAME, &lanes);
        }
        let count = field.particles().len();
        assert!((9..=11).contains(&count), "spawned {count}");
    }

    #[test]
    fn particles_finish_their_journey() {
        let mut field = ParticleField::new(7);
        field.step(Duration::from_secs(1), &[lane(1, 3.0)]);
        assert!(!field.particles().is_empty());
        for _ in 0..80 {
            field.step(FRAME, &[lane(1, 0.0)]);
        }
        assert!(
            field.particles().is_empty(),
            "particles should arrive and retire"
        );
    }

    #[test]
    fn particles_vanish_with_their_lane() {
        let mut field = ParticleField::new(7);
        field.step(Duration::from_secs(1), &[lane(1, 3.0), lane(2, 3.0)]);
        field.step(FRAME, &[lane(2, 0.0)]);
        assert!(
            field
                .particles()
                .iter()
                .all(|p| p.lane.node == NodeId::Process(2))
        );
    }

    #[test]
    fn particle_count_is_capped() {
        let mut field = ParticleField::new(7);
        let lanes: Vec<Lane> = (0..100).map(|pid| lane(pid, 1000.0)).collect();
        for _ in 0..10 {
            field.step(FRAME, &lanes);
        }
        assert!(field.particles().len() <= MAX_PARTICLES);
    }

    #[test]
    fn particles_stay_in_range() {
        let mut field = ParticleField::new(3);
        for _ in 0..40 {
            field.step(FRAME, &[lane(1, 30.0)]);
        }
        for p in field.particles() {
            assert!((0.0..1.0).contains(&p.progress), "{p:?}");
            assert!((-1.0..=1.0).contains(&p.offset), "{p:?}");
        }
    }

    #[test]
    fn direction_follows_the_data() {
        assert_eq!(FlowKind::Write.direction(), Direction::TowardDisk);
        assert_eq!(FlowKind::Shrink.direction(), Direction::TowardDisk);
        assert_eq!(FlowKind::Read.direction(), Direction::FromDisk);
        assert_eq!(FlowKind::Grow.direction(), Direction::FromDisk);
        assert_eq!(FlowKind::Fetch.direction(), Direction::TowardDisk);
    }

    #[test]
    fn link_particles_take_twice_as_long_to_cross() {
        let mut field = ParticleField::new(9);
        let link = Lane {
            key: LaneKey {
                node: NodeId::Link(1),
                kind: FlowKind::Write,
            },
            per_second: 20.0,
        };
        field.step(Duration::from_secs(1), &[lane(1, 20.0), link]);
        let max_speed = |node: NodeId| {
            field
                .particles()
                .iter()
                .filter(|p| p.lane.node == node)
                .map(|p| p.speed)
                .fold(0.0, f64::max)
        };
        assert!(max_speed(NodeId::Link(1)) <= (BASE_SPEED + SPEED_JITTER) / 2.0);
        assert!(max_speed(NodeId::Process(1)) > (BASE_SPEED + SPEED_JITTER) / 2.0);
    }

    #[test]
    fn curve_starts_and_ends_at_its_endpoints() {
        let (from, to) = ((2.0, 10.0), (40.0, 3.0));
        assert_eq!(curve_point(from, to, 0.0), from);
        assert_eq!(curve_point(from, to, 1.0), to);
        let (mx, my) = curve_point(from, to, 0.5);
        assert!(
            (mx - 21.0).abs() < 1e-9 && (my - 6.5).abs() < 1e-9,
            "midpoint {mx},{my}"
        );
    }

    #[test]
    fn rng_stays_in_unit_interval() {
        let mut rng = XorShift::new(0);
        for _ in 0..10_000 {
            let v = rng.next_unit();
            assert!((0.0..1.0).contains(&v), "{v}");
        }
    }
}
