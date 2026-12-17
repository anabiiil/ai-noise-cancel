# Normal mode — decisions and deferred items

Rulings made during execution (in order), and every deferred minor/parked item, copied from the execution ledger before it was deleted.

## Rulings

- Ruling: package names are `anc-dsp`, `anc-engine`, `anc-cli`, and the app package is `ai-noise-cancel`; workspace `members = ["crates/*"]` from T1, `app/src-tauri` added in T8 — plan's commands use these names — cost if wrong: rename only.
- Ruling: entering Normal = reset stages, run them for `latency_samples()` (480) warm-up while output stays raw input, THEN the 10 ms crossfade; leaving Normal = immediate 10 ms crossfade to raw. Total Off→Normal switch ≈ 20 ms — spec requires no click and bypass skipping processing; this satisfies both — cost if wrong: slightly slower switch-on.
- Ruling: acceptance "gain ≥ 0.99" is measured as output RMS over 5 ms windows vs latency-aligned input RMS: output ≥ input − 0.1 dB is not realistic through the denoiser, so the check is ≥ input − 1 dB for every window from onset+5 ms to burst end — spec criterion is "never gated mid-word", a 1 dB tolerance still catches gating — cost if wrong: test slightly looser than plan text.
- Ruling: "no xruns in the log" means the audio thread increments atomic counters (underruns/overruns) and `anc run` prints them from its own thread every 500 ms — keeps the Global no-logging-in-callbacks constraint.
- Ruling: model routing per user CLAUDE.md — implementers `medium-implementer` (T1,T2,T3,T5,T6,T8,T10,T11) and `heavy-implementer` (T4 processor timing, T7 live engine/concurrency, T9 app integration); task reviews sonnet; final review opus.
- Ruling: gate default attack = 2 ms (not 5) — spec says attack "5 ms or less"; plan test requires gain >= 0.99 within 5 ms of onset, impossible at 5 ms attack because the 5 ms detector window needs ~2 ms to cross threshold; 2 ms serves the clipped-syllable anti-goal — cost if wrong: slightly harder onset, inaudible on speech. Defaults live in one place (GateParams::default()), tests use it.
- Ruling: gate output must be independent of callback block size (same signal at block sizes 48 and 441 -> same output within small tolerance), since offline CLI results must predict live behaviour.
- Ruling (T4 blocker, plan defect): denoiser noise learning is driven by the RAW input, not the delayed gate. Processor runs a second Detector on the raw undelayed input (what the denoiser analyzes); a `speech_present` flag = raw level >= gate CLOSE threshold (open - hysteresis), held ~100 ms after it drops. Denoiser learns noise only while speech_present is false — this is the spec's "updates while the gate is closed" with the 480-sample misalignment removed — cost if wrong: denoiser adapts slightly differently to loud far sounds (they are gated anyway).
- Ruling: denoiser gain rises immediately (falls smoothed) only in frames where speech_present is true; noise-only frames keep the existing 0.6 smoothing. Keeps first syllables intact without hurting stationary-noise reduction.
- Ruling: the GATE's own detector stays on the denoised signal (spec: level measured after noise suppression). Do not share the raw-input detector between the two jobs.
- Ruling: acceptance tests run at two callback sizes (48 and 512); results must agree within a small tolerance (offline results must predict live). Acceptance criterion stays output >= input - 1 dB per 5 ms window (not loosened).
- Ruling (T6 fix): SharedParams multi-field state uses a seqlock: writers serialize on a Mutex (non-RT threads only), bump generation to odd (write), store fields, bump to even (Release); reader snapshot() loads gen Acquire, bails if odd, reads fields, fence(Acquire), re-loads gen; returns None if changed (audio thread keeps previous params and retries next callback).  stays a standalone atomic OUTSIDE the seqlock so the audio thread (watchdog) can write it without locking.
- Ruling (T6 fix, corrected entry): SharedParams multi-field state uses a seqlock: writers serialize on a Mutex (non-RT threads only), bump generation to odd, store fields, bump to even (Release); reader snapshot() loads gen Acquire, bails if odd, reads fields, fence(Acquire), re-loads gen; returns None if changed (audio thread keeps previous params, retries next callback). The `mode` field stays a standalone atomic OUTSIDE the seqlock so the audio-thread watchdog can write it without locking.
- Ruling (T7): in Off mode the engine still measures a cheap raw input level (block RMS in dBFS, no DSP stages) into SharedMeter.level_db so the UI meter/calibration screen shows input; gate_open=false and distance None in Off. Spec "bypass skips all processing" refers to the audio path; a level read doesn't touch output — cost if wrong: negligible CPU.
- Ruling (T7): Xrun/RealtimeDenied/DeviceChanged not treated as device loss — accepted (rebuilding every second would be worse).
- Ruling (T7 I1): adaptive ring target max(240, out + in/2 + 48) accepted — a fixed 240 is physically impossible with >=256-frame callbacks. Consequence: ~27-28 ms on 480/512-frame backends (WASAPI shared), still under the 30 ms ceiling. T10 UI must show a visible warning when latency_ms > 20 (and stronger above 30); T11 manual test records latency on both OSes — cost if wrong: Windows latency above target, surfaced not hidden.
- Ruling (T7 I2): drift update cadence ~every 10 ms of device frames (not per callback) accepted — matches DriftController's tuning assumption.
- Ruling (T7 I3): supervisor tick/try_build covered only by an ignored hardware test; accepted — T11 manual script covers physical unplug/replug.
- Ruling (T9): native tray labels/tooltip live in one Rust string table (tray.rs consts) — the webview strings.js can't feed the native tray; the Global "all strings in strings.js" applies to the webview UI — cost if wrong: two string tables to translate later.
- Ruling (T9): extra edits to settings.rs (CalibrationMatch serde kind/calibration), lib.rs run() wiring, tauri.conf.json (withGlobalTauri, window visibility at startup) and additive AppState fields (hotkey_active, settings_save_blocked) accepted. T10 must disable device pickers during calibration (set_devices -> Err "busy").
- Ruling (T10): window opens at 900x640 (minWidth 600); add tauri-plugin-opener scoped to the two setup URLs only; UI preselects (without starting) the default input and the detected virtual mic in the pickers — user still confirms; numbers with units inside Arabic text wrapped in <bdi dir="ltr">.
- Ruling (T11): bundle identifier com.ainoisecancel.desktop kept (neutral, no personal name) instead of plan's com.anabil.ai-noise-cancel — cost if wrong: identifier rename before first public release.
- Ruling (final F1): speech_present = raw level >= close threshold AND raw level >= tracked raw noise floor + 10 dB, floor tracked by minimum statistics (min of 100 ms minima over ~1.5 s, slowly rising); the denoiser noise profile and tracked floor persist across Off->Normal toggles (only overlap/state buffers reset). No seeding from calibration silence (fast adaptation covers spec item 7's intent) — cost if wrong: first ~0.5 s after Normal less suppressed.
- Ruling (final F3): saved device keys resolve in one place: id match = exact; unique name match = re-key settings to the current device (so calibration matching yields NameOnly -> prompt, no auto-restore of Normal); ambiguous name = treat as not present (user picks). Engine find_device prefers id, name only if unique.
- Ruling (final minors): calibration stored with input_channel (None = all); channel mismatch = no match. Ring-target max decays over ~5 s. Failed set_devices reverts to previous devices (not persisted). README fixes. Off-meter units and resampler difference documented only.
Final: parked — try_start may re-key/save before busy check (narrow race with set_devices) — Ruling: real, deferred; worst case persists a renamed key, no audio harm.
Final: parked — ambiguous-name device returning stays DeviceLost while banner says it will recover — Ruling: wording only, deferred.

## Deferred minors and parked items

  Deferred minors (T1): rms sums in f32 (accumulate f64 cheaply); lin_to_db NaN passes through; BlockContext lacks Default/Debug derives — carry to T2/T4.
  Deferred minors (T2): detector chunk test checks count only; open_threshold_db/estimate_distance_cm unvalidated for distance<=0 -> T8 must validate Calibration/settings on load; calibration accepts speech relative to floor only -> T9 calibrate_speech should also require an absolute minimum (e.g. >= -70 dBFS) ; rumble test margin thin.
  Deferred minors (T3): denoiser noise/gain can go denormal on long silent gate-open stretches -> T4 adds an epsilon floor/flush; gate onset test uses mean not min; hold/release test sparse; no tests for set_params/reset/set_strength; block-size test guards independence not causality. Pipeline must stay [Denoise, Gate] so denoiser learns from pre-gate audio.
Task 4: minor (deferred): new(_max_block) unused — doc it; denoise.rs:7 long doc line; rapid-toggle test from settled Off never reaches fade-in reversal; latency_samples() is 0 during warm-up/fade-in (T7 must not assume 480 immediately); no test for 100 ms speech hold; meter stale gate_open in Off.
Task 5: minor (deferred): first ~20 ms of offline output is raw (warm-up+fade) undocumented; output keeps 10 ms delay (doc); no validation of --cal-cm/--max-cm/--strength (<=0 -> NaN thresholds); test gaps: int WAV, 48k no-resample path, unequal-channel downmix, CLI-level/JSON.
Task 6: minor (deferred): calibration_never_seen_half_written weak (fields not zeroed on None); stress test reader-starvation flake risk (low); drift sim lacks block quantization/jitter; drift bound asserts tautological.
Task 7: minor (deferred): no-alloc test misses toggles/generation/underrun paths; drift integrator runs while unprimed; overrun counter mixes 3 causes; capture() while DeviceLost waits full timeout -> T9 should fail fast on DeviceLost status before capturing; resync threshold fixed +30 ms; resync leaves staged frames; latency_ms ignores input resampler delay; no OutputPath clock-mismatch integration test; anc run doesn't validate calibration/max-cm/strength.
Task 8: minor (deferred): fixed temp name settings.json.tmp (T9 must serialize saves behind a mutex); wrong-typed single field treats whole file corrupt; no dedupe of calibrations by id; hotkey/input_channel unvalidated; settings_path relative fallback; csp null (set default-src 'self' before T10 — do in this fix); empty device names NameOnly-match.
Task 8: minor (deferred): CSP lacks connect-src ipc: http://ipc.localhost (T9 must add + verify in tauri dev); unknown fields dropped on save; load/save callers must honor save_allowed (T9) with a visible warning (T10).
Task 9: minor (deferred): quit during capture delays clean stop (≤5 s); hotkey unregister failure only logged; set_start_at_login order vs save; startup restore rule/switch_devices/hotkey failure untested.
Task 9: minor (deferred): startup restart can be skipped silently if user set_devices races it; set_devices hides save_failed behind restart error.
Task 10: minor (deferred): stale S when newest get_state fails; event.listen rejection leaves UI blank; hotkey capture can't re-enter current combo; name-only "recalibrate" choice not durable; normalAvailable event field overwritten (T9 contract doc stale); device names inside templates not isolated.
Task 10: minor (deferred): minimized window keeps meter polling; late timed-out get_meter may assign stale data for one frame; any future hide/show path must call emit_visibility.
Task 11: minor (deferred): manual-test steps 4/22 cite earlier-task verification without pointers; README hotkey Accessibility/Input Monitoring claim unsupported by code; Windows step 2 marker reads like N/A; shortDescription English.
Final: parked — try_start may re-key/save before busy check (narrow race with set_devices) — Ruling: real, deferred; worst case persists a renamed key, no audio harm.
Final: parked — ambiguous-name device returning stays DeviceLost while banner says it will recover — Ruling: wording only, deferred.

## Pre-flight scan


| Rows | Produces vs consumes / self-check | Finding |
|---|---|---|
| T1 self | level.rs tests vs fns; `cargo test -p anc-dsp` | Package name must be `anc-dsp` (dir crates/dsp). Members list only names dsp; later crates must be added. |
| T1↔T2 | lin_to_db/rms/SAMPLE_RATE | consistent |
| T2 self | measure_speech_level tests vs signature | consistent; serde derive needs serde dep in anc-dsp (stated) |
| T2↔T3 | Detector consumed by gate | consistent |
| T3 self | gate tests vs behaviour; denoise strength 0 identity | consistent |
| T3↔T4 | Stage/BlockContext; gate+denoise in pipeline | CONFLICT: entering Normal resets stages; denoiser emits 480 zeros, so a 10 ms crossfade raw→processed fades to silence then steps into the sine = click; `crossfade_has_no_click` would fail. |
| T4 self | acceptance "gain ≥ 0.99 from 5 ms after onset" | Output is delayed 480 samples in Normal and passes through the denoiser; "gain" undefined at sample level. |
| T4↔T5 | Processor used by process_wav | consistent |
| T5 self | first-half RMS within 1 dB | consistent (whole-half RMS, latency irrelevant) |
| T6↔T7 | DeviceKey, DriftController, OverrunWatch, SharedParams, SharedMeter, EngineStatus | consistent |
| T7 self | "no xruns in the log" vs Global "callbacks never log" | needs ruling |
| T6/T7↔T8 | DeviceKey, Calibration, Mode used by Settings | consistent; app crate depends on anc-dsp + anc-engine |
| T8 self | `cargo test -p ai-noise-cancel` | `cargo tauri init` may name the package differently |
| T8↔T9 | Settings API, match_calibration | AppState field type was CalibrationMatch (fixed in plan); needs Serialize |
| T9↔T10 | commands + state-changed event | consistent |
| T11 self | cross-target check fallback | consistent |

