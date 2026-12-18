//! Voice DSP. Everything here is plain Rust with no I/O, so it is tested offline with
//! synthetic signals. `VoiceChain::process` runs on the real-time audio thread: it must not
//! allocate, lock, or do I/O.
//!
//! Signal flow: input ─► PSOLA pitch/formant shifter ─► high-pass ─► low-pass ─► drive
//! ─► helmet ─► compressor ─► gain ─► safety clamp. Bypass crossfades to the input delayed
//! by the same latency, so switching never changes timing.

pub mod effects;
pub mod presets;
pub mod psola;
pub mod yin;

use effects::{Biquad, Compressor, Helmet, Smoothed, db_to_gain, saturate};
use psola::Shifter;

use crate::params::Settings;

/// Filter coefficients and smoothed controls update every this many samples.
const CONTROL_BLOCK: usize = 32;
/// Time constant of control smoothing.
const SMOOTHING_SECONDS: f32 = 0.02;
/// Input beyond this magnitude is clamped before processing.
const INPUT_LIMIT: f32 = 4.0;
/// Voiced-only running pitch average time constant for the monotone control.
const ROBOT_AVERAGE_SECONDS: f32 = 1.75;
/// Low mechanical buzz frequency; a 60 Hz modulator creates audible nearby sidebands.
const ROBOT_RING_HZ: f32 = 60.0;
/// Full robot control remains a subtle amplitude modulation.
const ROBOT_RING_MAX_DEPTH: f32 = 0.35;

/// The whole effect chain for one mono stream.
pub struct VoiceChain {
    rate: f32,
    shifter: Shifter,
    high_pass: Biquad,
    low_pass: Biquad,
    helmet: Helmet,
    compressor: Compressor,
    settings: Settings,
    initialized: bool,
    pitch_override: Option<f32>,
    /// Running voiced average in log Hz; held through unvoiced regions.
    average_log_pitch: Option<f32>,
    /// Ring-modulator phase in cycles.
    robot_phase: f32,
    /// Absolute sample counter, so control updates do not depend on block sizes.
    n: usize,
    // Smoothed controls.
    shift_mix: Smoothed,
    ratio: Smoothed,
    formant: Smoothed,
    low_cut: Smoothed,
    high_cut: Smoothed,
    drive: Smoothed,
    helmet_mix: Smoothed,
    robot_mix: Smoothed,
    compress: Smoothed,
    gain: Smoothed,
    wet: Smoothed,
}

impl VoiceChain {
    /// Allocates every buffer the chain needs at `sample_rate`.
    pub fn new(sample_rate: f32) -> Self {
        let control_rate = sample_rate / CONTROL_BLOCK as f32;
        let smooth = |value: f32| Smoothed::new(value, control_rate, SMOOTHING_SECONDS);
        let defaults = Settings::default();
        let mut chain = Self {
            rate: sample_rate,
            shifter: Shifter::new(sample_rate),
            high_pass: Biquad::default(),
            low_pass: Biquad::default(),
            helmet: Helmet::new(sample_rate),
            compressor: Compressor::new(sample_rate),
            settings: defaults,
            initialized: false,
            pitch_override: None,
            average_log_pitch: None,
            robot_phase: 0.0,
            n: 0,
            shift_mix: smooth(0.0),
            ratio: smooth(1.0),
            formant: smooth(1.0),
            low_cut: smooth(defaults.low_cut_hz),
            high_cut: smooth(defaults.high_cut_hz),
            drive: smooth(0.0),
            helmet_mix: smooth(0.0),
            robot_mix: smooth(0.0),
            compress: smooth(0.0),
            gain: smooth(1.0),
            wet: smooth(1.0),
        };
        chain.update_controls();
        chain
    }

    /// Applies new settings. Called once per block before `process`; must not allocate.
    /// The first call snaps every control; later calls glide to the new values.
    pub fn set(&mut self, settings: &Settings) {
        self.settings = *settings;
        if !self.initialized {
            self.initialized = true;
            let t = self.targets();
            self.shift_mix.snap(t.shift_mix);
            self.ratio.snap(t.ratio);
            self.formant.snap(t.formant);
            self.low_cut.snap(t.low_cut);
            self.high_cut.snap(t.high_cut);
            self.drive.snap(t.drive);
            self.helmet_mix.snap(t.helmet);
            self.robot_mix.snap(t.robot);
            self.compress.snap(t.compress);
            self.gain.snap(t.gain);
            self.wet.snap(t.wet);
            self.update_controls();
        }
    }

    /// Clears all streaming DSP state without allocating. The next `set` snaps controls.
    pub fn reset(&mut self) {
        self.shifter.reset();
        self.reset_effects();
        self.initialized = false;
        self.pitch_override = None;
        self.average_log_pitch = None;
        self.robot_phase = 0.0;
        self.n = 0;
    }

    /// Overrides the pitch ratio set by `Settings::pitch_semitones` (for autotune);
    /// `None` returns control to the settings.
    pub fn override_pitch_ratio(&mut self, ratio: Option<f32>) {
        self.pitch_override = ratio.filter(|r| r.is_finite() && *r > 0.0);
    }

