//! The GUI: voice presets, effect sliders, input picker, level meters, palette theming.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{RichText, Sense, Stroke, Vec2};

use crate::apps::{self, Action, Voice};
use crate::audio::{Engine, SourceInfo, Status};
use crate::config::{CustomVoice, SavedState, Store};
use crate::dsp::presets::Preset;
use crate::params::{Meters, Params, Settings};
use crate::theme::{Palette, ThemeWatcher};

const THEME_POLL: Duration = Duration::from_secs(1);
/// Meter fall speed, in dB per second.
const METER_FALL_DB_PER_S: f32 = 30.0;
/// Lowest level the meters show.
const METER_FLOOR_DB: f32 = -60.0;
const SAVE_DEBOUNCE: Duration = Duration::from_secs(1);

pub struct Persistence {
    pub state: SavedState,
    pub custom_voices: Vec<CustomVoice>,
    pub store: Option<Store>,
}

pub struct App {
    engine: Engine,
    params: Arc<Params>,
    meters: Arc<Meters>,
    settings: Settings,
    /// Built-in or custom voice the settings came from; `None` for unsaved custom sliders.
    selected_voice: Option<String>,
    custom_voices: Vec<CustomVoice>,
    store: Option<Store>,
    dirty_since: Option<Instant>,
    save_as: Option<String>,
    rename: Option<String>,
    delete_confirm: bool,
    voice_error: Option<String>,
    input: Option<String>,
    monitor: bool,
    app_voices: BTreeMap<String, String>,
    app_routes: BTreeMap<u32, String>,
    record_down: bool,
    input_meter: MeterBallistics,
    output_meter: MeterBallistics,
    theme: Option<ThemeWatcher>,
    palette: Palette,
    last_theme_poll: Instant,
}

impl App {
    pub fn new(
        ctx: &egui::Context,
        engine: Engine,
        params: Arc<Params>,
        meters: Arc<Meters>,
        persistence: Persistence,
        theme: Option<ThemeWatcher>,
    ) -> Self {
        let settings = params.load();
        let selected_voice = persistence.state.selected_voice.clone();
        let mut app = Self {
            engine,
            params,
            meters,
            settings,
            selected_voice,
            custom_voices: persistence.custom_voices,
            store: persistence.store,
            dirty_since: None,
            save_as: None,
            rename: None,
            delete_confirm: false,
            voice_error: None,
            input: persistence.state.input,
            monitor: persistence.state.monitor,
            app_voices: persistence.state.app_voices.clone(),
            app_routes: BTreeMap::new(),
            record_down: false,
            input_meter: MeterBallistics::default(),
            output_meter: MeterBallistics::default(),
            theme,
            palette: Palette::default(),
            last_theme_poll: Instant::now(),
        };
        app.engine.set_monitor(app.monitor);
        app.apply_theme(ctx, true);
        app
    }

    fn apply_theme(&mut self, ctx: &egui::Context, force: bool) {
        let changed = self.theme.as_mut().and_then(ThemeWatcher::poll);
        if let Some(palette) = changed {
            self.palette = palette;
        } else if !force {
            return;
        }
        ctx.set_visuals(self.palette.visuals());
    }

    fn mark_dirty(&mut self) { self.dirty_since = Some(Instant::now()); }

    fn saved_state(&self) -> SavedState {
        SavedState { settings: self.settings, selected_voice: self.selected_voice.clone(), input: self.input.clone(), monitor: self.monitor, app_voices: self.app_voices.clone() }
    }

    fn save_now(&mut self) {
        if let Some(store) = &self.store
            && let Err(error) = store.save(&self.saved_state(), &self.custom_voices)
        {
            eprintln!("omashu-voice: could not save settings: {error}");
        }
        self.dirty_since = None;
    }

    fn select_preset(&mut self, preset: Preset) {
        let bypass = self.settings.bypass;
        self.settings = Settings { bypass, ..preset.settings() };
        self.selected_voice = Some(preset.label().to_owned());
        self.params.store(&self.settings);
        self.mark_dirty();
        if self.engine.preview().has_clip() { self.engine.replay(); }
    }

