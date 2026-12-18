'use strict';

(() => {
  // ---------------------------------------------------------------- helpers
  const tauri = window.__TAURI__;
  const invoke = (cmd, args) => tauri.core.invoke(cmd, args);
  const $ = (id) => document.getElementById(id);

  const IS_MAC = /Mac/i.test(navigator.platform || navigator.userAgent || '');
  const METER_MIN_DB = -80;
  const METER_MAX_DB = 0;
  const CAL_DISTANCE_MIN = 5;
  const CAL_DISTANCE_MAX = 150;
  const SILENCE_SECONDS = 2;
  const SPEECH_SECONDS = 3;
  // App-added latency targets; AI cleanup adds the model and its queue.
  const LATENCY_WARN_MS = 20;
  const LATENCY_HIGH_MS = 30;
  // With AI the measured app-added delay is about 57 ms on 2.7 ms callbacks
  // and 67-68 ms on 10 ms callbacks (the engine reports up to about 75 ms
  // there), so only a higher figure is shown in red.
  const LATENCY_WARN_AI_MS = 60;
  const LATENCY_HIGH_AI_MS = 80;

  // ------------------------------------------------------------- language
  // The saved language (settings.language from get_state) is the truth; the
  // localStorage copy only paints the right language before get_state
  // answers. Switching saves through set_language, then reloads the webview:
  // the audio engine lives in Rust and keeps running untouched.
  const LANG_CACHE_KEY = 'anc.language';
  // A notice to show after the reload that follows a language switch.
  const PENDING_NOTICE_KEY = 'anc.pendingNotice';
  /** Same rule as the backend: anything but "en" means Arabic. */
  const normLang = (v) => (v === 'en' ? 'en' : 'ar');
  const otherLang = (l) => (l === 'ar' ? 'en' : 'ar');
  let lang = 'ar';
  let STR = STRINGS.ar;

  function storage(kind) {
    try {
      return window[kind] || null;
    } catch (_) {
      return null; // storage blocked
    }
  }

  function cachedLanguage() {
    const st = storage('localStorage');
    try {
      return normLang(st && st.getItem(LANG_CACHE_KEY));
    } catch (_) {
      return 'ar';
    }
  }

  /** Switches the strings and the page direction, and caches the choice. */
  function useLanguage(l) {
    lang = normLang(l);
    STR = STRINGS[lang];
    const root = document.documentElement;
    root.lang = lang;
    root.dir = lang === 'ar' ? 'rtl' : 'ltr';
    const st = storage('localStorage');
    try {
      if (st) st.setItem(LANG_CACHE_KEY, lang);
    } catch (_) {
      /* the cache is optional */
    }
  }

  /** Wraps `s` so digits and signs keep their order inside either text direction. */
  const ltr = (s) => '⁦' + s + '⁩';

  /** Western-digit number, with a real minus sign. */
  function num(v, decimals = 0) {
    const s = Number(v).toLocaleString('en-US', {
      minimumFractionDigits: decimals,
      maximumFractionDigits: decimals,
      useGrouping: false,
    });
    return s.replace('-', '−');
  }

  const db = (v) => num(v, 1) + ' ' + STR.units.db;
  const ms1 = (v) => num(v, 1) + ' ' + STR.units.ms;

  /** Fills `{name}` placeholders. Values are LTR-isolated numbers/strings. */
  function fmt(template, values = {}) {
    return template.replace(/\{(\w+)\}/g, (_, k) => {
      if (!(k in values)) return '';
      const v = String(values[k]);
      return /^[\u2212\d.\- ]+[A-Za-z]*$/.test(v) ? ltr(v) : v;
    });
  }

  /** Looks up "a.b.c" in STR. */
  function t(path) {
    const v = path.split('.').reduce((o, k) => (o == null ? o : o[k]), STR);
    return typeof v === 'string' ? v : '';
  }

  function setText(el, text) {
    if (el.textContent !== text) el.textContent = text;
  }

  const errCode = (e) => (typeof e === 'string' ? e : e && e.message ? e.message : '');

  function errMsg(e) {
    const code = errCode(e);
    return (Object.prototype.hasOwnProperty.call(STR.errors, code) && STR.errors[code]) || STR.errors.unknown;
  }

  // ------------------------------------------------------------------ state
  let S = null; // latest AppState from get_state
  let normalAvailable = false;
  let busy = null; // null | 'silence' | 'speech' | 'devices'
  let silenceDone = false;
  let nameOnlyDismissed = false;
  let refreshSeq = 0;
  let refreshTimer = null;
  // Device choices not committed yet (preselected defaults, or a half-made
  // choice on a fresh install). Only a committed (saved) value replaces them.
  let draft = { input: null, output: null };
  let thresholdPreview = null; // dB while a slider drag previews the marker
  let meterData = null;
  let hotkeyCapturing = false;
  let hotkeyError = '';
  let calInfo = '';
  let calError = '';
  let noticeTimer = null;
  let countdownTimer = null;
  let recheckNote = false;
  let rendered = false; // render() has run; strings are on screen

  const exactCal = () => (S && S.calibration && S.calibration.kind === 'exact' ? S.calibration.calibration : null);
  const statusKind = () => {
    const st = S && S.status;
    if (typeof st === 'string') return st;
    if (st && typeof st === 'object' && 'DeviceLost' in st) return 'DeviceLost';
    return 'Stopped';
  };

  /** Devices are saved (committed), so a stopped engine is a failure, not a fresh install. */
  const devicesCommitted = () => !!(S && S.settings.input && S.settings.output);

  /** Same rule as the backend: calibrated (exact) and an engine is running. */
  function computeNormalAvailable() {
    return !!exactCal() && statusKind() !== 'Stopped';
  }

  // ------------------------------------------------------------------- i18n
  function applyStrings() {
    document.querySelectorAll('[data-t]').forEach((el) => {
      el.textContent = t(el.getAttribute('data-t'));
    });
    document.querySelectorAll('[data-t-aria]').forEach((el) => {
      el.setAttribute('aria-label', t(el.getAttribute('data-t-aria')));
    });
    document.title = STR.appTitle;

    // Names the other language in its own script and direction.
    const langBtn = $('btn-lang');
    const target = otherLang(lang);
    langBtn.textContent = STR.lang.switchTo;
    langBtn.lang = target;
    langBtn.dir = target === 'ar' ? 'rtl' : 'ltr';
    langBtn.setAttribute('aria-label', STR.lang.switchToAria);
    langBtn.title = STR.lang.switchToAria;

    const steps = $('setup-steps');
    steps.textContent = '';
    STR.setup.howSteps.forEach((s) => {
      const li = document.createElement('li');
      li.textContent = s;
      steps.appendChild(li);
    });

    for (const [id, link, text] of [
      ['link-mac', STR.setup.macLink, STR.setup.macLinkText],
      ['link-win', STR.setup.winLink, STR.setup.winLinkText],
    ]) {
      const a = $(id);
      a.href = link;
      a.textContent = text;
    }
    document.querySelector(`[data-platform-badge="${IS_MAC ? 'mac' : 'win'}"]`).hidden = false;
    if (IS_MAC) {
      $('setup-mac').parentElement.prepend($('setup-mac'));
    } else {
      $('setup-win').parentElement.prepend($('setup-win'));
    }

    const rangeSel = $('sel-range');
    rangeSel.textContent = '';
    for (const [value, label] of [
      ['full', STR.tune.rangeOptions.full],
      ['-60', STR.tune.rangeOptions.m60],
      ['-40', STR.tune.rangeOptions.m40],
      ['-20', STR.tune.rangeOptions.m20],
    ]) {
      const o = document.createElement('option');
      o.value = value;
      // Option text is plain; bidi-isolate the numbers.
      o.textContent = value === 'full' ? label : ltr(label);
      rangeSel.appendChild(o);
    }
  }

  // ----------------------------------------------------------------- notice
  function showNotice(msg, kind = 'error') {
    const box = $('notice');
    box.classList.toggle('info', kind === 'info');
    box.setAttribute('role', kind === 'info' ? 'status' : 'alert');
    setText($('notice-text'), msg);
    box.hidden = false;
    clearTimeout(noticeTimer);
    // Errors stay until dismissed; the "link copied" confirmation fades.
    if (kind === 'info') {
      noticeTimer = setTimeout(() => {
        box.hidden = true;
      }, 4000);
    }
  }

  // ---------------------------------------------------------------- refresh
  async function refresh() {
    const seq = ++refreshSeq;
    let next;
    try {
      next = await invoke('get_state');
    } catch (e) {
      showNotice(errMsg(e));
      return;
    }
    if (seq !== refreshSeq) return; // a newer refresh superseded this one
    const want = normLang(next.settings && next.settings.language);
    if (want !== lang) {
      if (!rendered) {
        // First answer: nothing language-dependent is drawn yet, switch in place.
        useLanguage(want);
        applyStrings();
      } else if (!locked() && !hotkeyCapturing) {
        // Changed elsewhere while shown: reload, like the switch button.
        useLanguage(want);
        location.reload();
        return;
      }
    }
    S = next;
    normalAvailable = computeNormalAvailable();
    render();
  }

  function scheduleRefresh() {
    clearTimeout(refreshTimer);
    refreshTimer = setTimeout(refresh, 80);
  }

  // ----------------------------------------------------------------- render
  function currentScreen() {
    if (!S) return null;
    if (!S.has_virtual_mic) return 'setup';
    if (!S.settings.first_run_done) return 'firstrun';
    return 'main';
  }

  function render() {
    if (!S) return;
    rendered = true;
    const screen = currentScreen();
    $('screen-setup').hidden = screen !== 'setup';
    $('screen-firstrun').hidden = screen !== 'firstrun';
    $('screen-main').hidden = screen !== 'main';

    renderChip();
    renderLangButton();
    renderBanners();
    if (screen === 'setup') renderSetup();
    if (screen === 'firstrun') renderFirstRun();
    if (screen === 'main') {
      renderMain();
    }
    updateMeterPolling();
  }

  function renderChip() {
    const chip = $('chip');
    const kind = statusKind();
    let label = STR.chip.off;
    let cls = '';
    if (kind === 'DeviceLost') {
      label = STR.chip.deviceLost;
      cls = 'danger';
    } else if (kind === 'AutoBypassed') {
      label = STR.chip.autoBypassed;
      cls = 'warn';
    } else if (kind === 'Stopped') {
      label = STR.chip.stopped;
    } else if (S.mode === 'Normal') {
      label = STR.chip.normal;
      cls = 'on';
    }
    chip.className = 'chip' + (cls ? ' ' + cls : '');
    setText(chip, label);
  }

  /** A reload would drop a capture, device switch or hotkey capture in progress. */
  function renderLangButton() {
    $('btn-lang').disabled = locked() || hotkeyCapturing;
  }

  function renderBanners() {
    const kind = statusKind();
    $('banner-save').hidden = !S.settings_save_blocked;
    $('banner-auto').hidden = kind !== 'AutoBypassed';
    $('banner-ai').hidden = !(S.ai_auto_disabled && S.settings.ai_cleanup && kind !== 'Stopped');
    $('banner-lost').hidden = kind !== 'DeviceLost';
    $('banner-stopped').hidden = !(kind === 'Stopped' && devicesCommitted());
    $('btn-retry').disabled = locked();
  }

  function renderSetup() {
    setText($('setup-feedback'), recheckNote ? STR.setup.stillMissing : '');
  }

  function renderFirstRun() {
    setText($('firstrun-hotkey'), hotkeyDisplay(S.settings.hotkey));
    setText(
      $('firstrun-tray'),
      S.settings.keep_running_in_background ? STR.firstRun.trayBodyBackground : STR.firstRun.trayBodyQuit,
    );
  }

  // ------------------------------------------------------------ main screen
  function locked() {
    return busy !== null;
  }

  function deviceSignature(list) {
    return list.map((d) => d.key.id + '\u0000' + d.key.name + '\u0000' + d.channels).join('\u0001');
  }

  /** Same device: equal id, or (like the backend) equal name. */
  const sameDevice = (a, b) => a.id === b.id || a.name === b.name;
  const findDevice = (list, key) => (key ? list.find((d) => sameDevice(d.key, key)) || null : null);

  /** The value shown in a picker: an uncommitted choice, else the saved one. */
  function effectiveKey(kind) {
    return draft[kind] || S.settings[kind] || null;
  }

  /** Fresh install: preselect (not apply) the default mic and the virtual mic. */
  function preselectDevices() {
    const st = S.settings;
    if (!st.input && !draft.input) {
      const ins = visibleInputs();
      const pick = ins.find((d) => d.is_default) || ins[0];
      if (pick) draft.input = pick.key;
    }
    if (!st.output && !draft.output) {
      const pick = S.outputs.find((d) => d.is_virtual_mic);
      if (pick) draft.output = pick.key;
    }
  }

  function fillDeviceSelect(sel, list, selectedKey, force) {
    const matched = findDevice(list, selectedKey);
    const missing = selectedKey && !matched ? selectedKey : null;
    const sig = deviceSignature(list) + '|' + (missing ? missing.id : '') + '|' + (selectedKey ? 1 : 0);
    if (sel.dataset.sig !== sig) {
      sel.dataset.sig = sig;
      sel.textContent = '';
      if (!list.length && !missing) {
        const o = document.createElement('option');
        o.value = '';
        o.textContent = STR.devices.none;
        sel.appendChild(o);
      }
      if (!selectedKey) {
        const o = document.createElement('option');
        o.value = '';
        o.textContent = STR.devices.choose;
        o.disabled = true;
        sel.appendChild(o);
      }
      list.forEach((d) => {
        const o = document.createElement('option');
        o.value = d.key.id;
        o.textContent = d.key.name;
        sel.appendChild(o);
      });
      if (missing) {
        const o = document.createElement('option');
        o.value = missing.id;
        o.textContent = fmt(STR.devices.missing, { name: missing.name });
        sel.appendChild(o);
      }
    }
    if (force || document.activeElement !== sel) {
      sel.value = matched ? matched.key.id : selectedKey ? selectedKey.id : '';
    }
  }

  function visibleInputs() {
    // Never offer the virtual mic as a source: it would loop back.
    return S.inputs.filter((d) => !d.is_virtual_mic);
  }

  function renderMain(force = false) {
    const st = S.settings;

    renderLangButton();

    // mode
    const lock = locked();
    $('mode-off').checked = S.mode === 'Off';
    $('mode-normal').checked = S.mode === 'Normal';
    $('mode-off').disabled = lock;
    $('mode-normal').disabled = lock || !normalAvailable;
    $('mode-ai').disabled = true;
    $('mode-ai').checked = false;
    let hint = '';
    if (lock) hint = STR.mode.hintBusy;
    else if (!normalAvailable) {
      if (statusKind() === 'Stopped') {
        hint = devicesCommitted() ? STR.mode.hintEngineStopped : STR.mode.hintNoEngine;
      }
      else if (S.calibration.kind === 'name_only') hint = STR.mode.hintNameOnly;
      else hint = STR.mode.hintNeedsCalibration;
    }
    setText($('mode-hint'), hint);

    // devices
    if (st.input && st.output && !busy) draft = { input: null, output: null };
    preselectDevices();
    const inKey = effectiveKey('input');
    const outKey = effectiveKey('output');
    fillDeviceSelect($('sel-input'), visibleInputs(), inKey, force);
    fillDeviceSelect($('sel-output'), S.outputs, outKey, force);
    renderChannels(findDevice(S.inputs, inKey), force);
    $('sel-input').disabled = lock;
    $('sel-output').disabled = lock;
    $('sel-channel').disabled = lock;
    const committed = !!(st.input && st.output);
    $('btn-apply-devices').hidden = committed;
    $('btn-apply-devices').disabled = lock || !(inKey && outKey);
    setText(
      $('devices-status'),
      busy === 'devices' ? STR.devices.switching : committed ? '' : STR.devices.applyHint,
    );

    // calibration
    renderCalibration();

    // tuning
    const dist = $('rng-distance');
    if (force || document.activeElement !== dist) dist.value = String(st.max_distance_cm);
    setText($('out-distance'), fmt(STR.tune.maxDistanceValue, { n: num(Number(dist.value)) }));
    const noise = $('rng-noise');
    if (force || document.activeElement !== noise) noise.value = String(st.noise_strength);
    setText($('out-noise'), fmt(STR.tune.noiseValue, { n: num(Number(noise.value), 2) }));
    setText($('help-noise'), st.ai_cleanup ? STR.tune.noiseHelpAi : STR.tune.noiseHelp);
    const ai = $('chk-ai');
    if (force || document.activeElement !== ai) ai.checked = !!st.ai_cleanup;
    setText($('ai-status'), aiStatusText());
    const range = $('sel-range');
    if (force || document.activeElement !== range) {
      range.value = rangeOptionFor(st.gate_range_db);
    }

    // general
    renderHotkey();
    const login = $('chk-login');
    if (force || document.activeElement !== login) login.checked = !!st.start_at_login;
    const bg = $('chk-background');
    if (force || document.activeElement !== bg) bg.checked = !!st.keep_running_in_background;

    renderLatency();
  }

  /** "بيجهّز…" while the model loads in a running engine; a note if it failed. */
  function aiStatusText() {
    if (!S.settings.ai_cleanup) return '';
    if (S.ai_failed) return STR.tune.aiFailed;
    const kind = statusKind();
    if (!S.ai_ready && (kind === 'Running' || kind === 'AutoBypassed')) return STR.tune.aiLoading;
    return '';
  }

  /** Option value for a stored range; unexpected values snap to the nearest option. */
  function rangeOptionFor(db) {
    if (db == null || !Number.isFinite(db)) return 'full';
    const options = [-60, -40, -20];
    const best = options.reduce((p, c) => (Math.abs(c - db) < Math.abs(p - db) ? c : p));
    return String(best);
  }

  function renderChannels(inInfo, force) {
    const field = $('field-channel');
    const channels = inInfo ? inInfo.channels : 0;
    field.hidden = !(channels > 1);
    if (channels > 1) {
      const sel = $('sel-channel');
      const sig = String(channels);
      if (sel.dataset.sig !== sig) {
        sel.dataset.sig = sig;
        sel.textContent = '';
        const all = document.createElement('option');
        all.value = '';
        all.textContent = STR.devices.allChannels;
        sel.appendChild(all);
        for (let c = 0; c < channels; c++) {
          const o = document.createElement('option');
          o.value = String(c);
          o.textContent = fmt(STR.devices.channelN, { n: c + 1 });
          sel.appendChild(o);
        }
      }
      if (force || document.activeElement !== sel) {
        const c = S.settings.input_channel;
        sel.value = c == null || c >= channels ? '' : String(c);
      }
    }
  }

  function renderCalibration() {
    const cal = S.calibration;
    const lock = locked();
    let status = STR.cal.statusNone;
    if (cal.kind === 'exact') {
      status = fmt(STR.cal.statusExact, {
        level: db(cal.calibration.level_db),
        cm: num(cal.calibration.distance_cm),
      });
    }
    setText($('cal-status'), status);

    $('cal-nameonly').hidden = !(cal.kind === 'name_only' && !nameOnlyDismissed);
    $('btn-nameonly-redo').disabled = lock;
    $('btn-nameonly-keep').disabled = lock;

    const hasEngine = statusKind() === 'Running' || statusKind() === 'AutoBypassed';
    $('btn-cal-silence').disabled = lock || !hasEngine;
    $('btn-cal-speech').disabled = lock || !hasEngine || !silenceDone;
    $('cal-distance').disabled = lock;
    $('cal-needsilence').hidden = silenceDone;

    $('cal-progress').hidden = !(busy === 'silence' || busy === 'speech');
    setText($('cal-info'), calInfo);
    setText($('cal-error'), calError);
  }

  function renderLatency() {
    const ms = S.latency_ms;
    const el = $('meter-latency');
    const warn = $('latency-warning');
    if (!ms || ms <= 0) {
      setText(el, STR.meter.latencyNone);
      el.className = 'latency';
      warn.hidden = true;
      return;
    }
    setText(el, fmt(STR.meter.latency, { n: ms1(ms) }));
    // AI thresholds as soon as AI is the target (also while it warms up,
    // when the engine already reports the latency it settles at).
    const aiTarget =
      S.ai_active ||
      (S.mode === 'Normal' && S.settings.ai_cleanup && S.ai_ready && !S.ai_auto_disabled);
    const warnAt = aiTarget ? LATENCY_WARN_AI_MS : LATENCY_WARN_MS;
    const highAt = aiTarget ? LATENCY_HIGH_AI_MS : LATENCY_HIGH_MS;
    const high = ms > highAt;
    const mid = ms > warnAt;
    el.className = 'latency' + (high ? ' high' : mid ? ' warn' : '');
    warn.hidden = !mid;
    warn.className = 'latency-warning' + (high ? ' high' : '');
    const limit = num(high ? highAt : warnAt) + ' ' + STR.units.ms;
    setText(warn, fmt(high ? STR.meter.latencyHigh : STR.meter.latencyWarn, { n: limit }));
  }

  // ----------------------------------------------------------------- hotkey
  function modGlyph(m) {
    const K = IS_MAC ? STR.keys.mac : STR.keys.pc;
    const glyphs = { CommandOrControl: K.cmdOrCtrl, Control: K.ctrl, Alt: K.alt, Shift: K.shift, Super: K.super };
    return glyphs[m] || m;
  }
  const MOD_ORDER = IS_MAC
    ? ['Control', 'Alt', 'Shift', 'CommandOrControl', 'Super']
    : ['CommandOrControl', 'Control', 'Super', 'Alt', 'Shift'];

  function hotkeyDisplay(accel) {
    if (!accel) return '';
    const parts = accel.split('+');
    const key = parts.pop();
    const mods = MOD_ORDER.filter((m) => parts.includes(m));
    const glyphs = mods.map(modGlyph);
    const shownKey = key.length === 1 ? key.toUpperCase() : key;
    return IS_MAC ? glyphs.join('') + shownKey : glyphs.concat(shownKey).join('+');
  }

  function renderHotkey() {
    const display = $('hotkey-display');
    if (!hotkeyCapturing) {
      display.classList.remove('listening');
      setText(display, hotkeyDisplay(S.settings.hotkey));
    }
    $('hotkey-badge').hidden = S.hotkey_active !== false;
    let msg = hotkeyError;
    if (!msg && S.hotkey_active === false) msg = STR.errors.hotkey_unavailable;
    setText($('hotkey-message'), msg);
    $('btn-hotkey').disabled = false;
  }

  function accelFromEvent(e) {
    const mods = [];
    if (e.metaKey) mods.push(IS_MAC ? 'CommandOrControl' : 'Super');
    if (e.ctrlKey) mods.push(IS_MAC ? 'Control' : 'CommandOrControl');
    if (e.altKey) mods.push('Alt');
    if (e.shiftKey) mods.push('Shift');
    let key = null;
    const c = e.code;
    if (/^Key[A-Z]$/.test(c)) key = c.slice(3);
    else if (/^Digit[0-9]$/.test(c)) key = c.slice(5);
    else if (/^F([1-9]|1[0-9]|2[0-4])$/.test(c)) key = c;
    else if (c === 'Space') key = 'Space';
    else if (/^Arrow(Up|Down|Left|Right)$/.test(c)) key = c.slice(5);
    return { mods, key };
  }

  function stopHotkeyCapture() {
    hotkeyCapturing = false;
    $('btn-hotkey').textContent = STR.general.hotkeyChange;
    renderLangButton();
    if (S) renderHotkey();
  }

  function startHotkeyCapture() {
    hotkeyCapturing = true;
    hotkeyError = '';
    const display = $('hotkey-display');
    display.classList.add('listening');
    setText(display, STR.general.hotkeyListening);
    setText($('hotkey-message'), '');
    $('btn-hotkey').textContent = STR.general.hotkeyCancel;
    renderLangButton();
    $('btn-hotkey').focus();
  }

  async function onHotkeyKey(e) {
    if (!hotkeyCapturing) return;
    if (e.type === 'keyup') {
      e.preventDefault();
      return;
    }
    if (e.key === 'Escape') {
      e.preventDefault();
      stopHotkeyCapture();
      return;
    }
    if (e.key === 'Tab') {
      stopHotkeyCapture();
      return;
    }
    e.preventDefault();
    const { mods, key } = accelFromEvent(e);
    if (['Meta', 'Control', 'Alt', 'Shift'].includes(e.key) || !key) return; // wait for a real key
    const hasMainMod = mods.some((m) => m !== 'Shift');
    if (!hasMainMod) {
      hotkeyError = STR.general.hotkeyNeedsModifier;
      setText($('hotkey-message'), hotkeyError);
      return;
    }
    const accel = mods.concat(key).join('+');
    stopHotkeyCapture();
    try {
      await invoke('set_hotkey', { accel });
      hotkeyError = '';
    } catch (err) {
      hotkeyError = errMsg(err);
    }
    await refresh();
    if (S) renderHotkey();
  }

  // ------------------------------------------------------------------ meter
  let meterTimer = null;
  let meterInFlight = false;
  const meterCache = {};

  // Window visibility. `tauriVisible` comes from Tauri (the `window-visibility`
  // event emitted by the Rust show/hide paths, plus `isVisible()`); it is null
  // until known. The webview's own visibilityState is only a fallback, because
  // a window hidden to the tray may not fire visibilitychange.
  let tauriVisible = null;

  function windowShown() {
    if (tauriVisible === false) return false;
    return tauriVisible === true || document.visibilityState === 'visible';
  }

  function updateMeterPolling() {
    const want = windowShown() && !!S && !$('screen-main').hidden;
    if (want) startMeter();
    else stopMeter();
  }

  function setTauriVisible(v) {
    const was = windowShown();
    tauriVisible = v;
    updateMeterPolling();
    if (!was && windowShown()) scheduleRefresh();
  }

  async function queryTauriVisible() {
    try {
      const w = tauri.window && tauri.window.getCurrentWindow();
      if (w) setTauriVisible(await w.isVisible());
    } catch (_) {
      /* keep the last known value */
    }
  }

  function startMeter() {
    if (meterTimer) return;
    meterTimer = setInterval(pollMeter, 50);
    pollMeter();
  }

  function stopMeter() {
    clearInterval(meterTimer);
    meterTimer = null;
  }

  const METER_TIMEOUT_MS = 1000;
  let meterToken = 0;

  async function pollMeter() {
    if (meterInFlight || !S || $('screen-main').hidden) return;
    if (!windowShown()) {
      stopMeter();
      return;
    }
    meterInFlight = true;
    const token = ++meterToken;
    // A hung invoke must not stop the meter for good: give up after a second.
    const release = setTimeout(() => {
      if (token === meterToken) meterInFlight = false;
    }, METER_TIMEOUT_MS);
    try {
      const m = await invoke('get_meter');
      meterData = m;
      drawMeter();
    } catch (_) {
      // transient; the next tick retries
    } finally {
      clearTimeout(release);
      if (token === meterToken) meterInFlight = false;
    }
  }

  function cached(el, key, text) {
    if (meterCache[key] !== text) {
      meterCache[key] = text;
      el.textContent = text;
    }
  }

  const pct = (db) => Math.min(1, Math.max(0, (db - METER_MIN_DB) / (METER_MAX_DB - METER_MIN_DB))) * 100;

  function drawMeter() {
    const m = meterData;
    if (!m || !S) return;
    const off = S.mode === 'Off';
    const level = Number.isFinite(m.level_db) ? m.level_db : METER_MIN_DB;

    const fill = $('meter-fill');
    fill.style.width = pct(level).toFixed(1) + '%';
    fill.classList.toggle('open', !off && !!m.gate_open);
    $('meter').setAttribute('aria-valuenow', String(Math.round(Math.max(METER_MIN_DB, level))));

    const thr = thresholdPreview != null ? thresholdPreview : m.threshold_db;
    const marker = $('meter-threshold');
    const thrOk = Number.isFinite(thr) && thr > METER_MIN_DB;
    marker.hidden = !thrOk;
    if (thrOk) marker.style.insetInlineStart = pct(thr).toFixed(1) + '%';

    cached($('meter-level'), 'level', fmt(STR.meter.level, { db: db(Math.max(-120, level)) }));
    cached(
      $('meter-threshold-text'),
      'thr',
      thrOk ? fmt(STR.meter.threshold, { db: db(thr) }) : STR.meter.thresholdNone,
    );

    const pill = $('meter-state');
    const stateText = off ? STR.meter.off : m.gate_open ? STR.meter.near : STR.meter.far;
    cached(pill, 'state', stateText);
    pill.classList.toggle('near', !off && !!m.gate_open);

    cached(
      $('meter-distance'),
      'dist',
      m.distance_cm == null ? STR.meter.distanceNone : fmt(STR.meter.distance, { n: num(m.distance_cm) }),
    );
  }

  /** Marker position the gate will use at `cm`, for the slider preview. */
  function previewThresholdDb(cm) {
    const cal = exactCal();
    if (!cal || !(cal.distance_cm > 0)) return null;
    return cal.level_db - 20 * Math.log10(cm / cal.distance_cm);
  }

  // ---------------------------------------------------------------- actions
  async function run(fn) {
    try {
      await fn();
      return true;
    } catch (e) {
      showNotice(errMsg(e));
      return false;
    } finally {
      await refresh();
    }
  }

  function findKey(list, current, id) {
    const hit = list.find((d) => d.key.id === id);
    if (hit) return hit.key;
    return current && current.id === id ? current : null;
  }

  /** Commits the shown choices with set_devices (explicit user action). */
  async function applyDevices(inputChanged) {
    if (locked() || !S) return;
    const inKey = effectiveKey('input');
    const outKey = effectiveKey('output');
    if (!inKey || !outKey) return;
    const ch = $('sel-channel').value;
    busy = 'devices';
    silenceDone = false;
    calInfo = '';
    calError = '';
    nameOnlyDismissed = false;
    renderMain();
    const ok = await run(() =>
      invoke('set_devices', {
        input: inKey,
        output: outKey,
        inputChannel: inputChanged || ch === '' || $('field-channel').hidden ? null : Number(ch),
      }),
    );
    busy = null;
    // A committed choice replaces the draft; after a failure on an already
    // configured setup, fall back to the saved values.
    if (ok || (S && S.settings.input && S.settings.output)) draft = { input: null, output: null };
    if (S) renderMain(!ok);
  }

  async function changeMode(mode) {
    const ok = await run(() => invoke('set_mode', { mode }));
    if (!ok && S) renderMain(true);
  }

  async function setAiCleanup(on) {
    const ok = await run(() => invoke('set_ai_cleanup', { on }));
    if (!ok && S) renderMain(true);
  }

  async function retryEngine() {
    $('btn-retry').disabled = true;
    await run(() => invoke('retry_engine'));
  }

  async function resumeAfterAutoBypass() {
    const ok = await run(async () => {
      await invoke('clear_auto_bypass');
      await invoke('set_mode', { mode: 'Normal' });
    });
    if (!ok && S) renderMain(true);
  }

  /** Saves the other language, then reloads the webview in it. */
  async function switchLanguage() {
    if (locked() || hotkeyCapturing) return;
    const next = otherLang(lang);
    const btn = $('btn-lang');
    btn.disabled = true;
    try {
      await invoke('set_language', { language: next });
    } catch (e) {
      // save_failed: the language is applied (and the tray relabelled), only
      // not written to disk. Switch anyway and say so after the reload.
      if (errCode(e) !== 'save_failed') {
        showNotice(errMsg(e));
        renderLangButton();
        return;
      }
      const ss = storage('sessionStorage');
      try {
        if (ss) ss.setItem(PENDING_NOTICE_KEY, 'save_failed');
      } catch (_) {
        /* the notice is lost; the banner logic still works */
      }
    }
    useLanguage(next);
    location.reload();
  }

  /** Shows a notice left by switchLanguage before the reload. */
  function showPendingNotice() {
    const ss = storage('sessionStorage');
    try {
      const code = ss && ss.getItem(PENDING_NOTICE_KEY);
      if (!code) return;
      ss.removeItem(PENDING_NOTICE_KEY);
      showNotice(errMsg(code));
    } catch (_) {
      /* nothing to show */
    }
  }

  // ------------------------------------------------------------ calibration
  function startCountdown(seconds, template) {
    stopCountdown();
    const bar = $('cal-progress-bar');
    const text = $('cal-progress-text');
    bar.style.transition = 'none';
    bar.style.width = '0%';
    void bar.offsetWidth; // restart the CSS transition
    bar.style.transition = `width ${seconds}s linear`;
    bar.style.width = '100%';

    const end = performance.now() + seconds * 1000;
    const tick = () => {
      const left = Math.ceil((end - performance.now()) / 1000);
      setText(text, left > 0 ? fmt(template, { n: num(left) }) : STR.cal.processing);
    };
    tick();
    countdownTimer = setInterval(tick, 100);
  }

  function stopCountdown() {
    clearInterval(countdownTimer);
    countdownTimer = null;
  }

  async function capture(kind, seconds, template, call) {
    if (locked()) return;
    busy = kind;
    calInfo = '';
    calError = '';
    renderMain();
    startCountdown(seconds, template);
    let result = null;
    try {
      result = await call();
    } catch (e) {
      calError = errMsg(e);
      if (kind === 'speech' && /needs_silence/.test(String(e))) silenceDone = false;
    } finally {
      stopCountdown();
      busy = null;
    }
    return result;
  }

  async function calibrateSilence() {
    const floor = await capture('silence', SILENCE_SECONDS, STR.cal.listenSilence, () =>
      invoke('calibrate_silence'),
    );
    if (floor !== null && floor !== undefined) {
      silenceDone = true;
      calInfo = fmt(STR.cal.silenceDone, { floor: db(floor) });
    }
    await refresh();
    if (S) renderMain();
  }

  async function calibrateSpeech() {
    const cm = Number($('cal-distance').value);
    if (!Number.isFinite(cm) || cm < CAL_DISTANCE_MIN || cm > CAL_DISTANCE_MAX) {
      calInfo = '';
      calError = fmt(STR.cal.distanceInvalid, { min: CAL_DISTANCE_MIN, max: CAL_DISTANCE_MAX });
      renderMain();
      return;
    }
    const res = await capture('speech', SPEECH_SECONDS, STR.cal.listenSpeech, () =>
      invoke('calibrate_speech', { distanceCm: cm }),
    );
    if (res) {
      silenceDone = false;
      nameOnlyDismissed = false;
      calInfo = fmt(STR.cal.speechDone, { level: db(res.level_db), cm: num(res.distance_cm) });
    }
    await refresh();
    if (S) renderMain();
  }

  // ----------------------------------------------------------------- events
  function copyText(text) {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      return navigator.clipboard.writeText(text);
    }
    return Promise.reject(new Error('no clipboard'));
  }

  async function openOrCopyLink(url) {
    // The opener plugin is scoped to the two setup URLs; anything else (or a
    // failure) falls back to copying the address.
    try {
      await invoke('plugin:opener|open_url', { url });
      return;
    } catch (_) {
      /* fall through to copy */
    }
    try {
      await copyText(url);
      showNotice(STR.setup.linkCopied, 'info');
    } catch (_) {
      showNotice(STR.setup.linkCopyFailed);
    }
  }

  function bindEvents() {
    document.querySelectorAll('a.ext').forEach((a) => {
      // click covers plain and ctrl/cmd-click; auxclick covers the middle button.
      // Both must never navigate the app window itself.
      const open = (e) => {
        e.preventDefault();
        openOrCopyLink(a.href);
      };
      a.addEventListener('click', open);
      a.addEventListener('auxclick', open);
    });
    document.querySelectorAll('[data-copy]').forEach((b) => {
      b.addEventListener('click', () => openOrCopyLink($(b.getAttribute('data-copy')).href));
    });

    $('btn-lang').addEventListener('click', switchLanguage);

    $('notice-close').addEventListener('click', () => {
      $('notice').hidden = true;
    });

    $('btn-recheck').addEventListener('click', async () => {
      const btn = $('btn-recheck');
      btn.disabled = true;
      setText(btn, STR.setup.rechecking);
      recheckNote = false;
      await refresh();
      recheckNote = !!S && !S.has_virtual_mic;
      btn.disabled = false;
      setText(btn, STR.setup.recheck);
      if (S) renderSetup();
    });

    $('btn-ack').addEventListener('click', async () => {
      $('btn-ack').disabled = true;
      await run(() => invoke('ack_first_run'));
      $('btn-ack').disabled = false;
    });

    $('btn-resume').addEventListener('click', resumeAfterAutoBypass);
    $('btn-ai-resume').addEventListener('click', () => setAiCleanup(true));
    $('chk-ai').addEventListener('change', () => setAiCleanup($('chk-ai').checked));
    $('btn-retry').addEventListener('click', retryEngine);

    // Mode switch.
    document.querySelectorAll('input[name="mode"]').forEach((r) => {
      r.addEventListener('change', () => {
        if (r.checked && r.value !== 'AI') changeMode(r.value);
      });
    });

    // Devices.
    ['sel-input', 'sel-output', 'sel-channel'].forEach((id) => {
      $(id).addEventListener('change', () => {
        if (id === 'sel-input') {
          $('sel-channel').dataset.sig = '';
          draft.input = findKey(visibleInputs(), effectiveKey('input'), $('sel-input').value);
        } else if (id === 'sel-output') {
          draft.output = findKey(S.outputs, effectiveKey('output'), $('sel-output').value);
        }
        // Changing a picker applies the choice once both are known.
        applyDevices(id === 'sel-input');
      });
    });
    $('btn-apply-devices').addEventListener('click', () => applyDevices(false));

    // Calibration.
    $('btn-cal-silence').addEventListener('click', calibrateSilence);
    $('btn-cal-speech').addEventListener('click', calibrateSpeech);
    $('btn-nameonly-redo').addEventListener('click', () => {
      nameOnlyDismissed = true;
      renderMain();
      $('btn-cal-silence').focus();
    });
    $('btn-nameonly-keep').addEventListener('click', async () => {
      await run(() => invoke('accept_name_only_calibration'));
    });

    // Sliders: preview live, apply on change.
    const dist = $('rng-distance');
    dist.addEventListener('input', () => {
      const cm = Number(dist.value);
      setText($('out-distance'), fmt(STR.tune.maxDistanceValue, { n: num(cm) }));
      thresholdPreview = previewThresholdDb(cm);
      if (meterData) drawMeter();
    });
    dist.addEventListener('change', async () => {
      const cm = Number(dist.value);
      await run(() => invoke('set_max_distance', { cm }));
      thresholdPreview = null;
      if (S) renderMain(true);
    });

    const noise = $('rng-noise');
    noise.addEventListener('input', () => {
      setText($('out-noise'), fmt(STR.tune.noiseValue, { n: num(Number(noise.value), 2) }));
    });
    noise.addEventListener('change', async () => {
      await run(() => invoke('set_noise_strength', { s: Number(noise.value) }));
      if (S) renderMain(true);
    });

    $('sel-range').addEventListener('change', async () => {
      const v = $('sel-range').value;
      await run(() => invoke('set_gate_range', { db: v === 'full' ? null : Number(v) }));
      if (S) renderMain(true);
    });

    // Hotkey.
    $('btn-hotkey').addEventListener('click', () => {
      if (hotkeyCapturing) stopHotkeyCapture();
      else startHotkeyCapture();
    });
    $('btn-hotkey').addEventListener('keydown', onHotkeyKey);
    $('btn-hotkey').addEventListener('keyup', onHotkeyKey);
    $('btn-hotkey').addEventListener('blur', () => {
      if (hotkeyCapturing) stopHotkeyCapture();
    });

    $('chk-background').addEventListener('change', async () => {
      const on = $('chk-background').checked;
      await run(() => invoke('set_keep_running_in_background', { on }));
      if (S) renderMain(true);
    });

    $('chk-login').addEventListener('change', async () => {
      const on = $('chk-login').checked;
      await run(() => invoke('set_start_at_login', { on }));
      if (S) renderMain(true);
    });

    // Visibility: poll the meter only while the window can be seen.
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState === 'visible') refresh();
      updateMeterPolling();
      queryTauriVisible();
    });
    window.addEventListener('focus', scheduleRefresh);
  }

  async function init() {
    useLanguage(cachedLanguage());
    applyStrings();
    bindEvents();
    showPendingNotice();
    await tauri.event.listen('state-changed', (e) => {
      const p = e && e.payload;
      if (p && typeof p.normal_available === 'boolean') normalAvailable = p.normal_available;
      scheduleRefresh();
    });
    await tauri.event.listen('window-visibility', (e) => {
      const p = e && e.payload;
      if (p && typeof p.visible === 'boolean') setTauriVisible(p.visible);
    });
    try {
      const w = tauri.window && tauri.window.getCurrentWindow();
      if (w) await w.onFocusChanged(queryTauriVisible);
    } catch (_) {
      /* window API unavailable: the Rust event and visibilityState still work */
    }
    await queryTauriVisible();
    await refresh();
    // Latency and hot-plugged devices: a slow refresh while the window is visible.
    setInterval(() => {
      if (windowShown() && !busy && !hotkeyCapturing) refresh();
    }, 10000);
  }

  init().catch((e) => showNotice(errMsg(e)));
})();
