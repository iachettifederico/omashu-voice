//! Streaming TD-PSOLA (time-domain pitch-synchronous overlap-add) pitch and formant shifter.
//!
//! A voiced sound is a train of glottal pulses, each one "ringing" the vocal tract. PSOLA
//! cuts the input into windowed grains one pitch period apart (analysis marks, spacing
//! `T_a`) and lays them back down at a new spacing `T_s = T_a / ratio` (synthesis marks).
//! The grain spacing sets the new pitch; the grain contents, which carry the vocal tract
//! resonances (formants), stay the same. Resampling each grain by `formant` while
//! reading it scales those resonances independently of the pitch.
//!
//! Output sample `i` is produced when input sample `i` arrives. Synthesis mark `s`
//! reads input around `s - latency`, and its grain is laid down `lead` samples before the
//! output reaches `s`, so the chain has a constant delay of `latency` samples.

use super::yin::Yin;

/// Ring buffers are this long; must exceed latency + the longest grain.
const RING: usize = 1 << 13;
const MASK: usize = RING - 1;
/// How often the pitch detector runs, in samples.
const HOP: usize = 256;
/// Grain spacing used for unvoiced sounds and silence (5 ms at 48 kHz).
const UNVOICED_SECONDS: f32 = 0.005;
/// Hops a lost pitch is held before falling back to the unvoiced spacing.
const PITCH_HOLD_HOPS: u32 = 3;

pub struct Shifter {
    input: Vec<f32>,
    acc: Vec<f32>,
    weight: Vec<f32>,
    frame: Vec<f32>,
    yin: Yin,
    /// Absolute index of the next input sample.
    n: usize,
    latency: usize,
    lead: usize,
    unvoiced_period: f32,
    period: f32,
    detected: Option<f32>,
    unvoiced_hops: u32,
    /// Next synthesis mark, absolute output time.
    next_mark: f64,
    /// Current analysis mark, absolute input time.
    analysis_mark: f64,
    ratio: f32,
    formant: f32,
    /// Previous output for the formant-up spectral tilt compensation.
    formant_previous: f32,
}

impl Shifter {
    pub fn new(sample_rate: f32) -> Self {
        let yin = Yin::new(sample_rate);
        let lead = yin.max_period();
        let latency = (sample_rate * 0.030).round() as usize;
        assert!(latency + 4 * lead < RING, "ring too short for {sample_rate} Hz");
        let unvoiced_period = sample_rate * UNVOICED_SECONDS;
        Self {
            input: vec![0.0; RING],
            acc: vec![0.0; RING],
            weight: vec![0.0; RING],
            frame: vec![0.0; yin.frame_len()],
            yin,
            n: 0,
            latency,
            lead,
            unvoiced_period,
            period: unvoiced_period,
            detected: None,
            unvoiced_hops: PITCH_HOLD_HOPS,
            next_mark: latency as f64,
            analysis_mark: 0.0,
            ratio: 1.0,
            formant: 1.0,
            formant_previous: 0.0,
        }
    }

    pub fn latency(&self) -> usize {
        self.latency
    }

    /// Clears streaming samples, pitch tracking, and overlap-add state without allocating.
    pub fn reset(&mut self) {
        self.input.fill(0.0);
        self.acc.fill(0.0);
        self.weight.fill(0.0);
        self.frame.fill(0.0);
        self.n = 0;
        self.period = self.unvoiced_period;
        self.detected = None;
        self.unvoiced_hops = PITCH_HOLD_HOPS;
        self.next_mark = self.latency as f64;
        self.analysis_mark = 0.0;
        self.ratio = 1.0;
        self.formant = 1.0;
        self.formant_previous = 0.0;
    }

    /// Last detected pitch in Hz, `None` when unvoiced.
    pub fn detected_hz(&self) -> Option<f32> {
        self.detected
    }

    /// Output pitch / input pitch. Called per block; autotune can drive it directly.
    pub fn set_ratio(&mut self, ratio: f32) {
        self.ratio = ratio.clamp(0.25, 4.0);
    }

