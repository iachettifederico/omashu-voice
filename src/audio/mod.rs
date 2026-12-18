//! PipeWire I/O: captures the selected source, processes it, and publishes the result as the
//! "Omashu Voice" virtual microphone (plus an optional headphone monitor).

pub mod preview;
mod router;
pub use preview::{ClipPlayer, PreviewControl, PreviewFeeder};

use std::{
    cell::{Cell, RefCell, UnsafeCell},
    collections::BTreeMap,
    ffi::CString,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::Duration,
};

use pipewire as pw;
use pw::{properties::properties, spa};
use spa::{param::audio::{AudioFormat, AudioInfoRaw}, pod::Pod};

use crate::params::{Meters, Params, Settings};

const SAMPLE_RATE: u32 = 48_000;
const MAX_QUANTUM: usize = 8_192;
/// Requested graph quantum: 256 samples at 48 kHz.
const NODE_LATENCY: &str = "256/48000";
const RING_CAPACITY: usize = MAX_QUANTUM * 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MonitorAudio {
    Live,
    Preview,
}

/// The virtual microphone always receives the live processed audio. Preview playback takes
/// monitor priority; otherwise live monitoring routes the live processed audio.
fn monitor_route(was_playing: bool, is_playing: bool, live_monitor: bool) -> (bool, Option<MonitorAudio>) {
    let monitor = if was_playing || is_playing {
        Some(MonitorAudio::Preview)
    } else {
        live_monitor.then_some(MonitorAudio::Live)
    };
    (true, monitor)
}

/// The real-time processor supplied by the DSP layer.
///
/// The engine intentionally knows nothing about `VoiceChain`: this makes PipeWire I/O testable
/// with a passthrough processor and keeps the audio boundary independent of DSP construction.
pub trait Processor: Send + 'static {
    fn process(&mut self, settings: &Settings, input: &[f32], output: &mut [f32]);
    /// Clears streaming state before a sound-check replay.
    fn reset(&mut self);
    fn pitch_hz(&self) -> Option<f32>;
}

/// A PipeWire audio source the user can pick as input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    /// `node.name`, used as `target.object`.
    pub name: String,
    /// `node.description`, shown in the GUI.
    pub description: String,
}

/// What the GUI shows about the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Starting,
    Running,
    Error(String),
}

/// A capture stream that can be assigned to a virtual source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppStream {
    /// PipeWire global node id; this is the metadata subject.
    pub id: u32,
    /// PipeWire `node.name`.
    pub node_name: String,
    /// Application label, if the client published one.
    pub application_name: Option<String>,
    /// Per-stream label, if the client published one.
    pub media_name: Option<String>,
    /// Owning process id, if the client published one and it was numeric.
    pub process_id: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MetadataOperation {
    SetTarget { stream_id: u32, target: String },
    ClearTarget { stream_id: u32 },
}

/// Tracks only streams this engine changed, so restoration never alters another application's
/// existing routing choice.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MovedStream {
    target: String,
    original_target: Option<String>,
}

#[derive(Default)]
struct MovedStreams {
    targets: BTreeMap<u32, MovedStream>,
}

type DefaultMetadata = Rc<RefCell<Option<(u32, Rc<pw::metadata::Metadata>)>>>;

impl MovedStreams {
    fn route(&mut self, stream_id: u32, target: Option<String>, original_target: Option<String>) -> Option<MetadataOperation> {
        match target {
            Some(target) => {
                self.targets.entry(stream_id).or_insert_with(|| MovedStream {
                    target: target.clone(), original_target,
                }).target = target.clone();
                Some(MetadataOperation::SetTarget { stream_id, target })
            }
            None => self.targets.remove(&stream_id).map(|moved| restore_operation(stream_id, moved.original_target)),
        }
    }

    fn remove(&mut self, stream_id: u32) { self.targets.remove(&stream_id); }

    fn restore_target(&mut self, target: &str) -> Vec<MetadataOperation> {
        let streams = self.targets.iter().filter_map(|(&stream_id, moved)| {
            (moved.target == target).then_some(stream_id)
        }).collect::<Vec<_>>();
        streams.into_iter().filter_map(|stream_id| self.targets.remove(&stream_id).map(|moved| {
            restore_operation(stream_id, moved.original_target)
        })).collect()
    }

    fn restore_all(&mut self) -> Vec<MetadataOperation> {
        std::mem::take(&mut self.targets).into_iter()
            .map(|(stream_id, moved)| restore_operation(stream_id, moved.original_target))
            .collect()
    }
}

fn restore_operation(stream_id: u32, original_target: Option<String>) -> MetadataOperation {
    match original_target {
        Some(target) => MetadataOperation::SetTarget { stream_id, target },
        None => MetadataOperation::ClearTarget { stream_id },
    }
}

struct VoiceEntry {
    node_name: String,
    params: Arc<Params>,
}

/// GUI-side bookkeeping for lazily-created per-app voice sources.
#[derive(Default)]
struct VoiceBook {
    entries: BTreeMap<String, VoiceEntry>,
}

impl VoiceBook {
    fn ensure(&mut self, key: &str) -> String {
        if let Some(entry) = self.entries.get(key) { return entry.node_name.clone(); }
        let base = voice_slug(key);
        let mut slug = base.clone();
        let mut suffix = 2;
        while self.entries.values().any(|entry| entry.node_name == format!("omashu-voice-{slug}")) {
            slug = format!("{base}-{suffix}");
            suffix += 1;
        }
        let node_name = format!("omashu-voice-{slug}");
        self.entries.insert(key.to_owned(), VoiceEntry { node_name: node_name.clone(), params: Arc::new(Params::new(Settings::default())) });
        node_name
    }

