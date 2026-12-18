//! Named voices: each preset is a recipe of `Settings` over the same building blocks.

use crate::params::Settings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset { Clean, Chipmunk, Vader }

impl Preset {
    pub const ALL: [Preset; 3] = [Preset::Clean, Preset::Chipmunk, Preset::Vader];
    pub fn label(self) -> &'static str { match self { Preset::Clean => "Clean", Preset::Chipmunk => "Chipmunk", Preset::Vader => "Darth Vader" } }
    pub fn settings(self) -> Settings {
        match self {
            Self::Clean => Settings::default(),
            Self::Chipmunk => Settings { pitch_semitones: 9.0, formant_semitones: 7.0, low_cut_hz: 150.0, ..Settings::default() },
            Self::Vader => Settings { pitch_semitones: -4.0, formant_semitones: -4.0, drive: 0.3, helmet: 0.5, low_cut_hz: 70.0, high_cut_hz: 5_000.0, compress: 0.6, ..Settings::default() },
        }
    }
}
