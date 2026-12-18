use std::fs;
use std::collections::BTreeMap;
use std::path::PathBuf;

use omashu_voice::config::{apply_startup_overrides, CustomVoice, SavedState, Store};
use omashu_voice::dsp::presets::Preset;
use omashu_voice::params::Settings;

struct TempDir(PathBuf);

impl TempDir {
    fn join(&self, path: &str) -> PathBuf { self.0.join(path) }
}

impl Drop for TempDir {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

fn temp_dir(tag: &str) -> TempDir {
    let dir = std::env::temp_dir().join(format!("omashu-voice-config-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    TempDir(dir)
}

fn detailed_settings() -> Settings {
    Settings { bypass: true, pitch_semitones: -4.5, formant_semitones: 3.0, drive: 0.25, helmet: 0.5, robot: 0.75, low_cut_hz: 90.0, high_cut_hz: 6_000.0, compress: 0.7, gain_db: -3.0 }
}

#[test]
fn store_round_trips_every_saved_field_and_custom_voices() {
    let dir = temp_dir("round-trip");
    let store = Store::new(dir.join("settings.conf"));
    let state = SavedState {
        settings: detailed_settings(),
        selected_voice: Some("My Vader".into()),
        input: Some("alsa_input.yeti".into()),
        monitor: true,
        app_voices: BTreeMap::new(),
    };
    let voices = vec![
        CustomVoice { name: "My Vader".into(), settings: detailed_settings() },
        CustomVoice { name: "Bright".into(), settings: Settings { robot: 0.2, ..Settings::default() } },
    ];
    store.save(&state, &voices).unwrap();
    assert_eq!(store.load(), (state, voices));
}

#[test]
fn missing_and_corrupt_files_are_safe_and_clamp_values() {
    let dir = temp_dir("invalid");
    let store = Store::new(dir.join("settings.conf"));
    assert_eq!(store.load(), (SavedState::default(), vec![]));
    fs::write(store.path(), "garbage\npitch_semitones=wat\nrobot=9\nlow_cut_hz=-1\nselected_voice=  Saved  \n[voice Saved]\ngain_db=100\nunknown=value\n").unwrap();
    let (state, voices) = store.load();
    assert_eq!(state.settings.robot, 1.0);
    assert_eq!(state.settings.low_cut_hz, 20.0);
    assert_eq!(state.selected_voice.as_deref(), Some("Saved"));
    assert_eq!(voices, vec![CustomVoice { name: "Saved".into(), settings: Settings { gain_db: 24.0, ..Settings::default() } }]);
}

#[test]
fn save_is_atomic_and_replaces_previous_content() {
    let dir = temp_dir("atomic");
    let store = Store::new(dir.join("nested/settings.conf"));
    store.save(&SavedState::default(), &[]).unwrap();
    assert!(!store.path().with_extension("conf.tmp").exists());
    let changed = SavedState { monitor: true, ..SavedState::default() };
    store.save(&changed, &[]).unwrap();
    assert_eq!(store.load().0, changed);
}

#[test]
fn names_are_validated_and_mutations_preserve_the_store() {
    let dir = temp_dir("names");
    let store = Store::new(dir.join("settings.conf"));
    let mut voices = vec![CustomVoice { name: "Mine".into(), settings: Settings::default() }];
    assert_eq!(store.validate_name("   ", &voices, None), Err("Voice name cannot be empty".into()));
    assert_eq!(store.validate_name(&"x".repeat(41), &voices, None), Err("Voice name must be at most 40 characters".into()));
    assert_eq!(store.validate_name("clean", &voices, None), Err("A voice named Clean already exists".into()));
    assert_eq!(store.validate_name("mine", &voices, None), Err("A voice named Mine already exists".into()));
    assert_eq!(store.add_voice(&mut voices, "  Bright  ", detailed_settings()), Ok(()));
    assert_eq!(voices[1].name, "Bright");
    let before = voices.clone();
    assert_eq!(store.rename_voice(&mut voices, "Mine", "bright"), Err("A voice named Bright already exists".into()));
    assert_eq!(voices, before);
    assert!(store.delete_voice(&mut voices, "Mine"));
    assert_eq!(voices.len(), 1);
}

#[test]
fn app_choices_round_trip_names_with_spaces_and_brackets() {
    let dir = temp_dir("app-choices");
    let store = Store::new(dir.join("settings.conf"));
    let state = SavedState {
        app_voices: BTreeMap::from([
            ("Firefox [work profile]".into(), "Darth Vader".into()),
            ("My App".into(), "Bright".into()),
        ]),
        ..SavedState::default()
    };
    let voices = vec![CustomVoice { name: "Bright".into(), settings: Settings::default() }];
    store.save(&state, &voices).unwrap();
    assert_eq!(store.load(), (state, voices));
}

#[test]
fn corrupt_app_sections_are_ignored_and_forgetting_removes_only_that_app() {
    let dir = temp_dir("app-corrupt");
    let store = Store::new(dir.join("settings.conf"));
    fs::write(store.path(), "[app Valid App]\nvoice=Clean\n[app Missing Voice]\nignored=true\n[app Unknown Voice]\nvoice=Gone\n[app Other]\nvoice=Chipmunk\n").unwrap();
    let (mut state, voices) = store.load();
    assert!(voices.is_empty());
    assert_eq!(state.app_voices, BTreeMap::from([("Valid App".into(), "Clean".into()), ("Other".into(), "Chipmunk".into())]));
    state.app_voices.remove("Valid App");
    store.save(&state, &voices).unwrap();
    assert_eq!(store.load().0.app_voices, BTreeMap::from([("Other".into(), "Chipmunk".into())]));
}

#[test]
fn accepted_builtin_app_choice_is_actually_routable() {
    use omashu_voice::{apps::{self, Action, Voice}, audio::AppStream};
    let dir = temp_dir("app-builtin-case");
    let store = Store::new(dir.join("settings.conf"));
    fs::write(store.path(), "[app Browser]\nvoice=clean\n").unwrap();
    let before = fs::read(store.path()).unwrap();
    let (state, _) = store.load();
    assert_eq!(fs::read(store.path()).unwrap(), before);
    assert!(state.app_voices.contains_key("Browser"));
    let streams = [AppStream { id: 7, node_name: "browser-input".into(), application_name: Some("Browser".into()), media_name: None, process_id: None }];
    let voices = Preset::ALL.map(|preset| Voice { name: preset.label().into(), settings: preset.settings() });
    let actions = apps::reconcile(&streams, &state.app_voices, &voices, &BTreeMap::new());
    assert!(actions.iter().any(|action| matches!(action, Action::Route { stream_id: 7, voice } if voice == "Clean")));
}

#[test]
fn explicit_cli_values_override_restored_startup_values() {
    let restored = SavedState { settings: detailed_settings(), selected_voice: Some("My Vader".into()), input: Some("saved-input".into()), monitor: true, app_voices: BTreeMap::new() };
    let effective = apply_startup_overrides(restored.clone(), Some(Preset::Chipmunk), Some("cli-input".into()));
    assert_eq!(effective.settings, Preset::Chipmunk.settings());
    assert_eq!(effective.selected_voice.as_deref(), Some("Chipmunk"));
    assert_eq!(effective.input.as_deref(), Some("cli-input"));
    assert!(effective.monitor);
    assert_eq!(apply_startup_overrides(restored.clone(), None, None), restored);
}
