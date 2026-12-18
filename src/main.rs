use std::sync::Arc;

use anyhow::Result;
use clap::{Parser, ValueEnum};

use omashu_voice::app::{App, Persistence};
use omashu_voice::audio::{Config, Engine};
use omashu_voice::config::{apply_startup_overrides, Store};
use omashu_voice::dsp::VoiceChain;
use omashu_voice::dsp::presets::Preset;
use omashu_voice::params::{Meters, Params};
use omashu_voice::theme::{ThemeWatcher, default_palette_path};
use omashu_voice::voice::SAMPLE_RATE;

/// Live voice effects, published as the "Omashu Voice" virtual microphone.
#[derive(Parser, Debug)]
#[command(version)]
struct Args {
    /// PipeWire source `node.name` to capture [default: the system default source].
    #[arg(long)]
    input: Option<String>,
    /// Voice at startup, overriding the saved voice.
    #[arg(long, value_enum)]
    preset: Option<PresetArg>,
    /// omashu_os palette.conf to theme the window from
    /// [default: $XDG_STATE_HOME/omashu_os/theme/current/palette.conf].
    #[arg(long)]
    palette: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum PresetArg {
    Clean,
    Chipmunk,
    Vader,
}

impl From<PresetArg> for Preset {
    fn from(arg: PresetArg) -> Self {
        match arg {
            PresetArg::Clean => Preset::Clean,
            PresetArg::Chipmunk => Preset::Chipmunk,
            PresetArg::Vader => Preset::Vader,
        }
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    let store = Store::default_path().map(Store::new);
    let (restored, custom_voices) = store.as_ref().map_or_else(
        || (Default::default(), vec![]),
        Store::load,
    );
    let state = apply_startup_overrides(restored, args.preset.map(Preset::from), args.input);
    let params = Arc::new(Params::new(state.settings));
    let meters = Arc::new(Meters::default());
    let theme = args.palette.or_else(default_palette_path).map(ThemeWatcher::new);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Omashu Voice")
            .with_app_id("omashu-voice")
            .with_inner_size([560.0, 620.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Omashu Voice",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let config = Config {
                node_name: "omashu-voice".into(),
                description: "Omashu Voice".into(),
                input: state.input.clone(),
                sample_rate: SAMPLE_RATE,
            };
            let preview_processor = Box::new(VoiceChain::new(SAMPLE_RATE as f32));
            let engine = Engine::start(
                config,
                params.clone(),
                meters.clone(),
                Box::new(|| Box::new(VoiceChain::new(SAMPLE_RATE as f32))),
                preview_processor,
                move || ctx.request_repaint(),
            );
            Ok(Box::new(App::new(&cc.egui_ctx, engine, params, meters, Persistence { state, custom_voices, store }, theme)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("GUI failed: {e}"))
}