    fn select_custom_voice(&mut self, voice: &CustomVoice) {
        let bypass = self.settings.bypass;
        self.settings = Settings { bypass, ..voice.settings };
        self.selected_voice = Some(voice.name.clone());
        self.params.store(&self.settings);
        self.mark_dirty();
        if self.engine.preview().has_clip() { self.engine.replay(); }
    }

    fn available_app_voices(&self) -> Vec<Voice> {
        Preset::ALL.into_iter().map(|preset| Voice { name: preset.label().to_owned(), settings: preset.settings() })
            .chain(self.custom_voices.iter().cloned().map(|voice| Voice { name: voice.name, settings: voice.settings }))
            .collect()
    }

    fn sync_apps(&mut self) {
        let streams = self.engine.apps();
        let actions = apps::reconcile(&streams, &self.app_voices, &self.available_app_voices(), &self.app_routes);
        let mut sources = self.engine.voice_sources().into_iter().collect::<BTreeMap<_, _>>();
        for action in actions {
            match action {
                Action::EnsureVoice { name, settings } => {
                    let source = self.engine.ensure_voice(&name, &name, settings);
                    sources.insert(name, source);
                }
                Action::Route { stream_id, voice } => {
                    if let Some(source) = sources.get(&voice) {
                        self.engine.route_app(stream_id, Some(source.clone()));
                        self.app_routes.insert(stream_id, voice);
                    }
                }
                Action::Restore { stream_id } => {
                    self.engine.route_app(stream_id, None);
                    self.app_routes.remove(&stream_id);
                }
                Action::RemoveVoice { name } => {
                    self.engine.remove_voice(&name);
                    sources.remove(&name);
                }
            }
        }
    }

