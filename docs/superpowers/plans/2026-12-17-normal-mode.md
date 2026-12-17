# Normal Mode (v1) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build a macOS and Windows tray app. It takes the real mic, hides
far sounds (a distance gate calibrated by level) and steady noise, and
writes the result to a virtual mic (BlackHole or VB-Cable). An instant
bypass is always available.

**Architecture:** A Cargo workspace with four members:
- **`anc-dsp`:** pure, device-free DSP stages behind one `Stage` trait,
  plus the calibration math.
- **`anc-engine`:** cpal devices and streams, ring buffer, drift
  correction, watchdog and calibration capture.
- **`anc-cli`:** offline WAV processing and a headless live run.
- **`app/src-tauri`:** a Tauri v2 shell with tray, global hotkey and
  settings, and a plain HTML/JS Arabic RTL UI.

**Tech Stack:**
- Rust stable (edition 2021).
- Audio I/O: cpal 0.18.
- DSP: realfft 3, rubato 5 (async resampler with relative-ratio changes),
  ringbuf 0.6.
- File and CLI tools: hound 3 (WAV), clap 4.
- App: Tauri 2 with `tauri-plugin-global-shortcut` and
  `tauri-plugin-autostart`.
- Settings: serde/serde_json; `directories` for the config path.
- The UI is vanilla HTML/CSS/JS with no bundler.

**Spec:** `docs/superpowers/specs/2026-12-17-normal-mode-design.md`. Read it
before any task. It holds the defaults, limits and acceptance criteria this
plan refers to.

## Global Constraints

- Internal audio is 48 000 Hz, mono, `f32`.
- Added app latency target is ≤ 20 ms, with a hard ceiling of 30 ms. It is
  measured from the input callback to the output callback. Device and OS
  buffers are excluded.
- Real-time callbacks never allocate, lock, log, or do I/O. All buffers
  are preallocated. Parameters cross threads via atomics or lock-free
  queues only.
- No network use. No telemetry.
- The virtual mic is not bundled:
  - macOS: BlackHole 2ch. Device name contains `BlackHole`.
  - Windows: VB-Cable. Device name contains `CABLE Input`.
- Defaults:
  - Calibration distance: 15 cm.
  - Max distance: 30 cm (slider 5–150).
  - Gate range: full mute (option −20 to −60 dB).
  - Gate timing: hysteresis 4 dB, attack ≤ 5 ms, hold 200 ms, release
    150 ms.
  - Mode crossfade: 10 ms.
  - Noise strength: 0.4 on a 0–1 scale.
- Default hotkey is `CommandOrControl+Alt+N`: ⌥⌘N on macOS, Ctrl+Alt+N on
  Windows. It is configurable.
- UI is Arabic, `dir="rtl"`, with Western digits. Every user-facing string
  lives in `app/ui/strings.js`.
- Targets: macOS 13+ (arm64, x86_64), Windows 10/11 x64. Builds are
  unsigned.
- "Normal" mode is unavailable until the current input device has a
  calibration. The AI mode appears in the UI only, disabled, labelled
  "قريباً".

## Review Focus

1. **Silence-only or too-quiet calibration.** The user clicks calibrate and
   says nothing, or the mic is muted. The app must refuse with a clear
   message and never store a calibration built from noise. Test:
   `measure_speech_level_rejects_noise_only` in Task 2.
2. **Device sample rates other than 48 kHz** (44.1 kHz mic, 44.1 kHz or
   96 kHz virtual cable). Audio must still flow at the correct pitch and
   latency. Test: `drift_controller_handles_rate_mismatch` in Task 6, plus
   the 44.1 kHz check in Task 7's live run.
3. **Toggling the mode mid-sentence many times quickly.** There must be no
   clicks, no stuck half-faded state, and the final state must equal the
   last request. Test: `rapid_mode_toggles_settle_to_last_request` in
   Task 4.
4. **Settings file missing, corrupt, or from an older version.** The app
   starts with defaults and does not crash; a corrupt file is backed up,
   not lost. Test: `corrupt_settings_file_falls_back_to_defaults` in
   Task 8.
5. **Mic unplugged while in Normal mode.** The engine reports
   `DeviceLost`, does not panic, and resumes when the device returns. This
   is covered manually in Task 11's test script. The pure state handling
   is tested by `engine_status_transitions_on_device_loss` in Task 7.

---

## File Structure

```
Cargo.toml                         # workspace: crates/*, app/src-tauri
crates/dsp/src/lib.rs              # Stage trait, BlockContext, re-exports
crates/dsp/src/level.rs            # dB helpers
crates/dsp/src/detector.rs         # speech-band detector (100 Hz–4 kHz, 5 ms RMS every 1 ms)
crates/dsp/src/calibration.rs      # Calibration, threshold/distance math, level measurement
crates/dsp/src/gate.rs             # DistanceGate stage
crates/dsp/src/denoise.rs          # NoiseSuppressor stage (STFT spectral gain)
crates/dsp/src/processor.rs        # Processor: mode, crossfade, pipeline, meter
crates/dsp/tests/acceptance.rs     # near/far synthetic acceptance tests
crates/engine/src/lib.rs
crates/engine/src/devices.rs       # enumeration, DeviceKey, virtual-mic detection
crates/engine/src/channels.rs      # downmix/upmix helpers
crates/engine/src/drift.rs         # DriftController
crates/engine/src/watchdog.rs      # OverrunWatch
crates/engine/src/shared.rs        # SharedParams (atomics), Meter snapshot, EngineStatus
crates/engine/src/engine.rs        # Engine: streams, capture, supervisor
crates/cli/src/main.rs             # `anc process`, `anc devices`, `anc run`
app/src-tauri/src/main.rs
app/src-tauri/src/settings.rs      # Settings, persistence, calibration matching
app/src-tauri/src/commands.rs      # Tauri commands
app/src-tauri/src/tray.rs          # tray/menu bar menu
app/src-tauri/src/hotkey.rs        # global shortcut
app/src-tauri/Info.plist           # NSMicrophoneUsageDescription
app/src-tauri/tauri.conf.json
app/ui/index.html, app/ui/app.js, app/ui/strings.js, app/ui/style.css
docs/manual-test.md, README.md
```

