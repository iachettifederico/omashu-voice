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
        Box::new(|| Box::new(Passthrough)), Box::new(Passthrough), || {},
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
        Box::new(|| Box::new(Passthrough)), Box::new(Passthrough), || {},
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

#[test]
#[ignore = "requires the running user PipeWire server and a capture device"]
fn clears_crashed_omashu_target_metadata_for_our_probe() {
    let suffix = format!("{}", std::process::id());
    let node_name = format!("omashu-voice-cleanup-test-{suffix}");
    let probe_node = format!("omashu-voice-cleanup-probe-{suffix}");
    let stale_source = format!("omashu-voice-stale-{suffix}");
    let recording = std::env::temp_dir().join(format!("{probe_node}.wav"));
    let probe = Probe(Command::new("pw-record")
        .args(["--properties", &format!("node.name={probe_node}")])
        .arg(&recording).spawn().expect("pw-record must be installed"));
    let helper = Engine::start(
        Config { node_name: node_name.clone(), description: "Omashu Voice cleanup test".into(), input: None, sample_rate: 48_000 },
        Arc::new(Params::new(Settings::default())), Arc::new(Meters::default()),
        Box::new(|| Box::new(Passthrough)), Box::new(Passthrough), || {},
    );
    wait_until(Duration::from_secs(3), || helper.status() == Status::Running);
    wait_until(Duration::from_secs(3), || helper.apps().iter().any(|app| app.node_name == probe_node));
    let id = helper.apps().into_iter().find(|app| app.node_name == probe_node).expect("probe must be tracked").id;
    drop(helper);
    let status = Command::new("pw-metadata").args(["-n", "default", &id.to_string(), "target.object", &stale_source])
        .status().expect("pw-metadata must be installed");
    assert!(status.success(), "pw-metadata must accept the probe metadata entry");
    let engine = Engine::start(
        Config { node_name, description: "Omashu Voice cleanup test".into(), input: None, sample_rate: 48_000 },
        Arc::new(Params::new(Settings::default())), Arc::new(Meters::default()),
        Box::new(|| Box::new(Passthrough)), Box::new(Passthrough), || {},
    );
    wait_until(Duration::from_secs(3), || engine.status() == Status::Running);
    wait_until(Duration::from_secs(3), || {
        let metadata = Command::new("pw-metadata").args(["-n", "default", &id.to_string()]).output().expect("pw-metadata must be installed");
        !String::from_utf8_lossy(&metadata.stdout).contains(&stale_source)
    });
    drop(engine);
    drop(probe);
    let _ = fs::remove_file(recording);
}

#[test]
#[ignore = "requires the running user PipeWire server and a capture device"]
fn per_app_voices_publish_route_and_are_removed() {
    let suffix = format!("{}", std::process::id());
    let main_node = format!("omashu-voice-test-{suffix}");
    let key_a = format!("Voice A {suffix}");
    let key_b = format!("Voice B {suffix}");
    let source_a = format!("omashu-voice-voice-a-{suffix}");
    let source_b = format!("omashu-voice-voice-b-{suffix}");
    let probe_node = format!("omashu-voice-probe-{suffix}");
    let recording = std::env::temp_dir().join(format!("{probe_node}.wav"));
    let engine = Engine::start(
        Config { node_name: main_node, description: "Omashu Voice test".into(), input: None, sample_rate: 48_000 },
        Arc::new(Params::new(Settings::default())), Arc::new(Meters::default()),
        Box::new(|| Box::new(Passthrough)), Box::new(Passthrough), || {},
    );
    wait_until(Duration::from_secs(3), || engine.status() == Status::Running);
    assert_eq!(engine.ensure_voice(&key_a, "Voice A", Settings::default()), source_a);
    assert_eq!(engine.ensure_voice(&key_b, "Voice B", Settings::default()), source_b);
    wait_until(Duration::from_secs(3), || dump_contains(&source_a) && dump_contains(&source_b));
    assert!(dump_contains("Omashu Voice – Voice A"));
    assert!(dump_contains("Omashu Voice – Voice B"));

    let probe = Probe(Command::new("pw-record")
        .args(["--properties", &format!("node.name={probe_node}")])
        .arg(&recording).spawn().expect("pw-record must be installed"));
    wait_until(Duration::from_secs(3), || engine.apps().iter().any(|app| app.node_name == probe_node));
    let app = engine.apps().into_iter().find(|app| app.node_name == probe_node).expect("probe must be tracked");
    engine.route_app(app.id, Some(source_a.clone()));
    wait_until(Duration::from_secs(3), || nodes_are_linked(&probe_node, &source_a));
    engine.update_voice(&key_a, Settings { gain_db: 6.0, ..Settings::default() });
    let source_recording = std::env::temp_dir().join(format!("{source_a}.wav"));
    let recorder = Command::new("timeout").args(["--signal=INT", "--kill-after=1", "1", "pw-record", "--target", &source_a])
        .arg(&source_recording).status().expect("timeout and pw-record must be installed");
    assert_eq!(recorder.code(), Some(124), "timeout should stop pw-record after one second");
    let wav = fs::read(&source_recording).expect("voice source should write a WAV file");
    let _ = fs::remove_file(source_recording);
    assert!(wav.len() > 44 && wav[44..].iter().any(|byte| *byte != 0), "updated voice source must flow audio");

    engine.remove_voice(&key_a);
    wait_until(Duration::from_secs(3), || !dump_contains(&source_a));
    wait_until(Duration::from_secs(3), || !links_for(&probe_node).is_empty() && !nodes_are_linked(&probe_node, &source_a));
    drop(engine);
    wait_until(Duration::from_secs(3), || !dump_contains(&source_b));
    drop(probe);
    let _ = fs::remove_file(recording);
}