    fn apps_panel(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Apps").strong());
        let streams = self.engine.apps();
        let active_names = streams.iter().map(apps::app_name).collect::<BTreeSet<_>>();
        if streams.is_empty() {
            ui.label("No app is using a microphone right now.");
        } else {
            let voices = self.available_app_voices();
            for stream in &streams {
                let app = apps::app_name(stream);
                let multiple = streams.iter().filter(|other| apps::app_name(other) == app).count() > 1;
                let label = if multiple { stream.media_name.as_ref().map_or(app.clone(), |media| format!("{app} — {media}")) } else { app.clone() };
                let mut choice = self.app_voices.get(&app).cloned();
                ui.horizontal(|ui| {
                    ui.label(label);
                    egui::ComboBox::from_id_salt(("app-voice", stream.id))
                        .selected_text(choice.as_deref().unwrap_or("Real mic (no effect)"))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut choice, None, "Real mic (no effect)");
                            for voice in &voices { ui.selectable_value(&mut choice, Some(voice.name.clone()), &voice.name); }
                        });
                });
                if choice != self.app_voices.get(&app).cloned() {
                    match choice { Some(voice) => { self.app_voices.insert(app, voice); }, None => { self.app_voices.remove(&app); } }
                    self.mark_dirty();
                    self.sync_apps();
                }
            }
        }
        let remembered = self.app_voices.keys().filter(|name| !active_names.contains(*name)).cloned().collect::<Vec<_>>();
        if !remembered.is_empty() {
            ui.collapsing("Remembered apps", |ui| {
                for app in remembered {
                    ui.horizontal(|ui| {
                        ui.label(&app);
                        if ui.small_button("Forget").clicked() { self.app_voices.remove(&app); self.mark_dirty(); }
                    });
                }
            });
        }
    }

    fn sound_check(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Sound check").strong());
        let preview = self.engine.preview();
        let recording = preview.is_recording();
        let playing = preview.is_playing();
        ui.horizontal(|ui| {
            let label = if recording { "Recording…" } else { "Hold to record" };
            // Sensing drags keeps a long press from turning into a cancelled click.
            let button = egui::Button::new(label).min_size(Vec2::new(120.0, 32.0)).sense(Sense::click_and_drag());
            let response = ui.add(button);
            let primary_down = ui.input(|input| input.pointer.primary_down());
            match hold_transition(self.record_down, response.is_pointer_button_down_on(), primary_down) {
                Some(Hold::Start) => {
                    self.record_down = true;
                    self.engine.start_recording();
                }
                Some(Hold::Stop) => {
                    self.record_down = false;
                    self.engine.stop_recording();
                }
                None => {}
            }
            if ui.add_enabled(preview.has_clip(), egui::Button::new("Replay")).clicked() { self.engine.replay(); }
            if ui.add_enabled(recording || playing, egui::Button::new("Stop")).clicked() {
                self.record_down = false;
                self.engine.stop_preview();
            }
        });
        if recording {
            ui.label(format!("Recording… {}", duration_label(preview.recorded_seconds())));
            ui.small(format!("Recording stops and plays automatically at {}.", duration_label(preview.maximum_seconds())));
        } else if playing {
            ui.label("Playing…");
            ui.add(egui::ProgressBar::new(preview.progress()));
        }
        ui.small("Hold to record, release to hear it with the current voice. Pick another voice to hear the same clip again.");
    }

    fn presets(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Voice").strong());
        ui.horizontal_wrapped(|ui| {
            for preset in Preset::ALL {
                let selected = self.selected_voice.as_deref() == Some(preset.label());
                let button = egui::Button::new(RichText::new(preset.label()).size(16.0))
                    .selected(selected)
                    .min_size(Vec2::new(120.0, 40.0));
                if ui.add(button).clicked() {
                    self.select_preset(preset);
                }
            }
            for voice in self.custom_voices.clone() {
                let selected = self.selected_voice.as_deref() == Some(voice.name.as_str());
                if ui.add(egui::Button::new(RichText::new(&voice.name).size(16.0)).selected(selected).min_size(Vec2::new(120.0, 40.0))).clicked() {
                    self.select_custom_voice(&voice);
                }
            }
            if self.selected_voice.is_none() { ui.label(RichText::new("Custom").italics()); }
        });
        self.voice_management(ui);
    }

    fn voice_management(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Save as…").clicked() { self.save_as = Some(String::new()); self.voice_error = None; }
            let selected_custom = self.selected_voice.as_ref().and_then(|name| self.custom_voices.iter().find(|voice| voice.name == *name));
            if let Some(voice) = selected_custom {
                let name = voice.name.clone();
                if voice.settings != self.settings && ui.button("Update").clicked() {
                    if let Some(voice) = self.custom_voices.iter_mut().find(|voice| voice.name == name) { voice.settings = self.settings; }
                    self.engine.update_voice(&name, self.settings);
                    self.mark_dirty();
                }
                if ui.button("Rename").clicked() { self.rename = Some(name); self.voice_error = None; }
                if ui.button("Delete").clicked() { self.delete_confirm = true; }
            }
        });
        if let Some(mut name) = self.save_as.take() {
            let mut save = false;
            let mut cancel = false;
            ui.horizontal(|ui| {
                ui.label("Voice name");
                ui.text_edit_singleline(&mut name);
                save = ui.button("Save").clicked();
                cancel = ui.button("Cancel").clicked();
            });
            if save {
                let result = self.store.as_ref().map_or_else(|| Err("Settings storage is unavailable".into()), |store| store.add_voice(&mut self.custom_voices, &name, self.settings));
                match result { Ok(()) => { self.selected_voice = self.custom_voices.last().map(|voice| voice.name.clone()); self.mark_dirty(); }, Err(error) => { self.voice_error = Some(error); self.save_as = Some(name); } }
            } else if !cancel { self.save_as = Some(name); } else { self.voice_error = None; }
        }
        if let Some(mut new_name) = self.rename.take() {
            let mut save = false;
            let mut cancel = false;
            ui.horizontal(|ui| {
                ui.label("New name");
                ui.text_edit_singleline(&mut new_name);
                save = ui.button("Save rename").clicked();
                cancel = ui.button("Cancel").clicked();
            });
            if save {
                let original = self.selected_voice.clone().unwrap_or_default();
                let result = self.store.as_ref().map_or_else(|| Err("Settings storage is unavailable".into()), |store| store.rename_voice(&mut self.custom_voices, &original, &new_name));
                match result { Ok(()) => {
                    let renamed = new_name.trim().to_owned();
                    for voice in self.app_voices.values_mut() { if *voice == original { *voice = renamed.clone(); } }
                    self.selected_voice = Some(renamed);
                    self.sync_apps();
                    self.mark_dirty();
                }, Err(error) => { self.voice_error = Some(error); self.rename = Some(new_name); } }
            } else if !cancel { self.rename = Some(new_name); } else { self.voice_error = None; }
        }
        if self.delete_confirm {
            ui.horizontal(|ui| {
                ui.label("Delete this voice?");
                if ui.button("Delete").clicked() {
                    if let Some(name) = self.selected_voice.clone()
                        && let Some(store) = &self.store
                    {
                        store.delete_voice(&mut self.custom_voices, &name);
                        self.app_voices.retain(|_, voice| voice != &name);
                        self.sync_apps();
                        self.mark_dirty();
                    }
                    self.selected_voice = None;
                    self.delete_confirm = false;
                }
                if ui.button("Cancel").clicked() { self.delete_confirm = false; }
            });
        }
        if let Some(error) = &self.voice_error { ui.colored_label(self.palette.urgent, error); }
    }

    fn sliders(&mut self, ui: &mut egui::Ui) {
        let before = self.settings;
        let s = &mut self.settings;
        ui.spacing_mut().slider_width = (ui.available_width() - 180.0).max(120.0);
        egui::Grid::new("sliders").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            row(ui, "Pitch", egui::Slider::new(&mut s.pitch_semitones, -12.0..=12.0).step_by(0.5).suffix(" st"));
            row(ui, "Formants", egui::Slider::new(&mut s.formant_semitones, -12.0..=12.0).step_by(0.5).suffix(" st"));
            row(ui, "Drive", egui::Slider::new(&mut s.drive, 0.0..=1.0));
            row(ui, "Helmet", egui::Slider::new(&mut s.helmet, 0.0..=1.0));
            row(ui, "Robot", egui::Slider::new(&mut s.robot, 0.0..=1.0));
            row(ui, "Low cut", egui::Slider::new(&mut s.low_cut_hz, 20.0..=500.0).logarithmic(true).suffix(" Hz"));
            row(ui, "High cut", egui::Slider::new(&mut s.high_cut_hz, 2000.0..=20000.0).logarithmic(true).suffix(" Hz"));
            row(ui, "Compress", egui::Slider::new(&mut s.compress, 0.0..=1.0));
            row(ui, "Gain", egui::Slider::new(&mut s.gain_db, -24.0..=24.0).step_by(0.5).suffix(" dB"));
        });
        if self.settings != before {
            if self.settings.bypass == before.bypass {
                self.selected_voice = None;
            }
            self.params.store(&self.settings);
            self.mark_dirty();
        }
    }

    fn routing(&mut self, ui: &mut egui::Ui) {
        let sources = self.engine.sources();
        let selected_text = source_label(&sources, self.input.as_deref());
        let mut choice = self.input.clone();
        ui.horizontal(|ui| {
            ui.label("Input");
            egui::ComboBox::from_id_salt("input")
                .selected_text(selected_text)
                .width((ui.available_width() - 8.0).max(160.0))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut choice, None, "System default");
                    for source in &sources {
                        ui.selectable_value(&mut choice, Some(source.name.clone()), &source.description);
                    }
                });
        });
        if choice != self.input {
            self.input = choice.clone();
            self.engine.select_input(choice);
            self.mark_dirty();
        }
        ui.horizontal(|ui| {
            let mut bypass = self.settings.bypass;
            if ui.toggle_value(&mut bypass, "Bypass").changed() {
                self.settings.bypass = bypass;
                self.params.store(&self.settings);
                self.mark_dirty();
            }
            if ui.toggle_value(&mut self.monitor, "Monitor").changed() {
                self.engine.set_monitor(self.monitor);
                self.mark_dirty();
            }
            if self.monitor {
                ui.small("Use headphones to avoid feedback.");
            }
        });
    }

    fn levels(&mut self, ui: &mut egui::Ui) {
        let now = Instant::now();
        let input = self.input_meter.update(self.meters.input_peak.load(), now);
        let output = self.output_meter.update(self.meters.output_peak.load(), now);
        meter(ui, "In", input, &self.palette);
        meter(ui, "Out", output, &self.palette);
        let pitch = self.meters.pitch_hz.load();
        let text = note_name(pitch).map_or_else(|| "Pitch: –".to_owned(), |note| format!("Pitch: {pitch:.0} Hz ({note})"));
        ui.label(text);
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        match self.engine.status() {
            Status::Starting => {
                ui.label("Virtual microphone: starting…");
            }
            Status::Running => {
                ui.label("Virtual microphone: \"Omashu Voice\" is ready. Select it as the input in other apps.");
            }
            Status::Error(error) => {
                ui.colored_label(self.palette.urgent, format!("Virtual microphone: {error}"));
            }
        }
        ui.horizontal(|ui| {
            ui.small(format!("Theme: {}", self.palette.name));
            if ui.small_button("Reload theme").clicked()
                && let Some(theme) = &mut self.theme
            {
                theme.reload();
            }
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.last_theme_poll.elapsed() >= THEME_POLL {
            self.last_theme_poll = Instant::now();
            self.apply_theme(&ctx, false);
        }
        // Meters animate while audio runs; the engine also requests repaints on changes.
        ctx.request_repaint_after(Duration::from_millis(33));
        self.sync_apps();
        if self.dirty_since.is_some_and(|when| when.elapsed() >= SAVE_DEBOUNCE) { self.save_now(); }
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("Omashu Voice");
            ui.add_space(8.0);
            self.presets(ui);
            ui.add_space(12.0);
            self.sound_check(ui);
            ui.add_space(12.0);
            self.sliders(ui);
            ui.add_space(12.0);
            ui.separator();
            self.routing(ui);
            ui.add_space(12.0);
            ui.separator();
            self.apps_panel(ui);
            ui.add_space(8.0);
            self.levels(ui);
            ui.add_space(8.0);
            ui.separator();
            self.footer(ui);
        });
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if self.dirty_since.is_some() { self.save_now(); }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    Start,
    Stop,
}

