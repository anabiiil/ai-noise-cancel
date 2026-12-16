# AI Noise Cancel: Normal Mode (v1) Design

Date: 2026-12-17
Status: draft, awaiting approval

## Intent

A desktop tool for macOS and Windows that sits between the user's real
microphone and their call apps (Zoom, Meet, Discord, Teams...). It lets
through only the voice that is close to the mic and hides sounds that come
from farther away, plus steady background noise.

The user's own words: if they are farther than about 30 cm from the mic
and there are sounds, hide them; when they are close, keep their voice.

"Normal mode" uses no AI. A later "AI mode" will learn the user's voice
from a one-minute read-aloud script and separate it from other voices.
That mode is out of scope here, but v1 must leave room for it.

The user's hardest requirement: they must be able to switch processing off
instantly and keep working if anything goes wrong.

## Goals

1. **Audio path:** capture from a chosen physical mic, process, and write to
   a chosen output device. The output is a virtual mic that call apps select
   as their microphone: BlackHole 2ch on macOS, VB-Cable on Windows.
2. **Distance gate:** pass sound when it is as loud as the user's voice at
   or inside the chosen distance, and mute it otherwise.
3. **Steady-noise suppression:** remove constant background noise (AC, fan,
   hum) without AI.
4. **Three states, switchable instantly:**
   - **Off (bypass):** mic audio passes to the virtual mic unprocessed. The
     call keeps working and the user does not touch Zoom's settings.
   - **Normal:** gate plus noise suppression.
   - **AI:** shown in the UI as disabled, "coming later".
5. **Controls:** a menu bar icon (macOS) or tray icon (Windows) shows the
   current state and switches it. A global hotkey toggles between Off and
   the last active mode. The hotkey is user-configurable.
6. **Calibration:** see the Calibration section below.
7. **Live feedback:** an input level meter with the threshold drawn on it,
   the gate state shown as "close" or "far", and the estimated distance in
   cm.
8. **Persistence:** devices, calibration, settings and hotkey survive
   restarts, in a per-user config file.

## Non-goals (v1)

- AI voice separation, voice enrollment, or any ML model.
- Our own virtual audio driver. We rely on BlackHole and VB-Cable.
- Separating another person's voice from the user's while both talk.
- Echo cancellation. Call apps already do it.
- Linux and mobile.
- Code signing and notarization. See Decisions.

## Anti-goals (failure even if it "works")

- Chopping the user's words while they are inside the chosen distance:
  clipped first syllables, or dropouts mid-sentence.
- Added latency the other side of a call can notice. Target: 20 ms or
  less added inside the app, measured from input callback to output
  callback: ring buffer + resampling + DSP + lookahead. Hard ceiling:
  30 ms. Device and OS buffers (CoreAudio, WASAPI shared mode, the virtual
  cable hop) are outside this budget. They are reported in the UI and the
  debug log, not counted. *(Assistant's call: calls tolerate about 150 ms
  overall, so the user would not notice up to 30 ms of app latency.)*
- A failure that silences the call with no way out. Bypass must always
  work while the app runs.
- Audio leaving the machine. The app makes no network calls with audio.

## Physical basis and honest limits

A single mic cannot measure distance. The gate uses level as a proxy:
roughly, each doubling of distance drops the direct sound by about 6 dB
(inverse-square law). Rooms add reverberation, so this is approximate.
The live distance readout lets the user tune by ear and eye.

Known limits the user has accepted:

- A loud sound far away (a slammed door, a dog) can pass, because it reaches
  the mic as loud as the user's voice up close.
- While the gate is open, background passes along with the user's voice.
  Noise suppression removes only the steady part of it.
- Steady-noise suppression does not remove other people talking.

**v1 uses level-only gating.** Direct-to-reverberant ratio, coherence and
other spatial cues are out of scope for v1.