#[test]
#[ignore = "requires the running user PipeWire server and a capture device"]
fn preserves_explicit_source_and_latest_queued_route() {
    let start = |node_name: String| Engine::start(
        Config { description: node_name.clone(), node_name, input: None, sample_rate: 48_000 },
        Arc::new(Params::new(Settings::default())), Arc::new(Meters::default()),
        Box::new(|| Box::new(Passthrough)), Box::new(Passthrough), || {},
    );
    let suffix = std::process::id();
    let prior_name = format!("verifier-prior-mic-{suffix}");
    let prior = start(prior_name.clone());
    let engine = start(format!("omashu-voice-verifier-{suffix}"));
    wait_until(Duration::from_secs(3), || prior.status() == Status::Running && engine.status() == Status::Running);
    let a = engine.ensure_voice("Verifier A", "Verifier A", Settings::default());
    let b = engine.ensure_voice("Verifier B", "Verifier B", Settings::default());
    wait_until(Duration::from_secs(3), || dump_contains(&a) && dump_contains(&b));
    let probe_name = format!("verifier-routing-probe-{suffix}");
    let recording = std::env::temp_dir().join(format!("{probe_name}.wav"));
    let probe = Probe(Command::new("pw-record").args(["--properties", &format!("node.name={probe_name}")]).arg(&recording).spawn().unwrap());
    wait_until(Duration::from_secs(3), || engine.apps().iter().any(|app| app.node_name == probe_name));
    let id = engine.apps().into_iter().find(|app| app.node_name == probe_name).unwrap().id;
    assert!(Command::new("pw-metadata").args(["-n", "default", &id.to_string(), "target.object", &prior_name]).status().unwrap().success());
    wait_until(Duration::from_secs(3), || nodes_are_linked(&probe_name, &prior_name));
    engine.route_app(id, Some(a.clone()));
    wait_until(Duration::from_secs(3), || nodes_are_linked(&probe_name, &a));
    engine.route_app(id, None);
    wait_until(Duration::from_secs(3), || nodes_are_linked(&probe_name, &prior_name));
    for _ in 0..10 { engine.route_app(id, Some(a.clone())); engine.route_app(id, Some(b.clone())); }
    wait_until(Duration::from_secs(3), || nodes_are_linked(&probe_name, &b));
    thread::sleep(Duration::from_millis(200));
    assert!(nodes_are_linked(&probe_name, &b));
    engine.remove_voice("Verifier B");
    wait_until(Duration::from_secs(3), || nodes_are_linked(&probe_name, &prior_name));
    engine.route_app(id, Some(a.clone()));
    wait_until(Duration::from_secs(3), || nodes_are_linked(&probe_name, &a));
    drop(engine);
    wait_until(Duration::from_secs(3), || nodes_are_linked(&probe_name, &prior_name));
    drop(probe); drop(prior);
    fs::remove_file(recording).unwrap();
}
