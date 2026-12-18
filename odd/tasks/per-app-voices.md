# Per-app voices

List the applications that are capturing audio and let the user pick a voice for each one.
Omashu Voice runs one effect chain and one virtual source per voice in use and routes each
app's capture stream to its voice, restoring the original routing when it stops.

## Specs

- S1: "see a list of all the windows that are using audio input and allow me to use a specific voice for each one of them". PipeWire exposes applications (capture streams with `application.name`), not windows; the list shows apps (L2).
- S2 (design, from the proposal the user accepted as feature 1, L3):
  1. The app lists every capture stream (`media.class = Stream/Input/Audio`) live, excluding Omashu Voice's own streams, showing the application name (and media name when a browser opens several).
  2. Each app gets a choice: "Real mic (no effect)", a built-in voice, or a saved custom voice.
  3. One effect chain and one virtual source per voice in use, created on demand and removed when unused. The existing "Omashu Voice" virtual microphone keeps working with the main voice.
  4. Routing moves the app's stream to its voice's virtual source the way pavucontrol moves streams (`target.object` in the default metadata), so the app does not need to select "Omashu Voice".
  5. Choices are remembered per application name in the settings file and re-applied when the app opens a mic again.
  6. When Omashu Voice exits (or a choice returns to "Real mic"), every moved stream returns to its original source.
- S3: Real-time safety as in v1 S2.7: audio callbacks never allocate, lock, or do I/O.

## Tasks

- T1 [S2.1, S2.4, S2.6] Engine: track capture streams from the registry; move/restore a stream via default metadata; restore on drop. Hardware test with `pw-record` as the app. Route: worker. Commit: 05fb074
- T2 [S2.3, S3] Engine: multiple voice chains and virtual sources created on demand. Route: worker. Commit: bb9a350
- T3 [S2.2, S2.5] GUI "Apps" panel and per-app persistence in settings.conf. Route: worker. Commit: a97ac57
- T4 [S1-S3] Verify: independent review (risk item 4, and routing of other apps), live check with a browser or pw-record. Route: verify. Commit: -

## Log

