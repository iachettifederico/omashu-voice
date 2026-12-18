//! Sound-check capture and playback split between the RT callback and a feeder thread.

use std::{
    cell::UnsafeCell,
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}},
    thread::{self, JoinHandle},
    time::Duration,
};

use crate::{audio::Processor, params::Settings};

const IDLE: u8 = 0;
const RECORDING: u8 = 1;
const PLAYING: u8 = 2;
const STATE_MASK: usize = 0b11;
const FEEDER_PERIOD: Duration = Duration::from_millis(10);

fn session_state(session: usize) -> u8 { (session & STATE_MASK) as u8 }
fn idle_session(session: usize) -> usize { session & !STATE_MASK }

/// Starts a distinct GUI session. The release CAS makes all prior request fields visible to the
/// RT player and feeder that acquire the returned session word.
fn next_session(session: &AtomicUsize, state: u8) -> usize {
    let mut current = session.load(Ordering::Acquire);
    loop {
        let next = ((current >> 2).wrapping_add(1) << 2) | state as usize;
        match session.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return next,
            Err(observed) => current = observed,
        }
    }
}

#[derive(Clone, Copy)]
struct Sample {
    value: f32,
    generation: usize,
}

/// Preallocated SPSC queue. One side exclusively calls `push` and the other `pop`.
struct SampleRing {
    data: Box<[UnsafeCell<Sample>]>,
    read: AtomicUsize,
    write: AtomicUsize,
}
unsafe impl Send for SampleRing {}
unsafe impl Sync for SampleRing {}

impl SampleRing {
    fn new(capacity: usize) -> Self {
        assert!(capacity > 1);
        Self {
            data: (0..capacity).map(|_| UnsafeCell::new(Sample { value: 0.0, generation: 0 })).collect(),
            read: AtomicUsize::new(0),
            write: AtomicUsize::new(0),
        }
    }
    fn push(&self, sample: Sample) -> bool {
        let write = self.write.load(Ordering::Relaxed);
        let next = (write + 1) % self.data.len();
        if next == self.read.load(Ordering::Acquire) { return false; }
        unsafe { *self.data[write].get() = sample; }
        self.write.store(next, Ordering::Release);
        true
    }
    fn pop(&self) -> Option<Sample> {
        let read = self.read.load(Ordering::Relaxed);
        if read == self.write.load(Ordering::Acquire) { return None; }
        let sample = unsafe { *self.data[read].get() };
        self.read.store((read + 1) % self.data.len(), Ordering::Release);
        Some(sample)
    }
    fn is_empty(&self) -> bool {
        self.read.load(Ordering::Acquire) == self.write.load(Ordering::Acquire)
    }
}

struct FeederState {
    clip: Vec<f32>,
    record_generation: usize,
    play_generation: usize,
    playback_position: usize,
}

impl FeederState {
    fn adopt_recording(&mut self, generation: usize) {
        self.clip.clear();
        self.record_generation = generation;
    }
}

struct Shared {
    session: AtomicUsize,
    recorded: AtomicUsize,
    position: AtomicUsize,
    record_generation: AtomicUsize,
    play_record_generation: AtomicUsize,
    record_active: AtomicBool,
    record_drops: AtomicUsize,
    record_ring: SampleRing,
    playback_ring: SampleRing,
    playback_finished: AtomicUsize,
    maximum_samples: usize,
    tail: usize,
    feeder: Mutex<FeederState>,
}

/// GUI-visible sound-check control. The feeder exclusively owns the growable clip.
#[derive(Clone)]
pub struct PreviewControl {
    shared: Arc<Shared>,
    sample_rate: u32,
}

impl PreviewControl {
    pub fn new(sample_rate: u32) -> Self {
        Self::with_limits(sample_rate, sample_rate as usize, sample_rate as usize, sample_rate as usize * 60 * 30, sample_rate as usize / 20)
    }

    fn with_limits(sample_rate: u32, record_ring: usize, playback_ring: usize, maximum_samples: usize, tail: usize) -> Self {
        Self {
            shared: Arc::new(Shared {
                session: AtomicUsize::new(IDLE as usize), recorded: AtomicUsize::new(0), position: AtomicUsize::new(0),
                record_generation: AtomicUsize::new(0), play_record_generation: AtomicUsize::new(0),
                record_active: AtomicBool::new(false), record_drops: AtomicUsize::new(0),
                record_ring: SampleRing::new(record_ring), playback_ring: SampleRing::new(playback_ring),
                playback_finished: AtomicUsize::new(0), maximum_samples, tail,
                feeder: Mutex::new(FeederState { clip: Vec::new(), record_generation: 0, play_generation: 0, playback_position: 0 }),
            }), sample_rate,
        }
    }

