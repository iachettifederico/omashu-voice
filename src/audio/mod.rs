//! PipeWire I/O: captures the selected source, runs `VoiceChain`, and publishes the result
//! as the "Omashu Voice" virtual microphone (plus an optional headphone monitor).

use std::sync::Arc;

use crate::params::{Meters, Params};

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
    pub sample_rate: u32,
}

/// Owns the PipeWire thread. Dropping it tears the virtual microphone down.
pub struct Engine {
    // Filled in by the PipeWire implementation.
}

impl Engine {
    /// Starts the PipeWire thread. `on_update` is called (from any thread) when sources,
    /// status or meters change so the GUI can repaint.
    pub fn start(
        config: Config,
        params: Arc<Params>,
        meters: Arc<Meters>,
        on_update: impl Fn() + Send + 'static,
    ) -> Self {
        let _ = (config, params, meters, on_update);
        todo!("T3")
    }

    pub fn status(&self) -> Status {
        todo!("T3")
    }

    /// Audio sources currently available, excluding Omashu Voice itself.
    pub fn sources(&self) -> Vec<SourceInfo> {
        todo!("T3")
    }

    /// Switches the captured source; `None` follows the default source.
    pub fn select_input(&self, name: Option<String>) {
        let _ = name;
        todo!("T3")
    }

    /// Plays the processed voice to the default output so the user can hear it.
    pub fn set_monitor(&self, enabled: bool) {
        let _ = enabled;
        todo!("T3")
    }
}