---

### Task 1: Toolchain, workspace, and DSP foundations

**Files:**
- Create: `Cargo.toml`, `.gitignore`, `crates/dsp/Cargo.toml`, `crates/dsp/src/lib.rs`, `crates/dsp/src/level.rs`

**Interfaces:**
- Produces:
  ```rust
  pub const SAMPLE_RATE: u32 = 48_000;
  pub fn lin_to_db(x: f32) -> f32;   // floors at -120.0 for x <= 1e-6
  pub fn db_to_lin(db: f32) -> f32;
  pub fn rms(block: &[f32]) -> f32;
  pub struct BlockContext { pub gate_open: bool, pub level_db: f32 }
  pub trait Stage: Send {
      fn process(&mut self, block: &mut [f32], ctx: &mut BlockContext);
      fn latency_samples(&self) -> usize;
      fn reset(&mut self);
  }
  ```
  How `BlockContext` is used:
  - The gate writes `gate_open` and `level_db`.
  - The denoiser reads the previous block's `gate_open` to decide when to
    learn noise.
  - A future AI stage plugs in the same way.

- [ ] **Step 1: Install the toolchain.** Rust is not installed on this
  machine. Install it via rustup from https://rustup.rs (ask the user before
  running the installer). Then:
  - Run `rustup target add x86_64-apple-darwin x86_64-pc-windows-msvc`.
  - Run `cargo install tauri-cli --version "^2" --locked`.
  - Verify `cargo --version`, then `cargo tauri --version`. Expected:
    both print versions.
- [ ] **Step 2: Create the workspace.**
  - Add the workspace `Cargo.toml` (resolver 2) with members
    `crates/dsp`.
  - Add a `.gitignore` covering `target/` and `app/src-tauri/gen/`.
- [ ] **Step 3: Write the failing tests** in `level.rs`:
  - `db_round_trip`: for `db in [-60.0, -20.0, 0.0]`,
    `(lin_to_db(db_to_lin(db)) - db).abs() < 1e-4`.
  - `silence_floors_at_minus_120`: `lin_to_db(0.0) == -120.0`.
  - `rms_of_full_scale_sine_is_minus_3db`: 1 kHz sine, amplitude 1.0,
    48 000 samples, `(lin_to_db(rms(&s)) + 3.01).abs() < 0.05`.
- [ ] **Step 4: Run** `cargo test -p anc-dsp`. Expected: FAIL (functions not
  defined).
- [ ] **Step 5: Implement** the functions above and the `Stage` /
  `BlockContext` definitions in `lib.rs`.
- [ ] **Step 6: Run** `cargo test -p anc-dsp`. Expected: PASS.
- [ ] **Step 7: Commit** with the message `feat(dsp): workspace, dB helpers, Stage trait`.

---

### Task 2: Speech-band detector and calibration math

**Files:**
- Create: `crates/dsp/src/detector.rs`, `crates/dsp/src/calibration.rs`

**Interfaces:**
- Consumes: `lin_to_db`, `rms`, `SAMPLE_RATE` (Task 1).
- Produces:
  ```rust
  pub struct Detector;  // owns HPF 100 Hz + LPF 4 kHz (RBJ biquads, Q=0.7071) and a 5 ms RMS window
  impl Detector {
      pub fn new() -> Self;
      /// Feeds samples; returns one level (dBFS) per completed 1 ms sub-block (48 samples).
      pub fn push(&mut self, samples: &[f32], out_levels: &mut impl FnMut(f32));
      pub fn reset(&mut self);
  }
  #[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
  pub struct Calibration { pub level_db: f32, pub distance_cm: f32, pub noise_floor_db: f32 }
  pub fn open_threshold_db(cal: &Calibration, max_distance_cm: f32) -> f32;    // L_cal − 20·log10(d_max/d_cal)
  pub fn estimate_distance_cm(cal: &Calibration, level_db: f32) -> Option<f32>; // None if level < noise_floor + 6 dB
  pub fn measure_noise_floor_db(samples: &[f32]) -> f32;                        // median detector level
  pub fn measure_speech_level_db(samples: &[f32], noise_floor_db: f32) -> Result<f32, CalibrationError>;
  pub enum CalibrationError { NotEnoughSpeech }
  ```
  - `measure_speech_level_db` takes the median of the detector levels that
    are ≥ `noise_floor_db + 10`.
  - It returns `NotEnoughSpeech` when fewer than 500 such levels exist
    (0.5 s of speech).
  - Add `serde` with `derive` to `anc-dsp`.