**Acceptance criterion for far-voice rejection** *(assistant's call)*:
- **Setup:** calibrated at 15 cm, max distance 30 cm, quiet room (about
  35 dBA or less).
- **Far voice is hidden:** a second person speaking at normal level from
  1 m or more, while the user is silent, is muted, with at most brief
  blips under 100 ms.
- **User's voice is kept:** the user speaking at normal level at 15 cm is
  never gated mid-word.
- **Edge band:** results between 30 cm and 60 cm are not specified, since
  inverse-square makes that a soft edge.
- **Overlap:** when both talk at once the gate is open and both pass. This
  is expected.

## Calibration

1. The user picks the mic and enters how far they are from it while
   speaking. Default: 15 cm.
2. The user speaks normally for about 3 seconds. The app measures the
   speech level of the active frames, using a robust statistic such as the
   median of the frame levels, not the peak.
3. The user sets the maximum distance with a slider in cm. Default: 30 cm.
   Range: 5 to 150 cm.
4. Gate open threshold = L_cal − 20·log10(d_max / d_cal), in dBFS.
5. Estimated distance = d_cal · 10^((L_cal − L_now) / 20). It is shown
   only while the input is above the noise floor.
6. Calibration is stored per input device. Switching mics loads that
   device's calibration, or asks the user to calibrate it.
   *(Assistant's call)*:
   - **Device key on macOS:** the CoreAudio device UID.
   - **Device key on Windows:** the endpoint ID, with the device name as a
     fallback when the ID has changed, for example after replugging into
     another port.
   - **When unsure:** if the app matched only by name, or found two devices
     with the same name, it shows a "recalibrate?" prompt instead of
     silently loading a calibration.
7. Before calibrating, the app records about 2 seconds of silence so the
   noise suppressor has a starting noise profile, and so the noise floor is
   known.

## Processing (Normal mode)

Internal format: 48 kHz, mono, f32. The app resamples on input and output
as needed.

**Pipeline:**

1. **Input:** downmix to mono. The input channel is selectable when the
   device has more than one.
   **Output** *(assistant's call)*: the mono result is copied to every
   channel of the output device, and the app matches the output device's
   own sample rate.
2. **Detector path (no audio output):**
   - Band-pass the signal to the speech band, about 100 Hz to 4 kHz, so
     low rumble and hiss do not open the gate.
   - Measure the level after noise suppression, so a high noise floor does
     not hold the gate open.
3. **Audio path:**
   - Steady-noise suppression comes first.
   - Then the gate gain is applied.
4. **Gate:**
   - Hysteresis: close at a few dB below the open threshold.
   - Fast attack: 5 ms or less.
   - Hold: about 200 ms.
   - Smooth release: about 150 ms.
   - Closed gain ("range"): user-selectable, from −20 dB to full mute.
     Default: full mute.
   - Optional short lookahead of 5 ms or less, if needed to keep first
     syllables. It must fit inside the latency budget.
5. **Noise suppression:**
   - Spectral subtraction or a Wiener-style filter.
   - The noise estimate updates continuously while the gate is closed, or
     by minimum statistics.
   - Strength slider. Default: conservative, to avoid "musical noise"
     artifacts.
6. **Bypass:** switching state crossfades over about 10 ms, so there is no
   click. Bypass skips all processing and copies input to output.

**Extensibility:** the pipeline is a list of processing stages behind one
interface (process block in place, report latency, reset). That way the
later AI stage can be inserted without restructuring.

## Audio engine

- Input and output are different devices with independent clocks. The
  engine must handle drift between them, for example with a ring buffer
  plus adaptive resampling, or small controlled drop/duplicate corrections.
  It must not grow latency without bound and must not underrun audibly.
- Real-time callbacks never allocate, lock, log or do I/O. Parameter
  changes reach the audio thread through lock-free means, for example
  atomics or a lock-free queue.
- **Device loss:** if the input or output device disappears, the UI says
  so and the engine retries when the device returns. It must not crash.
- **Missing virtual mic:** if no BlackHole or VB-Cable device exists, the
  app shows a setup screen. The screen says what to install, links to the
  official download page, and explains how to select the virtual mic in a
  call app.
- **Backends** *(assistant's call)*:
  - Windows uses shared-mode WASAPI through the normal cross-platform audio
    crate. Exclusive mode and ASIO are not required.
  - macOS uses CoreAudio.
- **Watchdog** *(assistant's call)*, inside the same process:
  - **Audio-thread overruns:** if the DSP misses its deadline repeatedly,
    for example 3 overruns within 1 s, the engine drops to bypass by
    itself. It shows a notice, then stays in bypass until the user
    switches back.
  - **UI freeze:** a frozen UI does not affect audio. The hotkey and tray
    switch the state through the engine directly.
  - **No helper process** in v1.
- **Crash:** if the app crashes, the virtual mic goes silent. The user then
  picks their real mic in the call app. The app explains this on first run.

## UI

- Arabic, right-to-left, for v1. Numbers use Western digits (0-9). Strings
  live in one table, so English can be added later.
- **Default hotkey** *(assistant's call)*:
  - macOS: ⌥⌘N. Windows: Ctrl+Alt+N.
  - It deliberately avoids the mute shortcuts of Zoom (⌘⇧A, Alt+A) and
    Teams (Ctrl+Shift+M).
  - It works while the window is unfocused or closed.
  - If the hotkey library needs a macOS permission (Accessibility or Input
    Monitoring), the app asks for it with an explanation. The tray always
    works without it.
- **macOS microphone permission:** the bundle carries the usage
  description that explains why the app needs the mic.
- **Main window:**
  - Device pickers: input mic, plus output (the virtual mic).
  - The calibration button and its flow.
  - The distance slider in cm.
  - The noise-suppression strength slider.
  - The gate range control.
  - The live meter, gate state and distance readout.
  - The state switch (Off / Normal / AI, disabled).
- **Tray/menu bar menu:**
  - The current state, with a check mark.
  - Off and Normal.
  - Open window, then Quit.
- Closing the window keeps the app running in the tray.
- Optional "start at login", off by default.

## Approaches considered

1. **Rust audio core + Tauri UI (chosen).** One codebase for both OSes. Rust
   is safe on the real-time thread, and the binary is small. Tauri provides
   the tray and global hotkeys. ML runtimes such as ONNX Runtime have Rust
   bindings, so the AI mode fits later.
2. **C++ with JUCE.** It is the industry standard for audio apps, and its
   device handling is excellent. Rejected: UI work is slower, and the
   license is either GPL or paid.
3. **Electron/Node or Python.** Rejected: they are heavy, latency is higher,
   and distributing a real-time audio app is painful. They are also a poor
   base for adding on-device ML later.

The user handed over the how. Option 1 is the builder's call, made by the
assistant.

## Decisions (assistant's calls, user may override)

- Stack: Rust plus Tauri.
- Virtual mic: depend on BlackHole 2ch on macOS and VB-Cable on Windows. Do
  not bundle them; link to the official downloads.
- Platforms: macOS 13+ on Apple Silicon and Intel, and Windows 10/11 x64.
- UI language: Arabic only for v1.
- Defaults: calibration distance 15 cm, max distance 30 cm, gate range full
  mute, conservative noise suppression.
- Builds are unsigned, for the user's own machines. Signing and
  notarization come later, if the tool is shared.
- No telemetry and no network use.

## Testing expectations

- **DSP:** the stages live in a library with no audio-device dependency,
  unit-tested with synthetic signals:
  - The gate opens and closes at the expected levels, with hysteresis and
    timing.
  - The distance-to-threshold math is correct.
  - Bypass is bit-exact.
  - Crossfades do not click.
  - Noise suppression reduces a stationary noise without destroying a
    tone or speech burst.
- **Offline CLI:** processes a WAV file with given settings, so behaviour
  can be checked by listening and in regression tests.
- **Manual test script, on both OSes:**
  - Talk at 15 cm, then at 60 cm.
  - A second person talks at 1 m.
  - Fan on.
  - Toggle bypass mid-sentence.
  - Unplug the mic.

## Left to the builder

- Exact DSP algorithms and parameters within the bounds above.
- Crate choices: audio I/O, resampling, FFT, hotkeys, config storage.
- The drift-compensation method.
- Visual layout and styling of the window.
- Project layout. Suggested: a workspace with a DSP crate, an engine crate,
  a CLI, and the Tauri app.
