# Omashu Voice

Live voice effects for your microphone, published as a virtual microphone.
Omashu Voice captures a PipeWire audio source (your mic), runs it through a voice
effect chain, and exposes the result as a new input device named **Omashu Voice**.
Select it in Discord, Meet, OBS, or a browser like any other microphone.

- **Voices:** Clean, Chipmunk, and Darth Vader presets, each a recipe over the same blocks.
- **Pitch and formants, independently:** a YIN pitch detector drives a TD-PSOLA shifter,
  so the note you speak and the apparent size of your head move separately.
- **Effects:** low/high cut, drive, metallic "helmet" resonance, compressor, gain.
- **No kernel module:** the virtual microphone is a PipeWire node
  (`media.class = Audio/Source`) that exists while the app runs.
- Themed from the omashu_os palette, with live reload.

Requirements: Linux with PipeWire (and WirePlumber or another session manager).

## Install on NixOS

The flake provides the application and a NixOS module. The following recipe is
self-contained for a NixOS flake configuration.

0. **Binary cache (recommended).** CI pushes every build of `main` to Cachix, so the
   app downloads in seconds instead of compiling for about 6 minutes. Add the cache to
   the NixOS configuration, then rebuild once so the setting is active before the
   app is installed:

   ```nix
   nix.settings = {
     substituters = [ "https://omashu-voice.cachix.org" ];
     trusted-public-keys = [
       "omashu-voice.cachix.org-1:yFdY61JDTJzSkxaZag49ldqx7V9UcHoXXeYb7DmQjoE="
     ];
   };
   ```

   NixOS merges these lists with the defaults (cache.nixos.org stays enabled). Use
   `extra-substituters` / `extra-trusted-public-keys` instead if the configuration
   already sets `substituters` with `lib.mkForce`.

1. Add this input to the `inputs` set in your system flake:

   ```nix
   omashu-voice.url = "github:iachettifederico/omashu-voice";
   ```

   Do **not** add `inputs.nixpkgs.follows = "nixpkgs"` to this input. The cache only
   has builds made with this repository's pinned nixpkgs; following the system nixpkgs
   changes the build hash, so the app would be compiled locally. (Following works, it
   is just slower.)

2. Import the module and enable it in the NixOS configuration. For example, if the
   configuration is defined inline in `flake.nix`:

   ```nix
   nixosConfigurations.hostname = nixpkgs.lib.nixosSystem {
     system = "x86_64-linux";
     specialArgs = { inherit inputs; };
     modules = [
       inputs.omashu-voice.nixosModules.default
       ({ ... }: {
         programs.omashu-voice = {
           enable = true;
           # package = pkgs.omashu-voice; # optional package override
         };
       })
       # ... the rest of the configuration
     ];
   };
   ```

   `programs.omashu-voice.enable` installs the package (command and desktop entry).
   It requires `services.pipewire.enable = true;`; evaluation fails with a clear
   message otherwise. No groups, kernel modules, or reboot are needed.

3. Rebuild and switch to the configuration (replace `hostname` and the flake path):

   ```sh
   sudo nixos-rebuild switch --flake /path/to/config#hostname
   ```

4. Verify the command, the GUI, and the virtual microphone:

   ```sh
   omashu-voice --help
   # Expected: usage/help text listing --input and --preset
   omashu-voice &
   # Expected: the Omashu Voice window opens.
   wpctl status | grep -i "omashu voice"
   # Expected: "Omashu Voice" listed under Audio > Sources while the app runs.
   ```

To uninstall, remove `inputs.omashu-voice.nixosModules.default` and the
`programs.omashu-voice` configuration, run `sudo nixos-rebuild switch --flake
/path/to/config#hostname`, and remove the flake input when nothing else uses it.

### Checklist for agents installing this

0. Cachix substituter and public key from step 0 configured and active (rebuilt once).
1. Flake input `omashu-voice` added **without** `inputs.nixpkgs.follows`.
2. `inputs.omashu-voice.nixosModules.default` imported and
   `programs.omashu-voice.enable = true;` set.
3. `services.pipewire.enable = true;` is set (it is on most desktop configurations).
4. `nixos-rebuild switch --flake ...` succeeded.
5. `omashu-voice --help` prints the usage, and with the app running
   `wpctl status` lists "Omashu Voice" as a source.

### Try it without installing

On a Nix-enabled Linux system with PipeWire:

```sh
nix run github:iachettifederico/omashu-voice
```

### Non-NixOS or manual installation