- [ ] **Step 1: Write the failing tests:**
  - `threshold_for_double_distance_is_6db_lower`: cal level −20 dB at
    15 cm, max 30 cm, so the threshold is within 0.01 of
    `-20 - 6.0206`.
  - `estimate_distance_inverts_threshold`:
    `estimate_distance_cm(cal, open_threshold_db(cal, 30.0))` is within
    0.1 of 30.0.
  - `estimate_distance_none_near_noise_floor`: floor −60, level −56, so
    the result is `None`.
  - `detector_rejects_low_rumble`: a 30 Hz sine at amplitude 0.5 gives
    levels below the level of a 1 kHz sine at amplitude 0.5 by ≥ 20 dB.
  - `detector_emits_one_level_per_ms`: pushing 4 800 samples in odd-sized
    chunks (7, 300, …) emits exactly 100 levels.
  - `measure_speech_level_finds_burst_level`: 2 s of white noise at
    −60 dBFS, plus 2 s of a 1 kHz tone at −20 dBFS. The noise floor is
    measured on the first 2 s; the result is within 1 dB of the 1 kHz
    tone's detector level.
  - `measure_speech_level_rejects_noise_only`: 3 s of −60 dBFS noise with
    a floor measured on the same noise gives `Err(NotEnoughSpeech)`.
- [ ] **Step 2: Run** `cargo test -p anc-dsp`. Expected: FAIL.
- [ ] **Step 3: Implement** the detector and calibration functions per the
  signatures above.
- [ ] **Step 4: Run** `cargo test -p anc-dsp`. Expected: PASS.
- [ ] **Step 5: Commit** with the message `feat(dsp): speech-band detector and calibration math`.

---

### Task 3: Distance gate and noise suppressor stages

**Files:**
- Create: `crates/dsp/src/gate.rs`, `crates/dsp/src/denoise.rs`

**Interfaces:**
- Consumes: `Stage`, `BlockContext`, `Detector`, `db_to_lin`.
- Produces:
  ```rust
  #[derive(Clone, Copy)]
  pub struct GateParams { pub open_threshold_db: f32, pub hysteresis_db: f32 /*4*/, pub attack_ms: f32 /*5*/,
                          pub hold_ms: f32 /*200*/, pub release_ms: f32 /*150*/, pub range_db: Option<f32> /*None = mute*/ }
  pub struct DistanceGate; impl DistanceGate { pub fn new(p: GateParams) -> Self; pub fn set_params(&mut self, p: GateParams); }
  impl Stage for DistanceGate {}   // latency 0
  pub struct NoiseSuppressor; impl NoiseSuppressor { pub fn new(strength: f32) -> Self; pub fn set_strength(&mut self, s: f32); }
  impl Stage for NoiseSuppressor {} // latency 480
  ```
- **Gate behaviour:**
  - It opens when the detector level is ≥ `open_threshold_db`.
  - Once the level falls below `open_threshold_db − hysteresis_db`, it
    holds for `hold_ms`, then ramps to the range gain over `release_ms`.
  - The opening ramp takes `attack_ms`.
  - Gain is applied per sample with linear ramps.
  - It writes `ctx.gate_open` and `ctx.level_db` (the last detector level
    in the block).
- **Denoiser algorithm** (the tests do not determine it, so it is fixed
  here):
  - STFT with N = 480 and hop = 240, using a sqrt-Hann window for both
    analysis and synthesis, with overlap-add.
  - Noise estimate: per-bin power `noise[k]`. While
    `ctx.gate_open == false`, update it as
    `noise = 0.95·noise + 0.05·|X|²`.
  - Gain per bin:
    `g = max(1 − α·noise/(|X|²+1e-12), floor)`, where `α = 2·strength`
    and `floor = db_to_lin(−25·strength)`.
  - Smooth the gain over time per bin: `g_s = 0.6·g_prev + 0.4·g`.
  - At `strength == 0`, the output is the input delayed by 480 samples.
  - All buffers are allocated in `new()`.

- [ ] **Step 1: Write the failing tests** (in each module's
  `#[cfg(test)]`):
  - `gate_opens_above_threshold`: a burst 6 dB above threshold. Within
    5 ms of onset, the output gain is ≥ 0.99.
  - `gate_mutes_below_threshold`: a constant 1 kHz tone 10 dB below
    threshold gives output RMS < 1e-6 (range `None`).
  - `gate_hysteresis_keeps_open`: open at +3 dB, then drop to −2 dB
    (inside the 4 dB band). It stays open for 1 s.
  - `gate_holds_then_releases`: after the signal drops 20 dB below
    threshold, gain is still 1.0 at 190 ms and at the range gain by
    200 + 150 + 5 ms.
  - `gate_range_attenuates_not_mutes`: `range_db = Some(-20.0)`, so the
    closed output is −20 ± 0.5 dB relative to the input.
  - `denoise_strength_zero_is_delayed_identity`:
    `output[n+480] ≈ input[n]`, max abs error < 1e-4.
  - `denoise_reduces_stationary_noise`: white noise at −40 dBFS with
    `gate_open=false` for 2 s, then measure the last 0.5 s. With strength
    0.4, the output RMS is ≥ 6 dB lower than the input.
  - `denoise_preserves_tone_when_gate_open`: learn noise as above, then a
    1 kHz tone at −20 dBFS plus the same noise with `gate_open=true`. The
    tone's band energy in the output is within 1.5 dB of the input.
- [ ] **Step 2: Run** `cargo test -p anc-dsp`. Expected: FAIL.
- [ ] **Step 3: Implement** `DistanceGate` and `NoiseSuppressor`.
- [ ] **Step 4: Run** `cargo test -p anc-dsp`. Expected: PASS.
- [ ] **Step 5: Commit** with the message `feat(dsp): distance gate and spectral noise suppressor`.

---

### Task 4: Processor (modes, crossfade, meter) and acceptance tests