    pub fn start_recording(&self) {
        self.shared.record_generation.fetch_add(1, Ordering::AcqRel);
        self.shared.recorded.store(0, Ordering::Release);
        self.shared.position.store(0, Ordering::Release);
        next_session(&self.shared.session, RECORDING);
    }
    pub fn stop_recording(&self) {
        let record_generation = self.shared.record_generation.load(Ordering::Acquire);
        self.start_playback(record_generation);
    }
    pub fn replay(&self) {
        if self.has_clip() {
            let record_generation = self.shared.record_generation.load(Ordering::Acquire);
            self.start_playback(record_generation);
        }
    }
    fn start_playback(&self, record_generation: usize) {
        self.shared.play_record_generation.store(record_generation, Ordering::Release);
        self.shared.position.store(0, Ordering::Release);
        next_session(&self.shared.session, PLAYING);
    }
    pub fn stop(&self) { next_session(&self.shared.session, IDLE); }
    pub fn is_recording(&self) -> bool { self.state() == RECORDING }
    pub fn is_playing(&self) -> bool { self.state() == PLAYING }
    pub fn state(&self) -> u8 { session_state(self.shared.session.load(Ordering::Acquire)) }
    fn finish_session(&self, session: usize) -> bool {
        self.shared.session.compare_exchange(session, idle_session(session), Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
    pub fn has_clip(&self) -> bool { self.shared.recorded.load(Ordering::Acquire) != 0 }
    pub fn recorded_seconds(&self) -> f32 { self.shared.recorded.load(Ordering::Acquire) as f32 / self.sample_rate as f32 }
    pub fn progress(&self) -> f32 {
        let length = self.shared.recorded.load(Ordering::Acquire);
        if length == 0 { 0.0 } else { (self.shared.position.load(Ordering::Acquire) as f32 / length as f32).clamp(0.0, 1.0) }
    }
    pub fn maximum_seconds(&self) -> f32 { self.shared.maximum_samples as f32 / self.sample_rate as f32 }
    pub fn dropped_samples(&self) -> usize { self.shared.record_drops.load(Ordering::Acquire) }

    fn step(&self) {
        let mut feeder = self.shared.feeder.lock().expect("preview feeder mutex poisoned");
        let record_generation = self.shared.record_generation.load(Ordering::Acquire);
        if feeder.record_generation != record_generation {
            feeder.adopt_recording(record_generation);
            self.shared.recorded.store(0, Ordering::Release);
        }
        while let Some(sample) = self.shared.record_ring.pop() {
            // A future generation can arrive while this invocation drains. Adopt it rather than
            // discarding it, which keeps a restarted recording independent of stale backlog.
            if sample.generation > feeder.record_generation {
                feeder.adopt_recording(sample.generation);
                self.shared.recorded.store(0, Ordering::Release);
            }
            if sample.generation != feeder.record_generation { continue; }
            if feeder.clip.len() < self.shared.maximum_samples {
                feeder.clip.push(sample.value);
                self.shared.recorded.store(feeder.clip.len(), Ordering::Release);
            }
        }
        let session = self.shared.session.load(Ordering::Acquire);
        if feeder.clip.len() == self.shared.maximum_samples
            && session_state(session) == RECORDING
            && feeder.record_generation == self.shared.record_generation.load(Ordering::Acquire)
        {
            self.shared.play_record_generation.store(feeder.record_generation, Ordering::Release);
            let playing = ((session >> 2).wrapping_add(1) << 2) | PLAYING as usize;
            let _ = self.shared.session.compare_exchange(session, playing, Ordering::AcqRel, Ordering::Acquire);
        }
        let session = self.shared.session.load(Ordering::Acquire);
        if feeder.play_generation != session {
            feeder.play_generation = session;
            feeder.playback_position = 0;
            self.shared.playback_finished.store(0, Ordering::Release);
        }
        if session_state(session) != PLAYING || self.shared.record_active.load(Ordering::Acquire) || !self.shared.record_ring.is_empty() { return; }
        // The session carries a separately published record generation; never fill it from an
        // older clip after a restart/release race.
        if self.shared.play_record_generation.load(Ordering::Acquire) != feeder.record_generation { return; }
        if feeder.clip.is_empty() {
            let _ = self.finish_session(session);
            return;
        }
        while feeder.playback_position < feeder.clip.len() + self.shared.tail {
            let value = feeder.clip.get(feeder.playback_position).copied().unwrap_or(0.0);
            if !self.shared.playback_ring.push(Sample { value, generation: session }) { break; }
            feeder.playback_position += 1;
        }
        if feeder.playback_position == feeder.clip.len() + self.shared.tail {
            self.shared.playback_finished.store(session, Ordering::Release);
        }
    }

    #[cfg(test)]
    fn drain_once_for_test(&self) { self.step(); }
}

/// Owns the non-RT feeder thread. It continues while the GUI is hidden.
pub struct PreviewFeeder { stop: Arc<AtomicBool>, thread: Option<JoinHandle<()>> }
impl PreviewFeeder {
    pub fn start(control: PreviewControl) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || while !thread_stop.load(Ordering::Acquire) {
            control.step();
            thread::sleep(FEEDER_PERIOD);
        });
        Self { stop, thread: Some(thread) }
    }
}
impl Drop for PreviewFeeder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}