/// Hold-to-record: start when a press begins on the button, stop when the primary button is
/// released anywhere. Long presses and leaving the button while held keep recording.
pub fn hold_transition(holding: bool, pressed_on_button: bool, primary_down: bool) -> Option<Hold> {
    match (holding, pressed_on_button, primary_down) {
        (false, true, true) => Some(Hold::Start),
        (true, _, false) => Some(Hold::Stop),
        _ => None,
    }
}

fn duration_label(seconds: f32) -> String {
    let seconds = seconds.floor().max(0.0) as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn row(ui: &mut egui::Ui, label: &str, slider: egui::Slider<'_>) {
    ui.label(label);
    ui.add(slider);
    ui.end_row();
}

fn source_label(sources: &[SourceInfo], selected: Option<&str>) -> String {
    match selected {
        None => "System default".to_owned(),
        Some(name) => sources
            .iter()
            .find(|source| source.name == name)
            .map_or_else(|| format!("{name} (unavailable)"), |source| source.description.clone()),
    }
}

fn meter(ui: &mut egui::Ui, label: &str, level_db: f32, palette: &Palette) {
    ui.horizontal(|ui| {
        ui.add_sized([32.0, 16.0], egui::Label::new(label));
        let width = ui.available_width().max(60.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 12.0), Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, 3.0, palette.surface);
        let fraction = meter_fraction(level_db);
        if fraction > 0.0 {
            let mut fill = rect;
            fill.set_width(rect.width() * fraction);
            let color = if level_db > -3.0 { palette.urgent } else { palette.accent };
            painter.rect_filled(fill, 3.0, color);
        }
        painter.rect_stroke(rect, 3.0, Stroke::new(1.0, palette.border), egui::StrokeKind::Inside);
    });
}