**Files:**
- Create: `crates/dsp/src/processor.rs`, `crates/dsp/tests/acceptance.rs`

**Interfaces:**
- Consumes: `DistanceGate`, `GateParams`, `NoiseSuppressor`, `Stage`,
  `Calibration`, `open_threshold_db`, `estimate_distance_cm`.
- Produces:
  ```rust
  #[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
  pub enum Mode { Off, Normal }   // AI added later
  #[derive(Clone, Copy, Debug, Default)]
  pub struct MeterSnapshot { pub level_db: f32, pub threshold_db: f32, pub gate_open: bool, pub distance_cm: Option<f32> }
  pub struct Processor;
  impl Processor {
      pub fn new(max_block: usize) -> Self;               // allocates everything
      pub fn set_mode(&mut self, m: Mode);                 // starts a 10 ms crossfade
      pub fn mode(&self) -> Mode;                          // last requested
      pub fn set_calibration(&mut self, cal: Option<Calibration>, max_distance_cm: f32);
      pub fn set_gate_range(&mut self, range_db: Option<f32>);
      pub fn set_noise_strength(&mut self, s: f32);
      pub fn process(&mut self, block: &mut [f32]);       // block.len() <= max_block
      pub fn meter(&self) -> MeterSnapshot;
      pub fn latency_samples(&self) -> usize;              // 480 in Normal, 0 in Off
  }
  ```
- **Rules:**
  - Pipeline order is `[NoiseSuppressor, DistanceGate]`, run over the
    shared `BlockContext`.
  - `set_mode(Normal)` without a calibration is ignored, and the mode
    stays `Off`.
  - In `Off`, once the crossfade completes, processing is skipped and the
    output equals the input bit for bit.
  - Switching into `Normal` resets the stages.
  - During the crossfade both paths are computed and mixed with a linear
    ramp over 480 samples.

- [ ] **Step 1: Write the failing unit tests** in `processor.rs`:
  - `off_mode_is_bit_exact`: random input, `Mode::Off`, output `==` input.
  - `normal_requires_calibration`: `set_mode(Normal)` with no calibration
    leaves `mode() == Off`.
  - `crossfade_has_no_click`: a 440 Hz sine at −6 dBFS through
    Off→Normal→Off, with the gate forced open (calibration well below the
    signal). The max |Δ| between consecutive output samples is ≤ 1.5× the
    max |Δ| of the input sine.
  - `rapid_mode_toggles_settle_to_last_request`: 50 toggles, each 1 ms
    apart, ending on `Off`. After 20 ms, output == input bit-exactly and
    `mode() == Off`.
- [ ] **Step 2: Write the failing acceptance tests** in
  `tests/acceptance.rs`. They use a synthetic "voice": 200 ms bursts of
  band-limited noise (300 Hz–3 kHz), with 300 ms gaps.
  - The calibration is taken from a near voice at −20 dBFS and 15 cm,
    with max distance 30 cm.
  - `near_voice_is_never_gated_mid_word`: the near voice at −20 dBFS.
    Every burst, from 5 ms after its onset to its end, has gain ≥ 0.99.
  - `far_voice_is_muted`: the far voice at 1 m, i.e. −20 −
    20·log10(100/15) ≈ −36.5 dBFS. The total open time is ≤ 100 ms per
    10 s.
  - `quiet_room_noise_stays_muted`: −60 dBFS noise only, so the output
    RMS is < 1e-5 after 1 s.
- [ ] **Step 3: Run** `cargo test -p anc-dsp`. Expected: FAIL.
- [ ] **Step 4: Implement** `Processor`.
- [ ] **Step 5: Run** `cargo test -p anc-dsp`. Expected: PASS.
- [ ] **Step 6: Commit** with the message `feat(dsp): processor with modes, crossfade, meter; acceptance tests`.

---

### Task 5: Offline CLI

**Files:**
- Create: `crates/cli/Cargo.toml` (binary name `anc`), `crates/cli/src/main.rs`, `crates/cli/src/offline.rs`
- Test: `crates/cli/tests/offline.rs`

**Interfaces:**
- Consumes: `Processor`, `Mode`, `Calibration`.
- Produces:
  ```rust
  pub struct OfflineOpts { pub cal: Calibration, pub max_distance_cm: f32, pub noise_strength: f32, pub range_db: Option<f32> }
  pub fn process_wav(input: &Path, output: &Path, opts: &OfflineOpts) -> anyhow::Result<()>;
  pub fn calibrate_wav(silence: &Path, speech: &Path, distance_cm: f32) -> anyhow::Result<Calibration>;
  ```
- **Behaviour:**
  - Input WAV of any rate and channel count is downmixed to mono and
    resampled to 48 kHz with rubato.
  - Output is mono 48 kHz f32 WAV.
- **CLI:**
  - `anc process <in> <out> --cal-db <f> --cal-cm <f> [--max-cm 30] [--strength 0.4] [--range-db <f>]`.
  - `anc calibrate <silence.wav> <speech.wav> [--cm 15]` prints the
    calibration as JSON.

- [ ] **Step 1: Write the failing test** `process_wav_mutes_far_and_keeps_near`:
  - Write a temp 44.1 kHz stereo WAV with near bursts at −20 dBFS in the
    first 5 s, then far bursts at −36.5 dBFS in the next 5 s.
  - Run `process_wav` with the matching calibration.
  - Assert that the output is 48 kHz mono, the RMS of the first half is
    within 1 dB of the input near RMS, and the second-half RMS is ≥ 40 dB
    lower.