    fn params(&self, key: &str) -> Option<Arc<Params>> { self.entries.get(key).map(|entry| Arc::clone(&entry.params)) }

    fn remove(&mut self, key: &str) -> Option<String> { self.entries.remove(key).map(|entry| entry.node_name) }

    fn sources(&self) -> Vec<(String, String)> {
        self.entries.iter().map(|(key, entry)| (key.clone(), entry.node_name.clone())).collect()
    }

    fn contains_source(&self, source: &str) -> bool {
        self.entries.values().any(|entry| entry.node_name == source)
    }
}

fn voice_slug(key: &str) -> String {
    let mut slug = String::new();
    let mut previous_separator = true;
    for character in key.chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
            previous_separator = false;
        } else if !previous_separator {
            slug.push('-');
            previous_separator = true;
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() { "voice".into() } else { slug.to_owned() }
}

/// Whether a metadata target belongs to an Omashu Voice virtual source.
fn is_omashu_source_name(name: &str) -> bool {
    name == "omashu-voice" || name.starts_with("omashu-voice-")
}

fn metadata_target_value(value: Option<&str>) -> Option<String> {
    value.map(|value| value.trim_matches('"').to_owned())
}

/// Crash cleanup runs once for metadata observed while binding. Later events can be delayed
/// echoes of routes queued by this engine, so they must never clear a live route.
/// Only per-voice sources (`omashu-voice-<slug>`) are created by the Apps panel; the main
/// "omashu-voice" source is a microphone users may select by hand, so it is never cleared.
fn should_clear_startup_target(is_tracked: bool, target: Option<&str>) -> bool {
    !is_tracked && target.is_some_and(|name| name != "omashu-voice" && is_omashu_source_name(name))
}

pub struct Config {
    /// Name of the virtual source node (`node.name`).
    pub node_name: String,
    /// Description apps show for the virtual microphone.
    pub description: String,
    /// Source to capture; `None` follows the default source.
    pub input: Option<String>,
    /// Retained for API compatibility. PipeWire streams are deliberately negotiated at 48 kHz.
    pub sample_rate: u32,
}

enum Command {
    SelectInput(Option<String>),
    RouteApp(u32, Option<String>),
    EnsureVoice { key: String, node_name: String, description: String, params: Arc<Params> },
    RemoveVoice { key: String, node_name: String },
    SetMonitor(bool),
    EnsureMonitor,
    Quit,
}

