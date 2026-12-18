'use strict';
// Dev-only mock of window.__TAURI__ (not shipped). Returns realistic data for
// each screen; pick one with ?screen=...  See preview.html for the list.
(() => {
  const params = new URLSearchParams(location.search);
  const screen = params.get('screen') || 'main';

  const dev = (id, name, channels, extra = {}) => ({
    key: { id, name },
    channels,
    sample_rate: 48000,
    is_virtual_mic: false,
    is_default: false,
    ...extra,
  });
  const inputs = [
    dev('in-mbp', 'MacBook Pro Microphone', 1),
    dev('in-usb', 'USB Audio Interface (Scarlett 2i2)', 2, { is_default: true }),
    dev('in-bh', 'BlackHole 2ch', 2, { is_virtual_mic: true }),
  ];
  const outputs = [
    dev('out-spk', 'MacBook Pro Speakers', 2),
    dev('out-bh', 'BlackHole 2ch', 2, { is_virtual_mic: true }),
  ];
  const cal = { level_db: -24.3, distance_cm: 15, noise_floor_db: -58.2 };

  // The mock's own "settings file" for the language, so a switch survives the
  // reload the UI does (the app's own cache key is separate: get_state stays
  // the source of truth). ?lang=ar|en overrides it.
  const MOCK_LANG_KEY = 'anc.mock.language';
  const storedLang = () => {
    try {
      return localStorage.getItem(MOCK_LANG_KEY);
    } catch (_) {
      return null;
    }
  };
  const startLang = params.get('lang') || storedLang() || 'ar';

  const state = {
    settings: {
      version: 1,
      input: inputs[0].key,
      output: outputs[1].key,
      input_channel: null,
      max_distance_cm: 30,
      noise_strength: 0.4,
      gate_range_db: null,
      hotkey: 'CommandOrControl+Alt+N',
      last_active_mode: 'Normal',
      start_at_login: false,
      first_run_done: true,
      calibrations: [{ device: inputs[0].key, cal }],
      ai_cleanup: false,
      keep_running_in_background: false,
      // Like the backend: anything but "en" loads as Arabic.
      language: startLang === 'en' ? 'en' : 'ar',
    },
    inputs,
    outputs,
    has_virtual_mic: true,
    mode: 'Normal',
    status: 'Running',
    calibration: { kind: 'exact', calibration: cal },
    latency_ms: 11.4,
    settings_save_blocked: false,
    hotkey_active: true,
    ai_ready: false,
    ai_failed: false,
    ai_auto_disabled: false,
    ai_active: false,
  };

  // AI cleanup on and running; the model "loads" in 1.5 s when switched on.
  const aiOn = () => {
    state.settings.ai_cleanup = true;
    state.ai_ready = true;
    state.ai_active = state.mode === 'Normal';
    state.latency_ms = state.ai_active ? 57.3 : 11.4;
  };

  switch (screen) {
    case 'setup':
      state.has_virtual_mic = false;
      state.outputs = [outputs[0]];
      state.settings.output = null;
      state.status = 'Stopped';
      state.mode = 'Off';
      state.latency_ms = 0;
      break;
    case 'fresh':
      // Fresh install: nothing saved, engine not started; the UI preselects the
      // default mic (the USB interface here) and the virtual mic.
      state.settings.input = null;
      state.settings.output = null;
      state.settings.calibrations = [];
      state.calibration = { kind: 'none' };
      state.mode = 'Off';
      state.status = 'Stopped';
      state.latency_ms = 0;
      break;
    case 'firstrun':
      state.settings.first_run_done = false;
      // ?background=1 shows the copy for "keep running in the background".
      state.settings.keep_running_in_background = params.get('background') === '1';
      break;
    case 'calibrating':
      state.mode = 'Off';
      state.calibration = { kind: 'none' };
      break;
    case 'autobypass':
      state.mode = 'Off';
      state.status = 'AutoBypassed';
      break;
    case 'devicelost':
      state.status = { DeviceLost: { input: true, output: false } };
      break;
    case 'stopped':
      // Devices saved but the engine could not start (mic unplugged at launch).
      state.mode = 'Off';
      state.status = 'Stopped';
      state.latency_ms = 0;
      break;
    case 'latency-warn':
      state.latency_ms = params.get('ms') ? Number(params.get('ms')) : 27.6;
      break;
    case 'uncalibrated':
      state.mode = 'Off';
      state.calibration = { kind: 'none' };
      break;
    case 'nameonly':
      state.mode = 'Off';
      state.calibration = { kind: 'name_only', calibration: cal };
      break;
    case 'hotkey-off':
      state.hotkey_active = false;
      break;
    case 'saveblocked':
      state.settings_save_blocked = true;
      break;
    case 'ai':
      aiOn();
      break;
    case 'ai-loading':
      // Switched on, model still loading (?loading=hold keeps it loading).
      state.settings.ai_cleanup = true;
      break;
    case 'ai-auto-off':
      aiOn();
      state.ai_active = false;
      state.ai_auto_disabled = true;
      state.latency_ms = 11.4;
      break;
    case 'ai-failed':
      state.settings.ai_cleanup = true;
      state.ai_failed = true;
      break;
    case 'ai-warming':
      // Just switched on: the engine reports the AI latency before AI is active.
      state.settings.ai_cleanup = true;
      state.ai_ready = true;
      state.latency_ms = 57.3;
      break;
    case 'ai-latency-warn':
      aiOn();
      state.latency_ms = params.get('ms') ? Number(params.get('ms')) : 63.8;
      break;
    default:
      break;
  }

  const listeners = [];
  const emit = () =>
    listeners.forEach((fn) =>
      fn({
        payload: {
          mode: state.mode,
          status: state.status,
          calibrated: state.calibration.kind === 'exact',
          normal_available: state.calibration.kind === 'exact' && state.status !== 'Stopped',
          ai_cleanup: state.settings.ai_cleanup,
          ai_ready: state.ai_ready,
          ai_failed: state.ai_failed,
          ai_auto_disabled: state.ai_auto_disabled,
          ai_active: state.ai_active,
          language: state.settings.language,
        },
      }),
    );
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const clone = (o) => JSON.parse(JSON.stringify(o));

  // Moving meter: speech bursts near the mic, then quiet/far sounds.
  const t0 = performance.now();
  function meter() {
    const t = (performance.now() - t0) / 1000;
    const c = state.calibration.kind === 'exact' ? state.calibration.calibration : null;
    const thr = c
      ? c.level_db - 20 * Math.log10(state.settings.max_distance_cm / c.distance_cm)
      : -120;
    const phase = t % 6;
    let level = -58 + Math.sin(t * 3) * 1.5;
    if (phase < 2.5) level = -23 + Math.sin(t * 9) * 4;
    else if (phase < 4) level = -46 + Math.sin(t * 7) * 3;
    const open = state.mode === 'Normal' && state.status === 'Running' && level >= thr;
    const dist = c && level >= c.noise_floor_db + 6 && state.mode === 'Normal'
      ? c.distance_cm * Math.pow(10, (c.level_db - level) / 20)
      : null;
    return { level_db: level, threshold_db: thr, gate_open: open, distance_cm: dist };
  }

  // window.__mock.setVisible(false) simulates hiding the window to the tray.
  const visListeners = [];
  window.__mock = {
    visible: true,
    openedUrls: [],
    setVisible(v) {
      this.visible = v;
      listeners2['window-visibility'].forEach((fn) => fn({ payload: { visible: v } }));
    },
    meterCalls: 0,
  };
  const listeners2 = { 'window-visibility': visListeners };

  const handlers = {
    get_state: () => clone(state),
    get_meter: () => {
      window.__mock.meterCalls++;
      return meter();
    },
    'plugin:opener|open_url': async ({ url }) => {
      window.__mock.openedUrls.push(url);
      return null;
    },
    set_devices: async ({ input, output, inputChannel }) => {
      await sleep(600);
      state.settings.input = input;
      state.settings.output = output;
      state.settings.input_channel = inputChannel;
      state.latency_ms = 11.4;
      state.status = 'Running';
      emit();
      return null;
    },
    set_mode: async ({ mode }) => {
      if (mode === 'Normal' && state.calibration.kind !== 'exact') throw 'needs_calibration';
      state.mode = mode;
      if (mode === 'Normal') state.status = 'Running';
      state.ai_active = mode === 'Normal' && state.settings.ai_cleanup && state.ai_ready && !state.ai_auto_disabled;
      state.latency_ms = state.ai_active ? 57.3 : 11.4;
      emit();
      return null;
    },
    set_ai_cleanup: async ({ on }) => {
      state.settings.ai_cleanup = on;
      state.ai_auto_disabled = false;
      const apply = () => {
        state.ai_active = on && state.ai_ready && state.mode === 'Normal';
        state.latency_ms = state.ai_active ? 57.3 : 11.4;
        emit();
      };
      apply();
      if (on && !state.ai_ready && !state.ai_failed && params.get('loading') !== 'hold') {
        setTimeout(() => {
          state.ai_ready = true;
          apply();
        }, 1500);
      }
      return null;
    },
    toggle_bypass: async () => handlers.set_mode({ mode: state.mode === 'Normal' ? 'Off' : 'Normal' }),
    set_max_distance: async ({ cm }) => { state.settings.max_distance_cm = cm; return null; },
    set_noise_strength: async ({ s }) => { state.settings.noise_strength = s; return null; },
    set_gate_range: async ({ db }) => { state.settings.gate_range_db = db; return null; },
    calibrate_silence: async () => {
      // "calibrating" holds the call open so a screenshot can catch the progress UI.
      await sleep(screen === 'calibrating' ? 60000 : 2200);
      state.pendingFloor = -58.2;
      return -58.2;
    },
    calibrate_speech: async ({ distanceCm }) => {
      if (state.pendingFloor == null) throw 'needs_silence';
      await sleep(3200);
      if (params.get('speech') === 'fail') throw 'not_enough_speech';
      state.calibration = {
        kind: 'exact',
        calibration: { level_db: -24.3, distance_cm: distanceCm, noise_floor_db: state.pendingFloor },
      };
      state.pendingFloor = null;
      emit();
      return { level_db: -24.3, distance_cm: distanceCm, noise_floor_db: -58.2 };
    },
    accept_name_only_calibration: async () => {
      state.calibration = { kind: 'exact', calibration: state.calibration.calibration };
      emit();
      return null;
    },
    clear_auto_bypass: async () => { state.status = 'Running'; emit(); return null; },
    retry_engine: async () => {
      await sleep(400);
      // ?retry=fail keeps the devices missing.
      if (params.get('retry') === 'fail') throw 'devices_missing';
      state.status = 'Running';
      state.latency_ms = 11.4;
      emit();
      return null;
    },
    set_hotkey: async ({ accel }) => {
      if (accel === 'CommandOrControl+Alt+T') throw 'hotkey_unavailable';
      state.settings.hotkey = accel;
      state.hotkey_active = true;
      return null;
    },
    set_start_at_login: async ({ on }) => { state.settings.start_at_login = on; return null; },
    set_keep_running_in_background: async ({ on }) => {
      state.settings.keep_running_in_background = on;
      return null;
    },
    set_language: async ({ language }) => {
      if (language !== 'ar' && language !== 'en') throw 'invalid_value';
      state.settings.language = language;
      // Stands for the backend's in-memory settings, which outlive a webview
      // reload. Drop ?lang= so it does not override the switch on reload.
      try {
        localStorage.setItem(MOCK_LANG_KEY, language);
      } catch (_) {
        /* the switch still applies until the next reload */
      }
      if (params.has('lang')) {
        const url = new URL(location.href);
        url.searchParams.delete('lang');
        history.replaceState(null, '', url);
      }
      emit();
      // ?langsave=fail: applied but not saved, like a failed settings write.
      if (params.get('langsave') === 'fail') throw 'save_failed';
      return null;
    },
    ack_first_run: async () => { state.settings.first_run_done = true; emit(); return null; },
  };

  window.__TAURI__ = {
    core: {
      invoke: async (cmd, args) => {
        const h = handlers[cmd];
        if (!h) throw 'internal';
        return h(args || {});
      },
    },
    event: {
      listen: async (name, fn) => {
        if (name === 'state-changed') listeners.push(fn);
        if (name === 'window-visibility') visListeners.push(fn);
        return () => {};
      },
    },
    window: {
      getCurrentWindow: () => ({
        isVisible: async () => window.__mock.visible,
        onFocusChanged: async () => () => {},
      }),
    },
  };

  // The "calibrating" screen starts the silence capture by itself.
  if (screen === 'calibrating') {
    const go = setInterval(() => {
      const b = document.getElementById('btn-cal-silence');
      if (b && !b.disabled && !document.getElementById('screen-main').hidden) {
        clearInterval(go);
        setTimeout(() => b.click(), 300);
      }
    }, 100);
  }
})();
