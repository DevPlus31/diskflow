//! Exponentially weighted moving averages, for turning bursty byte counts into readable rates.

use std::time::Duration;

/// A time-aware moving average: older samples fade with time constant `tau`, not sample count.
///
/// Being time-aware matters because samples arrive at uneven intervals (file events are bursty,
/// frames are dropped when the terminal is slow).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ewma {
    value: f64,
    tau: Duration,
}

impl Ewma {
    /// Creates an average at zero that forgets old samples over roughly `tau`.
    #[must_use]
    pub fn new(tau: Duration) -> Self {
        Self { value: 0.0, tau }
    }

    /// The current smoothed value.
    #[must_use]
    pub fn value(&self) -> f64 {
        self.value
    }

    /// Blends in `sample` (already a per-second rate) that was observed over `dt`.
    ///
    /// A longer `dt` gives the sample more weight; a zero `dt` changes nothing.
    pub fn update(&mut self, sample: f64, dt: Duration) {
        if dt.is_zero() {
            return;
        }
        let keep = (-dt.as_secs_f64() / self.tau.as_secs_f64()).exp();
        self.value = self.value * keep + sample * (1.0 - keep);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAU: Duration = Duration::from_secs(1);
    const STEP: Duration = Duration::from_millis(100);

    #[test]
    fn converges_to_a_constant_sample() {
        let mut avg = Ewma::new(TAU);
        for _ in 0..100 {
            avg.update(500.0, STEP);
        }
        assert!((avg.value() - 500.0).abs() < 1.0, "got {}", avg.value());
    }

    #[test]
    fn decays_toward_zero_when_idle() {
        let mut avg = Ewma::new(TAU);
        avg.update(1000.0, Duration::from_secs(10));
        let busy = avg.value();
        avg.update(0.0, Duration::from_secs(1));
        assert!(
            avg.value() < busy * 0.4,
            "{} did not decay from {busy}",
            avg.value()
        );
    }

    #[test]
    fn zero_interval_is_a_no_op() {
        let mut avg = Ewma::new(TAU);
        avg.update(1000.0, Duration::ZERO);
        assert_eq!(avg.value(), 0.0);
    }

    #[test]
    fn longer_intervals_weigh_more() {
        let mut short = Ewma::new(TAU);
        let mut long = Ewma::new(TAU);
        short.update(100.0, STEP);
        long.update(100.0, STEP * 5);
        assert!(long.value() > short.value());
    }
}
