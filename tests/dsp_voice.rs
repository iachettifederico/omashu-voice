use std::{f32::consts::TAU, time::Instant};

use omashu_voice::{
    dsp::{presets::Preset, yin::Yin, VoiceChain},
    params::Settings,
};

const RATE: f32 = 48_000.0;
const SECONDS: usize = 3;

fn sine(hz: f32, amplitude: f32, frames: usize) -> Vec<f32> {
    (0..frames).map(|n| amplitude * (TAU * hz * n as f32 / RATE).sin()).collect()
}

fn saw(hz: f32, amplitude: f32, frames: usize) -> Vec<f32> {
    (0..frames).map(|n| amplitude * (2.0 * (n as f32 * hz / RATE).fract() - 1.0)).collect()
}

fn gliding_saw(low_hz: f32, high_hz: f32, amplitude: f32, frames: usize) -> Vec<f32> {
    let mut phase = 0.0;
    (0..frames)
        .map(|n| {
            // A 3 Hz glide repeatedly spans the requested 160–240 Hz range. The running
            // average can reject this natural, fast intonation after its initial warm-up.
            let hz = (low_hz + high_hz) * 0.5 + (high_hz - low_hz) * 0.5 * (TAU * 3.0 * n as f32 / RATE).sin();
            phase = (phase + hz / RATE).fract();
            amplitude * (2.0 * phase - 1.0)
        })
        .collect()
}

fn white_noise(frames: usize) -> Vec<f32> {
    let mut seed = 0x1234_5678_u32;
    (0..frames)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32 - 0.5
        })
        .collect()
}

fn render(settings: Settings, input: &[f32], block_size: usize) -> (VoiceChain, Vec<f32>) {
    let mut chain = VoiceChain::new(RATE);
    chain.set(&settings);
    let mut output = vec![0.0; input.len()];
    for (input, output) in input.chunks(block_size).zip(output.chunks_mut(block_size)) {
        chain.process(input, output);
    }
    (chain, output)
}

fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len() as f32).sqrt()
}

fn db_ratio(numerator: f32, denominator: f32) -> f32 {
    20.0 * (numerator / denominator).log10()
}

fn measured_pitch(samples: &[f32]) -> f32 {
    let mut yin = Yin::new(RATE);
    yin.detect(samples).expect("steady synthetic signal should be voiced")
}

fn steady<'a>(chain: &VoiceChain, output: &'a [f32]) -> &'a [f32] {
    let start = chain.latency_samples() + RATE as usize / 2;
    let yin = Yin::new(RATE);
    &output[start..start + yin.frame_len()]
}

fn normalized_correlation(a: &[f32], b: &[f32]) -> f32 {
    let dot = a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();
    dot / (rms(a) * rms(b) * a.len() as f32)
}

fn standard_deviation(values: &[f32]) -> f32 {
    let mean = values.iter().sum::<f32>() / values.len() as f32;
    (values.iter().map(|value| (value - mean).powi(2)).sum::<f32>() / values.len() as f32).sqrt()
}

fn goertzel_energy(samples: &[f32], hz: f32) -> f32 {
    let omega = TAU * hz / RATE;
    let coeff = 2.0 * omega.cos();
    let (q1, q2) = samples.iter().fold((0.0, 0.0), |(q1, q2), sample| (sample + coeff * q1 - q2, q1));
    q1 * q1 + q2 * q2 - coeff * q1 * q2
}

fn spectral_centroid(samples: &[f32]) -> f32 {
    let bins = 40..=800;
    let mut weighted_energy = 0.0;
    let mut energy = 0.0;
    for bin in bins {
        let hz = bin as f32 * RATE / samples.len() as f32;
        let (real, imaginary) = samples.iter().enumerate().fold((0.0, 0.0), |(real, imaginary), (n, sample)| {
            let phase = TAU * bin as f32 * n as f32 / samples.len() as f32;
            (real + sample * phase.cos(), imaginary - sample * phase.sin())
        });
        let magnitude_squared = real * real + imaginary * imaginary;
        weighted_energy += hz * magnitude_squared;
        energy += magnitude_squared;
    }
    weighted_energy / energy
}

#[test]
fn pitch_shifts_a_sawtooth_by_requested_semitones() {
    let input = saw(200.0, 0.5, RATE as usize * SECONDS);
    for (semitones, expected) in [(7.0, 299.7), (-4.0, 158.7), (12.0, 400.0)] {
        let (chain, output) = render(Settings { pitch_semitones: semitones, ..Settings::default() }, &input, 256);
        let found = measured_pitch(steady(&chain, &output));
        assert!((found - expected).abs() / expected < 0.02, "{semitones:+} st: expected {expected} Hz, got {found} Hz");
    }
}