- L1 (user): "something else I'd like is to see a list of all the windows that are using audio input and allow me to use a specific voice for each one of them, how hard would that be?"
- L2 (answer): PipeWire knows apps (streams), not windows; medium difficulty; design as in S2.
- L3 (user): "yep, let's do 3, then 1, I'll leave 2 for later" (1 = a voice per app, after publishing).
- L4 (evidence, T1): Engine::apps() and route_app(id, target); WirePlumber 0.5 honors untyped `target.object` in the default metadata (same as `pw-metadata -n default <id> target.object <name>`); ignored hardware test routes a pw-record probe to a test virtual source, restores it, and restores on Engine drop (2 hardware tests pass). No RED was captured before implementing (worker gap). Risk: a crash leaves target.object entries that could hit a reused node id; T2 adds startup cleanup of entries that point at our own sources. (05fb074)
- L5 (evidence, T2): RED (missing VoiceBook/is_omashu_source_name/restore_target) then GREEN; 4/4 hardware tests incl. two voice sources, probe routed to voice A with audio flowing, remove restores the probe, stale target.object cleanup at startup; DSP cost about 0.092 CPU s per audio s per Vader chain. (bb9a350)
- L6 (evidence, T3): Apps panel, `[app <name>]` sections with `voice=<name>`, pure reconciliation in src/apps.rs (5 tests), config tests 7/7; 56 tests green, clippy clean. (a97ac57)
- L7 (evidence): the worker saw `restarted_playback_never_emits_prior_recording` fail once. Parent reproduced 1/60: output `[0.0]`, never the stale `[1.0]`; the early-release branch ran only the concurrent feeder step, which can finish before the new sample is queued. The real feeder runs every 10 ms, so the test now runs the next step like the other branch: 0/150. (7fd4422)
- L8 (verify, T4): changes required. HIGH S2.6: restore deletes target.object instead of writing back the stream's original target (an app pinned to a non-default mic loses it). HIGH S2.4: a delayed echo of an older own route (A after B was queued) triggers a clear that wipes B. MEDIUM S2.5: `voice=clean` loads but reconcile matches case-sensitively, so nothing routes. Passed: S1, S2.1, S2.2, S3; S2.3 unproven (verifier sandbox could not reach PipeWire: "Host is down", same on baseline). Fix delegated with the verifier's regression tests.
- L9 (evidence): fix 3e88b91: original target.object kept per moved stream and written back on Real mic, voice removal and drop; stale-route cleanup is a one-shot startup pass, later echoes never clear tracked routes; app voice names canonicalized on load. Parent rerun: 60 tests, 5/5 live PipeWire tests incl. preserves_explicit_source_and_latest_queued_route, clippy clean. Re-verification launched.
- L10 (verify round 1, T4): S2.4 and S2.5 pass, S3 no regression; S2.6 fail on ordering: a route before the initial metadata snapshot recorded "unset", and restore then re-route before the restore echo recorded the previous Omashu voice as original.
- L11 (evidence, 38314ee): inline fix: src/audio/router.rs owns moved streams, each stream's original target for its lifetime (only non-Omashu values observed while not moved update it), and routes queued until the snapshot completes; the one-shot crash cleanup moved into Router::snapshot_complete. RED: 7 router tests failed to compile (API absent), GREEN 7/7 incl. both verifier scenarios. 67 tests, 5/5 live PipeWire tests 3 times, clippy clean.
- L12 (verify round 2 of 2, final, baseline 3eb5c47 vs candidate 36aa53f): S2.4 pass, S3 pass (RT paths byte-identical), S2.6 fail. Fixed: route before snapshot, restore then re-route before echo. New defects (baseline passes both): (1) removing a voice before the snapshot completes leaves a queued route that later points the app at the removed source (restore_target ignores pending routes); (2) a user who manually selected "Omashu Voice" before using the Apps panel gets ClearTarget instead of their original, because own echoes are recognized by name. Accepted limitation: a mic change in pavucontrol while an app is moved is replaced by the pre-move original on restore. Live routing unproven in the verifier sandbox (PipeWire unreachable). Review rounds exhausted; decision taken to the user.
- L13 (user): chose "Fix both, then one fresh review (recommended)".
- L14 (evidence, f478cef): Router records every value it writes as an expected echo per subject; any other observed value while not moved is the user's choice (even "omashu-voice"). restore_target also cancels queued routes to that voice. Startup cleanup no longer clears the main "omashu-voice" (a manual choice), only per-voice omashu-voice-* sources. RED: the two verifier regressions and the cleanup assertion failed; GREEN: 74 tests, 5/5 live PipeWire tests 3 times, clippy clean. Fresh review launched.
- L15 (fresh review, baseline 88b7a1e vs candidate f1b82e5): both L12 defects fixed; S2.4 pass; S3 pass (RT paths byte-identical). S2.6 fail, high: a restore that writes the value already in metadata produces no PipeWire event (confirmed against the installed PipeWire 1.6.12 metadata implementation: setting the same value twice emits one event), so the expected echo stays queued and later swallows a genuine identical user choice, leaving the wrong original (sequence: usb -> voice A -> user picks usb while moved -> Real mic (no-op write) -> user picks headset, then usb -> voice B -> restore gives headset). Advisory only: artificially reordered echoes. Live routing unproven in the verifier sandbox. Decision taken to the user.
- L16 (user): chose "Fix it, review once more (recommended)"; if that review still finds something, merge only with the user's OK.
- L17 (evidence, f61f5c0): Router::emit drops writes equal to the effective value (latest pending own write, else last observed), so every emitted write changes metadata and gets exactly one PipeWire event. Crash cleanup no longer marks cleared subjects as observed-unset (it would have suppressed its own clear). RED: the reviewer's no-op regression (adapted: the no-op restore now writes nothing) and a skip test failed; GREEN: 76 tests, 5/5 live PipeWire tests 3 times, clippy clean.
- L18 (user): "I see the effect sliders, but they're not applied", then "I think it's working now". Evidence: engine probe on the virtual mic: gain 0 dB rms 0.00092, -24 dB rms 0.000054 (-24.6 dB), +12 dB rms 0.00386; no omashu-voice process was running at the time of the report. No code change.
- L19 (last review, baseline f1b82e5 vs candidate d1363c4, interim report): L15 no-op defect fixed (fails baseline, passes candidate). New narrow race at src/audio/router.rs:53-68: skipping a write by the locally known value goes wrong when a foreign change (e.g. pavucontrol) is in flight at the same moment, either before a restore or between a pending write and a same-value route; the app stays on the foreign choice (probes leave "headset"). Baseline passes both. Hardware check still running when the user merged.
- L20 (user): invoked `cmp` (commit, merge, push) after the interim finding: merge with this race as a known issue.