/// Owns the PipeWire thread. Dropping it tears the virtual microphone down.
pub struct Engine {
    commands: pw::channel::Sender<Command>,
    status: Arc<Mutex<Status>>,
    sources: Arc<Mutex<BTreeMap<u32, SourceInfo>>>,
    apps: Arc<Mutex<BTreeMap<u32, AppStream>>>,
    main_source: String,
    voices: Arc<Mutex<VoiceBook>>,
    preview: PreviewControl,
    preview_feeder: Option<PreviewFeeder>,
    live_monitor: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    /// Starts the PipeWire thread. `on_update` is called (from the PipeWire thread) when
    /// sources, status or meters change so the GUI can repaint.
    pub fn start(
        config: Config,
        params: Arc<Params>,
        meters: Arc<Meters>,
        processor_factory: Box<dyn Fn() -> Box<dyn Processor> + Send>,
        preview_processor: Box<dyn Processor>,
        on_update: impl Fn() + Send + 'static,
    ) -> Self {
        let (commands, receiver) = pw::channel::channel();
        let preview = PreviewControl::new(SAMPLE_RATE);
        let preview_feeder = PreviewFeeder::start(preview.clone());
        let live_monitor = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(Status::Starting));
        let sources = Arc::new(Mutex::new(BTreeMap::new()));
        let apps = Arc::new(Mutex::new(BTreeMap::new()));
        let voices = Arc::new(Mutex::new(VoiceBook::default()));
        let main_source = config.node_name.clone();
        let thread_voices = Arc::clone(&voices);
        let thread_status = Arc::clone(&status);
        let thread_sources = Arc::clone(&sources);
        let thread_apps = Arc::clone(&apps);
        let thread_preview = preview.clone();
        let thread_live_monitor = Arc::clone(&live_monitor);
        let thread = std::thread::spawn(move || {
            run_engine(
                config,
                params,
                meters,
                processor_factory,
                preview_processor,
                thread_preview,
                thread_live_monitor,
                receiver,
                thread_status,
                thread_sources,
                thread_apps,
                thread_voices,
                Box::new(on_update),
            );
        });
        Self { commands, status, sources, apps, main_source, voices, preview, preview_feeder: Some(preview_feeder), live_monitor, thread: Some(thread) }
    }

    pub fn status(&self) -> Status {
        self.status.lock().expect("engine status mutex poisoned").clone()
    }

    /// Audio sources currently available, excluding Omashu Voice itself.
    pub fn sources(&self) -> Vec<SourceInfo> {
        self.sources.lock().expect("engine source mutex poisoned").values().cloned().collect()
    }

    /// Capture streams currently available for per-app routing, excluding this process.
    pub fn apps(&self) -> Vec<AppStream> {
        self.apps.lock().expect("engine apps mutex poisoned").values().cloned().collect()
    }

    /// Routes a capture stream to one of this engine's sources; `None` restores default routing.
    pub fn route_app(&self, stream_id: u32, target: Option<String>) {
        let allowed = target.as_deref().is_none_or(|target| target == self.main_source || self.voices.lock().expect("voice mutex poisoned").contains_source(target));
        if allowed { let _ = self.commands.send(Command::RouteApp(stream_id, target)); }
    }

    /// Creates a voice source on demand, or updates its lock-free RT settings.
    pub fn ensure_voice(&self, key: &str, display_name: &str, settings: Settings) -> String {
        let mut voices = self.voices.lock().expect("voice mutex poisoned");
        let existing = voices.params(key);
        let node_name = voices.ensure(key);
        let params = voices.params(key).expect("voice was just inserted");
        params.store(&settings);
        if existing.is_none() {
            let _ = self.commands.send(Command::EnsureVoice { key: key.into(), node_name: node_name.clone(), description: format!("Omashu Voice – {display_name}"), params });
        }
        node_name
    }

    /// Updates an existing voice without synchronizing with its real-time callback.
    pub fn update_voice(&self, key: &str, settings: Settings) {
        if let Some(params) = self.voices.lock().expect("voice mutex poisoned").params(key) { params.store(&settings); }
    }

    /// Restores apps routed to this voice before removing its PipeWire streams.
    pub fn remove_voice(&self, key: &str) {
        if let Some(node_name) = self.voices.lock().expect("voice mutex poisoned").remove(key) {
            let _ = self.commands.send(Command::RemoveVoice { key: key.into(), node_name });
        }
    }

    pub fn voice_sources(&self) -> Vec<(String, String)> {
        self.voices.lock().expect("voice mutex poisoned").sources()
    }

    /// Switches the captured source; `None` follows the default source.
    pub fn select_input(&self, name: Option<String>) {
        let _ = self.commands.send(Command::SelectInput(name));
    }

    /// Plays the processed voice to the default output so the user can hear it.
    pub fn set_monitor(&self, enabled: bool) {
        self.live_monitor.store(enabled, Ordering::Release);
        let _ = self.commands.send(Command::SetMonitor(enabled));
    }

    pub fn preview(&self) -> &PreviewControl { &self.preview }

    pub fn start_recording(&self) {
        self.preview.start_recording();
        let _ = self.commands.send(Command::EnsureMonitor);
    }

    pub fn stop_recording(&self) { self.preview.stop_recording(); }

    pub fn replay(&self) {
        if self.preview.has_clip() {
            self.preview.replay();
            let _ = self.commands.send(Command::EnsureMonitor);
        }
    }

    pub fn stop_preview(&self) { self.preview.stop(); }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // Join after PipeWire stops calling the RT side of the preview.
        self.preview_feeder.take();
    }
}

type CaptureStream = (pw::stream::StreamRc, pw::stream::StreamListener<CaptureData>);
type OutputStream = (pw::stream::StreamRc, pw::stream::StreamListener<Arc<SpscRing>>);

struct CaptureData {
    params: Arc<Params>,
    meters: Arc<Meters>,
    processor: Box<dyn Processor>,
    // Extra voices have no sound-check or monitor path, keeping their RT callback minimal.
    preview: Option<ClipPlayer>,
    live_monitor: Option<Arc<AtomicBool>>,
    virtual_ring: Arc<SpscRing>,
    monitor_ring: Option<Arc<SpscRing>>,
}

