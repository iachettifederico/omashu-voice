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

#[track_caller]
fn wait_until(timeout: Duration, predicate: impl Fn() -> bool) {
    let deadline = Instant::now() + timeout;
    while !predicate() && Instant::now() < deadline { thread::sleep(Duration::from_millis(20)); }
    assert!(predicate(), "condition was not satisfied within {timeout:?}");
}

fn dump_contains(needle: &str) -> bool {
    let dump = Command::new("pw-dump").output().expect("pw-dump must be installed");
    String::from_utf8_lossy(&dump.stdout).contains(needle)
}

fn links_for(node_name: &str) -> Vec<String> {
    let links = Command::new("pw-link").arg("-l").output().expect("pw-link must be installed");
    assert!(links.status.success(), "pw-link failed: {}", String::from_utf8_lossy(&links.stderr));
    String::from_utf8_lossy(&links.stdout).lines().filter(|line| line.contains(node_name)).map(str::to_owned).collect()
}

fn nodes_are_linked(first: &str, second: &str) -> bool {
    let links = Command::new("pw-link").arg("-l").output().expect("pw-link must be installed");
    assert!(links.status.success(), "pw-link failed: {}", String::from_utf8_lossy(&links.stderr));
    let links = String::from_utf8_lossy(&links.stdout);
    links.lines().zip(links.lines().skip(1)).any(|(node, port)| {
        (node.contains(first) && port.contains(second)) || (node.contains(second) && port.contains(first))
    })
}

struct Probe(std::process::Child);
impl Drop for Probe {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "requires the running user PipeWire server and a capture device"]
fn publishes_records_switches_and_removes_virtual_microphone() {
    let node_name = format!("omashu-voice-test-{}", std::process::id());
    let engine = Engine::start(
        Config { node_name: node_name.clone(), description: "Omashu Voice test".into(), input: None, sample_rate: 48_000 },
        Arc::new(Params::new(Settings::default())), Arc::new(Meters::default()),
        Box::new(Passthrough), Box::new(Passthrough), || {},
    );
    wait_until(Duration::from_secs(3), || engine.status() != Status::Starting);
    assert_eq!(engine.status(), Status::Running);
    wait_until(Duration::from_secs(3), || !engine.sources().is_empty());
    let sources = engine.sources();
    assert!(!sources.iter().any(|source| source.name == node_name));
    assert!(dump_contains(&node_name));
    assert!(dump_contains("\"media.class\": \"Audio/Source\""));

    let recording = std::env::temp_dir().join(format!(
        "omashu-voice-{}-{}.wav", std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).expect("system clock is before epoch").as_nanos(),
    ));
    let recorder = Command::new("timeout")
        .args(["--signal=INT", "--kill-after=1", "1", "pw-record", "--target", &node_name])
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
    assert!(dump_contains(&node_name));
    engine.select_input(None);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(engine.status(), Status::Running);
    assert!(dump_contains(&node_name));

    drop(engine);
    wait_until(Duration::from_secs(3), || !dump_contains(&node_name));
}

#[test]
#[ignore = "requires the running user PipeWire server and a capture device"]
fn routes_and_restores_only_its_own_pw_record_probe() {
    let test_node = format!("omashu-voice-test-{}", std::process::id());
    let probe_node = format!("omashu-routing-probe-{}", std::process::id());
    let recording = std::env::temp_dir().join(format!("{probe_node}.wav"));
    let engine = Engine::start(
        Config { node_name: test_node.clone(), description: "Omashu Voice routing test".into(), input: None, sample_rate: 48_000 },
        Arc::new(Params::new(Settings::default())), Arc::new(Meters::default()),
        Box::new(Passthrough), Box::new(Passthrough), || {},
    );
    wait_until(Duration::from_secs(3), || engine.status() == Status::Running);
    let probe = Probe(Command::new("pw-record")
        .args(["--properties", &format!("node.name={probe_node}")])
        .arg(&recording)
        .spawn()
        .expect("pw-record must be installed"));
    wait_until(Duration::from_secs(3), || engine.apps().iter().any(|app| app.node_name == probe_node));
    let app = engine.apps().into_iter().find(|app| app.node_name == probe_node).expect("probe must be tracked");
    engine.route_app(app.id, Some(test_node.clone()));
    wait_until(Duration::from_secs(3), || nodes_are_linked(&probe_node, &test_node));

    engine.route_app(app.id, None);
    wait_until(Duration::from_secs(3), || !links_for(&probe_node).is_empty() && !nodes_are_linked(&probe_node, &test_node));

    engine.route_app(app.id, Some(test_node.clone()));
    wait_until(Duration::from_secs(3), || nodes_are_linked(&probe_node, &test_node));
    drop(engine);
    wait_until(Duration::from_secs(3), || !links_for(&probe_node).is_empty() && !nodes_are_linked(&probe_node, &test_node));
    drop(probe);
    fs::remove_file(recording).expect("remove recording scratch file");
}
