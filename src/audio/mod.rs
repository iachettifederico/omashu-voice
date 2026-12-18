//! PipeWire I/O: captures the selected source, processes it, and publishes the result as the
//! "Omashu Voice" virtual microphone (plus an optional headphone monitor).

pub mod preview;
pub use preview::{ClipPlayer, PreviewControl, PreviewFeeder};

use std::{
    cell::{RefCell, UnsafeCell},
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
    SetMonitor(bool),
    EnsureMonitor,
    Quit,
}

/// Owns the PipeWire thread. Dropping it tears the virtual microphone down.
pub struct Engine {
    commands: pw::channel::Sender<Command>,
    status: Arc<Mutex<Status>>,
    sources: Arc<Mutex<BTreeMap<u32, SourceInfo>>>,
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
        processor: Box<dyn Processor>,
        preview_processor: Box<dyn Processor>,
        on_update: impl Fn() + Send + 'static,
    ) -> Self {
        let (commands, receiver) = pw::channel::channel();
        let preview = PreviewControl::new(SAMPLE_RATE);
        let preview_feeder = PreviewFeeder::start(preview.clone());
        let live_monitor = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(Status::Starting));
        let sources = Arc::new(Mutex::new(BTreeMap::new()));
        let thread_status = Arc::clone(&status);
        let thread_sources = Arc::clone(&sources);
        let thread_preview = preview.clone();
        let thread_live_monitor = Arc::clone(&live_monitor);
        let thread = std::thread::spawn(move || {
            run_engine(
                config,
                params,
                meters,
                processor,
                preview_processor,
                thread_preview,
                thread_live_monitor,
                receiver,
                thread_status,
                thread_sources,
                Box::new(on_update),
            );
        });
        Self { commands, status, sources, preview, preview_feeder: Some(preview_feeder), live_monitor, thread: Some(thread) }
    }

    pub fn status(&self) -> Status {
        self.status.lock().expect("engine status mutex poisoned").clone()
    }

    /// Audio sources currently available, excluding Omashu Voice itself.
    pub fn sources(&self) -> Vec<SourceInfo> {
        self.sources.lock().expect("engine source mutex poisoned").values().cloned().collect()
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
    preview: ClipPlayer,
    live_monitor: Arc<AtomicBool>,
    virtual_ring: Arc<SpscRing>,
    monitor_ring: Arc<SpscRing>,
}

#[allow(clippy::too_many_arguments)]
fn run_engine(
    config: Config,
    params: Arc<Params>,
    meters: Arc<Meters>,
    processor: Box<dyn Processor>,
    preview_processor: Box<dyn Processor>,
    preview_control: PreviewControl,
    live_monitor: Arc<AtomicBool>,
    receiver: pw::channel::Receiver<Command>,
    status: Arc<Mutex<Status>>,
    sources: Arc<Mutex<BTreeMap<u32, SourceInfo>>>,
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
            processor, ClipPlayer::new(preview_processor, preview_control),
            live_monitor, Arc::clone(&virtual_ring), Arc::clone(&monitor_ring),
        )?)));
        let monitor: Rc<RefCell<Option<OutputStream>>> = Rc::new(RefCell::new(None));

        let registry_sources = Arc::clone(&sources);
        let own_name = config.node_name.clone();
        let registry_update = Rc::clone(&update);
        let remove_sources = Arc::clone(&sources);
        let remove_update = Rc::clone(&update);
        let registry = core.get_registry_rc()?;
        let _registry_listener = registry.add_listener_local()
            .global(move |object| {
                let Some(props) = object.props else { return; };
                let Some(source) = source_from_properties(
                    props.get("media.class"), props.get("node.name"), props.get("node.description"), &own_name,
                ) else { return; };
                registry_sources.lock().expect("engine source mutex poisoned").insert(object.id, source);
                registry_update();
            })
            .global_remove(move |id| {
                if remove_sources.lock().expect("engine source mutex poisoned").remove(&id).is_some() {
                    remove_update();
                }
            })
            .register();

        let timer_update = Rc::clone(&update);
        let _meter_timer = mainloop.loop_().add_timer(move |_| timer_update());
        _meter_timer.update_timer(Some(Duration::from_millis(33)), Some(Duration::from_millis(33)));

        let command_loop = mainloop.clone();
        let command_core = core.clone();
        let command_group = group.clone();
        let command_monitor = Arc::clone(&monitor_ring);
        let command_monitor_state = Rc::clone(&monitor);
        let command_capture = Rc::clone(&capture);
        let _commands = receiver.attach(mainloop.loop_(), move |command| match command {
            Command::Quit => command_loop.quit(),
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
                // The capture stream and listener (including its processor) stay alive. This runs
                // on PipeWire's main-loop thread, never in the RT process callback.
                if let Some((stream, _)) = command_capture.borrow().as_ref()
                    && let Err(error) = reconnect_capture(stream, input) {
                    eprintln!("failed to switch PipeWire capture input: {error}");
                }
            }
        });

        // Keep streams and listeners alive for the complete loop lifetime.
        let _keep_alive = (virtual_stream, virtual_listener, capture, monitor);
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
    preview: ClipPlayer,
    live_monitor: Arc<AtomicBool>,
    virtual_ring: Arc<SpscRing>,
    monitor_ring: Arc<SpscRing>,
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
        let was_playing = data.preview.is_playing();
        let mut preview_output = [0.0_f32; MAX_QUANTUM];
        data.preview.process(&settings, input, &mut preview_output[..count]);
        let (_, monitor_audio) = monitor_route(
            was_playing,
            data.preview.is_playing(),
            data.live_monitor.load(Ordering::Acquire),
        );
        match monitor_audio {
            Some(MonitorAudio::Live) => data.monitor_ring.push_slice(&processed[..count]),
            Some(MonitorAudio::Preview) => data.monitor_ring.push_slice(&preview_output[..count]),
            None => {},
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
    (name != own_name).then(|| SourceInfo { name: name.to_owned(), description: description.unwrap_or(name).to_owned() })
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
        assert_eq!(source_from_properties(Some("Audio/Source"), Some("Yeti Nano"), None, "omashu-voice"), Some(SourceInfo { name: "Yeti Nano".into(), description: "Yeti Nano".into() }));
        assert_eq!(source_from_properties(Some("Audio/Sink"), Some("sink"), None, "omashu-voice"), None);
    }

    #[test]
    fn monitor_routes_live_audio_except_during_preview_playback() {
        assert_eq!(monitor_route(false, false, false), (true, None));
        assert_eq!(monitor_route(false, false, true), (true, Some(MonitorAudio::Live)));
        assert_eq!(monitor_route(true, true, true), (true, Some(MonitorAudio::Preview)));
        assert_eq!(monitor_route(true, false, false), (true, Some(MonitorAudio::Preview)));
    }
}