#[allow(clippy::too_many_arguments)]
fn run_engine(
    config: Config,
    params: Arc<Params>,
    meters: Arc<Meters>,
    processor_factory: Box<dyn Fn() -> Box<dyn Processor> + Send>,
    preview_processor: Box<dyn Processor>,
    preview_control: PreviewControl,
    live_monitor: Arc<AtomicBool>,
    receiver: pw::channel::Receiver<Command>,
    status: Arc<Mutex<Status>>,
    sources: Arc<Mutex<BTreeMap<u32, SourceInfo>>>,
    apps: Arc<Mutex<BTreeMap<u32, AppStream>>>,
    voices: Arc<Mutex<VoiceBook>>,
    on_update: Box<dyn Fn() + Send>,
) {
    pw::init();
    let update = Rc::new(on_update);
    let result = (|| -> Result<(), pw::Error> {
        let mainloop = pw::main_loop::MainLoopRc::new(None)?;
        let context = pw::context::ContextRc::new(&mainloop, None)?;
        let core = context.connect_rc(None)?;
        let group = format!("{}-group-{}", config.node_name, std::process::id());
        let virtual_ring = Arc::new(SpscRing::new(RING_CAPACITY));
        let monitor_ring = Arc::new(SpscRing::new(RING_CAPACITY));

        let (virtual_stream, virtual_listener) = create_output(
            &core, "omashu-voice-source", &config.node_name, &config.description, &group,
            Arc::clone(&virtual_ring), true,
        )?;
        let capture = Rc::new(RefCell::new(Some(create_capture(
            &core, config.input.clone(), &group, Arc::clone(&params), Arc::clone(&meters),
            processor_factory(), Some(ClipPlayer::new(preview_processor, preview_control)),
            Some(live_monitor), Arc::clone(&virtual_ring), Some(Arc::clone(&monitor_ring)),
        )?)));
        let monitor: Rc<RefCell<Option<OutputStream>>> = Rc::new(RefCell::new(None));
        let voice_streams: Rc<RefCell<BTreeMap<String, (CaptureStream, OutputStream)>>> = Rc::new(RefCell::new(BTreeMap::new()));
        let selected_input = Rc::new(RefCell::new(config.input.clone()));

        let metadata: DefaultMetadata = Rc::new(RefCell::new(None));
        // Owns moved streams, their original targets, and routes queued before the initial
        // metadata snapshot (see router.rs).
        let router = Rc::new(RefCell::new(router::Router::default()));
        let startup_cleanup_pending = Rc::new(Cell::new(None));
        let registry_sources = Arc::clone(&sources);
        let registry_apps = Arc::clone(&apps);
        let own_name = config.node_name.clone();
        let own_process_id = std::process::id();
        let registry_update = Rc::clone(&update);
        let remove_sources = Arc::clone(&sources);
        let remove_apps = Arc::clone(&apps);
        let remove_update = Rc::clone(&update);
        let metadata_for_remove = Rc::clone(&metadata);
        let router_for_remove = Rc::clone(&router);
        let registry = core.get_registry_rc()?;
        let registry_for_metadata = registry.clone();
        let metadata_for_registry = Rc::clone(&metadata);
        let startup_metadata = Rc::clone(&metadata);
        let metadata_router = Rc::clone(&router);
        let startup_router = Rc::clone(&router);
        let startup_pending = Rc::clone(&startup_cleanup_pending);
        let startup_pending_for_done = Rc::clone(&startup_cleanup_pending);
        let quit_after_sync = Rc::new(Cell::new(None));
        let done_loop = mainloop.clone();
        let done_pending = Rc::clone(&quit_after_sync);
        let _done_listener = core.add_listener_local().done(move |id, sequence| {
            if id != pw::core::PW_ID_CORE { return; }
            if startup_pending_for_done.get() == Some(sequence) {
                startup_pending_for_done.set(None);
                let operations = startup_router.borrow_mut().snapshot_complete();
                if let Some((_, metadata)) = startup_metadata.borrow().as_ref() {
                    for operation in operations { apply_metadata_operation(metadata, operation); }
                }
            }
            if done_pending.get() == Some(sequence) { done_loop.quit(); }
        }).register();
        let metadata_core = core.clone();
        let metadata_listeners: Rc<RefCell<Vec<pw::metadata::MetadataListener>>> = Rc::new(RefCell::new(Vec::new()));
        let metadata_listeners_for_registry = Rc::clone(&metadata_listeners);
        let _registry_listener = registry.add_listener_local()
            .global(move |object| {
                let Some(props) = object.props else { return; };
                if object.type_ == pw::types::ObjectType::Metadata && props.get("metadata.name") == Some("default") {
                    match registry_for_metadata.bind::<pw::metadata::Metadata, _>(object) {
                        Ok(bound) => {
                            let bound = Rc::new(bound);
                            let router = Rc::clone(&metadata_router);
                            let listener = bound.add_listener_local().property(move |subject, key, _type_, value| {
                                if key == Some("target.object") {
                                    router.borrow_mut().observe(subject, metadata_target_value(value));
                                }
                                0
                            }).register();
                            metadata_listeners_for_registry.borrow_mut().push(listener);
                            *metadata_for_registry.borrow_mut() = Some((object.id, bound));
                            // The sync marks the end of the initial metadata snapshot. Cleanup is
                            // deliberately one-shot: later events may be old write echoes.
                            if let Ok(sequence) = metadata_core.sync(0) { startup_pending.set(Some(sequence)); }
                        },
                        Err(error) => eprintln!("failed to bind PipeWire default metadata: {error}"),
                    }
                    return;
                }
                if let Some(source) = source_from_properties(
                    props.get("media.class"), props.get("node.name"), props.get("node.description"), &own_name,
                ) {
                    registry_sources.lock().expect("engine source mutex poisoned").insert(object.id, source);
                    registry_update();
                    return;
                }
                if let Some(app) = app_from_properties(
                    object.id, props.get("media.class"), props.get("node.name"), props.get("application.name"),
                    props.get("media.name"), props.get("application.process.id"), (own_process_id, &own_name),
                ) {
                    registry_apps.lock().expect("engine apps mutex poisoned").insert(object.id, app);
                    registry_update();
                }
            })
            .global_remove(move |id| {
                let source_removed = remove_sources.lock().expect("engine source mutex poisoned").remove(&id).is_some();
                let app_removed = remove_apps.lock().expect("engine apps mutex poisoned").remove(&id).is_some();
                router_for_remove.borrow_mut().stream_removed(id);
                if metadata_for_remove.borrow().as_ref().is_some_and(|(metadata_id, _)| *metadata_id == id) {
                    *metadata_for_remove.borrow_mut() = None;
                }
                if source_removed || app_removed { remove_update(); }
            })
            .register();

        let timer_update = Rc::clone(&update);
        let _meter_timer = mainloop.loop_().add_timer(move |_| timer_update());
        _meter_timer.update_timer(Some(Duration::from_millis(33)), Some(Duration::from_millis(33)));

        let command_loop = mainloop.clone();
        let command_core = core.clone();
        let command_metadata = Rc::clone(&metadata);
        let command_router = Rc::clone(&router);
        let command_group = group.clone();
        let command_monitor = Arc::clone(&monitor_ring);
        let command_monitor_state = Rc::clone(&monitor);
        let command_capture = Rc::clone(&capture);
        let command_voices = Rc::clone(&voice_streams);
        let command_meters = Arc::clone(&meters);
        let command_input = Rc::clone(&selected_input);
        let command_factory = processor_factory;
        let command_quit_after_sync = Rc::clone(&quit_after_sync);
        let _commands = receiver.attach(mainloop.loop_(), move |command| match command {
            Command::Quit => {
                let operations = command_router.borrow_mut().restore_all();
                let Some(metadata) = command_metadata.borrow().as_ref().map(|(_, metadata)| Rc::clone(metadata)) else {
                    command_loop.quit();
                    return;
                };
                for operation in operations.iter().cloned() { apply_metadata_operation(&metadata, operation); }
                if operations.is_empty() { command_loop.quit(); }
                else if let Ok(sequence) = command_core.sync(0) { command_quit_after_sync.set(Some(sequence)); }
                else { command_loop.quit(); }
            }
            Command::RouteApp(stream_id, target) => {
                let Some(metadata) = command_metadata.borrow().as_ref().map(|(_, metadata)| Rc::clone(metadata)) else { return; };
                // Routes before the initial snapshot are queued inside the router and replayed
                // when it completes, so the original target is always known.
                for operation in command_router.borrow_mut().route(stream_id, target) {
                    apply_metadata_operation(&metadata, operation);
                }
            },
            Command::EnsureVoice { key, node_name, description, params } => {
                let voice_group = format!("{node_name}-group-{}", std::process::id());
                let ring = Arc::new(SpscRing::new(RING_CAPACITY));
                let output = create_output(&command_core, "omashu-voice-source", &node_name, &description, &voice_group, Arc::clone(&ring), true);
                let capture = create_capture(&command_core, command_input.borrow().clone(), &voice_group, params, Arc::clone(&command_meters), command_factory(), None, None, ring, None);
                match (capture, output) {
                    (Ok(capture), Ok(output)) => { command_voices.borrow_mut().insert(key, (capture, output)); }
                    (Err(error), _) | (_, Err(error)) => eprintln!("failed to create per-app voice {node_name}: {error}"),
                }
            }
            Command::RemoveVoice { key, node_name } => {
                if let Some(metadata) = command_metadata.borrow().as_ref().map(|(_, metadata)| Rc::clone(metadata)) {
                    for operation in command_router.borrow_mut().restore_target(&node_name) {
                        apply_metadata_operation(&metadata, operation);
                    }
                }
                command_voices.borrow_mut().remove(&key);
            }
            Command::SetMonitor(enabled) => {
                let mut monitor = command_monitor_state.borrow_mut();
                if enabled && monitor.is_none() {
                    *monitor = create_output(&command_core, "omashu-voice-monitor", "omashu-voice-monitor", "Omashu Voice Monitor", &command_group, Arc::clone(&command_monitor), false).ok();
                }
            }
            Command::EnsureMonitor => {
                let mut monitor = command_monitor_state.borrow_mut();
                if monitor.is_none() {
                    *monitor = create_output(&command_core, "omashu-voice-monitor", "omashu-voice-monitor", "Omashu Voice Monitor", &command_group, Arc::clone(&command_monitor), false).ok();
                }
            }
            Command::SelectInput(input) => {
                // Stream reconnection and all per-voice construction happen on PipeWire's
                // main-loop thread, never in an RT process callback.
                *command_input.borrow_mut() = input.clone();
                if let Some((stream, _)) = command_capture.borrow().as_ref()
                    && let Err(error) = reconnect_capture(stream, input.clone()) {
                    eprintln!("failed to switch PipeWire capture input: {error}");
                }
                for ((stream, _), _) in command_voices.borrow().values() {
                    if let Err(error) = reconnect_capture(stream, input.clone()) {
                        eprintln!("failed to switch per-app PipeWire capture input: {error}");
                    }
                }
            }
        });

        // Keep streams and listeners alive for the complete loop lifetime.
        let _keep_alive = (virtual_stream, virtual_listener, capture, monitor, voice_streams, metadata_listeners, voices);
        *status.lock().expect("engine status mutex poisoned") = Status::Running;
        update();
        mainloop.run();
        Ok(())
    })();
    if let Err(error) = result {
        *status.lock().expect("engine status mutex poisoned") = Status::Error(error.to_string());
        update();
    }
}