#[test]
fn formant_shift_preserves_pitch_and_moves_spectral_centroid() {
    let input = saw(200.0, 0.5, RATE as usize * SECONDS);
    let (clean_chain, clean) = render(Settings::default(), &input, 256);
    let (high_chain, high) = render(Settings { formant_semitones: 6.0, ..Settings::default() }, &input, 256);
    let (low_chain, low) = render(Settings { formant_semitones: -6.0, ..Settings::default() }, &input, 256);
    let input_centroid = spectral_centroid(steady(&clean_chain, &clean));
    let high_steady = steady(&high_chain, &high);
    let low_steady = steady(&low_chain, &low);
    assert!((measured_pitch(high_steady) - 200.0).abs() / 200.0 < 0.02);
    assert!((measured_pitch(low_steady) - 200.0).abs() / 200.0 < 0.02);
    let high_centroid = spectral_centroid(high_steady);
    let low_centroid = spectral_centroid(low_steady);
    assert!(
        high_centroid > input_centroid * 1.10 && low_centroid < input_centroid * 0.90,
        "centroids: input {input_centroid}, formant-up {high_centroid}, formant-down {low_centroid}"
    );
}

#[test]
fn default_is_correlated_and_initial_bypass_is_an_exact_delayed_copy() {
    let input = saw(200.0, 0.5, RATE as usize * SECONDS);
    let (chain, ordinary) = render(Settings::default(), &input, 64);
    let latency = chain.latency_samples();
    assert!(normalized_correlation(&ordinary[latency..], &input[..input.len() - latency]) > 0.99);

    let (chain, bypass) = render(Settings { bypass: true, ..Settings::default() }, &input, 1_000);
    let latency = chain.latency_samples();
    for (actual, expected) in bypass[latency..].iter().zip(&input[..input.len() - latency]) {
        assert!((actual - expected).abs() <= 1e-6, "expected {expected}, got {actual}");
    }
}

#[test]
fn vader_output_is_independent_of_input_block_size() {
    let input = saw(150.0, 0.3, RATE as usize * SECONDS);
    let (_, reference) = render(Preset::Vader.settings(), &input, 1);
    for block_size in [64, 256, 1_000] {
        let (_, output) = render(Preset::Vader.settings(), &input, block_size);
        for (actual, expected) in output.iter().zip(&reference) {
            assert!((actual - expected).abs() <= 1e-5, "block size {block_size}: expected {expected}, got {actual}");
        }
    }
}

