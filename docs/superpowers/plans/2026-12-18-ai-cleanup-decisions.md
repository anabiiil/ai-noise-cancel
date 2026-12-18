# AI cleanup — execution rulings and deferred items

Branch `ai-cleanup` (bb1bd58..ac961c5). Spec: `docs/superpowers/specs/2026-12-18-ai-cleanup-design.md`.
The user asked for a full build without plan reviews or questions, so every call below is the controller's ruling.

## Rulings

- **AI is a separate switch, not a new `Mode`.** The "ذكاء اصطناعي — قريباً" mode stays reserved for the later voice-separation mode.
- **The classic denoiser keeps running while AI is on.** That keeps it warm as the fallback partner. Cost: about 2.4 µs per 128-frame callback on M4.
- **Latency with 10 ms callbacks** (Windows, 44.1 kHz/441):
  - Accepted at ≤ 70 ms (measured 66.6–68.4 ms); the target stays ≤ 60 ms for small callbacks (56.5 ms at 48 kHz/128).
  - With AI on, the UI warns yellow above 60 ms and red above 80 ms.
  - Cost if wrong: about 10 ms more delay in Windows calls.
- **Speech loss on Bluetooth-headset audio (I5).**
  - On the user's 16 kHz headset recording the model lowers speech by about 5.5–7 dB. That is over-suppression of codec-degraded narrowband speech, not noise removal.
  - The settings that restore the speech level also stop the cleaning during speech, so they were not adopted.
  - Advice: use a wideband mic, or lower the strength.
- **Closing the window quits the app by default**, at the user's request: they open it only for meetings. `keep_running_in_background` (default off) restores close-to-tray. Start at login stays off by default.
- **One AI worker for the app's life.** A device change does not reload the model, and the auto-disable latch carries over.

## Deferred (Minor, from reviews)

- **A Failed model state is sticky until the app restarts** (load error, NaN hop). This is acceptable because the user restarts the app for each meeting.
- **A lost wake-up in `WorkerQueue::push`** can sleep the worker up to 50 ms (one miss). The window is nanoseconds wide.
- **The NaN lookahead covers only the current 48-sample piece.** A possible click on a NaN at a piece boundary has no test.
- **Callbacks above about 9216 samples still clamp.**
- **Not tested:**
  - closing the window while an engine restart is in flight;
  - the latch carry-over at app level;
  - the bounded worker join on a hung hop.
- **Skipped from the first review:**
  - M5: restart on callback growth.
  - M8: worker heartbeat.
  - M10: a longer miss fade, which would cost latency.
  - M11: the tray copy stays in Rust, as the native-label exception.

## Unverified (needs a person or Windows)

- Voice quality on the user's receiver mic, and live use in a meeting.
- Dock reopen and close-to-quit in the real GUI.
- Windows build, the MMCSS priority call and the Windows latency. The Windows cross-check from macOS needs the stub archiver in the README.