#[allow(clippy::too_many_arguments)]
fn create_capture(
    core: &pw::core::CoreRc,
    input: Option<String>,
    group: &str,
    params: Arc<Params>,
    meters: Arc<Meters>,
    processor: Box<dyn Processor>,
    preview: Option<ClipPlayer>,
    live_monitor: Option<Arc<AtomicBool>>,
    virtual_ring: Arc<SpscRing>,
    monitor_ring: Option<Arc<SpscRing>>,
) -> Result<CaptureStream, pw::Error> {
    let mut props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Communication",
        "node.group" => group,
        "node.link-group" => group,
        // Ask for small quanta (about 5 ms) so the graph adds little delay on top of the DSP.
        "node.latency" => NODE_LATENCY,
    };
    if let Some(input) = input { props.insert("target.object", input); }
    let stream = pw::stream::StreamRc::new(core.clone(), "omashu-voice-capture", props)?;
    let listener = stream.add_local_listener_with_user_data(CaptureData {
        params, meters, processor, preview, live_monitor, virtual_ring, monitor_ring,
    }).process(|stream, data| {
        let Some(mut buffer) = stream.dequeue_buffer() else { return; };
        let Some(raw) = buffer.datas_mut().first_mut() else { return; };
        let chunk_size = raw.chunk().size() as usize;
        let Some(bytes) = raw.data() else { return; };
        let count = (chunk_size / std::mem::size_of::<f32>()).min(MAX_QUANTUM).min(bytes.len() / 4);
        let input = unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast::<f32>(), count) };
        let mut processed = [0.0_f32; MAX_QUANTUM];
        let settings = data.params.load();
        data.processor.process(&settings, input, &mut processed[..count]);
        data.meters.input_peak.store(input.iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs())));
        data.meters.output_peak.store(processed[..count].iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs())));
        data.meters.pitch_hz.store(data.processor.pitch_hz().unwrap_or(0.0));
        data.virtual_ring.push_slice(&processed[..count]);
        if let (Some(preview), Some(live_monitor), Some(monitor_ring)) = (&mut data.preview, &data.live_monitor, &data.monitor_ring) {
            let was_playing = preview.is_playing();
            let mut preview_output = [0.0_f32; MAX_QUANTUM];
            preview.process(&settings, input, &mut preview_output[..count]);
            let (_, monitor_audio) = monitor_route(was_playing, preview.is_playing(), live_monitor.load(Ordering::Acquire));
            match monitor_audio {
                Some(MonitorAudio::Live) => monitor_ring.push_slice(&processed[..count]),
                Some(MonitorAudio::Preview) => monitor_ring.push_slice(&preview_output[..count]),
                None => {},
            }
        }
    }).register()?;
    let mut format = audio_format();
    stream.connect(spa::utils::Direction::Input, None, pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS, &mut format)?;
    Ok((stream, listener))
}

