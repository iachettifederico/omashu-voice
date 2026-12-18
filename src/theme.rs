//! omashu_os palette theming.
//!
//! omashu_os describes each theme preset in a `palette.conf` (`key=value`, `#` comments,
//! `#rrggbb` colors). The active preset is the directory the
//! `~/.local/state/omashu_os/theme/current` symlink points to. This module reads that
//! palette, maps it to egui visuals, and notices when the user switches presets.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use egui::Color32;

/// The palette keys the app uses, with dark fallbacks for missing keys.
#[derive(Debug, Clone, PartialEq)]
pub struct Palette {
    pub name: String,
    pub dark: bool,
    pub bg: Color32,
    pub fg: Color32,
    pub surface: Color32,
    pub accent: Color32,
    pub selection_bg: Color32,
    pub selection_fg: Color32,
    pub border: Color32,
    pub urgent: Color32,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            name: "Fallback".into(),
            dark: true,
            bg: Color32::from_rgb(0x1e, 0x1e, 0x2e),
            fg: Color32::from_rgb(0xcd, 0xd6, 0xf4),
            surface: Color32::from_rgb(0x31, 0x32, 0x44),
            accent: Color32::from_rgb(0x89, 0xb4, 0xfa),
            selection_bg: Color32::from_rgb(0x45, 0x47, 0x5a),
            selection_fg: Color32::from_rgb(0xcd, 0xd6, 0xf4),
            border: Color32::from_rgb(0x45, 0x47, 0x5a),
            urgent: Color32::from_rgb(0xf3, 0x8b, 0xa8),
        }
    }
}

/// Parses `#rrggbb` (the `#` is optional).
pub fn parse_hex(value: &str) -> Option<Color32> {
    let hex = value.trim().strip_prefix('#').unwrap_or(value.trim());
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let channel = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some(Color32::from_rgb(channel(0)?, channel(2)?, channel(4)?))
}

impl Palette {
    /// Parses `palette.conf` text. Unknown keys are ignored; missing or invalid colors keep
    /// the fallback value.
    pub fn parse(text: &str) -> Self {
        let values: HashMap<&str, &str> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.trim(), value.trim()))
            .collect();

        let mut palette = Self::default();
        if let Some(name) = values.get("name") {
            palette.name = (*name).to_string();
        }
        if let Some(mode) = values.get("mode") {
            palette.dark = *mode != "light";
        }
        let colors: [(&str, &mut Color32); 8] = [
            ("bg", &mut palette.bg),
            ("fg", &mut palette.fg),
            ("surface", &mut palette.surface),
            ("accent", &mut palette.accent),
            ("selection_bg", &mut palette.selection_bg),
            ("selection_fg", &mut palette.selection_fg),
            ("focused_border", &mut palette.border),
            ("urgent_border", &mut palette.urgent),
        ];
        for (key, slot) in colors {
            if let Some(color) = values.get(key).and_then(|v| parse_hex(v)) {
                *slot = color;
            }
        }
        palette
    }

    /// egui visuals that follow this palette.
    pub fn visuals(&self) -> egui::Visuals {
        let mut v = if self.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
        v.override_text_color = Some(self.fg);
        v.panel_fill = self.bg;
        v.window_fill = self.bg;
        v.window_stroke = egui::Stroke::new(1.0, self.border);
        v.extreme_bg_color = self.surface;
        v.faint_bg_color = self.surface;
        v.hyperlink_color = self.accent;
        v.error_fg_color = self.urgent;
        v.selection.bg_fill = self.accent;
        v.selection.stroke = egui::Stroke::new(1.0, self.bg);

        let w = &mut v.widgets;
        w.noninteractive.bg_fill = self.bg;
        w.noninteractive.weak_bg_fill = self.bg;
        w.noninteractive.bg_stroke = egui::Stroke::new(1.0, self.surface);
        w.noninteractive.fg_stroke = egui::Stroke::new(1.0, self.fg);
        for state in [&mut w.inactive, &mut w.hovered, &mut w.open] {
            state.bg_fill = self.surface;
            state.weak_bg_fill = self.surface;
            state.fg_stroke = egui::Stroke::new(1.0, self.fg);
        }
        w.hovered.bg_stroke = egui::Stroke::new(1.0, self.accent);
        w.active.bg_fill = self.accent;
        w.active.weak_bg_fill = self.accent;
        w.active.bg_stroke = egui::Stroke::new(1.0, self.accent);
        w.active.fg_stroke = egui::Stroke::new(1.0, self.bg);
        v
    }
}

/// Default location of the active palette: `$XDG_STATE_HOME/omashu_os/theme/current/palette.conf`,
/// falling back to `~/.local/state`.
pub fn default_palette_path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".local/state")))?;
    Some(state.join("omashu_os/theme/current/palette.conf"))
}

/// Watches a palette file, including the preset symlink in its path, for changes.
pub struct ThemeWatcher {
    path: PathBuf,
    seen: Option<(PathBuf, SystemTime)>,
}

