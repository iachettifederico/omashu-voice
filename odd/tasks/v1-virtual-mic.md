# v1 virtual microphone

GUI app that captures a microphone through PipeWire, applies voice effects, and publishes the
result as a virtual microphone ("Omashu Voice") other apps can select. Rust + egui/eframe,
themed from the omashu_os palette like omashu-camera. Installable from its Nix flake.

## Specs

- S1: "I can add voice effects to a mic or other device and I can select a new virtual microphone/input with the effects. Similar to what we did with omashu-camera, but for voice".
- S2: Approved v1 scope ("yes, go ahead!" to this proposal): "the foundation plus the two clearest proofs: the virtual mic, the pitch/formant shifter, and the Chipmunk and Vader presets". Design derived from the proposal:
  1. Virtual microphone: a PipeWire node `media.class = Audio/Source` named "Omashu Voice"; no kernel module (see L5).
  2. Input picker: any PipeWire audio source, default the system default source.
  3. Pitch detector (YIN) and a pitch + formant shifter (TD-PSOLA) with independent pitch (semitones) and formant controls.
  4. Basic effects: EQ filters, distortion, metallic "helmet" resonance, compressor, gain.
  5. Presets as recipes over those blocks: Clean, Chipmunk ("way up (+7 to +12 semitones)", formants "up"), Darth Vader (pitch "down (−3 to −5)", formants "down (big chest)", "distortion, band-pass "helmet" EQ, compression, slight metallic reverb").
  6. GUI: preset buttons, sliders to tweak, bypass, input/output level meters, optional monitor to headphones.
  7. Real-time safety: the audio callback does not allocate, lock or do I/O.
- S3: "I will want to be able to install this app like we did with omashu-camera": flake package with `.desktop` entry, `nixosModules.default` with `programs.omashu-voice.enable`, overlay, README install recipe an agent can follow, CI workflow.
- S4 (non-goals for v1, planned next): old man, old lady, voice to instrument, autotune ("maybe we could play to turn a voice into an instrument and add some autotune"). The engine must expose per-block pitch ratio so autotune can drive it later.
- S5: Hear the output: "I'd like to be able how the output sounds like. I'm not sure about the UX for that". Chosen UX ("Sound check (recommended)"): "Hold a Record button and say a phrase (up to ~10 s). On release it plays back through the current voice. Clicking another preset replays the same clip with that voice, so you can compare voices on identical audio. Plus a Replay button. Live Monitor stays as is."
  - S5.1: "I should be able to record as much as I want. RN the recording is too small". Design: no 10 s limit; the recording grows off the real-time thread, with a 30-minute memory safety cap.
- S6: Darth Vader is "not sounding as well as I'd like it to": "Not deep enough" and "it needs to sound a bit more robotic, right now I think it just changes pitch". Design: a new `robot` control (0..1) that flattens intonation toward the speaker's own running average pitch (monotone, through the shifter's per-block ratio) plus a subtle ring modulation; Vader goes deeper (pitch -5 st, formants lower) with stronger helmet and drive so it is clearly more than a pitch change.
- S7: "and we need to be able to save settings". Chosen ("Both (recommended)"): "The app remembers everything between runs (voice, sliders, input device). You can also save the current sliders as your own named voice (e.g. "My Vader") that appears next to the built-in presets, and rename or delete it. Stored in ~/.config/omashu-voice/." Design: plain `key=value` file at `$XDG_CONFIG_HOME/omashu-voice/settings.conf` (no new dependencies), validated and clamped on load, written atomically (temp file + rename), saved shortly after a change and on exit; explicit `--preset`/`--input` flags override the restored state for that run; built-in presets stay read-only.

## Tasks