    /// Processes one block. `input.len() == output.len()`, any length. Never allocates.
    pub fn process(&mut self, input: &[f32], output: &mut [f32]) {
        for (x, y) in input.iter().zip(output.iter_mut()) {
            if self.n.is_multiple_of(CONTROL_BLOCK) {
                self.update_controls();
            }
            self.n += 1;
            *y = self.sample(*x);
        }
    }

    /// Delay the chain adds, in samples.
    pub fn latency_samples(&self) -> usize {
        self.shifter.latency()
    }

    /// Last detected voice pitch in Hz, `None` when unvoiced or silent.
    pub fn detected_pitch_hz(&self) -> Option<f32> {
        self.shifter.detected_hz()
    }

    fn sample(&mut self, x: f32) -> f32 {
        let x = if x.is_finite() { x.clamp(-INPUT_LIMIT, INPUT_LIMIT) } else { 0.0 };
        let shifted = self.shifter.push(x);
        let dry = self.shifter.delayed();
        let mix = self.shift_mix.value();
        let mut v = dry + (shifted - dry) * mix;

        v = self.high_pass.run(v);
        v = self.low_pass.run(v);
        v = saturate(v, self.drive.value());
        v = self.helmet.run(v, self.helmet_mix.value());
        let robot_depth = ROBOT_RING_MAX_DEPTH * self.robot_mix.value();
        if robot_depth > 0.0 {
            let carrier = (std::f32::consts::TAU * self.robot_phase).sin();
            v *= (1.0 - robot_depth) + robot_depth * carrier;
            self.robot_phase = (self.robot_phase + ROBOT_RING_HZ / self.rate).fract();
        }
        v = self.compressor.run(v, self.compress.value());
        v *= self.gain.value();

        if !v.is_finite() {
            self.reset_effects();
            v = 0.0;
        }
        let wet = self.wet.value();
        (dry + (v - dry) * wet).clamp(-1.0, 1.0)
    }

    fn reset_effects(&mut self) {
        self.high_pass.reset();
        self.low_pass.reset();
        self.helmet.reset();
        self.compressor.reset();
    }

    fn targets(&mut self) -> Targets {
        let s = &self.settings;
        let robot = s.robot.clamp(0.0, 1.0);
        if let Some(pitch) = self.shifter.detected_hz().filter(|pitch| pitch.is_finite() && *pitch > 0.0) {
            let log_pitch = pitch.ln();
            let alpha = 1.0 - (-(CONTROL_BLOCK as f32) / (self.rate * ROBOT_AVERAGE_SECONDS)).exp();
            self.average_log_pitch = Some(match self.average_log_pitch {
                Some(average) => average + alpha * (log_pitch - average),
                None => log_pitch,
            });
        }
        let base_ratio = semitones(s.pitch_semitones);
        let ratio = match (self.pitch_override, self.average_log_pitch, self.shifter.detected_hz()) {
            (Some(override_ratio), _, _) => override_ratio,
            (None, Some(average), Some(pitch)) if robot > 0.0 && pitch.is_finite() && pitch > 0.0 => {
                base_ratio * (robot * (average - pitch.ln())).exp()
            }
            _ => base_ratio,
        };
        let formant = semitones(s.formant_semitones);
        let shifting = (ratio - 1.0).abs() > 1e-3 || (formant - 1.0).abs() > 1e-3;
        Targets {
            shift_mix: if shifting { 1.0 } else { 0.0 },
            ratio,
            formant,
            low_cut: s.low_cut_hz.clamp(20.0, 500.0),
            high_cut: s.high_cut_hz.clamp(2000.0, 20000.0),
            drive: s.drive.clamp(0.0, 1.0),
            helmet: s.helmet.clamp(0.0, 1.0),
            robot,
            compress: s.compress.clamp(0.0, 1.0),
            gain: db_to_gain(s.gain_db.clamp(-24.0, 24.0)),
            wet: if s.bypass { 0.0 } else { 1.0 },
        }
    }

    fn update_controls(&mut self) {
        let t = self.targets();
        let ratio = self.ratio.next(t.ratio);
        let formant = self.formant.next(t.formant);
        self.shifter.set_ratio(ratio);
        self.shifter.set_formant(formant);
        self.shift_mix.next(t.shift_mix);
        let low_cut = self.low_cut.next(t.low_cut);
        let high_cut = self.high_cut.next(t.high_cut);
        self.high_pass.set_highpass(self.rate, low_cut, std::f32::consts::FRAC_1_SQRT_2);
        self.low_pass.set_lowpass(self.rate, high_cut.min(self.rate * 0.45), std::f32::consts::FRAC_1_SQRT_2);
        self.drive.next(t.drive);
        self.helmet_mix.next(t.helmet);
        self.robot_mix.next(t.robot);
        self.compress.next(t.compress);
        self.gain.next(t.gain);
        self.wet.next(t.wet);
    }
}

struct Targets {
    shift_mix: f32,
    ratio: f32,
    formant: f32,
    low_cut: f32,
    high_cut: f32,
    drive: f32,
    helmet: f32,
    robot: f32,
    compress: f32,
    gain: f32,
    wet: f32,
}

/// Frequency ratio for a shift of `st` semitones.
pub fn semitones(st: f32) -> f32 {
    2f32.powf(st / 12.0)
}