/// Converts a linear peak to dBFS, floored at the meter floor.
pub fn peak_to_db(peak: f32) -> f32 {
    if !peak.is_finite() || peak <= 0.0 {
        return METER_FLOOR_DB;
    }
    (20.0 * peak.log10()).clamp(METER_FLOOR_DB, 0.0)
}

/// Position of a dB level on the meter, 0..=1.
pub fn meter_fraction(level_db: f32) -> f32 {
    ((level_db - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0)
}

/// Peak meter that jumps up instantly and falls at a fixed rate, so short peaks stay visible.
#[derive(Debug, Default)]
pub struct MeterBallistics {
    level_db: Option<f32>,
    last: Option<Instant>,
}

impl MeterBallistics {
    pub fn update(&mut self, peak: f32, now: Instant) -> f32 {
        let target = peak_to_db(peak);
        let elapsed = self.last.map_or(0.0, |last| now.duration_since(last).as_secs_f32());
        self.last = Some(now);
        let fallen = self.level_db.map_or(METER_FLOOR_DB, |level| level - METER_FALL_DB_PER_S * elapsed);
        let level = target.max(fallen).max(METER_FLOOR_DB);
        self.level_db = Some(level);
        level
    }
}

/// Nearest note name for a frequency, e.g. 440 Hz -> "A4". `None` for 0 or invalid input.
pub fn note_name(hz: f32) -> Option<String> {
    const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    if !hz.is_finite() || hz <= 0.0 {
        return None;
    }
    let midi = (69.0 + 12.0 * (hz / 440.0).log2()).round() as i32;
    let name = NAMES[midi.rem_euclid(12) as usize];
    Some(format!("{name}{}", midi.div_euclid(12) - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_name_maps_frequencies_to_the_nearest_note() {
        assert_eq!(note_name(440.0).as_deref(), Some("A4"));
        assert_eq!(note_name(261.63).as_deref(), Some("C4"));
        assert_eq!(note_name(110.0).as_deref(), Some("A2"));
        assert_eq!(note_name(450.0).as_deref(), Some("A4"));
        assert_eq!(note_name(0.0), None);
        assert_eq!(note_name(f32::NAN), None);
    }

    #[test]
    fn peak_to_db_floors_silence_and_caps_at_zero() {
        assert_eq!(peak_to_db(0.0), METER_FLOOR_DB);
        assert_eq!(peak_to_db(f32::NAN), METER_FLOOR_DB);
        assert!((peak_to_db(0.5) - -6.0206).abs() < 0.01);
        assert_eq!(peak_to_db(2.0), 0.0);
        assert_eq!(meter_fraction(METER_FLOOR_DB), 0.0);
        assert_eq!(meter_fraction(0.0), 1.0);
        assert!((meter_fraction(-30.0) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn meter_jumps_up_and_falls_at_a_fixed_rate() {
        let mut meter = MeterBallistics::default();
        let start = Instant::now();
        assert!((meter.update(1.0, start) - 0.0).abs() < 1e-6);
        let later = meter.update(0.0, start + Duration::from_millis(500));
        assert!((later - -15.0).abs() < 0.01, "fell to {later}");
        let peak = meter.update(0.5, start + Duration::from_millis(600));
        assert!((peak - -6.02).abs() < 0.01, "a new peak jumps up: {peak}");
    }

    #[test]
    fn source_label_names_default_known_and_missing_sources() {
        let sources = [SourceInfo { name: "alsa_input.yeti".into(), description: "Yeti Nano".into() }];
        assert_eq!(source_label(&sources, None), "System default");
        assert_eq!(source_label(&sources, Some("alsa_input.yeti")), "Yeti Nano");
        assert_eq!(source_label(&sources, Some("gone")), "gone (unavailable)");
    }
}

#[cfg(test)]
mod hold_tests {
    use super::*;

    #[test]
    fn recording_starts_on_press_and_stops_only_on_release() {
        // Press on the button starts.
        assert_eq!(hold_transition(false, true, true), Some(Hold::Start));
        // Held longer than a click (egui then reports a drag): still recording.
        assert_eq!(hold_transition(true, false, true), None);
        // Pointer dragged off the button while held: still recording.
        assert_eq!(hold_transition(true, false, true), None);
        // Released anywhere: stop.
        assert_eq!(hold_transition(true, false, false), Some(Hold::Stop));
        // Mouse held elsewhere then moved over the button: no start.
        assert_eq!(hold_transition(false, false, true), None);
        assert_eq!(hold_transition(false, false, false), None);
    }
}