- T1 [S2, S3] Scaffold: git, Cargo project, flake devShell (pipewire, libclang), DSP interface, theme module from omashu-camera. Route: inline. Commit: 190cd9a
- T2 [S2.3-S2.5, S2.7] DSP: YIN, PSOLA shifter, effects, presets, chain, no-allocation test. Route: worker (partial) then inline rewrite + worker tests. Commit: 75bcbe2
- T3 [S2.1, S2.2, S2.6, S2.7] PipeWire engine: capture stream, virtual source, monitor, source listing, meters. Route: worker (partial x2) + inline fix. Commit: 48e602a, 2c8866e, af0a23a
- T4 [S2.6] GUI. Route: inline. Commit: 48e602a
- T5 [S3] Flake package, NixOS module, README install recipe, CI. Route: inline. Commit: 48e602a
- T6 [S1-S3] Verify end to end: virtual source visible, audio flows with effects, nix build and flake check. Route: inline. Commit: af0a23a
- T7 [S5, S2.7] Sound check: RT-owned clip recorder/player with a second processor, preview output, GUI hold-to-record, replay, preset-click replay. Route: worker. Commit: 4402c04
- T8 [S5.1, S2.7] Unbounded sound check recording: RT <-> non-RT rings, clip stored by a feeder thread, 30 min cap, GUI shows elapsed time. Route: worker. Commit: 199fd54
- T9 [S6, S2.7] Robot control (monotone + ring mod), deeper and more robotic Vader, GUI slider. Route: worker. Commit: 35d73a6
- T10 [S7] Settings persistence and named custom voices (save as, rename, delete). Route: worker after T9 (shares src/app.rs, src/params.rs). Commit: d59f6a6
- T11 [S3] Publish: public GitHub repo, CI with Cachix push (omashu-voice cache), flake nixConfig and README binary-cache step. Route: inline. Commit: -

## Log

