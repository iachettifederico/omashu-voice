//! Persistent settings and named custom voices.
//!
//! The format deliberately stays a small, human-editable `key=value` file so it needs no
//! serialization dependency. Invalid entries are ignored rather than preventing startup.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::dsp::presets::Preset;
use crate::params::Settings;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SavedState {
    pub settings: Settings,
    /// A built-in or custom voice label; `None` means sliders are custom.
    pub selected_voice: Option<String>,
    /// PipeWire `node.name`; `None` follows the system default.
    pub input: Option<String>,
    pub monitor: bool,
    /// Voice selections remembered by PipeWire `application.name`.
    pub app_voices: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CustomVoice {
    pub name: String,
    pub settings: Settings,
}

/// A settings file at an explicit path. Tests and callers can use a temporary path without
/// changing process environment variables.
#[derive(Debug, Clone)]
pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn new(path: PathBuf) -> Self { Self { path } }

    pub fn default_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".config")))?;
        Some(base.join("omashu-voice/settings.conf"))
    }

    pub fn path(&self) -> &Path { &self.path }

    /// Loads a missing or malformed file as safely as possible. A read failure is reported and
    /// returns defaults so the GUI remains usable.
    pub fn load(&self) -> (SavedState, Vec<CustomVoice>) {
        match fs::read_to_string(&self.path) {
            Ok(text) => parse(&text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (SavedState::default(), vec![]),
            Err(error) => {
                eprintln!("omashu-voice: could not read {}: {error}", self.path.display());
                (SavedState::default(), vec![])
            }
        }
    }

    /// Writes through a sibling temporary file, syncs it, then renames it into place.
    pub fn save(&self, state: &SavedState, voices: &[CustomVoice]) -> io::Result<()> {
        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let temporary = self.path.with_extension("conf.tmp");
        let mut file = File::create(&temporary)?;
        file.write_all(serialize(state, voices).as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(temporary, &self.path)
    }

    pub fn validate_name(&self, name: &str, voices: &[CustomVoice], replacing: Option<&str>) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() { return Err("Voice name cannot be empty".into()); }
        if name.chars().count() > 40 { return Err("Voice name must be at most 40 characters".into()); }
        if let Some(label) = builtin_label(name) { return Err(format!("A voice named {label} already exists")); }
        if let Some(existing) = voices.iter().find(|voice| {
            !replacing.is_some_and(|old| voice.name.eq_ignore_ascii_case(old)) && voice.name.eq_ignore_ascii_case(name)
        }) {
            return Err(format!("A voice named {} already exists", existing.name));
        }
        Ok(name.to_owned())
    }

    pub fn add_voice(&self, voices: &mut Vec<CustomVoice>, name: &str, settings: Settings) -> Result<(), String> {
        let name = self.validate_name(name, voices, None)?;
        voices.push(CustomVoice { name, settings });
        Ok(())
    }

    pub fn rename_voice(&self, voices: &mut [CustomVoice], old: &str, new: &str) -> Result<(), String> {
        let Some(index) = voices.iter().position(|voice| voice.name == old) else { return Err("Voice no longer exists".into()); };
        let name = self.validate_name(new, voices, Some(old))?;
        voices[index].name = name;
        Ok(())
    }

    pub fn delete_voice(&self, voices: &mut Vec<CustomVoice>, name: &str) -> bool {
        let Some(index) = voices.iter().position(|voice| voice.name == name) else { return false; };
        voices.remove(index);
        true
    }
}

/// Applies explicit command-line choices after loading the saved state.
pub fn apply_startup_overrides(mut state: SavedState, preset: Option<Preset>, input: Option<String>) -> SavedState {
    if let Some(preset) = preset {
        state.settings = preset.settings();
        state.selected_voice = Some(preset.label().to_owned());
    }
    if input.is_some() { state.input = input; }
    state
}

fn builtin_label(name: &str) -> Option<&'static str> {
    Preset::ALL.into_iter().map(Preset::label).find(|label| label.eq_ignore_ascii_case(name))
}

enum Section {
    Voice(String, Settings),
    App { name: String, voice: Option<String>, malformed: bool },
}

