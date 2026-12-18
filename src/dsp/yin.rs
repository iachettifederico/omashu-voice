//! YIN fundamental frequency estimator (de Cheveigné & Kawahara, 2002).
//!
//! For each candidate period `tau` YIN measures how different the signal is from itself
//! shifted by `tau`, normalizes that by the running mean, and picks the first dip below
//! a threshold. A clean dip means the signal repeats: it is voiced, with that period.

/// Lowest pitch detected, in Hz (deep male voices go down to about 80 Hz).
pub const MIN_HZ: f32 = 75.0;
/// Highest pitch detected, in Hz.
pub const MAX_HZ: f32 = 1000.0;
/// Dips of the normalized difference below this value count as periodic.
const THRESHOLD: f32 = 0.15;
/// Frames quieter than this RMS (about -60 dBFS) are silence.
const SILENCE_RMS: f32 = 1e-3;

pub struct Yin {
    sample_rate: f32,
    window: usize,
    min_tau: usize,
    max_tau: usize,
    diff: Vec<f32>,
}

impl Yin {
    pub fn new(sample_rate: f32) -> Self {
        let max_tau = (sample_rate / MIN_HZ).ceil() as usize;
        let min_tau = ((sample_rate / MAX_HZ).floor() as usize).max(2);
        // Integration window of about 21 ms at 48 kHz.
        let window = (sample_rate * 0.0213).round() as usize;
        Self { sample_rate, window, min_tau, max_tau, diff: vec![0.0; max_tau + 2] }
    }

    /// Samples `detect` needs, oldest first.
    pub fn frame_len(&self) -> usize {
        self.window + self.max_tau + 1
    }

    /// Longest period it can report, in samples.
    pub fn max_period(&self) -> usize {
        self.max_tau
    }

    /// Estimates the pitch of `frame` (at least `frame_len()` samples). `None` when the
    /// frame is silent or not periodic. Never allocates.
    pub fn detect(&mut self, frame: &[f32]) -> Option<f32> {
        let w = self.window;
        let frame = &frame[..self.frame_len()];
        let energy: f32 = frame[..w].iter().map(|x| x * x).sum();
        if (energy / w as f32).sqrt() < SILENCE_RMS {
            return None;
        }

        // Difference function d(tau) and its cumulative mean normalized form d'(tau).
        self.diff[0] = 1.0;
        let mut running = 0.0;
        for tau in 1..=self.max_tau {
            let d: f32 = frame[..w].iter().zip(&frame[tau..tau + w]).map(|(a, b)| (a - b) * (a - b)).sum();
            running += d;
            self.diff[tau] = if running > 0.0 { d * tau as f32 / running } else { 1.0 };
        }

        // First dip below the threshold, then walk down to its local minimum.
        let mut tau = self.min_tau;
        while tau < self.max_tau && self.diff[tau] >= THRESHOLD {
            tau += 1;
        }
        if tau >= self.max_tau {
            return None;
        }
        while tau + 1 < self.max_tau && self.diff[tau + 1] < self.diff[tau] {
            tau += 1;
        }

        // Parabolic interpolation around the minimum for sub-sample precision.
        let (a, b, c) = (self.diff[tau - 1], self.diff[tau], self.diff[tau + 1]);
        let denom = a - 2.0 * b + c;
        let shift = if denom.abs() > 1e-12 { (0.5 * (a - c) / denom).clamp(-1.0, 1.0) } else { 0.0 };
        Some(self.sample_rate / (tau as f32 + shift))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 48_000.0;

    fn sine(hz: f32, n: usize) -> Vec<f32> {
        (0..n).map(|i| (std::f32::consts::TAU * hz * i as f32 / RATE).sin() * 0.5).collect()
    }

    fn saw(hz: f32, n: usize) -> Vec<f32> {
        (0..n).map(|i| ((i as f32 * hz / RATE).fract() * 2.0 - 1.0) * 0.5).collect()
    }

    #[test]
    fn detects_a_sine_and_a_sawtooth_within_one_percent() {
        let mut yin = Yin::new(RATE);
        let n = yin.frame_len();
        for (signal, hz) in [(sine(220.0, n), 220.0), (saw(110.0, n), 110.0), (saw(300.0, n), 300.0)] {
            let found = yin.detect(&signal).expect("periodic signal is voiced");
            assert!((found - hz).abs() / hz < 0.01, "expected {hz} Hz, found {found}");
        }
    }

    #[test]
    fn silence_and_white_noise_are_unvoiced() {
        let mut yin = Yin::new(RATE);
        let n = yin.frame_len();
        assert_eq!(yin.detect(&vec![0.0; n]), None);
        let mut seed = 0x1234_5678_u32;
        let noise: Vec<f32> = (0..n)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1 << 24) as f32 - 0.5
            })
            .collect();
        assert_eq!(yin.detect(&noise), None);
    }
}
