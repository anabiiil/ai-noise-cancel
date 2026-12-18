# Arabic / English UI — design

Date: 2026-12-18. Branch `bilingual-ui`, cut from `ai-cleanup`.
Status: decided by the user ("خلي البرنامج عربي انجليزي"); the calls below were made without further questions.

## Intent

The user wants to use the app in Arabic or in English, and to be able to hand it to someone who does not read Arabic. Until now the UI was Arabic only and right-to-left.

## Decisions

- **One setting, two languages.** `Settings.language` is `"ar"` or `"en"`. It defaults to Arabic:
  - for new installs;
  - for settings files that do not have the field, so existing users keep Arabic;
  - for an unknown or wrongly typed value (for example `"fr"`). Such a value never makes the rest of the file unreadable, unlike other wrongly typed fields.
- **The `set_language(language)` command.** It accepts only `"ar"` or `"en"`, and anything else returns `invalid_value`. It saves the setting, then calls `notify()`, which relabels the tray and menu bar (items, status line and tooltip) at once. A failed save still applies the language in memory and returns `save_failed`, like the other settings.
- **Tray.** The labels live in `tray.rs` as two label tables, and the app name stays "AI Noise Cancel". At startup the menu is built in the saved language. `StateSnapshot` carries `language`, so `tray::refresh` relabels the menu only when the language changes.
- **Strings.** `app/ui/strings.js` holds `STRINGS.ar` and `STRINGS.en`, with exactly the same keys, array lengths and `{placeholder}` names. `node app/dev/check-strings.mjs` enforces this.
  - The English copy is written fresh, as plain, short English with the same meaning as the Arabic.
  - Brand and product names stay as they are (BlackHole 2ch, VB-Cable, CABLE Output, Zoom, Meet, Teams, dB, ms).
  - Distances use "سم" in Arabic and "cm" in English.
- **The switch.** A compact button in the top bar, next to the status chip, is visible on every screen (setup, first run, main).
  - It names the other language in that language's own script, with matching `lang`/`dir`: "English" while the UI is in Arabic, "العربية" while it is in English.
  - Clicking it calls `set_language`, then reloads the webview.
  - The audio engine lives in Rust, so a reload does not touch it. `init` only reads: `get_state`, `get_meter` and the event listeners. Nothing in it changes the mode, AI or devices.
  - The button is disabled during a calibration capture, a device switch or a hotkey capture, because a reload would drop that in-progress UI state.
  - On `save_failed` the UI still switches, since the language did change in the backend, and shows the save-failed notice after the reload.
- **Startup without a wrong-language flash.**
  - The UI first paints in the language cached in `localStorage` (Arabic when there is none).
  - The language in `get_state` is the truth. If it differs, the UI switches in place before the first render, without a reload, so a missing cache can never cause a reload loop.
- **Direction.** `<html lang dir>` follows the language: `ar`/`rtl` or `en`/`ltr`. CSS that forced RTL now follows the page:
  - `.value` and the hotkey "listening" prompt follow the page direction.
  - The meter scale is ordered from the inline start, like the fill and the threshold marker: −80 on the right in Arabic and on the left in English. Each label stays LTR, so "−80" never reads "80−".
  - English uses a Latin-first font stack.
- **Preview.** `app/dev/mock-tauri.js` carries `settings.language` and implements `set_language`. In the preview:
  - `?lang=en` starts in English;
  - the choice survives the reload in the mock's own `localStorage` key;
  - `&langsave=fail` simulates a failed save.

## Not done

- No automatic pick from the OS language: Arabic stays the default, as asked.
- No live tray check in this change: the tray is covered by unit tests. Launching the real app would read and write the user's own settings file.
