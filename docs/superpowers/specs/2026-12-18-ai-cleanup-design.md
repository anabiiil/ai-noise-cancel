# AI cleanup (DeepFilterNet) — design

Date: 2026-12-18. Branch `ai-cleanup`, cut from `normal-mode`.
Status: approved by the user ("نفذ ٢", option 2 of three), with an explicit instruction to build it fully without further plan reviews or questions. Every open call below is the builder's ruling.

## Intent

The user wants their voice cleaned the way macOS Voice Isolation cleans it: background noise (fans, AC, keyboard, street) removed, voice kept natural. It must behave the same on macOS and Windows, with any mic, and be switchable off instantly like the rest of the app.

The current spectral denoiser barely touches real noise. On the user's own 2-minute headset recording it lowered the background by a median of 1.7 dB. DeepFilterNet3 lowered it by 21.9 dB.

## Approaches considered

1. **Use the OS's own voice processing** (Apple voice-processing I/O plus the user picking Voice Isolation; Windows Voice Clarity through communications mode).
   - For: best quality, low latency.
   - Against: two unrelated code paths with different results. On macOS the user must pick the mode by hand. There are reports that it cuts other apps' input.
2. **Ship DeepFilterNet3 inside the app — chosen.**
   - For: the same result on both platforms. It is the official Rust runtime (`deep_filter`, MIT/Apache-2.0), so it fits our stack.
   - Against: about 40 ms of added latency.
3. **RNNoise.**
   - For: about 10 ms latency.
   - Against: clearly lower quality.

The user accepted the added latency.

## Goals

- **The toggle:** a new switch in "الضبط", "تنضيف بالذكاء الاصطناعي". It is off by default for settings files that do not have it, and it persists in the settings.
- **Where it acts:** it applies only in Normal mode.
- **What it does when on:** DeepFilterNet replaces the spectral `NoiseSuppressor` in the chain, giving `[DeepFilterNet, DistanceGate]`. Its output feeds the gate, so the gate's detector sees the cleaned signal.
- **What it leaves alone:**
  - Off mode stays bit-exact pass-through.
  - The hotkey still switches Off and Normal.
- **Switching:** turning it on or off while Normal is running crossfades between the two paths with no click, using the same FADE as today. The calibration and the classic denoiser's noise profile survive the switch.
- **The existing "قوة تقليل الضوضاء" slider (0..1):** when AI is on it drives DeepFilterNet's attenuation limit: `atten_lim_db = 6 + 54*s` for `s < 1`, and 100 (unlimited) at `s = 1`. When AI is off it keeps its current meaning.
- **Loading the model:**
  - The model is embedded in the binary (feature `default-model`), so nothing is downloaded at runtime.
  - Initialising it takes about 70 ms and allocates, so it must never run on an audio callback thread.
  - Until the model is ready, the classic path stays in use and the UI shows a "بيجهّز…" hint.
- **Real-time safety:**
  - Audio callbacks stay allocation-free and never block. The existing `callbacks_do_not_allocate` test must keep passing with AI on.
  - tract allocates per inference, so DeepFilterNet runs on its own worker thread. Lock-free SPSC rings connect it to the callback, which pushes raw 48 kHz samples and pulls enhanced ones.
  - The callback's stage adds a fixed queue margin on top of the model latency, so the worker has a full hop of slack.
- **When the worker falls behind** (enhanced samples not ready when the callback needs them):
  - That stretch falls back to the classic path for the missing samples, crossfaded and never silent or clicking.
  - The misses are counted. Three misses in one second auto-disables AI and returns to classic Normal, in the same way the existing `OverrunWatch` works.
  - The app shows a banner, "التنضيف بالذكاء الاصطناعي اتقفل تلقائياً لأن الجهاز مضغوط", with a "رجّعه" button that turns it back on.
- **Latency:**
  - The reported pipeline latency includes the AI stage (model latency plus queue margin), measured and not guessed: a test must check the reported number against an impulse or cross-correlation through the stage.
  - The app-added latency target with AI on is at most 60 ms.
  - The UI latency warning compares against 20 ms with AI off (unchanged) and 60 ms with AI on.
- **CLI:** `anc process --ai` and `anc run --ai` for offline and live testing.
- **Credits:** the README gets a short credit and licence line for DeepFilterNet.

## Non-goals

- Separating only the user's voice. That is the later enrollment-based "AI" mode, and the "ذكاء اصطناعي — قريباً" mode button stays as it is.
- GPU or NPU inference.
- Downloading models at runtime.
- Changing the distance-gate maths.

## Anti-goals

- **No dropouts from AI:** any audio dropout or click caused by turning AI on is a failure, even if the noise numbers look good.
- **No silent output:** the app must never fall back to silence. When AI cannot keep up, Normal continues without it.

## Constraints

- **Dependency:** `deep_filter = { git = "https://github.com/Rikorose/DeepFilterNet", tag = "v0.5.6", default-features = false, features = ["tract", "default-model"] }`. It is already verified to build here. Its API is `df::tract::{DfParams, DfTract, RuntimeParams}`:
  - `DfTract::new(DfParams::default(), &RuntimeParams::default_with_ch(1).with_atten_lim(db))`
  - `process(ArrayView2 [1, hop], ArrayViewMut2 [1, hop])`, with hop = 480 at 48 kHz
  - `set_atten_lim(db)`
  - It needs `ndarray 0.15`.
- **Measured on this M4:** 0.2 ms on average per 10 ms hop, about 6 ms worst case.
- **Placement:** put the DeepFilterNet dependency and the worker in a new crate, `crates/ai` (`anc-ai`), so `anc-dsp` stays light. Keep the real-time interface in `anc-dsp` as a trait, so the processor tests can use a fake enhancer. The fake must be able to simulate a stalled worker.
- **Windows:** `cargo check --target x86_64-pc-windows-msvc -p anc-dsp -p anc-engine -p anc-cli -p anc-ai` must pass. The Tauri crate cannot be cross-checked from macOS.
- **Everything that already exists must keep working:** all existing tests stay green, along with the device-loss recovery, the watchdog, the seqlock params, the settings sanitising and backups, and the Arabic RTL UI copy style.
- **UI copy:** all of it goes in `app/ui/strings.js`, in Egyptian Arabic.

## Left to the builder

- The exact trait shape and ring sizes.
- How the worker gets its parameter updates.
- The test fixtures. Do not commit any recording of the user's voice. Synthetic noise is fine. A speech-quality check may be an `#[ignore]` test.