- [ ] **Step 2: Run** `cargo test -p anc-cli`. Expected: FAIL.
- [ ] **Step 3: Implement** `offline.rs` and the clap subcommands in
  `main.rs`.
- [ ] **Step 4: Run** `cargo test -p anc-cli`. Expected: PASS.
- [ ] **Step 5: Commit** with the message `feat(cli): offline process and calibrate commands`.

---

### Task 6: Engine pure parts (devices model, channels, drift, watchdog, shared state)

**Files:**
- Create: `crates/engine/Cargo.toml`, `crates/engine/src/{lib,devices,channels,drift,watchdog,shared}.rs`

**Interfaces:**
- Produces:
  ```rust
  #[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
  pub struct DeviceKey { pub id: String, pub name: String }   // id = cpal DeviceId Display string
  #[derive(Clone, Debug, serde::Serialize)]
  pub struct DeviceInfo { pub key: DeviceKey, pub channels: u16, pub sample_rate: u32, pub is_virtual_mic: bool }
  pub fn is_virtual_mic_name(name: &str) -> bool;            // contains "BlackHole" or "CABLE Input" (case-insensitive)
  pub fn list_inputs() -> Vec<DeviceInfo>; pub fn list_outputs() -> Vec<DeviceInfo>;
  pub fn downmix(interleaved: &[f32], channels: usize, pick: Option<usize>, out: &mut [f32]);
  pub fn upmix(mono: &[f32], channels: usize, out: &mut [f32]);   // copy to every channel
  pub struct DriftController;  impl DriftController {
      pub fn new(target_fill: usize) -> Self;
      pub fn update(&mut self, fill: usize) -> f64;            // relative resample ratio, clamped to [0.995, 1.005]
  }
  pub struct OverrunWatch; impl OverrunWatch {
      pub fn new(max_overruns: u32 /*3*/, window: Duration /*1 s*/) -> Self;
      pub fn record(&mut self, now: Instant, dsp_time: Duration, budget: Duration) -> bool; // true = trip
  }
  pub struct SharedParams;   // atomics: mode, max_distance_cm, noise_strength, range_db(+mute flag), calibration fields, generation counter
  pub struct SharedMeter;    // atomics written by the audio thread; fn snapshot(&self) -> MeterSnapshot
  #[derive(Clone, Debug, PartialEq, serde::Serialize)]
  pub enum EngineStatus { Stopped, Running, DeviceLost { input: bool, output: bool }, AutoBypassed }
  ```
- **`DriftController`:** a PI controller on `fill − target_fill`. When the
  ring is fuller than the target, the output side consumes faster
  (ratio < 1 if the ratio is defined as output/input). Document the
  convention in the doc comment, and make it match rubato's relative
  ratio.
- **`list_inputs` / `list_outputs`** use cpal's default host.
  `DeviceKey.id` comes from `Device::id()` (cpal 0.18). If `id()` returns
  an error for a device, use `name` as the id.

- [ ] **Step 1: Write the failing tests:**
  - `virtual_mic_names`: true for "BlackHole 2ch" and
    "CABLE Input (VB-Audio Virtual Cable)"; false for "MacBook Air
    Microphone".
  - `downmix_averages_or_picks`: stereo `[1,0, 1,0]` with `None` gives
    `[0.5, 0.5]`; with `Some(0)` it gives `[1, 1]`.
  - `upmix_copies_to_all_channels`.
  - `drift_controller_converges`: simulate a producer at 48 000 Hz and a
    consumer at 48 000 × 1.001 Hz for 60 s in 10 ms steps. The fill stays
    within `target ± 480` after 5 s, and the ratio stays in bounds.
  - `drift_controller_handles_rate_mismatch`: the same with a 0.999
    consumer.
  - `overrun_watch_trips_on_three_in_a_second`: two overruns gives false;
    a third within 1 s gives true; three spread over 3 s give false.
