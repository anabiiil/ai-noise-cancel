'use strict';

// Every user-facing string of the UI lives here, in Arabic (`ar`) and English
// (`en`) with the same keys; `node app/dev/check-strings.mjs` checks that.
// The native tray labels are built in Rust (tray.rs) and are the only
// exception. Numbers are formatted by app.js with Western digits;
// `{n}`-style placeholders are filled by `fmt()` in app.js. app.js picks the
// tree for the saved language.
const STRINGS = Object.freeze({
  ar: Object.freeze({
    appTitle: 'AI Noise Cancel',

    // The top-bar switch names the other language in its own script.
    lang: {
      switchTo: 'English',
      switchToAria: 'Switch to English',
    },

    units: { db: 'dB', ms: 'ms' },

    // Hotkey display: macOS shows glyphs, other systems show names.
    keys: {
      mac: { cmdOrCtrl: '\u2318', ctrl: '\u2303', alt: '\u2325', shift: '\u21E7', super: '\u2318' },
      pc: { cmdOrCtrl: 'Ctrl', ctrl: 'Ctrl', alt: 'Alt', shift: 'Shift', super: 'Win' },
    },

    chip: {
      off: 'متوقف',
      normal: 'التنضيف شغال',
      autoBypassed: 'اتوقف تلقائياً',
      deviceLost: 'جهاز مش موجود',
      stopped: 'مش شغال',
    },

    banners: {
      saveBlocked:
        'مش هنقدر نحفظ الإعدادات: ملف الإعدادات مش اتقرأ أو معملناش له نسخة احتياطية. التغييرات هتشتغل، بس هتضيع لما تقفل التطبيق.',
      autoBypassed: 'تم إيقاف التنضيف تلقائياً بسبب ضغط على الجهاز',
      resume: 'رجّع التشغيل',
      aiAutoDisabled: 'التنضيف بالذكاء الاصطناعي اتقفل تلقائياً لأن الجهاز مضغوط',
      aiResume: 'رجّعه',
      deviceLost: 'المايك/المخرج مش موجود. هنرجع لوحدنا أول ما يرجع',
      engineStopped:
        'مفيش صوت خارج للمايك الافتراضي: الأجهزة المحفوظة مش متاحة أو مقدرناش نشغّلها. بنحاول تاني لوحدنا كل ثانيتين.',
      retry: 'أعد المحاولة',
    },

    setup: {
      title: 'محتاجين مايك افتراضي',
      lead:
        'التطبيق بيبعت الصوت النضيف لمايك افتراضي، وإنت بتختاره كمايك في برنامج المكالمات. المايك الافتراضي مش جاي مع التطبيق، لازم تسطّبه مرة واحدة.',
      recommended: 'الأنسب لجهازك',
      macTitle: 'ماك: BlackHole 2ch',
      macLinkText: 'existential.audio/blackhole',
      macLink: 'https://existential.audio/blackhole/',
      winTitle: 'ويندوز: VB-Cable',
      winLinkText: 'vb-audio.com/Cable',
      winLink: 'https://vb-audio.com/Cable/',
      copyLink: 'انسخ الرابط',
      linkCopied: 'الرابط اتنسخ. افتحه في المتصفح.',
      linkCopyFailed: 'معرفناش ننسخ الرابط. انسخه من الصفحة يدوياً.',
      howTitle: 'إزاي تستخدمه في المكالمات',
      howSteps: [
        'سطّب المايك الافتراضي وأعد تشغيل الجهاز لو طلب منك.',
        'ارجع هنا واضغط "أعد الفحص".',
        'افتح Zoom أو Meet أو Teams، ومن إعدادات الصوت اختار المايك الافتراضي كميكروفون: "BlackHole 2ch" على ماك، أو "CABLE Output" على ويندوز.',
      ],
      recheck: 'أعد الفحص',
      rechecking: 'بنفحص…',
      stillMissing: 'لسه مش لاقيين مايك افتراضي. تأكد إنك سطّبته وجرّب تاني.',
    },

    firstRun: {
      title: 'قبل ما نبدأ',
      hotkeyLead: 'اختصار الإيقاف والتشغيل السريع:',
      hotkeyNote: 'اضغطه في أي وقت وإنت في أي برنامج عشان تتخطى التنضيف فوراً وترجع للمايك العادي.',
      crashTitle: 'لو التطبيق اتقفل فجأة',
      crashBody:
        'المايك الافتراضي هيبقى صامت، والناس مش هتسمعك. ساعتها اختار المايك الحقيقي بتاعك في برنامج المكالمات.',
      trayTitle: 'قفل النافذة',
      trayBodyQuit:
        'قفل النافذة بيقفل التطبيق خالص وبيسيب المايك. افتحه تاني لما تدخل ميتينج. لو عايزه يفضل شغال في الخلفية، فعّل ده من "عام".',
      trayBodyBackground: 'قفل النافذة بيخلي التطبيق شغال في الخلفية. للخروج استخدم "خروج" من قايمة الأيقونة.',
      ok: 'تمام',
    },

    mode: {
      title: 'الوضع',
      off: 'إيقاف',
      normal: 'عادي',
      ai: 'ذكاء اصطناعي',
      soon: 'قريباً',
      hintNeedsCalibration: 'وضع "عادي" هيتفتح بعد ما تعاير المايك.',
      hintNameOnly: 'المايك ده محتاج تأكيد المعايرة قبل وضع "عادي".',
      hintNoEngine: 'اختار المايك والمخرج عشان وضع "عادي" يشتغل.',
      hintEngineStopped: 'وضع "عادي" هيرجع أول ما الصوت يشتغل على الأجهزة المحفوظة.',
      hintBusy: 'استنى لحد ما العملية الحالية تخلص.',
    },

    devices: {
      title: 'الأجهزة',
      input: 'المايك',
      output: 'المخرج (المايك الافتراضي)',
      channel: 'قناة المايك',
      allChannels: 'كل القنوات (دمج)',
      channelN: 'القناة {n}',
      missing: '(مش موجود) {name}',
      none: 'مفيش أجهزة متاحة',
      choose: 'اختار…',
      switching: 'بنبدّل الأجهزة…',
      apply: 'تطبيق',
      applyHint: 'اتأكد من المايك والمخرج، وبعدين اضغط "تطبيق" عشان نبدأ.',
    },

    cal: {
      title: 'المعايرة',
      intro: 'عشان نعرف مين قريب ومين بعيد، لازم نعرف صوتك من المسافة العادية.',
      statusNone: 'المايك ده لسه مش معاير.',
      statusExact: 'المايك ده معاير: صوتك {level} على مسافة {cm} سم.',
      nameOnlyPrompt: 'المايك ده شكله اتغير. تعيد المعايرة؟',
      nameOnlyRedo: 'إعادة المعايرة',
      nameOnlyKeep: 'استخدم القديمة',
      step1: 'الخطوة 1: ضوضاء المكان',
      step2: 'الخطوة 2: صوتك',
      silenceButton: 'اسكت ثانيتين',
      speechButton: 'اتكلم عادي 3 ثواني',
      distanceLabel: 'المسافة بينك وبين المايك (سم)',
      needSilenceFirst: 'ابدأ بالخطوة 1.',
      listenSilence: 'اسكت… {n}',
      listenSpeech: 'اتكلم عادي… {n}',
      processing: 'بنحلل التسجيل…',
      silenceDone: 'تمام، سجلنا الضوضاء (مستوى {floor}). كمّل للخطوة 2.',
      speechDone: 'تمت المعايرة: صوتك {level} على مسافة {cm} سم.',
      distanceInvalid: 'اكتب مسافة بين {min} و{max} سم.',
    },

    tune: {
      title: 'الضبط',
      maxDistance: 'أبعد مسافة مسموعة',
      maxDistanceValue: '{n} سم',
      maxDistanceHelp: 'أي صوت أبعد من كده بيتكتم.',
      noise: 'قوة تقليل الضوضاء',
      noiseValue: '{n}',
      noiseHelp: 'بيتحكم في المنضّف العادي: أعلى = ضوضاء أقل، لكن الصوت ممكن يبقى أقل طبيعية.',
      noiseHelpAi: 'مع الذكاء الاصطناعي بيحدد أقصى قد إيه الدوشة تتشال: أعلى = دوشة أقل، وعلى 1 بيشيلها كلها.',
      ai: 'تنضيف بالذكاء الاصطناعي',
      aiHelp: 'بيشيل الدوشة اللي ورا صوتك (مراوح، تكييف، كيبورد، شارع) ويسيب صوتك طبيعي، بس بيزوّد التأخير شوية.',
      aiLoading: 'بيجهّز…',
      aiFailed: 'التنضيف بالذكاء الاصطناعي مش متاح دلوقتي، وشغالين بالمنضّف العادي.',
      range: 'درجة كتم الصوت البعيد',
      rangeOptions: {
        full: 'كتم كامل',
        m60: '−60 dB',
        m40: '−40 dB',
        m20: '−20 dB',
      },
    },

    meter: {
      title: 'المستوى المباشر',
      levelAria: 'مستوى صوت المايك',
      threshold: 'عتبة الفتح: {db}',
      thresholdNone: 'عتبة الفتح: —',
      level: 'المستوى: {db}',
      near: 'قريب',
      far: 'بعيد',
      off: 'متوقف',
      distance: 'المسافة التقريبية: {n} سم',
      distanceNone: 'المسافة التقريبية: —',
      latency: 'التأخير المضاف: {n}',
      latencyNone: 'التأخير المضاف: —',
      latencyWarn: 'التأخير أعلى من المستهدف ({n}). لو لاحظت تأخير في المكالمة، جرّب أجهزة تانية.',
      latencyHigh:
        'التأخير عالي (أكتر من {n}) وممكن يبان في المكالمة. قلّل حجم الـ buffer في إعدادات الصوت أو جرّب أجهزة تانية.',
    },

    general: {
      title: 'عام',
      hotkey: 'اختصار الإيقاف والتشغيل',
      hotkeyChange: 'غيّر الاختصار',
      hotkeyCancel: 'إلغاء',
      hotkeyListening: 'اضغط الاختصار الجديد… (Esc للإلغاء)',
      hotkeyNeedsModifier: 'لازم مفتاح تعديل (Ctrl أو ⌥ أو ⌘) مع حرف أو رقم.',
      hotkeyInactive: 'غير مفعّل',
      startAtLogin: 'شغّل التطبيق مع بداية الجهاز',
      keepRunning: 'كمّل شغال في الخلفية لما أقفل النافذة',
      keepRunningHelp: 'لو مقفول، قفل النافذة بيقفل التطبيق خالص ويسيب المايك.',
    },

    notice: {
      close: 'إغلاق',
    },

    // Backend error code -> message.
    errors: {
      needs_calibration: 'لازم تعاير المايك الأول قبل وضع "عادي".',
      needs_silence: 'ابدأ بخطوة السكوت الأول (اسكت ثانيتين).',
      not_enough_speech:
        'مسمعناش كلام كفاية. اتكلم بصوت عادي وقرّب من المايك، وتأكد إنه مش مكتوم، وجرّب تاني.',
      no_engine: 'الصوت مش شغال دلوقتي. اختار المايك والمخرج الأول.',
      device_lost: 'المايك أو المخرج مش موجود دلوقتي. وصّله وجرّب تاني.',
      busy: 'في عملية شغالة دلوقتي. استنى لحظة وجرّب تاني.',
      capture_failed: 'التسجيل فشل. جرّب تاني.',
      device_changed: 'الجهاز اتغير أثناء التسجيل. أعد المحاولة.',
      engine_start_failed:
        'مقدرناش نشغّل الصوت على الأجهزة دي. جرّب أجهزة تانية، وتأكد إن التطبيق مسموح له يستخدم المايك.',
      no_devices: 'اختار المايك والمخرج الأول.',
      devices_missing: 'المايك أو المخرج المحفوظ مش موجود دلوقتي. وصّله وجرّب تاني، أو اختار أجهزة تانية.',
      invalid_value: 'القيمة مش صحيحة.',
      save_failed: 'التغيير اتطبّق، بس معرفناش نحفظه في ملف الإعدادات.',
      hotkey_invalid: 'الاختصار ده مش صالح. استخدم مفتاح تعديل (Ctrl أو ⌥ أو ⌘) مع حرف أو رقم.',
      hotkey_unavailable: 'الاختصار ده مستخدم في برنامج تاني. جرّب اختصار مختلف.',
      autostart_failed: 'معرفناش نظبط التشغيل مع بداية الجهاز.',
      no_name_only_match: 'مفيش معايرة قديمة تناسب المايك ده.',
      internal: 'حصلت مشكلة داخلية. جرّب تاني.',
      unknown: 'حصلت مشكلة غير متوقعة. جرّب تاني.',
    },
  }),

  en: Object.freeze({
    appTitle: 'AI Noise Cancel',

    // The top-bar switch names the other language in its own script.
    lang: {
      switchTo: 'العربية',
      switchToAria: 'التبديل إلى العربية',
    },

    units: { db: 'dB', ms: 'ms' },

    // Hotkey display: macOS shows glyphs, other systems show names.
    keys: {
      mac: { cmdOrCtrl: '\u2318', ctrl: '\u2303', alt: '\u2325', shift: '\u21E7', super: '\u2318' },
      pc: { cmdOrCtrl: 'Ctrl', ctrl: 'Ctrl', alt: 'Alt', shift: 'Shift', super: 'Win' },
    },

    chip: {
      off: 'Off',
      normal: 'Cleaning on',
      autoBypassed: 'Turned off automatically',
      deviceLost: 'Device missing',
      stopped: 'Not running',
    },

    banners: {
      saveBlocked:
        "Settings can't be saved: the settings file couldn't be read or backed up. Changes still work, but they'll be lost when you quit.",
      autoBypassed: 'Cleaning was turned off automatically because the computer was overloaded',
      resume: 'Turn back on',
      aiAutoDisabled: 'AI cleanup was turned off automatically because the computer was overloaded',
      aiResume: 'Turn back on',
      deviceLost: "The mic or output is missing. We'll pick up again as soon as it's back",
      engineStopped:
        "No audio is reaching the virtual mic: the saved devices aren't available or couldn't be started. Retrying every 2 seconds.",
      retry: 'Try again',
    },

    setup: {
      title: 'A virtual mic is needed',
      lead:
        "The app sends your cleaned voice to a virtual mic, which you pick as the microphone in your call app. The virtual mic doesn't come with the app; install it once.",
      recommended: 'Best for this computer',
      macTitle: 'Mac: BlackHole 2ch',
      macLinkText: 'existential.audio/blackhole',
      macLink: 'https://existential.audio/blackhole/',
      winTitle: 'Windows: VB-Cable',
      winLinkText: 'vb-audio.com/Cable',
      winLink: 'https://vb-audio.com/Cable/',
      copyLink: 'Copy link',
      linkCopied: 'Link copied. Open it in your browser.',
      linkCopyFailed: "Couldn't copy the link. Copy it from this page instead.",
      howTitle: 'Using it in calls',
      howSteps: [
        'Install the virtual mic, and restart the computer if asked.',
        'Come back here and click "Check again".',
        'Open Zoom, Meet or Teams and, in its audio settings, pick the virtual mic as the microphone: "BlackHole 2ch" on Mac, or "CABLE Output" on Windows.',
      ],
      recheck: 'Check again',
      rechecking: 'Checking…',
      stillMissing: "Still no virtual mic found. Make sure it's installed and try again.",
    },

    firstRun: {
      title: 'Before you start',
      hotkeyLead: 'Quick on/off shortcut:',
      hotkeyNote: 'Press it any time, in any app, to skip cleaning at once and go back to your plain mic.',
      crashTitle: 'If the app closes unexpectedly',
      crashBody:
        "The virtual mic goes silent and people won't hear you. Switch your call app back to your real mic.",
      trayTitle: 'Closing the window',
      trayBodyQuit:
        'Closing the window quits the app and releases the mic. Open it again before your next meeting. To keep it running in the background, turn that on under "General".',
      trayBodyBackground: 'Closing the window keeps the app running in the background. To quit, use "Quit" in the app icon\'s menu.',
      ok: 'Got it',
    },

    mode: {
      title: 'Mode',
      off: 'Off',
      normal: 'Normal',
      ai: 'AI',
      soon: 'Soon',
      hintNeedsCalibration: 'Normal unlocks once you calibrate the mic.',
      hintNameOnly: 'Confirm the calibration for this mic before using Normal.',
      hintNoEngine: 'Choose a mic and an output to use Normal.',
      hintEngineStopped: 'Normal comes back as soon as audio runs on the saved devices.',
      hintBusy: 'Wait for the current step to finish.',
    },

    devices: {
      title: 'Devices',
      input: 'Mic',
      output: 'Output (virtual mic)',
      channel: 'Mic channel',
      allChannels: 'All channels (mixed)',
      channelN: 'Channel {n}',
      missing: '{name} (missing)',
      none: 'No devices available',
      choose: 'Choose…',
      switching: 'Switching devices…',
      apply: 'Apply',
      applyHint: 'Check the mic and output, then click "Apply" to start.',
    },

    cal: {
      title: 'Calibration',
      intro: "To tell near from far, we need to hear your voice from your usual distance.",
      statusNone: "This mic isn't calibrated yet.",
      statusExact: 'This mic is calibrated: your voice is {level} at {cm} cm.',
      nameOnlyPrompt: 'This mic seems to have changed. Calibrate again?',
      nameOnlyRedo: 'Calibrate again',
      nameOnlyKeep: 'Use the old one',
      step1: 'Step 1: room noise',
      step2: 'Step 2: your voice',
      silenceButton: 'Stay quiet for 2 seconds',
      speechButton: 'Talk normally for 3 seconds',
      distanceLabel: 'Distance from you to the mic (cm)',
      needSilenceFirst: 'Start with step 1.',
      listenSilence: 'Stay quiet… {n}',
      listenSpeech: 'Talk normally… {n}',
      processing: 'Analyzing the recording…',
      silenceDone: 'Room noise recorded (level {floor}). Go on to step 2.',
      speechDone: 'Calibrated: your voice is {level} at {cm} cm.',
      distanceInvalid: 'Enter a distance between {min} and {max} cm.',
    },

    tune: {
      title: 'Tuning',
      maxDistance: 'Farthest distance let through',
      maxDistanceValue: '{n} cm',
      maxDistanceHelp: 'Any voice farther away than this is muted.',
      noise: 'Noise reduction strength',
      noiseValue: '{n}',
      noiseHelp: 'Controls the standard cleaner: higher means less noise, but your voice may sound less natural.',
      noiseHelpAi: 'With AI it sets how much noise may be removed: higher means less noise, and 1 removes all of it.',
      ai: 'AI cleanup',
      aiHelp: 'Removes noise behind your voice (fans, AC, keyboard, street) and keeps your voice natural, at the cost of a little extra delay.',
      aiLoading: 'Getting ready…',
      aiFailed: "AI cleanup isn't available right now; the standard cleaner is running instead.",
      range: 'How much to mute far voices',
      rangeOptions: {
        full: 'Fully mute',
        m60: '−60 dB',
        m40: '−40 dB',
        m20: '−20 dB',
      },
    },

    meter: {
      title: 'Live level',
      levelAria: 'Mic level',
      threshold: 'Open threshold: {db}',
      thresholdNone: 'Open threshold: —',
      level: 'Level: {db}',
      near: 'Near',
      far: 'Far',
      off: 'Off',
      distance: 'Approx. distance: {n} cm',
      distanceNone: 'Approx. distance: —',
      latency: 'Added delay: {n}',
      latencyNone: 'Added delay: —',
      latencyWarn: 'Delay is above target ({n}). If you notice lag in calls, try other devices.',
      latencyHigh:
        'Delay is high (over {n}) and may be noticeable in calls. Lower the buffer size in your audio settings or try other devices.',
    },

    general: {
      title: 'General',
      hotkey: 'On/off shortcut',
      hotkeyChange: 'Change shortcut',
      hotkeyCancel: 'Cancel',
      hotkeyListening: 'Press the new shortcut… (Esc to cancel)',
      hotkeyNeedsModifier: 'Use a modifier key (Ctrl, ⌥ or ⌘) with a letter or number.',
      hotkeyInactive: 'Not active',
      startAtLogin: 'Start the app when the computer starts',
      keepRunning: 'Keep running in the background when I close the window',
      keepRunningHelp: 'When off, closing the window quits the app and releases the mic.',
    },

    notice: {
      close: 'Close',
    },

    // Backend error code -> message.
    errors: {
      needs_calibration: 'Calibrate the mic before using Normal.',
      needs_silence: 'Do the quiet step first (stay quiet for 2 seconds).',
      not_enough_speech:
        "We didn't hear enough speech. Talk at a normal volume, move closer to the mic, make sure it isn't muted, and try again.",
      no_engine: "Audio isn't running right now. Choose a mic and an output first.",
      device_lost: 'The mic or output is missing right now. Plug it in and try again.',
      busy: 'Something else is in progress. Wait a moment and try again.',
      capture_failed: 'Recording failed. Try again.',
      device_changed: 'The device changed during recording. Try again.',
      engine_start_failed:
        "Couldn't start audio on these devices. Try other devices, and make sure the app is allowed to use the mic.",
      no_devices: 'Choose a mic and an output first.',
      devices_missing: 'The saved mic or output is missing right now. Plug it in and try again, or choose other devices.',
      invalid_value: "That value isn't valid.",
      save_failed: "The change is applied, but it couldn't be saved to the settings file.",
      hotkey_invalid: "That shortcut isn't valid. Use a modifier key (Ctrl, ⌥ or ⌘) with a letter or number.",
      hotkey_unavailable: 'Another app is already using that shortcut. Try a different one.',
      autostart_failed: "Couldn't change starting with the computer.",
      no_name_only_match: 'No earlier calibration fits this mic.',
      internal: 'Something went wrong inside the app. Try again.',
      unknown: 'Something unexpected went wrong. Try again.',
    },
  }),
});