fn reconnect_capture(stream: &pw::stream::StreamRc, input: Option<String>) -> Result<(), pw::Error> {
    let key = CString::new("target.object").expect("static key has no NUL");
    let value = input.map(|name| CString::new(name).expect("source names cannot contain NUL"));
    // PipeWire's Rust bindings do not yet wrap stream property updates. Mutating the stream's
    // property set is confined to the main-loop thread; then reconnecting makes the new target
    // take effect while retaining the stream listener and its RT-owned processor.
    unsafe {
        pw::sys::pw_properties_set(
            stream.properties().as_raw_ptr(), key.as_ptr(),
            value.as_ref().map_or(std::ptr::null(), |value| value.as_ptr()),
        );
        pw::sys::pw_stream_update_properties(stream.as_raw_ptr(), stream.properties().dict().as_raw_ptr());
    }
    stream.disconnect()?;
    let mut format = audio_format();
    stream.connect(
        spa::utils::Direction::Input,
        None,
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS,
        &mut format,
    )
}

fn create_output(
    core: &pw::core::CoreRc,
    stream_name: &str,
    node_name: &str,
    description: &str,
    group: &str,
    ring: Arc<SpscRing>,
    virtual_source: bool,
) -> Result<OutputStream, pw::Error> {
    let mut props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => if virtual_source { "Capture" } else { "Playback" },
        *pw::keys::MEDIA_ROLE => "Communication",
        *pw::keys::NODE_NAME => node_name,
        *pw::keys::NODE_DESCRIPTION => description,
        "node.group" => group,
        "node.link-group" => group,
        // Ask for small quanta (about 5 ms) so the graph adds little delay on top of the DSP.
        "node.latency" => NODE_LATENCY,
    };
    if virtual_source { props.insert(*pw::keys::MEDIA_CLASS, "Audio/Source"); }
    let stream = pw::stream::StreamRc::new(core.clone(), stream_name, props)?;
    let listener = stream.add_local_listener_with_user_data(ring).process(|stream, ring| {
        let Some(mut buffer) = stream.dequeue_buffer() else { return; };
        let Some(raw) = buffer.datas_mut().first_mut() else { return; };
        let Some(bytes) = raw.data() else { return; };
        let count = (bytes.len() / std::mem::size_of::<f32>()).min(MAX_QUANTUM);
        let output = unsafe { std::slice::from_raw_parts_mut(bytes.as_mut_ptr().cast::<f32>(), count) };
        ring.pop_into(output);
        let chunk = raw.chunk_mut();
        *chunk.offset_mut() = 0;
        *chunk.stride_mut() = std::mem::size_of::<f32>() as i32;
        *chunk.size_mut() = (count * std::mem::size_of::<f32>()) as u32;
    }).register()?;
    let mut format = audio_format();
    // AUTOCONNECT advertises the virtual source's output port to the session manager. Without it,
    // consumers targeting this node remain paused and PipeWire never drives its process callback.
    let flags = pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS
        | pw::stream::StreamFlags::AUTOCONNECT;
    stream.connect(spa::utils::Direction::Output, None, flags, &mut format)?;
    Ok((stream, listener))
}