#[test]
fn all_presets_sanitize_extreme_and_non_finite_input() {
    let mut input = vec![50.0, -50.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    input.extend(white_noise(8_192));
    for preset in Preset::ALL {
        let (_, output) = render(preset.settings(), &input, 64);
        assert!(output.iter().all(|sample| sample.is_finite() && sample.abs() <= 1.0), "{preset:?} emitted unsafe output");
    }
}

#[test]
fn effects_have_audible_measurable_results() {
    let frames = RATE as usize * SECONDS;
    let low_input = sine(50.0, 0.3, frames);
    let (_, low_flat) = render(Settings::default(), &low_input, 256);
    let (_, low_cut) = render(Settings { low_cut_hz: 300.0, ..Settings::default() }, &low_input, 256);
    assert!(db_ratio(rms(&low_cut[RATE as usize..]), rms(&low_flat[RATE as usize..])) < -12.0);

    let high_input = sine(10_000.0, 0.3, frames);
    let (_, high_flat) = render(Settings::default(), &high_input, 256);
    let (_, high_cut) = render(Settings { high_cut_hz: 2_000.0, ..Settings::default() }, &high_input, 256);
    assert!(db_ratio(rms(&high_cut[RATE as usize..]), rms(&high_flat[RATE as usize..])) < -12.0);

    let loud = sine(200.0, 0.9, frames);
    let (_, uncompressed) = render(Settings::default(), &loud, 256);
    let (_, compressed) = render(Settings { compress: 1.0, ..Settings::default() }, &loud, 256);
    assert!(rms(&compressed[RATE as usize..]) < rms(&uncompressed[RATE as usize..]));

    let quiet = sine(200.0, 0.02, frames);
    let (_, unity) = render(Settings::default(), &quiet, 256);
    let (_, gained) = render(Settings { gain_db: 6.0, ..Settings::default() }, &quiet, 256);
    assert!((rms(&gained[RATE as usize..]) / rms(&unity[RATE as usize..]) - 2.0).abs() < 0.10);

    let (_, driven) = render(Settings { drive: 0.5, ..Settings::default() }, &quiet, 256);
    let (_, helmeted) = render(Settings { helmet: 0.5, ..Settings::default() }, &quiet, 256);
    assert!(driven != unity, "drive did not change waveform");
    assert!(helmeted != unity, "helmet did not change waveform");
}

#[test]
fn robot_flattens_a_pitch_glide_without_changing_robot_zero() {
    let input = gliding_saw(160.0, 240.0, 0.4, RATE as usize * 3);
    let (_, ordinary) = render(Settings { robot: 0.0, ..Settings::default() }, &input, 256);
    let (_, monotone) = render(Settings { robot: 1.0, ..Settings::default() }, &input, 256);
    let yin = Yin::new(RATE);
    let start = RATE as usize + yin.frame_len();
    let pitches = |samples: &[f32]| {
        samples[start..]
            .chunks_exact(yin.frame_len())
            .filter_map(|window| Yin::new(RATE).detect(window))
            .collect::<Vec<_>>()
    };
    let input_spread = standard_deviation(&pitches(&input));
    let ordinary_spread = standard_deviation(&pitches(&ordinary));
    let monotone_spread = standard_deviation(&pitches(&monotone));
    assert!(monotone_spread < input_spread * 0.5, "robot spread {monotone_spread}, input {input_spread}");
    assert!((ordinary_spread / input_spread - 1.0).abs() < 0.15, "robot 0 changed glide spread: {ordinary_spread} vs {input_spread}");
}

#[test]
fn robot_zero_bypasses_the_new_stage_bit_for_bit() {
    let input = saw(150.0, 0.3, RATE as usize * SECONDS);
    let base = Settings { robot: 0.0, ..Preset::Vader.settings() };
    // A negative control is clamped to the same explicit bypass depth; neither monotone
    // nor ring modulation may perturb the legacy Vader path when the effective depth is zero.
    let bypassed = Settings { robot: -1.0, ..base };
    assert_eq!(render(base, &input, 256).1, render(bypassed, &input, 256).1);
}

#[test]
fn robot_ring_modulation_adds_mechanical_sidebands() {
    let input = sine(200.0, 0.3, RATE as usize * SECONDS);
    let (_, dry) = render(Settings::default(), &input, 256);
    let (_, robot) = render(Settings { robot: 1.0, ..Settings::default() }, &input, 256);
    let start = RATE as usize;
    let sideband = 260.0; // carrier + the 60 Hz mechanical modulator
    assert!(goertzel_energy(&robot[start..], sideband) > goertzel_energy(&dry[start..], sideband) * 20.0);
}

#[test]
fn pitch_override_wins_over_robot_monotone() {
    let input = saw(200.0, 0.4, RATE as usize * SECONDS);
    let mut chain = VoiceChain::new(RATE);
    chain.set(&Settings { robot: 1.0, ..Settings::default() });
    chain.override_pitch_ratio(Some(1.5));
    let mut output = vec![0.0; input.len()];
    for (source, destination) in input.chunks(256).zip(output.chunks_mut(256)) {
        chain.process(source, destination);
    }
    assert!((measured_pitch(steady(&chain, &output)) - 300.0).abs() / 300.0 < 0.02);
}

#[test]
fn presets_are_documented_recipes() {
    assert_eq!(Preset::Clean.settings(), Settings::default());
    assert_eq!(Preset::Clean.settings().robot, 0.0);
    assert_eq!(Preset::Clean.label(), "Clean");
    assert_eq!(Preset::Chipmunk.label(), "Chipmunk");
    assert_eq!(Preset::Vader.label(), "Darth Vader");

    let chipmunk = Preset::Chipmunk.settings();
    assert!((7.0..=12.0).contains(&chipmunk.pitch_semitones));
    assert!(chipmunk.formant_semitones > 0.0);
    assert_eq!(chipmunk.robot, 0.0);

    let vader = Preset::Vader.settings();
    assert!((-5.0..=-3.0).contains(&vader.pitch_semitones));
    assert!(vader.formant_semitones < 0.0);
    assert!(vader.robot > 0.0);
    assert!(vader.drive > 0.0 && vader.helmet > 0.0 && vader.compress > 0.0);
}

#[test]
fn reset_matches_a_fresh_chain_for_the_same_input() {
    let settings = Preset::Vader.settings();
    let input = saw(150.0, 0.3, 8_192);
    let mut reset_chain = VoiceChain::new(RATE);
    let mut warmup = vec![0.0; input.len()];
    reset_chain.set(&settings);
    reset_chain.process(&input, &mut warmup);
    reset_chain.reset();
    reset_chain.set(&settings);
    let mut reset_output = vec![0.0; input.len()];
    reset_chain.process(&input, &mut reset_output);
    let (_, fresh_output) = render(settings, &input, 256);
    assert_eq!(reset_output, fresh_output);
}

#[test]
fn preset_glide_has_no_large_discontinuity() {
    let input = sine(150.0, 0.3, RATE as usize * 2);
    let mut chain = VoiceChain::new(RATE);
    let mut output = vec![0.0; input.len()];
    let midpoint = input.len() / 2;
    chain.set(&Preset::Clean.settings());
    chain.process(&input[..midpoint], &mut output[..midpoint]);
    chain.set(&Preset::Chipmunk.settings());
    chain.process(&input[midpoint..], &mut output[midpoint..]);
    assert!(output.windows(2).all(|pair| (pair[1] - pair[0]).abs() <= 0.5));
}

#[test]
#[ignore = "reports release throughput on demand"]
fn throughput() {
    let input = saw(150.0, 0.3, RATE as usize * 10);
    let mut output = vec![0.0; input.len()];
    let mut chain = VoiceChain::new(RATE);
    chain.set(&Preset::Vader.settings());
    let started = Instant::now();
    chain.process(&input, &mut output);
    let elapsed = started.elapsed().as_secs_f64();
    let audio_seconds = input.len() as f64 / f64::from(RATE);
    eprintln!("Vader real-time factor: {:.4} seconds CPU/second audio", elapsed / audio_seconds);
}