impl ThemeWatcher {
    pub fn new(path: PathBuf) -> Self {
        Self { path, seen: None }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Forgets the last observed palette so the next poll reloads it.
    pub fn reload(&mut self) {
        self.seen = None;
    }

    /// Returns the palette the first time it is called and whenever the resolved file
    /// (a preset switch) or its modification time changed since the last call.
    /// Returns `None` when nothing changed or the file can't be read.
    pub fn poll(&mut self) -> Option<Palette> {
        let resolved = std::fs::canonicalize(&self.path).ok()?;
        let modified = std::fs::metadata(&resolved).and_then(|m| m.modified()).ok()?;
        let state = (resolved, modified);
        if self.seen.as_ref() == Some(&state) {
            return None;
        }
        let text = std::fs::read_to_string(&state.0).ok()?;
        self.seen = Some(state);
        Some(Palette::parse(&text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
# Palette source for the test preset.
name=Test Preset
mode=light
accent=#112233

bg=#fafafa
fg=#101010
surface=#e0e0e0
selection_bg=#abcdef
selection_fg=#000000
focused_border=#ff0000
urgent_border=#00ff00
ansi0=#45475a
";

    #[test]
    fn parse_hex_accepts_with_and_without_hash() {
        assert_eq!(parse_hex("#89b4fa"), Some(Color32::from_rgb(0x89, 0xb4, 0xfa)));
        assert_eq!(parse_hex("89B4FA"), Some(Color32::from_rgb(0x89, 0xb4, 0xfa)));
    }

    #[test]
    fn parse_hex_rejects_bad_values() {
        assert_eq!(parse_hex("#89b4f"), None);
        assert_eq!(parse_hex("#zzzzzz"), None);
        assert_eq!(parse_hex(""), None);
    }

    #[test]
    fn parse_reads_the_palette_keys() {
        let p = Palette::parse(SAMPLE);
        assert_eq!(p.name, "Test Preset");
        assert!(!p.dark);
        assert_eq!(p.accent, Color32::from_rgb(0x11, 0x22, 0x33));
        assert_eq!(p.bg, Color32::from_rgb(0xfa, 0xfa, 0xfa));
        assert_eq!(p.fg, Color32::from_rgb(0x10, 0x10, 0x10));
        assert_eq!(p.surface, Color32::from_rgb(0xe0, 0xe0, 0xe0));
        assert_eq!(p.selection_bg, Color32::from_rgb(0xab, 0xcd, 0xef));
        assert_eq!(p.selection_fg, Color32::from_rgb(0, 0, 0));
        assert_eq!(p.border, Color32::from_rgb(0xff, 0, 0));
        assert_eq!(p.urgent, Color32::from_rgb(0, 0xff, 0));
    }

    #[test]
    fn parse_keeps_fallbacks_for_missing_or_invalid_keys() {
        let p = Palette::parse("accent=not-a-color\n# bg=#ffffff\n");
        let fallback = Palette::default();
        assert_eq!(p.accent, fallback.accent);
        assert_eq!(p.bg, fallback.bg);
        assert!(p.dark);
    }

    #[test]
    fn visuals_follow_the_palette() {
        let p = Palette::parse(SAMPLE);
        let v = p.visuals();
        assert!(!v.dark_mode);
        assert_eq!(v.panel_fill, p.bg);
        assert_eq!(v.window_fill, p.bg);
        assert_eq!(v.override_text_color, Some(p.fg));
        assert_eq!(v.selection.bg_fill, p.accent);
        assert_eq!(v.widgets.inactive.bg_fill, p.surface);
        assert_eq!(v.widgets.active.bg_fill, p.accent);
    }

    /// Builds `<dir>/presets/<name>/palette.conf` files and a `<dir>/current` symlink.
    fn preset(dir: &Path, name: &str, accent: &str) -> PathBuf {
        let preset = dir.join("presets").join(name);
        std::fs::create_dir_all(&preset).unwrap();
        std::fs::write(preset.join("palette.conf"), format!("name={name}\naccent={accent}\n")).unwrap();
        preset
    }

    fn point_current_at(dir: &Path, preset: &Path) {
        let link = dir.join("current");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(preset, &link).unwrap();
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("omashu-voice-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn watcher_reports_first_load_then_only_preset_switches() {
        let dir = temp_dir("watch");
        let a = preset(&dir, "alpha", "#111111");
        let b = preset(&dir, "beta", "#222222");
        point_current_at(&dir, &a);

        let mut watcher = ThemeWatcher::new(dir.join("current/palette.conf"));
        assert_eq!(watcher.poll().map(|p| p.name), Some("alpha".into()));
        assert_eq!(watcher.poll(), None);

        point_current_at(&dir, &b);
        let switched = watcher.poll().expect("preset switch is reported");
        assert_eq!(switched.name, "beta");
        assert_eq!(switched.accent, Color32::from_rgb(0x22, 0x22, 0x22));
        assert_eq!(watcher.poll(), None);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn watcher_returns_none_for_a_missing_palette() {
        let dir = temp_dir("missing");
        let mut watcher = ThemeWatcher::new(dir.join("current/palette.conf"));
        assert_eq!(watcher.poll(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