fn audio_format() -> [&'static Pod; 1] {
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::F32LE);
    info.set_rate(SAMPLE_RATE);
    info.set_channels(1);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    info.set_position(position);
    let values = pw::spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &pw::spa::pod::Value::Object(pw::spa::pod::Object {
            type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
            id: spa::param::ParamType::EnumFormat.as_raw(), properties: info.into(),
        }),
    ).expect("serializing fixed audio format cannot fail").0.into_inner();
    // PipeWire copies params during connect. Leak the tiny POD because the API requires a borrowed
    // parameter and the connection outlives this helper.
    [Box::leak(Box::new(Pod::from_bytes(Box::leak(values.into_boxed_slice())).expect("valid SPA format pod")))]
}

/// A preallocated SPSC sample queue. The consumer discards queued backlog before playback so
/// normal scheduling stalls cannot turn into audible latency. A full queue still drops new samples:
/// only the producer writes `write` and only the consumer writes `read`, which keeps the SPSC
/// ownership rule intact without locking in either PipeWire callback.
struct SpscRing {
    data: Box<[UnsafeCell<f32>]>,
    read: AtomicUsize,
    write: AtomicUsize,
}

unsafe impl Send for SpscRing {}
unsafe impl Sync for SpscRing {}

impl SpscRing {
    fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self { data: (0..capacity).map(|_| UnsafeCell::new(0.0)).collect(), read: AtomicUsize::new(0), write: AtomicUsize::new(0) }
    }
    fn push_slice(&self, input: &[f32]) {
        let capacity = self.data.len();
        for &sample in input {
            let write = self.write.load(Ordering::Relaxed);
            let next = (write + 1) % capacity;
            if next == self.read.load(Ordering::Acquire) { break; }
            unsafe { *self.data[write].get() = sample; }
            self.write.store(next, Ordering::Release);
        }
    }
    fn pop_into(&self, output: &mut [f32]) {
        let capacity = self.data.len();
        let read = self.read.load(Ordering::Relaxed);
        let write = self.write.load(Ordering::Acquire);
        let available = (write + capacity - read) % capacity;
        // Start this quantum with the newest samples that can fill it. `read` is consumer-owned,
        // so moving it here cannot race the producer's writes to the buffer.
        if available > output.len() {
            self.read.store((write + capacity - output.len()) % capacity, Ordering::Release);
        }
        for slot in output {
            let read = self.read.load(Ordering::Relaxed);
            if read == self.write.load(Ordering::Acquire) { *slot = 0.0; continue; }
            *slot = unsafe { *self.data[read].get() };
            self.read.store((read + 1) % capacity, Ordering::Release);
        }
    }
}

fn source_from_properties(class: Option<&str>, name: Option<&str>, description: Option<&str>, own_name: &str) -> Option<SourceInfo> {
    match class? {
        "Audio/Source" | "Audio/Source/Virtual" => {},
        _ => return None,
    }
    let name = name?;
    (name != own_name && !is_omashu_source_name(name)).then(|| SourceInfo { name: name.to_owned(), description: description.unwrap_or(name).to_owned() })
}

fn app_from_properties(
    id: u32,
    class: Option<&str>,
    node_name: Option<&str>,
    application_name: Option<&str>,
    media_name: Option<&str>,
    process_id: Option<&str>,
    own: (u32, &str),
) -> Option<AppStream> {
    let (own_process_id, own_node_name) = own;
    if class != Some("Stream/Input/Audio") { return None; }
    let node_name = node_name?;
    let process_id = process_id.and_then(|id| id.parse().ok());
    if process_id == Some(own_process_id) || node_name == own_node_name { return None; }
    Some(AppStream {
        id,
        node_name: node_name.to_owned(),
        application_name: application_name.map(str::to_owned),
        media_name: media_name.map(str::to_owned),
        process_id,
    })
}