- L1 (user, original request): "I want to make a live voice sinthesizer, is that possible? the idea is that I can add voice effects to a mic or other device and I can select a new virtual microphone/input with the effects. Similar to what we did with omashu-camera, but for voice"
- L2 (user): "one of the effects I'd like is the darth vader voice, anothe the chipmunk voice, an old man, an old lady and maybe we could play to turn a voice into an instrument and add some autotune .... is all of that possible?"
- L3 (user): "yes, go ahead! Keep in mind that I will want to be able to install this app like we did with omashu-camera (in case it's useful to know before hand)"
- L4 (evidence): PipeWire 1.6.11 with WirePlumber; default source and sink are the Yeti Nano. No libpipewire dev headers outside Nix; the flake devShell provides them. Decision: own YIN + TD-PSOLA instead of Signalsmith Stretch (lower latency, about 25 ms budget, no C++ dependency).
- L5 (evidence): an output stream with `media.class = Audio/Source/Virtual` gets no ports (PipeWire log: `can't add port: -28, No space left on device`), so nothing links and the node stays suspended. With `Audio/Source` (the class PipeWire's virtual-source loopback examples use) the capture links to the mic, `pw-record --target omashu-voice` records audio, and `pactl list short sources` lists `omashu-voice float32le 1ch 48000Hz`. S2.1 updated accordingly.
- L6 (evidence): 26 tests green (YIN, PSOLA pitch +7/-4/+12 st within 2%, formant centroid, identity/bypass, block-size independence, safety, effects, presets, glide, zero allocations in set+process), clippy clean, `nix flake check` passes. Vader real-time factor 0.096 (release). Hardware test: node published, pw-record gets audio, switching input to a named source and back to default keeps the node, node removed on drop. Live GUI with `--preset vader`: valid F32 mono audio from omashu-voice; with `node.latency = 256/48000` the graph runs at quantum 256 (was 2048). Pending: a human listens to Chipmunk/Vader and checks the window.
- L7 (user): "I'd like to be able how the output sounds like. I'm not sure about the UX for that". Options offered: Sound check (recommended), Live monitor only, Both with A/B compare. User chose "Sound check (recommended)".
- L8 (evidence): `nix build .#default` exit 0 in 6m11s (checkPhase runs the tests); `result/bin/omashu-voice --help` prints the usage with --input/--preset/--palette; `result/share/applications/omashu-voice.desktop` installed.
- L9 (evidence): sound check worker: preview ClipPlayer/PreviewControl unit tests, reset equivalence and reset+process zero-allocation tests green; hardware test green; clippy clean. Parent: 30 tests pass, release GUI starts inside `nix develop` (the worker's launch outside the dev shell lacked Wayland libraries). Preview audio only reaches the monitor ring; the virtual mic gets the live chain output first. Pending: the user tries it by ear.
- L10 (user): "I should be able to record as much as I want. RN the recording is too small"
- L11 (user): "we could add a limit if it's somehow harmful to record too much, but it should be at least 30 secs. If not, unbounded is better". Decision: the only cost is RAM (about 11.5 MB per minute of 48 kHz float audio), and recording needs the button held, so the 30-minute cap stays only as a guard against a stuck button; it is far above the 30 s minimum.
- L12 (user): "weird because it cut off very quickly" / "I holded the button, that's still the way it should work, right?". Evidence: engine probe recorded 6.00 s with 0 drops and played back 6.00 s, so the engine was fine; the GUI button sensed clicks only, and egui turns a press longer than the click time into a drag, ending is_pointer_button_down_on. Fix: the button senses click_and_drag and recording stops only when the primary button is released (hold_transition, tested).
- L13 (verify, T8): fail on S5/S5.1: a feeder invocation draining while recording restarts drops the new samples or tags the old clip with the new play generation (reproduced: 0 vs 1 samples; stale 0.5 vs 0.25). Advisory: completion CAS not generation-bound. Pre-existing since T7: live Monitor silent (preview output overwrote the live buffer). S2.7 pass (scratch allocation-counting test). Fix delegated.
- L14 (user): "that's better. Darth Vader is not sounding as well as I'd like it to". Asked what is off; answer: selected "Not deep enough" and wrote "it needs to sound a bit more robotic, right now I think it just changes pitch".
- L15 (evidence): race and monitor fixes: 35 tests green, the restart regressions pass 5 stress runs, clippy clean (199fd54).
- L16 (user): "and we need to be able to save settings". Options offered: Both (recommended), Remember last state only, Named voices only. User chose "Both (recommended)".
- L17 (evidence): T9: 39 tests green incl. robot monotone spread, ring-mod sidebands, robot 0 bit-identical, override precedence; Vader RTF 0.091; clippy clean (35d73a6). Pending: user listens.
- L18 (evidence): T10: 44 tests green incl. config round trip, corrupt file, atomic write, name validation, CLI override; tests did not touch the real ~/.config; clippy clean (d59f6a6).
- L19 (user): "sounds better. How do I record?" and "something else I'd like is to see a list of all the windows that are using audio input and allow me to use a specific voice for each one of them, how hard would that be?". Answered: PipeWire exposes apps (streams), not windows; medium difficulty; awaiting go-ahead.
- L20 (user): next features order: "yep, let's do 3, then 1, I'll leave 2 for later" (3 = publish like omashu-camera, 1 = a voice per app, 2 = more voices later). Choices: repo "iachettifederico/omashu-voice, public", odd/ notes "Keep them public", Cachix "New cache omashu-voice" (user creates the cache, gives the public key, sets CACHIX_AUTH_TOKEN).
- L21 (evidence): https://github.com/iachettifederico/omashu-voice is public; first CI run green (clippy; nix flake check + nix build + --help in 8m45s); the Cachix step was skipped because CACHIX_AUTH_TOKEN is not set yet.
- L22 (evidence): CI run 50320241904 on 27c9d6f green, but the Cachix push failed: 403 "You're not authorized to access binary cache omashu-voice." The cache is still empty; the token needs write access to this cache.
- L23 (evidence): run 50329655491 on a1c296e green; no failed pushes; CI pushed /nix/store/1b3h4wrn2sw5ym9idzf0hihhshg3mipk-omashu-voice-0.1.0, identical to the local evaluation; narinfo HTTP 200 signed by omashu-voice.cachix.org-1, NAR downloads (HTTP 200, 7.2 MB). Publishing done.
