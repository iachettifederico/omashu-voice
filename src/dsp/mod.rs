//! Voice DSP. Everything here is plain Rust with no I/O, so it is tested offline with
//! synthetic signals. `VoiceChain::process` runs on the real-time audio thread: it must not
//! allocate, lock, or do I/O.

pub mod presets;

use crate::params::Settings;

/// The whole effect chain for one mono stream.
pub struct VoiceChain {
    // Filled in by the DSP implementation.
}

impl VoiceChain {
    /// Allocates every buffer the chain needs at `sample_rate`.
    pub fn new(sample_rate: f32) -> Self {
        let _ = sample_rate;
        todo!("T2")
    }

    /// Applies new settings. Called once per block before `process`; must not allocate.
    pub fn set(&mut self, settings: &Settings) {
        let _ = settings;
        todo!("T2")
    }

    /// Processes one block. `input.len() == output.len()`, any length (PipeWire quanta
    /// vary, typically 64..=2048). Must not allocate.
    pub fn process(&mut self, input: &[f32], output: &mut [f32]) {
        let _ = (input, output);
        todo!("T2")
    }

    /// Delay the chain adds, in samples.
    pub fn latency_samples(&self) -> usize {
        todo!("T2")
    }

    /// Last detected voice pitch in Hz, `None` when unvoiced or silent.
    pub fn detected_pitch_hz(&self) -> Option<f32> {
        todo!("T2")
    }
}