- [ ] **Step 2: Run** `cargo test -p anc-engine`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test -p anc-engine`. Expected: PASS.
- [ ] **Step 5: Commit** with the message `feat(engine): device model, channel helpers, drift controller, watchdog, shared state`.

---

### Task 7: Live engine (streams, capture, auto-bypass, device loss) and `anc run`

**Files:**
- Create: `crates/engine/src/engine.rs`
- Modify: `crates/engine/src/lib.rs`, `crates/cli/src/main.rs`

**Interfaces:**
- Consumes: everything from Task 6; `Processor`, `Mode`, `Calibration`.
- Produces:
  ```rust
  pub struct EngineConfig { pub input: DeviceKey, pub output: DeviceKey, pub input_channel: Option<usize> }
  pub struct Engine;
  impl Engine {
      pub fn start(cfg: EngineConfig, params: Arc<SharedParams>) -> anyhow::Result<Engine>;
      pub fn params(&self) -> &Arc<SharedParams>;
      pub fn meter(&self) -> MeterSnapshot;
      pub fn status(&self) -> EngineStatus;
      pub fn latency_ms(&self) -> f32;                 // app-internal, per Global Constraints
      pub fn capture(&self, seconds: f32) -> anyhow::Result<Vec<f32>>;  // blocking; mono 48 kHz raw input
      pub fn clear_auto_bypass(&self);
      pub fn stop(self);
  }
  fn next_status(current: &EngineStatus, event: StreamEvent) -> EngineStatus; // pure, unit-tested
  enum StreamEvent { InputLost, OutputLost, InputBack, OutputBack, Overrun }
  ```
- **Data path:**
  - **Input callback:** downmix, then a fixed-ratio resample to 48 kHz
    (skipped at 48 kHz), then `Processor::process` with params read from
    `SharedParams` (apply only when `generation` changed), then push to an
    SPSC `ringbuf`.
  - Also in the input callback: when capture is armed, copy the raw
    48 kHz mono into a second preallocated SPSC capture ring.
  - **Output callback:** pop through a rubato async resampler (48 kHz to
    the device rate), whose relative ratio comes from
    `DriftController::update(fill)`. Then `upmix`.
  - On underrun, output a 2 ms fade to zero; never block.
  - The ring target fill is 240 samples (5 ms).
- **Watchdog:**
  - Time the DSP in the input callback, with the budget being the
    callback's audio duration.
  - When `OverrunWatch` trips, store `Mode::Off` and `AutoBypassed`.
  - It stays bypassed until `clear_auto_bypass()`.
- **Device loss:** the cpal error callback marks the lost side. A
  supervisor thread polls the device list every 1 s, and rebuilds both
  streams when the lost device's key reappears. Never panic.

- [ ] **Step 1: Write the failing test** `engine_status_transitions_on_device_loss`:
  - `Running` + `InputLost` gives `DeviceLost{input:true, output:false}`.
  - Then `OutputLost` gives `{true,true}`.
  - Then `InputBack` gives `{false,true}`.
  - Then `OutputBack` gives `Running`.
  - `Running` + `Overrun` gives `AutoBypassed`.
- [ ] **Step 2: Run** `cargo test -p anc-engine`. Expected: FAIL.
- [ ] **Step 3: Implement** `Engine` and `next_status`.
- [ ] **Step 4: Add** `anc devices` (it lists inputs and outputs and marks
  virtual mics), and
  `anc run --input <name|id> --output <name|id> --cal-json <file> [--seconds 30]`.
  The latter prints a meter line and `latency_ms` every 500 ms.
- [ ] **Step 5: Run** `cargo test -p anc-engine`. Expected: PASS.
- [ ] **Step 6: Manual live check on this Mac.**
  - Use the MacBook Air Microphone as input. For output, use BlackHole
    2ch if the user has installed it; otherwise use the MacBook Air
    Speakers with headphones.
  - Record two calibration WAVs with QuickTime or any recorder: 2 s of
    silence and 3 s of speech at 15 cm. Create the JSON with
    `anc calibrate silence.wav speech.wav --cm 15 > cal.json`.
  - Run `anc run … --seconds 30`.
  - Expected:
    - The gate shows open when speaking at 15 cm and closed when silent
      or speaking from about 1 m.
    - `latency_ms` is ≤ 20, and never above 30.
    - There are no xruns in the log.
    - Also confirm the 44.1 kHz path by setting the output to 44.1 kHz in
      Audio MIDI Setup.
- [ ] **Step 7: Run** `cargo check --target x86_64-pc-windows-msvc -p anc-engine -p anc-cli`. Expected: success.
- [ ] **Step 8: Commit** with the message `feat(engine): live streams, capture, auto-bypass, device-loss recovery; anc run`.

---

### Task 8: App settings and calibration matching

**Files:**
- Create: the Tauri v2 project in `app/src-tauri`, generated by
  `cargo tauri init`. Set the frontend dist to `../ui`, with no dev server
  and no bundler. Add `app/src-tauri` to the workspace members.
- Create: `app/src-tauri/src/settings.rs`

**Interfaces:**
- Consumes: `DeviceKey`, `Calibration`, `Mode`.
- Produces:
  ```rust
  #[derive(Clone, Debug, Serialize, Deserialize)] #[serde(default)]
  pub struct Settings {
      pub version: u32,                          // 1
      pub input: Option<DeviceKey>, pub output: Option<DeviceKey>, pub input_channel: Option<usize>,
      pub max_distance_cm: f32,                  // 30
      pub noise_strength: f32,                   // 0.4
      pub gate_range_db: Option<f32>,            // None = mute
      pub hotkey: String,                        // "CommandOrControl+Alt+N"
      pub last_active_mode: Mode,                // Normal
      pub start_at_login: bool,                  // false
      pub first_run_done: bool,                  // false
      pub calibrations: Vec<StoredCalibration>,
  }
  pub struct StoredCalibration { pub device: DeviceKey, pub cal: Calibration }
  pub enum CalibrationMatch { Exact(Calibration), NameOnly(Calibration), None }
  pub fn match_calibration(s: &Settings, device: &DeviceKey) -> CalibrationMatch;
  pub fn upsert_calibration(s: &mut Settings, device: DeviceKey, cal: Calibration);
  pub fn load(path: &Path) -> Settings;          // missing → default; corrupt → rename to settings.json.bak-<unix-ts>, return default
  pub fn save(s: &Settings, path: &Path) -> io::Result<()>;   // write temp file then rename
  pub fn settings_path() -> PathBuf;             // directories::ProjectDirs("", "", "ai-noise-cancel").config_dir()/settings.json
  ```
- **Matching:**
  - `Exact` means the id is equal.
  - `NameOnly` means no id matched and exactly one stored calibration has
    the same name.
  - Two or more stored calibrations with the same name and no id match
    give `None`.

- [ ] **Step 1: Write the failing tests:**
  - `defaults_match_spec`: checks every default value listed above.
  - `match_exact_by_id`, `match_name_only_when_id_changed`,
    `ambiguous_names_match_none`.
  - `upsert_replaces_same_id`.
  - `save_then_load_round_trips` (in a temp dir).
  - `missing_file_gives_defaults`.
  - `corrupt_settings_file_falls_back_to_defaults`: write `"{not json"`.
    `load` returns the defaults and a `settings.json.bak-*` file exists.
  - `unknown_fields_and_missing_fields_tolerated`: `{"version":1,"max_distance_cm":50,"future":true}`
    loads with `max_distance_cm == 50.0` and the other fields at their
    defaults.
- [ ] **Step 2: Run** `cargo test -p ai-noise-cancel` (the app crate name).
  Expected: FAIL.
- [ ] **Step 3: Implement** `settings.rs`.
- [ ] **Step 4: Run** the same command. Expected: PASS.
- [ ] **Step 5: Commit** with the message `feat(app): Tauri scaffold and settings with calibration matching`.

---

### Task 9: App shell (commands, tray, hotkey, close-to-tray, autostart, permissions)

**Files:**
- Create: `app/src-tauri/src/{commands,tray,hotkey}.rs`, `app/src-tauri/Info.plist`
- Modify: `app/src-tauri/src/main.rs`, `app/src-tauri/tauri.conf.json`, `app/src-tauri/Cargo.toml`

**Interfaces:**
- Consumes: `Engine`, `SharedParams`, `EngineStatus`, `list_inputs`,
  `list_outputs`, `Settings` API, `measure_noise_floor_db`,
  `measure_speech_level_db`, `CalibrationError`.
- Produces the Tauri commands the UI (Task 10) calls. Each returns
  `Result<T, String>`.
  ```
  get_state() -> AppState { settings, inputs: Vec<DeviceInfo>, outputs: Vec<DeviceInfo>, has_virtual_mic: bool,
                            mode: Mode, status: EngineStatus, calibration: CalibrationMatch, latency_ms: f32 }   // CalibrationMatch derives Serialize (tag = "kind")
  get_meter() -> MeterSnapshot                   // UI polls every 50 ms
  set_devices(input: DeviceKey, output: DeviceKey, input_channel: Option<usize>)   // on a failed start: previous devices restored, nothing saved, error returned
  set_mode(mode: Mode)                           // Normal refused (Err "needs_calibration") without calibration
  toggle_bypass()                                // Off ↔ last_active_mode; same code path as hotkey and tray
  set_max_distance(cm: f32), set_noise_strength(s: f32), set_gate_range(db: Option<f32>)
  calibrate_silence() -> f32                     // captures 2 s, returns noise floor dB (held in app state)
  calibrate_speech(distance_cm: f32) -> Calibration   // captures 3 s; Err "not_enough_speech"; on success upsert + save
  accept_name_only_calibration()                 // user keeps a NameOnly match instead of recalibrating
  clear_auto_bypass()
  retry_engine()                                 // start the engine on the saved devices now; Err "devices_missing" / "engine_start_failed" / "busy" (the status watcher also retries every 2 s)
  set_hotkey(accel: String)                      // Err "hotkey_unavailable" if registration fails; old one kept
  set_start_at_login(on: bool)
  ack_first_run()
  ```
- The commands emit the event `state-changed` whenever mode or status
  changes, so the tray, hotkey and UI stay in sync.
- **Tray:**
  - Check items: Off ("إيقاف") and Normal ("عادي"). Normal is disabled
    without a calibration.
  - A disabled AI item: "ذكاء اصطناعي (قريباً)".
  - Then "فتح النافذة" and "خروج".
  - A disabled status line on top: "الصوت شغال", "مفيش صوت — الجهاز مش
    متاح" (Stopped), "المايك أو المخرج مش موجود" (DeviceLost) or
    "تم الإيقاف تلقائياً" (AutoBypassed).
  - The tray tooltip shows the current mode and, unless `Running`, the
    status line in parentheses.
- **Window close:** `CloseRequested` → `prevent_close()` + `hide()`.
- **Hotkey:** registered from `settings.hotkey` via
  `tauri-plugin-global-shortcut`; it calls `toggle_bypass`.
- **Autostart:** uses `tauri-plugin-autostart`, off by default.
- **Info.plist:** `NSMicrophoneUsageDescription` =
  "يحتاج التطبيق للمايك علشان ينضف صوتك قبل ما يوصل لبرامج المكالمات."
- **Startup:** if saved devices exist and are present, start the engine in
  `Off` mode. Then restore `last_active_mode` only if that device has an
  `Exact` calibration.

- [ ] **Step 1: Write the failing test**
  `toggle_bypass_flips_between_off_and_last_active`. It runs against a
  pure `fn next_mode(current: Mode, last_active: Mode, calibrated: bool) -> Mode`
  in `commands.rs`:
  - Normal → Off.
  - Off → Normal when calibrated.
  - Off → Off when not calibrated.
- [ ] **Step 2: Run** `cargo test -p ai-noise-cancel`. Expected: FAIL.
- [ ] **Step 3: Implement** the commands, tray, hotkey, window handling,
  autostart and Info.plist.
- [ ] **Step 4: Run** `cargo test -p ai-noise-cancel`. Expected: PASS.
- [ ] **Step 5: Run** `cargo tauri dev` from `app/src-tauri`. Expected:
  - The tray icon appears.
  - ⌥⌘N flips the tray check between Off and Normal once calibrated, or
    stays Off when not calibrated.
  - Closing the window keeps the app in the tray.
- [ ] **Step 6: Commit** with the message `feat(app): commands, tray, global hotkey, close-to-tray, autostart`.

---

### Task 10: Arabic RTL UI

**Files:**
- Create: `app/ui/index.html`, `app/ui/app.js`, `app/ui/strings.js`, `app/ui/style.css`

**Interfaces:**
- Consumes: the commands and the `state-changed` event from Task 9, via
  `window.__TAURI__` (`app.withGlobalTauri = true`).
- **Screens:**
  1. **Setup:** shown when `has_virtual_mic == false`.
     - It says what to install: BlackHole 2ch on macOS, VB-Cable on
       Windows.
     - It links to https://existential.audio/blackhole/ and
       https://vb-audio.com/Cable/.
     - It explains how to pick the virtual mic as the mic in Zoom, Meet
       and Teams.
     - A "أعد الفحص" button re-runs `get_state`.
  2. **First run:** shown once, until `ack_first_run`. It tells the user:
     - the hotkey;
     - that if the app ever closes unexpectedly the virtual mic goes
       silent, and they should then pick their real mic in the call app.
  3. **Main:**
     - Input and output pickers, plus an input-channel picker when
       `channels > 1`.
     - The mode switch: إيقاف / عادي / ذكاء اصطناعي (disabled, "قريباً").
     - The calibration card:
       1. "اسكت ثانيتين" → `calibrate_silence`.
       2. A distance input (default 15 cm), then "اتكلم عادي ٣ ثواني" →
          `calibrate_speech`.
       3. Result or error text.
       4. The NameOnly prompt "المايك ده شكله اتغير. تعيد المعايرة؟",
          with the choices إعادة المعايرة / استخدم القديمة.
     - The distance slider (5–150 cm), the noise strength slider (0–1),
       and the range selector (كتم كامل, −60, −40, −20 dB).
     - The live meter: a bar for `level_db` with a threshold marker, the
       state "قريب"/"بعيد", and "المسافة التقريبية: N سم" when
       `distance_cm` is present.
     - Latency readout.
     - The hotkey field (with the error message when it is taken) and the
       start-at-login toggle.
  4. **Banners:**
     - `AutoBypassed`: "تم إيقاف التنضيف تلقائياً بسبب ضغط على الجهاز",
       with a "رجّع التشغيل" button → `clear_auto_bypass`, then
       `set_mode(Normal)`.
     - `DeviceLost`: "المايك/المخرج مش موجود. هنرجع لوحدنا أول ما يرجع".
- All strings come from `strings.js`. Numbers are formatted with
  Western digits. The page has `<html lang="ar" dir="rtl">`.

- [ ] **Step 1: Build the screens and wire the commands.**
- [ ] **Step 2: Run** `cargo tauri dev`. Walk through each item below and
  take a screenshot of each screen. Expected: every item behaves as
  stated.
  - **No-virtual-mic setup:** test by picking no BlackHole, or by
    temporarily renaming the detection string in a debug build.
  - **First run:** the screen appears, then never again after "تمام".
  - **Calibration:** succeeds with speech. With silence, it shows the
    not-enough-speech error.
  - **Meter:** moves; "قريب" at 15 cm, "بعيد" at about 1 m.
  - **Sliders:** they change the threshold marker live.
  - **Mode in sync:** ⌥⌘N updates the UI mode switch and the tray
    together.
  - **Layout:** right-to-left with no clipped Arabic text at 900×640 and
    at 600×640.
- [ ] **Step 3: Commit** with the message `feat(ui): Arabic RTL main, setup, first-run and calibration screens`.

---

### Task 11: Packaging, Windows check, docs, manual test script

**Files:**
- Create: `README.md`, `docs/manual-test.md`
- Modify: `app/src-tauri/tauri.conf.json` (bundle identifier `com.anabil.ai-noise-cancel`, app name "AI Noise Cancel", targets `app` + `dmg` on macOS, `nsis` on Windows)

- [ ] **Step 1: Write the README.** It covers:
  - What the app does and its limits (copied from the spec's "Physical
    basis and honest limits").
  - Installing BlackHole or VB-Cable.
  - Building: `cargo tauri build`; Windows builds run on a Windows
    machine with the MSVC build tools and WebView2.
  - How to select the virtual mic in call apps.
  - The hotkey.
  - What to do if the app crashes.
- [ ] **Step 2: Write `docs/manual-test.md`.** It turns the spec's manual
  test list and acceptance criterion into numbered steps, each with an
  expected result. They run on both OSes:
  1. Calibrate at 15 cm.
  2. Talk at 15 cm: never cut mid-word.
  3. Talk at 60 cm.
  4. A second person at 1 m while the user is silent: muted, blips under
     100 ms.
  5. Fan on: steady noise reduced.
  6. Toggle bypass mid-sentence: no click, the call continues.
  7. Unplug the mic in Normal mode, then plug it back: recovers without a
     restart.
  8. Quit the app mid-call: the virtual mic goes silent, as documented.
  9. Join a Zoom test call with the virtual mic.
- [ ] **Step 3: Run** `cargo test --workspace`. Expected: all pass.
- [ ] **Step 4: Run** `cargo check --target x86_64-pc-windows-msvc --workspace`.
  Expected: success. If the Tauri crates cannot be checked cross-target,
  check the `anc-dsp`, `anc-engine` and `anc-cli` packages only, and note
  it in the README.
- [ ] **Step 5: Run** `cargo tauri build` on macOS. Expected: a `.app` and
  `.dmg` under `target/release/bundle/`. Launch the `.app` from Finder and
  confirm that the mic permission prompt shows the Arabic description.
- [ ] **Step 6: Run** `docs/manual-test.md` on macOS and record the
  results in the file. Windows results are recorded by the user on their
  Windows machine.
- [ ] **Step 7: Commit** with the message `docs: README and manual test script; bundle config`.
