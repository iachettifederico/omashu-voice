//! Allocation-free sound-check recorder and player owned by the capture callback.

use std::sync::{Arc, atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering}};

use crate::{audio::Processor, params::Settings};

/// Shared sound-check state. GUI methods only use atomics; audio data remains RT-owned.
#[derive(Clone)]
pub struct PreviewControl {
    state: Arc<AtomicU8>,
    recorded: Arc<AtomicUsize>,
    position: Arc<AtomicUsize>,
    restart: Arc<AtomicBool>,
    capacity: usize,
    sample_rate: u32,
}

const IDLE: u8 = 0;
const RECORDING: u8 = 1;
const PLAYING: u8 = 2;

impl PreviewControl {
    pub fn new(capacity: usize, sample_rate: u32) -> Self {
        Self {
            state: Arc::new(AtomicU8::new(IDLE)),
            recorded: Arc::new(AtomicUsize::new(0)),
            position: Arc::new(AtomicUsize::new(0)),
            restart: Arc::new(AtomicBool::new(false)),
            capacity,
            sample_rate,
        }
    }

    pub fn start_recording(&self) {
        self.recorded.store(0, Ordering::Release);
        self.position.store(0, Ordering::Release);
        self.restart.store(false, Ordering::Release);
        self.state.store(RECORDING, Ordering::Release);
    }

    pub fn stop_recording(&self) {
        if self.recorded.load(Ordering::Acquire) != 0 {
            self.restart.store(true, Ordering::Release);
            self.state.store(PLAYING, Ordering::Release);
        } else {
            self.state.store(IDLE, Ordering::Release);
        }
    }

    pub fn replay(&self) {
        if self.has_clip() {
            self.restart.store(true, Ordering::Release);
            self.state.store(PLAYING, Ordering::Release);
        }
    }

    pub fn stop(&self) { self.state.store(IDLE, Ordering::Release); }
    pub fn is_recording(&self) -> bool { self.state() == RECORDING }
    pub fn is_playing(&self) -> bool { self.state() == PLAYING }
    pub fn state(&self) -> u8 { self.state.load(Ordering::Acquire) }
    pub fn has_clip(&self) -> bool { self.recorded.load(Ordering::Acquire) != 0 }
    pub fn recorded_seconds(&self) -> f32 { self.recorded.load(Ordering::Acquire) as f32 / self.sample_rate as f32 }
    pub fn progress(&self) -> f32 {
        let length = self.recorded.load(Ordering::Acquire);
        if length == 0 { 0.0 } else { (self.position.load(Ordering::Acquire) as f32 / length as f32).clamp(0.0, 1.0) }
    }
    pub fn capacity_seconds(&self) -> f32 { self.capacity as f32 / self.sample_rate as f32 }
}

/// RT-side fixed-capacity clip recorder and processor-backed player.
pub struct ClipPlayer {
    clip: Box<[f32]>,
    scratch: Box<[f32]>,
    preview: Box<dyn Processor>,
    control: PreviewControl,
    position: usize,
    tail: usize,
}

impl ClipPlayer {
    pub fn new(preview: Box<dyn Processor>, control: PreviewControl, max_block: usize, tail: usize) -> Self {
        Self {
            clip: vec![0.0; control.capacity].into_boxed_slice(),
            scratch: vec![0.0; max_block].into_boxed_slice(),
            preview,
            control,
            position: 0,
            tail,
        }
    }

    pub fn is_playing(&self) -> bool { self.control.is_playing() }

    /// Writes only preview audio into `output`; idle and recording are silent.
    pub fn process(&mut self, settings: &Settings, input: &[f32], output: &mut [f32]) {
        output.fill(0.0);
        match self.control.state.load(Ordering::Acquire) {
            RECORDING => self.record(input),
            PLAYING => self.play(settings, output),
            _ => {},
        }
    }

