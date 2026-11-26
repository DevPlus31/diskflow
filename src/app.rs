//! Application state: the flow model, the particle field, and what the user controls.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::{
    flow::FlowModel,
    lanes,
    particles::{Lane, ParticleField},
    sources::Signal,
};

/// How long a source error stays on screen.
const ERROR_TTL: Duration = Duration::from_secs(10);
/// Seed for particle jitter; fixed so runs look alike.
const PARTICLE_SEED: u64 = 0x5EED_D15C;

/// Whether the view is live or frozen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Live,
    /// Frozen: incoming data is discarded and the animation stops.
    Paused,
}

/// How many nodes fit on each side of the flow view, decided by the last draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slots {
    pub processes: usize,
    pub paths: usize,
}

/// Everything the main loop and the UI share.
#[derive(Debug)]
pub struct App {
    model: FlowModel,
    field: ParticleField,
    mode: Mode,
    slots: Slots,
    /// The latest source error and when it arrived.
    last_error: Option<(String, Instant)>,
    quit: bool,
}

impl App {
    /// Creates a live app around `model`.
    #[must_use]
    pub fn new(model: FlowModel) -> Self {
        Self {
            model,
            field: ParticleField::new(PARTICLE_SEED),
            mode: Mode::Live,
            slots: Slots {
                processes: 8,
                paths: 8,
            },
            last_error: None,
            quit: false,
        }
    }

    #[must_use]
    pub fn model(&self) -> &FlowModel {
        &self.model
    }

    #[must_use]
    pub fn field(&self) -> &ParticleField {
        &self.field
    }

    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        self.last_error
            .as_ref()
            .map(|(message, _)| message.as_str())
    }

    #[must_use]
    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// Tells the app how many nodes the flow view can show, so only visible lanes animate.
    pub fn set_slots(&mut self, slots: Slots) {
        self.slots = slots;
    }

    /// Applies one message from a background source. Data is discarded while paused; errors
    /// are always kept.
    pub fn handle(&mut self, signal: Signal, now: Instant) {
        match (signal, self.mode) {
            (Signal::Error(message), _) => self.last_error = Some((message, now)),
            (_, Mode::Paused) => {}
            (Signal::File(change), Mode::Live) => self.model.record_file_change(change),
            (Signal::Processes(sample), Mode::Live) => {
                self.model.record_process_sample(&sample, now);
            }
            (Signal::Trace(batch), Mode::Live) => self.model.record_trace(&batch, now),
        }
    }

    /// Folds queued file changes into rates and expires old errors. Call a few times a second.
    pub fn tick(&mut self, now: Instant) {
        if self.mode == Mode::Live {
            self.model.tick(now);
        }
        if self
            .last_error
            .as_ref()
            .is_some_and(|(_, at)| now.saturating_duration_since(*at) >= ERROR_TTL)
        {
            self.last_error = None;
        }
    }

    /// Advances the particle animation by `dt`.
    pub fn animate(&mut self, dt: Duration) {
        if self.mode == Mode::Live {
            let lanes = self.lanes();
            self.field.step(dt, &lanes);
        }
    }

    /// The lanes that should be emitting particles, for the nodes the view can show.
    #[must_use]
    pub fn lanes(&self) -> Vec<Lane> {
        lanes::lanes(&self.model, self.slots.processes, self.slots.paths)
    }

    /// Reacts to a key press: quit, pause, or change grouping depth.
    pub fn on_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.quit = true,
            KeyCode::Char('p' | ' ') => {
                self.mode = match self.mode {
                    Mode::Live => Mode::Paused,
                    Mode::Paused => {
                        self.model.resume(Instant::now());
                        Mode::Live
                    }
                };
            }
            KeyCode::Char('+' | '=') | KeyCode::Right => {
                self.model.set_depth(self.model.depth() + 1);
            }
            KeyCode::Char('-' | '_') | KeyCode::Left => {
                self.model.set_depth(self.model.depth().saturating_sub(1));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        flow::IoSource,
        particles::{FlowKind, LaneKey, NodeId},
        sources::processes::{ProcessIo, ProcessSample},
    };
    use std::path::PathBuf;

    fn app() -> App {
        App::new(FlowModel::new(
            PathBuf::from("/root"),
            2,
            IoSource::Disk,
            Instant::now(),
        ))
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn busy_sample() -> Signal {
        Signal::Processes(ProcessSample {
            elapsed: Duration::from_secs(1),
            processes: vec![ProcessIo {
                pid: 42,
                name: "writer".to_owned(),
                read_bytes: 0,
                written_bytes: 1 << 20,
            }],
        })
    }

    #[test]
    fn keys_control_quit_pause_and_depth() {
        let mut app = app();
        app.on_key(press(KeyCode::Char('+')));
        assert_eq!(app.model().depth(), 3);
        app.on_key(press(KeyCode::Char('-')));
        app.on_key(press(KeyCode::Char('-')));
        app.on_key(press(KeyCode::Char('-')));
        assert_eq!(app.model().depth(), 1, "depth never drops below one");

        app.on_key(press(KeyCode::Char('p')));
        assert_eq!(app.mode(), Mode::Paused);
        app.on_key(press(KeyCode::Char(' ')));
        assert_eq!(app.mode(), Mode::Live);

        assert!(!app.should_quit());
        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.should_quit());
    }

    #[test]
    fn busy_processes_get_lanes_and_particles() {
        let mut app = app();
        app.handle(busy_sample(), Instant::now());
        let lanes = app.lanes();
        let write = lanes.iter().find(|l| {
            l.key
                == LaneKey {
                    node: NodeId::Process(42),
                    kind: FlowKind::Write,
                }
        });
        assert!(write.is_some_and(|l| l.per_second > 0.0), "{lanes:?}");

        app.animate(Duration::from_secs(1));
        assert!(!app.field().particles().is_empty());
    }

    #[test]
    fn pausing_freezes_data_and_animation() {
        let mut app = app();
        app.on_key(press(KeyCode::Char('p')));
        app.handle(busy_sample(), Instant::now());
        assert!(app.model().top_processes(5).is_empty());
        app.animate(Duration::from_secs(1));
        assert!(app.field().particles().is_empty());
    }

    #[test]
    fn source_errors_show_even_while_paused_then_expire() {
        let mut app = app();
        let now = Instant::now();
        app.on_key(press(KeyCode::Char('p')));
        app.handle(Signal::Error("boom".to_owned()), now);
        assert_eq!(app.last_error(), Some("boom"));
        app.tick(now + ERROR_TTL / 2);
        assert_eq!(app.last_error(), Some("boom"));
        app.tick(now + ERROR_TTL);
        assert_eq!(app.last_error(), None);
    }
}