```sh
cargo build --release
./target/release/omashu-voice
```

The build needs Rust, `pkg-config`, `libclang`, and the PipeWire development headers
(`libpipewire-0.3-dev` on Debian/Ubuntu, `pipewire-devel` on Fedora). At runtime
winit/wgpu need Wayland, libxkbcommon, Vulkan loader, libGL, X11, Xcursor, Xi, and
Xrandr libraries.

### Troubleshooting

- **"Omashu Voice" does not appear in an app:** the device only exists while
  Omashu Voice is running. Restart the other app's device list (or the app) after
  starting Omashu Voice. Check `wpctl status` for the source.
- **The window shows a PipeWire error:** PipeWire is not running for this user.
  Check `systemctl --user status pipewire wireplumber`.
- **Howling or echo with Monitor on:** the monitor plays your processed voice on the
  default output. Use headphones, or turn Monitor off.

## Usage

For a development shell:

```sh
nix develop
cargo run --release
```

Options (`cargo run --release -- --help`):

| Option | Default | Meaning |
|---|---|---|
| `--input` | system default source | PipeWire source `node.name` to capture (see `wpctl status`, or pick it in the window) |
| `--preset` | saved voice | Voice at startup: `clean`, `chipmunk`, or `vader`; overrides the saved voice for this run |
| `--palette` | `$XDG_STATE_HOME/omashu_os/theme/current/palette.conf` | omashu_os palette used for the window theme |

## Settings

Omashu Voice saves settings in `$XDG_CONFIG_HOME/omashu-voice/settings.conf` (or
`~/.config/omashu-voice/settings.conf` when `XDG_CONFIG_HOME` is unset). It remembers
all sliders, Bypass, the selected voice, input device, and Monitor setting. Use **Save
as…** to keep the current sliders as a named custom voice; named voices appear next to
the built-ins and can be updated, renamed, or deleted. `--preset` and `--input` override
restored values for that run without changing the saved file.

## Apps

The **Apps** panel lists applications that are currently capturing your microphone. Pick
**Real mic (no effect)** or a built-in/saved custom voice for each app. Omashu Voice routes
that app's capture stream itself, so the app does not need to select the Omashu Voice device.

Choices are remembered by application name in `settings.conf` and applied when that app next
opens its microphone. The panel keeps inactive choices under **Remembered apps**, where they can
be forgotten. Routes return to the real microphone when you choose Real mic or quit Omashu Voice.
Each active per-app voice has its own effect chain; Darth Vader costs roughly 9% of one CPU core
per active voice.

## Controls

- **Voice:** pick a built-in or saved custom voice. Moving a built-in's sliders turns it into a *Custom* voice; changed saved voices offer **Update**.
- **Pitch** (semitones) changes the note you speak; **Formants** (semitones) changes the
  apparent size of the speaker: up sounds smaller, down sounds bigger.
- **Drive**, **Helmet**, **Robot**, **Low cut**, **High cut**, **Compress**, and **Gain** shape the tone. **Robot** flattens voiced intonation toward your running average pitch and adds a subtle mechanical buzz.
- **Input** chooses the captured source; **System default** follows the default source.
- **Bypass** passes your voice through untouched with the same delay.
- **Sound check:** hold **Record** to capture as much as you need, then release to hear the clip through the current voice. Recording is capped at 30 minutes for memory safety and automatically starts playback at the cap. Choose another preset or use **Replay** to compare that same phrase; **Stop** ends recording or playback.
- **Monitor** plays the live processed voice on the default output so you can hear it.
- The meters show input and output peaks, plus the detected pitch and note.

## How it works

```text
mic ──► capture stream ──► VoiceChain ──► ring ──► "Omashu Voice" (Audio/Source)
                            │                 └──► monitor stream (optional)
              YIN pitch ─► PSOLA pitch/formant ─► filters ─► drive ─► helmet ─► robot ─► compressor ─► gain
```

All streams share one PipeWire node group so they run on the same clock. The audio
callbacks never allocate, lock, or do I/O; the GUI talks to them through atomics.

## Theming

The window follows the active omashu_os theme preset (`palette.conf` behind the
`~/.local/state/omashu_os/theme/current` symlink) and reloads it when the preset changes.

## Tests

```sh
nix develop -c cargo test                                   # DSP, GUI helpers, theme
nix develop -c cargo test -- --ignored --test-threads=1     # needs a running PipeWire
```

## License

MIT. See [LICENSE](LICENSE).
