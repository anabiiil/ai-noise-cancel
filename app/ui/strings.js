'use strict';

// Every user-facing string of the UI lives here (the native tray labels are
// built in Rust before any webview exists and are the only exception).
// Numbers are formatted by app.js with Western digits; `{n}`-style
// placeholders are filled by `fmt()` in app.js.
const STR = Object.freeze({
  appTitle: 'AI Noise Cancel',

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
});
