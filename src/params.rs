//! Lock-free state shared between the GUI thread and the real-time audio thread.
//!
//! The audio callback must never lock or allocate, so every value is an atomic. `f32`
//! values are stored as their bit pattern in an `AtomicU32`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// An `f32` that can be shared between threads without locks.
#[derive(Debug, Default)]
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub fn new(value: f32) -> Self {
        Self(AtomicU32::new(value.to_bits()))
    }

    pub fn load(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }

    pub fn store(&self, value: f32) {
        self.0.store(value.to_bits(), Ordering::Relaxed);
    }
}

/// Every knob of the voice chain. Presets are values of this type.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// Pass the input through untouched.
    pub bypass: bool,
    /// Pitch shift in semitones, -12..=12.
    pub pitch_semitones: f32,
    /// Formant (vocal tract size) shift in semitones, -12..=12. Positive sounds smaller.
    pub formant_semitones: f32,
    /// Saturation amount, 0..=1.
    pub drive: f32,
    /// Metallic "helmet" resonance mix, 0..=1.
    pub helmet: f32,
    /// Monotone pitch flattening and mechanical ring modulation, 0..=1.
    pub robot: f32,
    /// High-pass cutoff in Hz, 20..=500.
    pub low_cut_hz: f32,
    /// Low-pass cutoff in Hz, 2000..=20000.
    pub high_cut_hz: f32,
    /// Compressor amount, 0..=1 (0 = off).
    pub compress: f32,
    /// Output gain in dB, -24..=24.
    pub gain_db: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            bypass: false,
            pitch_semitones: 0.0,
            formant_semitones: 0.0,
            drive: 0.0,
            helmet: 0.0,
            robot: 0.0,
            low_cut_hz: 20.0,
            high_cut_hz: 20000.0,
            compress: 0.0,
            gain_db: 0.0,
        }
    }
}

/// `Settings` shared with the audio thread.
#[derive(Debug, Default)]
pub struct Params {
    bypass: AtomicBool,
    pitch_semitones: AtomicF32,
    formant_semitones: AtomicF32,
    drive: AtomicF32,
    helmet: AtomicF32,
    robot: AtomicF32,
    low_cut_hz: AtomicF32,
    high_cut_hz: AtomicF32,
    compress: AtomicF32,
    gain_db: AtomicF32,
}

impl Params {
    pub fn new(settings: Settings) -> Self {
        let params = Self::default();
        params.store(&settings);
        params
    }

    pub fn store(&self, s: &Settings) {
        self.bypass.store(s.bypass, Ordering::Relaxed);
        self.pitch_semitones.store(s.pitch_semitones);
        self.formant_semitones.store(s.formant_semitones);
        self.drive.store(s.drive);
        self.helmet.store(s.helmet);
        self.robot.store(s.robot);
        self.low_cut_hz.store(s.low_cut_hz);
        self.high_cut_hz.store(s.high_cut_hz);
        self.compress.store(s.compress);
        self.gain_db.store(s.gain_db);
    }

    pub fn load(&self) -> Settings {
        Settings {
            bypass: self.bypass.load(Ordering::Relaxed),
            pitch_semitones: self.pitch_semitones.load(),
            formant_semitones: self.formant_semitones.load(),
            drive: self.drive.load(),
            helmet: self.helmet.load(),
            robot: self.robot.load(),
            low_cut_hz: self.low_cut_hz.load(),
            high_cut_hz: self.high_cut_hz.load(),
            compress: self.compress.load(),
            gain_db: self.gain_db.load(),
        }
    }
}

/// Levels the audio thread publishes for the GUI.
#[derive(Debug, Default)]
pub struct Meters {
    /// Peak of the last input block, linear 0..=1.
    pub input_peak: AtomicF32,
    /// Peak of the last output block, linear 0..=1.
    pub output_peak: AtomicF32,
    /// Detected voice pitch in Hz, 0 when unvoiced.
    pub pitch_hz: AtomicF32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_round_trip_settings() {
        let s = Settings {
            bypass: true,
            pitch_semitones: -4.5,
            formant_semitones: 3.0,
            drive: 0.25,
            helmet: 0.5,
            robot: 0.75,
            low_cut_hz: 90.0,
            high_cut_hz: 6000.0,
            compress: 0.7,
            gain_db: -3.0,
        };
        let params = Params::new(Settings::default());
        assert_eq!(params.load(), Settings::default());
        params.store(&s);
        assert_eq!(params.load(), s);
    }
}