fn parse(text: &str) -> (SavedState, Vec<CustomVoice>) {
    let mut state = SavedState::default();
    let mut voices = Vec::new();
    let mut app_choices = Vec::new();
    let mut section = None;
    let mut malformed = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        if line.starts_with('[') && line.ends_with(']') {
            finish_section(&mut section, &mut voices, &mut app_choices);
            if let Some(name) = line.strip_prefix("[voice ").and_then(|rest| rest.strip_suffix(']')).map(str::trim).filter(|name| !name.is_empty()) {
                section = Some(Section::Voice(name.to_owned(), Settings::default()));
            } else if let Some(name) = line.strip_prefix("[app ").and_then(|rest| rest.strip_suffix(']')).map(str::trim).filter(|name| !name.is_empty()) {
                section = Some(Section::App { name: name.to_owned(), voice: None, malformed: false });
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { malformed = true; continue; };
        let (key, value) = (key.trim(), value.trim());
        match section.as_mut() {
            Some(Section::Voice(_, settings)) => set_setting(settings, key, value),
            Some(Section::App { voice, malformed, .. }) => {
                if key == "voice" && voice.is_none() { *voice = nonempty(value); } else { *malformed = true; }
            }
            None => match key {
                "selected_voice" => state.selected_voice = nonempty(value),
                "input" => state.input = nonempty(value),
                "monitor" => if let Some(value) = bool_value(value) { state.monitor = value; },
                _ => set_setting(&mut state.settings, key, value),
            },
        }
    }
    finish_section(&mut section, &mut voices, &mut app_choices);
    if malformed { eprintln!("omashu-voice: ignored malformed settings entries"); }
    if let Some(name) = state.selected_voice.as_deref()
        && builtin_label(name).is_none() && !voices.iter().any(|voice| voice.name == name) {
        state.selected_voice = None;
    }
    for (app, voice) in app_choices {
        let canonical = builtin_label(&voice).map(str::to_owned).or_else(|| {
            voices.iter().find(|custom| custom.name.eq_ignore_ascii_case(&voice)).map(|custom| custom.name.clone())
        });
        if let Some(voice) = canonical { state.app_voices.insert(app, voice); }
    }
    (state, voices)
}

fn finish_section(section: &mut Option<Section>, voices: &mut Vec<CustomVoice>, app_choices: &mut Vec<(String, String)>) {
    match section.take() {
        Some(Section::Voice(name, settings)) => {
            let valid = Store::new(PathBuf::new()).validate_name(&name, voices, None);
            if let Ok(name) = valid { voices.push(CustomVoice { name, settings }); }
        }
        Some(Section::App { name, voice: Some(voice), malformed: false }) => app_choices.push((name, voice)),
        Some(Section::App { .. }) | None => {},
    }
}

fn nonempty(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn bool_value(value: &str) -> Option<bool> {
    match value { "true" => Some(true), "false" => Some(false), _ => None }
}

fn number(value: &str) -> Option<f32> { value.parse::<f32>().ok().filter(|value| value.is_finite()) }

fn set_setting(settings: &mut Settings, key: &str, value: &str) {
    match key {
        "bypass" => if let Some(value) = bool_value(value) { settings.bypass = value; },
        "pitch_semitones" => if let Some(value) = number(value) { settings.pitch_semitones = value.clamp(-12.0, 12.0); },
        "formant_semitones" => if let Some(value) = number(value) { settings.formant_semitones = value.clamp(-12.0, 12.0); },
        "drive" => if let Some(value) = number(value) { settings.drive = value.clamp(0.0, 1.0); },
        "helmet" => if let Some(value) = number(value) { settings.helmet = value.clamp(0.0, 1.0); },
        "robot" => if let Some(value) = number(value) { settings.robot = value.clamp(0.0, 1.0); },
        "low_cut_hz" => if let Some(value) = number(value) { settings.low_cut_hz = value.clamp(20.0, 500.0); },
        "high_cut_hz" => if let Some(value) = number(value) { settings.high_cut_hz = value.clamp(2000.0, 20000.0); },
        "compress" => if let Some(value) = number(value) { settings.compress = value.clamp(0.0, 1.0); },
        "gain_db" => if let Some(value) = number(value) { settings.gain_db = value.clamp(-24.0, 24.0); },
        _ => {}
    }
}

fn serialize(state: &SavedState, voices: &[CustomVoice]) -> String {
    let mut text = String::from("# Omashu Voice settings. You may edit this file while the app is closed.\n");
    write_state(&mut text, state);
    for voice in voices {
        text.push_str(&format!("\n[voice {}]\n", voice.name));
        write_settings(&mut text, &voice.settings);
    }
    for (app, voice) in &state.app_voices {
        text.push_str(&format!("\n[app {app}]\nvoice={voice}\n"));
    }
    text
}

fn write_state(text: &mut String, state: &SavedState) {
    write_settings(text, &state.settings);
    if let Some(name) = &state.selected_voice { text.push_str(&format!("selected_voice={name}\n")); }
    if let Some(input) = &state.input { text.push_str(&format!("input={input}\n")); }
    text.push_str(&format!("monitor={}\n", state.monitor));
}

fn write_settings(text: &mut String, settings: &Settings) {
    text.push_str(&format!("bypass={}\npitch_semitones={}\nformant_semitones={}\ndrive={}\nhelmet={}\nrobot={}\nlow_cut_hz={}\nhigh_cut_hz={}\ncompress={}\ngain_db={}\n", settings.bypass, settings.pitch_semitones, settings.formant_semitones, settings.drive, settings.helmet, settings.robot, settings.low_cut_hz, settings.high_cut_hz, settings.compress, settings.gain_db));
}