    /// Formant scale: above 1 moves the vocal tract resonances up (smaller speaker).
    pub fn set_formant(&mut self, factor: f32) {
        self.formant = factor.clamp(0.25, 4.0);
    }

    /// The input sample from exactly `latency` samples ago (call after `push`).
    pub fn delayed(&self) -> f32 {
        self.input[(self.n - 1 + RING - self.latency) & MASK]
    }

    /// Feeds one input sample and returns the shifted output sample for the same instant.
    pub fn push(&mut self, x: f32) -> f32 {
        let i = self.n;
        self.input[i & MASK] = x;
        self.n += 1;
        if self.n.is_multiple_of(HOP) && self.n >= self.frame.len() {
            self.track_pitch();
        }
        while self.next_mark - (self.lead as f64) <= i as f64 {
            self.place_grain();
        }
        let slot = i & MASK;
        let y = self.acc[slot] / self.weight[slot].max(0.2);
        self.acc[slot] = 0.0;
        self.weight[slot] = 0.0;

        // Windowed grains naturally lose some high-frequency energy. Compensate that
        // loss when formants move up with a gentle pre-emphasis, so the requested
        // resonance move remains audible rather than being masked by the PSOLA window.
        let emphasized = y + (self.formant - 1.0).max(0.0) * 4.0 * (y - self.formant_previous);
        self.formant_previous = y;
        emphasized
    }

    fn track_pitch(&mut self) {
        let len = self.frame.len();
        let start = self.n - len;
        for (k, sample) in self.frame.iter_mut().enumerate() {
            *sample = self.input[(start + k) & MASK];
        }
        match self.yin.detect(&self.frame) {
            Some(hz) => {
                self.detected = Some(hz);
                self.period = (self.yin_rate() / hz).max(2.0);
                self.unvoiced_hops = 0;
            }
            None => {
                self.unvoiced_hops = self.unvoiced_hops.saturating_add(1);
                if self.unvoiced_hops >= PITCH_HOLD_HOPS {
                    self.detected = None;
                    self.period = self.unvoiced_period;
                }
            }
        }
    }

    fn yin_rate(&self) -> f32 {
        self.unvoiced_period / UNVOICED_SECONDS
    }

    fn place_grain(&mut self) {
        let s = self.next_mark;
        let t_a = self.period as f64;
        let t_s = t_a / self.ratio as f64;
        let f = self.formant as f64;

        // Keep the analysis marks one period apart, nearest to the input time of `s`.
        let target = s - self.latency as f64;
        if self.analysis_mark < target - 4.0 * t_a {
            self.analysis_mark = target;
        }
        while self.analysis_mark + 0.5 * t_a < target {
            self.analysis_mark += t_a;
        }
        let a = self.analysis_mark;

        // Grain half-width: cover the synthesis spacing and one source period, limited so
        // the grain only reads input that has arrived and only writes future output.
        let available = (self.latency as f64 - self.lead as f64 - (a - target).max(0.0) - 2.0).max(8.0);
        let half = t_s.max(t_a / f).min(self.lead as f64).min(available / f).max(4.0);

        let first = (s - half).ceil() as i64;
        let last = (s + half).floor() as i64;
        let oldest = self.n as f64 - (RING - 2) as f64;
        for k in first..=last {
            let d = k as f64 - s;
            let w = 0.5 * (1.0 + (std::f64::consts::PI * d / half).cos());
            let src = a + d * f;
            let sample = if src >= oldest { self.read(src) } else { 0.0 };
            let slot = (k as usize) & MASK;
            self.acc[slot] += (w * sample as f64) as f32;
            self.weight[slot] += w as f32;
        }
        self.next_mark += t_s.max(1.0);
    }

    /// Linear interpolation of the input at absolute (fractional) time `t`.
    fn read(&self, t: f64) -> f32 {
        let t = t.max(0.0);
        let i = t.floor() as usize;
        let frac = (t - i as f64) as f32;
        let a = self.input[i & MASK];
        let b = self.input[(i + 1) & MASK];
        a + (b - a) * frac
    }
}