    fn record(&mut self, input: &[f32]) {
        let start = self.control.recorded.load(Ordering::Acquire).min(self.clip.len());
        let count = input.len().min(self.clip.len().saturating_sub(start));
        self.clip[start..start + count].copy_from_slice(&input[..count]);
        let length = start + count;
        self.control.recorded.store(length, Ordering::Release);
        if length == self.clip.len() {
            self.control.restart.store(true, Ordering::Release);
            let _ = self.control.state.compare_exchange(RECORDING, PLAYING, Ordering::AcqRel, Ordering::Acquire);
        }
    }

    fn play(&mut self, settings: &Settings, output: &mut [f32]) {
        if self.control.restart.swap(false, Ordering::AcqRel) {
            self.position = 0;
            self.preview.reset();
        }
        let length = self.control.recorded.load(Ordering::Acquire).min(self.clip.len());
        let total = length + self.tail;
        let count = output.len().min(total.saturating_sub(self.position));
        if count != 0 {
            assert!(count <= self.scratch.len(), "preview block exceeds preallocated scratch");
            let clip_count = length.saturating_sub(self.position).min(count);
            self.scratch[..clip_count].copy_from_slice(&self.clip[self.position..self.position + clip_count]);
            self.scratch[clip_count..count].fill(0.0);
            self.preview.process(settings, &self.scratch[..count], &mut output[..count]);
            self.position += count;
            self.control.position.store(self.position.min(length), Ordering::Release);
        }
        if self.position >= total {
            let _ = self.control.state.compare_exchange(PLAYING, IDLE, Ordering::AcqRel, Ordering::Acquire);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Gain { resets: Arc<AtomicUsize> }
    impl Processor for Gain {
        fn process(&mut self, _: &Settings, input: &[f32], output: &mut [f32]) {
            for (input, output) in input.iter().zip(output) { *output = input * 2.0; }
        }
        fn pitch_hz(&self) -> Option<f32> { None }
        fn reset(&mut self) { self.resets.fetch_add(1, Ordering::Relaxed); }
    }

    fn gain() -> (Box<dyn Processor>, Arc<AtomicUsize>) {
        let resets = Arc::new(AtomicUsize::new(0));
        (Box::new(Gain { resets: Arc::clone(&resets) }), resets)
    }

    #[test]
    fn records_raw_input_then_plays_the_clip_through_processor() {
        let control = PreviewControl::new(4, 4);
        let mut player = ClipPlayer::new(gain().0, control.clone(), 2, 2);
        let settings = Settings::default();
        control.start_recording();
        let mut output = [9.0; 2];
        player.process(&settings, &[1.0, 2.0], &mut output);
        assert_eq!(output, [0.0, 0.0]);
        control.stop_recording();
        player.process(&settings, &[0.0, 0.0], &mut output);
        assert_eq!(output, [2.0, 4.0]);
        player.process(&settings, &[0.0, 0.0], &mut output);
        assert_eq!(output, [0.0, 0.0]);
    }

    #[test]
    fn capacity_starts_playback_and_newer_gui_state_is_not_clobbered() {
        let control = PreviewControl::new(2, 2);
        let mut player = ClipPlayer::new(gain().0, control.clone(), 2, 0);
        let settings = Settings::default();
        control.start_recording();
        player.process(&settings, &[3.0, 4.0], &mut [0.0; 2]);
        assert!(control.is_playing());
        control.start_recording();
        player.process(&settings, &[], &mut [0.0; 2]);
        assert!(control.is_recording());
    }

    #[test]
    fn replay_resets_processor_and_idle_routes_nothing() {
        let control = PreviewControl::new(2, 2);
        let (gain, resets) = gain();
        let mut player = ClipPlayer::new(gain, control.clone(), 2, 0);
        let settings = Settings::default();
        let mut output = [7.0; 2];
        player.process(&settings, &[1.0, 2.0], &mut output);
        assert_eq!(output, [0.0, 0.0]);
        control.start_recording();
        player.process(&settings, &[1.0, 2.0], &mut output);
        control.stop_recording();
        player.process(&settings, &[0.0, 0.0], &mut output);
        assert_eq!(output, [2.0, 4.0]);
        control.replay();
        player.process(&settings, &[0.0, 0.0], &mut output);
        assert_eq!(output, [2.0, 4.0]);
        assert_eq!(resets.load(Ordering::Relaxed), 2);
    }
}