/// RT-side recorder and player. It only accesses preallocated rings and atomics.
pub struct ClipPlayer { preview: Box<dyn Processor>, control: PreviewControl, play_generation: usize, position: usize }
impl ClipPlayer {
    pub fn new(preview: Box<dyn Processor>, control: PreviewControl) -> Self { Self { preview, control, play_generation: usize::MAX, position: 0 } }
    pub fn is_playing(&self) -> bool { self.control.is_playing() }
    pub fn process(&mut self, settings: &Settings, input: &[f32], output: &mut [f32]) {
        output.fill(0.0);
        match self.control.state() {
            RECORDING => self.record(input),
            PLAYING => self.play(settings, output),
            _ => {},
        }
    }
    fn record(&mut self, input: &[f32]) {
        self.control.shared.record_active.store(true, Ordering::Release);
        let generation = self.control.shared.record_generation.load(Ordering::Acquire);
        if self.control.state() == RECORDING {
            for &value in input {
                if !self.control.shared.record_ring.push(Sample { value, generation }) {
                    self.control.shared.record_drops.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        self.control.shared.record_active.store(false, Ordering::Release);
    }
    fn play(&mut self, settings: &Settings, output: &mut [f32]) {
        let generation = self.control.shared.session.load(Ordering::Acquire);
        // The dispatch state can become stale between `process` and here. Never let an old
        // playback callback consume or complete a newer recording session.
        if session_state(generation) != PLAYING { return; }
        if self.play_generation != generation {
            self.play_generation = generation;
            self.position = 0;
            self.control.shared.position.store(0, Ordering::Release);
            self.preview.reset();
        }
        for sample in output.iter_mut() {
            loop {
                match self.control.shared.playback_ring.pop() {
                    Some(frame) if frame.generation == generation => {
                        *sample = frame.value;
                        self.position += 1;
                        let length = self.control.shared.recorded.load(Ordering::Acquire);
                        self.control.shared.position.store(self.position.min(length), Ordering::Release);
                        break;
                    }
                    Some(_) => continue,
                    None => break,
                }
            }
        }
        // `output` is the preallocated PipeWire callback buffer; process through a fixed
        // stack copy so the preview processor never observes stale playback-ring data.
        let mut input = [0.0_f32; 8192];
        assert!(output.len() <= input.len(), "preview block exceeds maximum quantum");
        input[..output.len()].copy_from_slice(output);
        self.preview.process(settings, &input[..output.len()], output);
        if self.control.shared.playback_finished.load(Ordering::Acquire) == generation
            && self.control.shared.playback_ring.is_empty()
        {
            let _ = self.control.finish_session(generation);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Gain { resets: Arc<AtomicUsize> }
    impl Processor for Gain {
        fn process(&mut self, _: &Settings, input: &[f32], output: &mut [f32]) { for (i, o) in input.iter().zip(output) { *o = *i * 2.0; } }
        fn pitch_hz(&self) -> Option<f32> { None }
        fn reset(&mut self) { self.resets.fetch_add(1, Ordering::Relaxed); }
    }
    fn setup(maximum: usize) -> (PreviewControl, ClipPlayer, Arc<AtomicUsize>) {
        let control = PreviewControl::with_limits(4, 128, 128, maximum, 2);
        let resets = Arc::new(AtomicUsize::new(0));
        let player = ClipPlayer::new(Box::new(Gain { resets: Arc::clone(&resets) }), control.clone());
        (control, player, resets)
    }
    fn record(control: &PreviewControl, player: &mut ClipPlayer, samples: &[f32]) {
        control.start_recording();
        for chunk in samples.chunks(2) { player.process(&Settings::default(), chunk, &mut [0.0; 2]); control.drain_once_for_test(); }
        control.stop_recording();
        control.drain_once_for_test();
    }
    #[test]
    fn feeder_records_more_than_the_former_ten_second_limit() {
        let (control, mut player, _) = setup(200);
        let clip: Vec<f32> = (0..100).map(|n| n as f32).collect();
        record(&control, &mut player, &clip);
        let mut heard = Vec::new();
        while control.is_playing() { let mut out = [0.0; 2]; player.process(&Settings::default(), &[], &mut out); heard.extend(out); control.drain_once_for_test(); }
        assert_eq!(&heard[..100], clip.iter().map(|x| x * 2.0).collect::<Vec<_>>());
    }
    #[test]
    fn cap_autoplays_restart_is_fresh_stop_then_record_replaces_and_idle_is_silent() {
        let (control, mut player, resets) = setup(4);
        control.start_recording();
        player.process(&Settings::default(), &[1.0, 2.0, 3.0, 4.0, 5.0], &mut [0.0; 5]);
        control.drain_once_for_test();
        assert!(control.is_playing(), "the cap starts playback without a release");
        let mut out = [0.0; 2]; player.process(&Settings::default(), &[], &mut out); assert_eq!(out, [2.0, 4.0]);
        control.replay(); control.drain_once_for_test(); player.process(&Settings::default(), &[], &mut out); assert_eq!(out, [2.0, 4.0]); assert!(resets.load(Ordering::Relaxed) >= 2);
        control.stop(); record(&control, &mut player, &[9.0, 10.0]); player.process(&Settings::default(), &[], &mut out); assert_eq!(out, [18.0, 20.0]);
        control.stop(); player.process(&Settings::default(), &[], &mut out); assert_eq!(out, [0.0, 0.0]);
    }
    #[test]
    fn overflow_drops_without_blocking_and_counts() {
        let control = PreviewControl::with_limits(4, 3, 8, 20, 0);
        control.start_recording();
        // A tiny RT ring accepts two frames and drops the rest without waiting for a feeder.
        let mut player = ClipPlayer::new(Box::new(Gain { resets: Arc::new(AtomicUsize::new(0)) }), control.clone());
        player.process(&Settings::default(), &[1.0, 2.0, 3.0, 4.0], &mut [0.0; 4]);
        assert_eq!(control.dropped_samples(), 2);
    }

    fn restart_during_feeder_drain(release_early: bool) {
        for _ in 0..50 {
            let control = PreviewControl::with_limits(48_000, 48_000, 48_000, 48_000 * 1800, 0);
            let mut player = ClipPlayer::new(Box::new(Gain { resets: Arc::new(AtomicUsize::new(0)) }), control.clone());
            control.start_recording();
            for _ in 0..5 { player.process(&Settings::default(), &[0.5; 8192], &mut [0.0; 8192]); }
            std::thread::scope(|scope| {
                let feeder = scope.spawn(|| control.step());
                while control.shared.recorded.load(Ordering::Acquire) == 0 { std::hint::spin_loop(); }
                control.start_recording();
                player.process(&Settings::default(), &[0.25], &mut [0.0]);
                if release_early { control.stop_recording(); }
                feeder.join().unwrap();
            });
            if !release_early {
                control.stop_recording();
            }
            // The concurrent step may finish before the new sample is queued; the real feeder
            // runs again 10 ms later, so give it that next step before checking the output.
            control.step();
            assert_eq!(control.shared.recorded.load(Ordering::Acquire), 1);
            let mut out = [0.0];
            player.process(&Settings::default(), &[], &mut out);
            assert_eq!(out, [0.5], "Gain must process the new 0.25 sample");
        }
    }

    #[test]
    fn restarted_recording_survives_inflight_feeder() { restart_during_feeder_drain(false); }

    #[test]
    fn restarted_playback_never_emits_prior_recording() { restart_during_feeder_drain(true); }

    #[test]
    fn replay_after_completion_check_stays_playing() {
        let (control, _player, _) = setup(4);
        control.shared.recorded.store(1, Ordering::Release);
        let stale_session = next_session(&control.shared.session, PLAYING);
        control.replay();
        assert!(control.is_playing());
        assert_ne!(control.shared.session.load(Ordering::Acquire), stale_session);
        assert!(!control.finish_session(stale_session));
        assert!(control.is_playing(), "a stale completion must not stop a replay");
    }
}