fn apply_metadata_operation(metadata: &pw::metadata::Metadata, operation: MetadataOperation) {
    match operation {
        // Match `pw-metadata -n default <id> target.object <name>`: WirePlumber 0.5
        // honors its untyped string value when selecting the stream target node.
        MetadataOperation::SetTarget { stream_id, target } => metadata.set_property(stream_id, "target.object", None, Some(&target)),
        MetadataOperation::ClearTarget { stream_id } => metadata.set_property(stream_id, "target.object", None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_preserves_fifo_and_fills_underruns_with_silence() {
        let ring = SpscRing::new(8);
        ring.push_slice(&[1.0, 2.0, 3.0]);
        let mut output = [9.0; 5];
        ring.pop_into(&mut output);
        assert_eq!(output, [1.0, 2.0, 3.0, 0.0, 0.0]);
    }

    #[test]
    fn ring_discards_oldest_backlog_before_playback() {
        let ring = SpscRing::new(8);
        ring.push_slice(&[1.0, 2.0, 3.0, 4.0, 5.0]);
        let mut output = [0.0; 2];
        ring.pop_into(&mut output);
        assert_eq!(output, [4.0, 5.0]);
    }

    #[test]
    fn source_filter_excludes_our_virtual_source() {
        assert_eq!(source_from_properties(Some("Audio/Source/Virtual"), Some("omashu-voice"), Some("Omashu Voice"), "omashu-voice"), None);
        assert_eq!(source_from_properties(Some("Audio/Source/Virtual"), Some("omashu-voice-vader"), Some("Omashu Voice – Vader"), "omashu-voice"), None);
        assert_eq!(source_from_properties(Some("Audio/Source"), Some("Yeti Nano"), None, "omashu-voice"), Some(SourceInfo { name: "Yeti Nano".into(), description: "Yeti Nano".into() }));
        assert_eq!(source_from_properties(Some("Audio/Sink"), Some("sink"), None, "omashu-voice"), None);
    }

    #[test]
    fn app_filter_includes_capture_streams_and_excludes_our_nodes() {
        assert_eq!(
            app_from_properties(42, Some("Stream/Input/Audio"), Some("browser-input"), Some("Firefox"), Some("Meet"), Some("1234"), (99, "omashu-voice")),
            Some(AppStream { id: 42, node_name: "browser-input".into(), application_name: Some("Firefox".into()), media_name: Some("Meet".into()), process_id: Some(1234) }),
        );
        assert_eq!(app_from_properties(1, Some("Audio/Source"), Some("mic"), None, None, None, (99, "omashu-voice")), None);
        assert_eq!(app_from_properties(2, Some("Stream/Input/Audio"), Some("ours"), None, None, Some("99"), (99, "omashu-voice")), None);
        assert_eq!(app_from_properties(3, Some("Stream/Input/Audio"), Some("omashu-voice"), None, None, Some("100"), (99, "omashu-voice")), None);
    }

    #[test]
    fn moved_streams_remember_and_restore_the_original_target() {
        let mut moved = MovedStreams::default();
        assert_eq!(moved.route(7, Some("voice-a".into()), Some("prior-mic".into())), Some(MetadataOperation::SetTarget { stream_id: 7, target: "voice-a".into() }));
        assert_eq!(moved.route(7, Some("voice-b".into()), Some("voice-a".into())), Some(MetadataOperation::SetTarget { stream_id: 7, target: "voice-b".into() }));
        assert_eq!(moved.route(7, None, Some("voice-b".into())), Some(MetadataOperation::SetTarget { stream_id: 7, target: "prior-mic".into() }));
        assert_eq!(moved.route(7, None, None), None);
        let _ = moved.route(8, Some("voice-a".into()), None);
        let _ = moved.route(9, Some("voice-b".into()), Some("other-mic".into()));
        moved.remove(8);
        assert_eq!(moved.restore_all(), vec![MetadataOperation::SetTarget { stream_id: 9, target: "other-mic".into() }]);
        assert!(moved.restore_all().is_empty());
    }

    #[test]
    fn removing_a_voice_restores_the_original_target() {
        let mut moved = MovedStreams::default();
        let _ = moved.route(7, Some("voice-a".into()), Some("prior-mic".into()));
        let _ = moved.route(8, Some("voice-a".into()), None);
        assert_eq!(moved.restore_target("voice-a"), vec![
            MetadataOperation::SetTarget { stream_id: 7, target: "prior-mic".into() },
            MetadataOperation::ClearTarget { stream_id: 8 },
        ]);
    }

    #[test]
    fn delayed_own_route_echo_never_clears_a_tracked_stream() {
        assert!(!should_clear_startup_target(true, Some("omashu-voice-a")));
    }

    #[test]
    fn startup_cleanup_only_clears_untracked_omashu_targets() {
        assert!(should_clear_startup_target(false, Some("omashu-voice-stale")));
        assert!(!should_clear_startup_target(false, Some("foreign-mic")));
        // The main "Omashu Voice" mic is something users pick by hand; only per-voice sources
        // are created by the Apps panel and can be crash leftovers.
        assert!(!should_clear_startup_target(false, Some("omashu-voice")));
        assert!(!should_clear_startup_target(true, Some("omashu-voice-stale")));
    }

    #[test]
    fn monitor_routes_live_audio_except_during_preview_playback() {
        assert_eq!(monitor_route(false, false, false), (true, None));
        assert_eq!(monitor_route(false, false, true), (true, Some(MonitorAudio::Live)));
        assert_eq!(monitor_route(true, true, true), (true, Some(MonitorAudio::Preview)));
        assert_eq!(monitor_route(true, false, false), (true, Some(MonitorAudio::Preview)));
    }

    #[test]
    fn voice_slugs_are_ascii_unique_and_stable() {
        let mut voices = VoiceBook::default();
        assert_eq!(voices.ensure("My Voice"), "omashu-voice-my-voice");
        assert_eq!(voices.ensure("Mý Voice"), "omashu-voice-m-voice");
        assert_eq!(voices.ensure("my voice"), "omashu-voice-my-voice-2");
        assert_eq!(voices.ensure("My Voice"), "omashu-voice-my-voice");
        assert_eq!(voices.ensure("世界"), "omashu-voice-voice");
    }

    #[test]
    fn only_omashu_source_metadata_is_cleaned() {
        assert!(is_omashu_source_name("omashu-voice"));
        assert!(is_omashu_source_name("omashu-voice-vader"));
        assert!(!is_omashu_source_name("omashu-voiceful"));
        assert!(!is_omashu_source_name("another-source"));
    }

    #[test]
    fn removing_a_voice_restores_its_routed_apps_before_forgetting_it() {
        let mut voices = VoiceBook::default();
        let source = voices.ensure("Vader");
        let mut moved = MovedStreams::default();
        moved.route(7, Some(source.clone()), None);
        moved.route(8, Some("external-source".into()), None);
        assert_eq!(moved.restore_target(&source), vec![MetadataOperation::ClearTarget { stream_id: 7 }]);
        assert_eq!(voices.remove("Vader"), Some(source));
        assert!(voices.sources().is_empty());
        assert_eq!(moved.restore_all(), vec![MetadataOperation::ClearTarget { stream_id: 8 }]);
    }
}
