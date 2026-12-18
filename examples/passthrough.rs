//! Run a PipeWire virtual microphone which passes its selected input through unchanged.

use std::{sync::Arc, thread, time::Duration};

use omashu_voice::{
    audio::{Config, Engine, Processor},
    params::{Meters, Params, Settings},
};

struct Passthrough;

impl Processor for Passthrough {
    fn process(&mut self, _: &Settings, input: &[f32], output: &mut [f32]) {
        output.copy_from_slice(input);
    }

    fn reset(&mut self) {}

    fn pitch_hz(&self) -> Option<f32> { None }
}

fn main() {
    let _engine = Engine::start(
        Config {
            node_name: "omashu-voice".into(),
            description: "Omashu Voice".into(),
            input: None,
            sample_rate: 48_000,
        },
        Arc::new(Params::new(Settings::default())),
        Arc::new(Meters::default()),
        Box::new(|| Box::new(Passthrough)),
        Box::new(Passthrough),
        || {},
    );
    eprintln!("Omashu Voice is running; press Ctrl+C to stop.");
    loop { thread::sleep(Duration::from_secs(1)); }
}
