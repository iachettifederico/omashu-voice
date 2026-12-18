//! Connects the DSP to the PipeWire engine.

use crate::audio::Processor;
use crate::dsp::VoiceChain;
use crate::params::Settings;

/// Sample rate the engine negotiates with PipeWire.
pub const SAMPLE_RATE: u32 = 48_000;

impl Processor for VoiceChain {
    fn process(&mut self, settings: &Settings, input: &[f32], output: &mut [f32]) {
        self.set(settings);
        VoiceChain::process(self, input, output);
    }

    fn reset(&mut self) { VoiceChain::reset(self); }

    fn pitch_hz(&self) -> Option<f32> {
        self.detected_pitch_hz()
    }
}
