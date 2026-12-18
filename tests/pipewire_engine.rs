use std::{
    fs,
    process::Command,
    sync::Arc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use omashu_voice::{audio::{Config, Engine, Processor, Status}, params::{Meters, Params, Settings}};

struct Passthrough;
impl Processor for Passthrough {
    fn process(&mut self, _: &Settings, input: &[f32], output: &mut [f32]) { output.copy_from_slice(input); }
    fn reset(&mut self) {}
    fn pitch_hz(&self) -> Option<f32> { None }
}

fn wait_until(timeout: Duration, predicate: impl Fn() -> bool) {
    let deadline = Instant::now() + timeout;
    while !predicate() && Instant::now() < deadline { thread::sleep(Duration::from_millis(20)); }
    assert!(predicate(), "condition was not satisfied within {timeout:?}");
}

fn dump_contains(needle: &str) -> bool {
    let dump = Command::new("pw-dump").output().expect("pw-dump must be installed");
    String::from_utf8_lossy(&dump.stdout).contains(needle)
}

#[test]
#[ignore = "requires the running user PipeWire server and a capture device"]
fn publishes_records_switches_and_removes_virtual_microphone() {
    let engine = Engine::start(
        Config { node_name: "omashu-voice".into(), description: "Omashu Voice".into(), input: None, sample_rate: 48_000 },
        Arc::new(Params::new(Settings::default())), Arc::new(Meters::default()),
        Box::new(Passthrough), Box::new(Passthrough), || {},
    );
    wait_until(Duration::from_secs(3), || engine.status() != Status::Starting);
    assert_eq!(engine.status(), Status::Running);
    wait_until(Duration::from_secs(3), || !engine.sources().is_empty());
    let sources = engine.sources();
    assert!(!sources.iter().any(|source| source.name == "omashu-voice"));
    assert!(dump_contains("omashu-voice"));
    assert!(dump_contains("\"media.class\": \"Audio/Source\""));

    let recording = std::env::temp_dir().join(format!(
        "omashu-voice-{}-{}.wav", std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).expect("system clock is before epoch").as_nanos(),
    ));
    let recorder = Command::new("timeout")
        .args(["--signal=INT", "--kill-after=1", "1", "pw-record", "--target", "omashu-voice"])
        .arg(&recording)
        .status()
        .expect("timeout and pw-record must be installed");
    assert_eq!(recorder.code(), Some(124), "timeout should stop pw-record after one second");
    let wav = fs::read(&recording).expect("pw-record should write a WAV file");
    fs::remove_file(&recording).expect("remove recording scratch file");
    assert!(wav.len() > 44, "WAV should contain audio frames");
    assert!(wav[44..].iter().any(|byte| *byte != 0), "captured audio should not be all zero");

    engine.select_input(Some(sources[0].name.clone()));
    thread::sleep(Duration::from_millis(200));
    assert_eq!(engine.status(), Status::Running);
    assert!(dump_contains("omashu-voice"));
    engine.select_input(None);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(engine.status(), Status::Running);
    assert!(dump_contains("omashu-voice"));

    drop(engine);
    wait_until(Duration::from_secs(3), || !dump_contains("omashu-voice"));
}
