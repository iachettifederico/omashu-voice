//! Named voices: each preset is a recipe of `Settings` over the same building blocks.

use crate::params::Settings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Clean,
    Chipmunk,
    Vader,
}

impl Preset {
    pub const ALL: [Preset; 3] = [Preset::Clean, Preset::Chipmunk, Preset::Vader];

    pub fn label(self) -> &'static str {
        match self {
            Preset::Clean => "Clean",
            Preset::Chipmunk => "Chipmunk",
            Preset::Vader => "Darth Vader",
        }
    }

    pub fn settings(self) -> Settings {
        let _ = self;
        todo!("T2")
    }
}
