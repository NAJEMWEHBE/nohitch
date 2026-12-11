/**
 * Centralized i18n-ready dictionary for the Controls tab, Controls Guide,
 * PlayStation accessible glyph labels, and the Quick Guide Controls card.
 *
 * Keys follow the canonical `controls.*` and `quickGuide.controls.*` namespaces
 * so wiring into `feat/multi-language` and `dev/quick-guide` is a direct merge.
 */

export type ControlsLocale = 'en' | 'ar';

export const CONTROLS_STRINGS = {
  en: {
    // Rail & tab header
    'controls.tabLabel': 'Controls',
    'controls.title': 'Controls Guide & Prompt Profile',
    'controls.subtitle':
      'See how each in-game Xbox prompt maps to your PlayStation pad, Xbox pad, or PC keyboard & mouse.',

    // Prompt Profile switcher
    'controls.profile.heading': 'Prompt Profile',
    'controls.profile.hint':
      'Auto follows the last controller or keyboard & mouse you used. Lock a profile if a translation layer reports the wrong pad.',
    'controls.profile.auto': 'Auto',
    'controls.profile.playstation': 'PlayStation',
    'controls.profile.xbox': 'Xbox',
    'controls.profile.pc': 'PC Keyboard & Mouse',
    'controls.profile.returnToAuto': 'Return to Auto',
    'controls.profile.activeSummary': 'Showing {profile} prompts',
    'controls.profile.lockedSummary': 'Locked to {profile}',

    // Test strip slot (Ticket 06 mounts live tester here)
    'controls.testStrip.label': 'Input test strip',
    'controls.testStrip.standby':
      'Controller and keyboard test area — live input highlight connects here.',
    'controls.testStrip.title': 'Press any button to test',
    'controls.testStrip.liveSdl': 'Live: press a controller button, a key or a mouse button.',
    'controls.testStrip.liveFallback':
      'Live: Xbox controllers, keys and mouse buttons light up here.',
    'controls.testStrip.idle':
      'Keys and mouse buttons light up here. The controller test runs while this tab is in front.',
    'controls.testStrip.paused':
      'Paused while game is running — active device shown from live status',
    'controls.testStrip.activeDevice': 'Active device: {device}',
    'controls.testStrip.captureOff': 'Test paused while you pick a key.',
    'controls.testStrip.pressedLabel': 'Inputs pressed now',
    'controls.testStrip.hint.notDetected':
      'No controller detected. Plug it in or pair it, then press a button.',
    'controls.testStrip.hint.remoteDesktop':
      'Remote Desktop: controllers plugged into this PC do not show in a remote session.',
    'controls.testStrip.hint.sdlMissing':
      'Copy SDL3.dll beside NoHitch to test PlayStation pads. Xbox pads still light up.',
    'controls.testStrip.input.guide': 'Home button',
    'controls.testStrip.input.touchpad': 'Touchpad',

    // Diagnostics & banners
    'controls.error.brokenTitle': 'Keymap file has an invalid line (line {line})',
    'controls.error.brokenBody':
      'Last valid bindings are kept active until line {line} is fixed: {text}',
    'controls.error.genericTitle': 'Keymap could not be read cleanly',
    'controls.error.genericBody':
      'Last valid bindings are kept active. Details: {error}',
    'controls.readOnly.title': 'Custom Keymap override is read-only',
    'controls.readOnly.body':
      'LARP_MNK_BINDINGS points to {path}. Edit that file directly to change Prompt Profile or keys.',
    'controls.noFile.notice':
      'No personal Keymap file exists yet — showing the shipped defaults. Switching Prompt Profile creates your per-user Keymap automatically.',

    // Groups
    'controls.group.movement': 'Movement',
    'controls.group.camera': 'Camera / Aim',
    'controls.group.actions': 'Actions',
    'controls.group.menus': 'Menus / Map',

    // Table headers & slot labels
    'controls.col.action': 'Action',
    'controls.col.xboxRef': 'Original game prompt (Xbox)',
    'controls.col.activePlayStation': 'PlayStation controller',
    'controls.col.activeXbox': 'Xbox controller',
    'controls.col.activePc': 'PC Keyboard & Mouse',
    'controls.slot.primary': 'Primary',
    'controls.slot.secondary': 'Secondary',
    'controls.slot.unbound': 'Unbound',
    'controls.slot.extraCount': '+{count} more',
    'controls.badge.linked': 'Shared default',
    'controls.menuMouse.note':
      'Menu mouse is on: left click confirms, right click goes back, wheel scrolls menus.',

    // Optional keyboard look toggle
    'controls.optionalLook.label': 'Optional keyboard look',
    'controls.optionalLook.hint':
      'Show Look Up, Look Down, Look Left, and Look Right rows (unbound by default; mouse controls the camera).',

    // Canonical action labels
    'controls.action.moveUp': 'Move forward',
    'controls.action.moveDown': 'Move back',
    'controls.action.moveLeft': 'Move left',
    'controls.action.moveRight': 'Move right',
    'controls.action.sprint': 'Sprint',
    'controls.action.ls': 'Left stick click',
    'controls.action.lt': 'Aim (left trigger)',
    'controls.action.rt': 'Fire / Attack (right trigger)',
    'controls.action.rs': 'Right stick click',
    'controls.action.lookUp': 'Look up',
    'controls.action.lookDown': 'Look down',
    'controls.action.lookLeft': 'Look left',
    'controls.action.lookRight': 'Look right',
    'controls.action.a': 'Confirm / Interact',
    'controls.action.b': 'Back / Dodge',
    'controls.action.x': 'Reload / Use',
    'controls.action.y': 'Switch / Special',
    'controls.action.lb': 'Left bumper',
    'controls.action.rb': 'Right bumper',
    'controls.action.menu': 'Pause menu',
    'controls.action.view': 'Map / View',
    'controls.action.dpadUp': 'D-Pad up',
    'controls.action.dpadDown': 'D-Pad down',
    'controls.action.dpadLeft': 'D-Pad left',
    'controls.action.dpadRight': 'D-Pad right',

    // PlayStation accessible glyph labels (used on SVG aria-label and screen-reader row summary)
    'controls.ps.cross': 'PlayStation Cross',
    'controls.ps.circle': 'PlayStation Circle',
    'controls.ps.square': 'PlayStation Square',
    'controls.ps.triangle': 'PlayStation Triangle',
    'controls.ps.l1': 'PlayStation L1',
    'controls.ps.r1': 'PlayStation R1',
    'controls.ps.l2': 'PlayStation L2',
    'controls.ps.r2': 'PlayStation R2',
    'controls.ps.l3': 'PlayStation L3',
    'controls.ps.r3': 'PlayStation R3',
    'controls.ps.options': 'PlayStation Options',
    'controls.ps.create': 'PlayStation Create',
    'controls.ps.dpad-up': 'PlayStation D-Pad Up',
    'controls.ps.dpad-down': 'PlayStation D-Pad Down',
    'controls.ps.dpad-left': 'PlayStation D-Pad Left',
    'controls.ps.dpad-right': 'PlayStation D-Pad Right',
    'controls.ps.l-stick-up': 'PlayStation Left Stick Up',
    'controls.ps.l-stick-down': 'PlayStation Left Stick Down',
    'controls.ps.l-stick-left': 'PlayStation Left Stick Left',
    'controls.ps.l-stick-right': 'PlayStation Left Stick Right',
    'controls.ps.r-stick-up': 'PlayStation Right Stick Up',
    'controls.ps.r-stick-down': 'PlayStation Right Stick Down',
    'controls.ps.r-stick-left': 'PlayStation Right Stick Left',
    'controls.ps.r-stick-right': 'PlayStation Right Stick Right',

    // Screen-reader row summary template
    'controls.row.aria': '{action}. Game prompt: Xbox {xbox}. Active control: {active}.',

    // PC Keymap editor (Ticket 05)
    'controls.editor.resetDefaults': 'Reset to Defaults',
    'controls.editor.resetDone': 'Keymap reset to shipped defaults.',
    'controls.editor.clickToBind': 'Click to bind {slot} key for {action}',
    'controls.editor.clearSlot': 'Clear {slot} binding for {action}',
    'controls.editor.capturingShort': 'Press key…',
    'controls.editor.capturingBanner':
      'Listening for {action} ({slot}): Press key or mouse button… Esc to cancel.',
    'controls.editor.cancelCapture': 'Cancel',
    'controls.editor.swapped':
      'Swapped: {action} is now {key}; {otherAction} moved to {replacedWith}.',
    'controls.editor.swappedCleared':
      'Swapped: {action} is now {key}; {otherAction} was cleared.',
    'controls.editor.refusedHotkey':
      '{key} is reserved for NoHitch hotkeys (F1 / F9 / F10) and cannot be bound.',
    'controls.editor.refusedChord':
      'Alt+Enter toggles fullscreen and cannot be bound. Alt and Enter alone stay bindable.',
    'controls.editor.refusedDiagnostics':
      '{key} is reserved for diagnostics builds (F7 / F8) and cannot be bound.',
    'controls.editor.refusedInvalid':
      'That key cannot be bound in NoHitch.',

    // Mouse & Movement Feel panel (Ticket 05)
    'controls.feel.heading': 'Mouse & Movement Feel',
    'controls.feel.subtitle':
      'Changes reload live in the running Runtime within a second (except Native Aim, which applies after restart).',
    'controls.feel.aimSensitivity': 'Mouse Look Sensitivity',
    'controls.feel.aimSensitivityHint':
      'Native 1:1 camera look speed (AimSensitivity in radians per mouse count).',
    'controls.feel.aimSensitivityRaw': '{raw} rad/count',
    'controls.feel.wheelSensitivity': 'Wheel / Stick Mouse Sensitivity',
    'controls.feel.wheelSensitivityHint':
      'Mouse speed on the weapon wheel and on builds without native mouse look (Sensitivity).',
    'controls.feel.wheelSensitivityRaw': 'Raw {raw}',
    'controls.feel.invertY': 'Invert Y',
    'controls.feel.invertYHint':
      'Flips vertical mouse look on both native camera look and stick-emulated look.',
    'controls.feel.sprintMode': 'Sprint Mode',
    'controls.feel.sprintModeHint':
      'Choose how your Sprint key triggers sprinting in game.',
    'controls.feel.sprint.click': 'Click to sprint',
    'controls.feel.sprint.hold': 'Hold to sprint',
    'controls.feel.sprint.tap': 'Tap to sprint',
    'controls.feel.sprint.holda': 'Hold A to sprint',
    'controls.feel.menuMouse': 'Menu Mouse',
    'controls.feel.menuMouseHint':
      'Point, click, and scroll on game menus and the map (separate from world bindings).',
    'controls.feel.nativeAim': 'Native Aim',
    'controls.feel.nativeAimHint':
      'Uses direct 1:1 mouse camera look. Requires restarting the Runtime to take effect.',
    'controls.feel.profileIndicator': 'Profile Indicator',
    'controls.feel.profileIndicatorHint':
      'Shows a 2-second in-game corner notice when your active Prompt Profile switches.',

    // Quick Guide Controls card contract (`quickGuide.controls.*`)
    'quickGuide.controls.title': 'Controls',
    'quickGuide.controls.headline': 'Your Controls: PS5, Xbox & PC',
    'quickGuide.controls.summary':
      'Switch smoothly between Auto, PlayStation, Xbox, and PC Keyboard & Mouse prompts, press F1 in-game for a quick controls peek, and verify every button live in the Controls tab.',
    'quickGuide.controls.cta': 'Open Controls',
    'quickGuide.controls.highlight1':
      'Auto follows the last controller or keyboard & mouse you used; lock PlayStation, Xbox, or PC anytime.',
    'quickGuide.controls.highlight2':
      'Press F1 while playing for an in-game controls peek, or F10 for the full Controls page.',
    'quickGuide.controls.highlight3':
      'Use the live button tester in the Controls tab to confirm your pad, keys, and mouse respond before play.',
  },
  ar: {
    // Rail & tab header
    'controls.tabLabel': 'التحكم',
    'controls.title': 'دليل التحكم وملف الأيقونات',
    'controls.subtitle':
      'اعرف مقابل كل زر Xbox داخل اللعبة على يد PlayStation أو Xbox أو لوحة المفاتيح والفأرة.',

    // Prompt Profile switcher
    'controls.profile.heading': 'ملف الأيقونات',
    'controls.profile.hint':
      'الوضع التلقائي يتبع آخر جهاز استخدمته. يمكنك تثبيت ملف محدد إذا أظهر برنامج التحويل نوع يد مختلف.',
    'controls.profile.auto': 'تلقائي',
    'controls.profile.playstation': 'بلايستيشن',
    'controls.profile.xbox': 'إكس بوكس',
    'controls.profile.pc': 'لوحة المفاتيح والفأرة',
    'controls.profile.returnToAuto': 'العودة للتلقائي',
    'controls.profile.activeSummary': 'يعرض حالياً أزرار {profile}',
    'controls.profile.lockedSummary': 'مثبّت على {profile}',

    // Test strip slot
    'controls.testStrip.label': 'شريط اختبار الأزرار',
    'controls.testStrip.standby':
      'مساحة اختبار اليد ولوحة المفاتيح — يظهر هنا تمييز الأزرار المباشر.',
    'controls.testStrip.title': 'اضغط أي زر للاختبار',
    'controls.testStrip.liveSdl': 'مباشر: اضغط زرًا في يد التحكم أو مفتاحًا أو زر الفأرة.',
    'controls.testStrip.liveFallback':
      'مباشر: تضيء هنا أيادي إكس بوكس والمفاتيح وأزرار الفأرة.',
    'controls.testStrip.idle':
      'تضيء هنا المفاتيح وأزرار الفأرة. يعمل اختبار يد التحكم عندما تكون هذه الصفحة في المقدمة.',
    'controls.testStrip.paused':
      'الاختبار متوقف أثناء تشغيل اللعبة — الجهاز النشط معروض من الحالة المباشرة',
    'controls.testStrip.activeDevice': 'الجهاز النشط: {device}',
    'controls.testStrip.captureOff': 'الاختبار متوقف أثناء اختيار المفتاح.',
    'controls.testStrip.pressedLabel': 'المدخلات المضغوطة الآن',
    'controls.testStrip.hint.notDetected':
      'لم يتم العثور على يد تحكم. صِلها أو اقرنها، ثم اضغط زرًا.',
    'controls.testStrip.hint.remoteDesktop':
      'سطح المكتب البعيد: أيادي التحكم الموصولة بهذا الجهاز لا تظهر في الجلسة البعيدة.',
    'controls.testStrip.hint.sdlMissing':
      'انسخ ملف SDL3.dll بجانب NoHitch لاختبار أيادي بلايستيشن. أيادي إكس بوكس تضيء كالمعتاد.',
    'controls.testStrip.input.guide': 'زر الصفحة الرئيسية',
    'controls.testStrip.input.touchpad': 'لوحة اللمس',

    // Diagnostics & banners
    'controls.error.brokenTitle': 'ملف الأزرار يحتوي على سطر غير صالح (سطر {line})',
    'controls.error.brokenBody':
      'تم الإبقاء على آخر إعدادات سليمة حتى إصلاح السطر {line}: {text}',
    'controls.error.genericTitle': 'تعذّر قراءة ملف الأزرار بشكل كامل',
    'controls.error.genericBody':
      'تم الإبقاء على آخر إعدادات سليمة. التفاصيل: {error}',
    'controls.readOnly.title': 'ملف الأزرار المخصّص للقراءة فقط',
    'controls.readOnly.body':
      'المتغير LARP_MNK_BINDINGS يشير إلى {path}. عدّل الملف مباشرة لتغيير ملف الأيقونات أو الأزرار.',
    'controls.noFile.notice':
      'لا يوجد ملف أزرار شخصي بعد — تُعرض الإعدادات الافتراضية. اختيار ملف أيقونات ينشئ ملفك الشخصي تلقائياً.',

    // Groups
    'controls.group.movement': 'الحركة',
    'controls.group.camera': 'الكاميرا والتصويب',
    'controls.group.actions': 'الأوامر',
    'controls.group.menus': 'القوائم والخريطة',

    // Table headers & slot labels
    'controls.col.action': 'الأمر',
    'controls.col.xboxRef': 'زر اللعبة الأصلي (Xbox)',
    'controls.col.activePlayStation': 'يد بلايستيشن',
    'controls.col.activeXbox': 'يد إكس بوكس',
    'controls.col.activePc': 'لوحة المفاتيح والفأرة',
    'controls.slot.primary': 'أساسي',
    'controls.slot.secondary': 'بديل',
    'controls.slot.unbound': 'غير معيّن',
    'controls.slot.extraCount': '+{count} إضافية',
    'controls.badge.linked': 'مشترك افتراضياً',
    'controls.menuMouse.note':
      'فأرة القوائم مفعّلة: الزر الأيسر للتأكيد، والأيمن للرجوع، والعجلة للتمرير.',

    // Optional keyboard look toggle
    'controls.optionalLook.label': 'تحريك الكاميرا بلوحة المفاتيح (اختياري)',
    'controls.optionalLook.hint':
      'إظهار صفوف النظر للأعلى والأسفل واليسار واليمين (غير معيّنة افتراضياً لأن الفأرة تحرّك الكاميرا).',

    // Canonical action labels
    'controls.action.moveUp': 'التقدم للأمام',
    'controls.action.moveDown': 'الرجوع للخلف',
    'controls.action.moveLeft': 'التحرك لليسار',
    'controls.action.moveRight': 'التحرك لليمين',
    'controls.action.sprint': 'الركض السريع',
    'controls.action.ls': 'ضغط العصا اليسرى',
    'controls.action.lt': 'التصويب (الزناد الأيسر)',
    'controls.action.rt': 'إطلاق / هجوم (الزناد الأيمن)',
    'controls.action.rs': 'ضغط العصا اليمنى',
    'controls.action.lookUp': 'النظر للأعلى',
    'controls.action.lookDown': 'النظر للأسفل',
    'controls.action.lookLeft': 'النظر لليسار',
    'controls.action.lookRight': 'النظر لليمين',
    'controls.action.a': 'تأكيد / تفاعل',
    'controls.action.b': 'رجوع / تفادي',
    'controls.action.x': 'إعادة تعبئة / استخدام',
    'controls.action.y': 'تبديل / أمر خاص',
    'controls.action.lb': 'الكتف الأيسر',
    'controls.action.rb': 'الكتف الأيمن',
    'controls.action.menu': 'قائمة الإيقاف المؤقت',
    'controls.action.view': 'الخريطة / العرض',
    'controls.action.dpadUp': 'أسهم الاتجاه لأعلى',
    'controls.action.dpadDown': 'أسهم الاتجاه لأسفل',
    'controls.action.dpadLeft': 'أسهم الاتجاه لليسار',
    'controls.action.dpadRight': 'أسهم الاتجاه لليمين',

    // PlayStation accessible glyph labels
    'controls.ps.cross': 'بلايستيشن علامة X',
    'controls.ps.circle': 'بلايستيشن الدائرة',
    'controls.ps.square': 'بلايستيشن المربع',
    'controls.ps.triangle': 'بلايستيشن المثلث',
    'controls.ps.l1': 'بلايستيشن L1',
    'controls.ps.r1': 'بلايستيشن R1',
    'controls.ps.l2': 'بلايستيشن L2',
    'controls.ps.r2': 'بلايستيشن R2',
    'controls.ps.l3': 'بلايستيشن L3',
    'controls.ps.r3': 'بلايستيشن R3',
    'controls.ps.options': 'بلايستيشن Options',
    'controls.ps.create': 'بلايستيشن Create',
    'controls.ps.dpad-up': 'بلايستيشن سهم لأعلى',
    'controls.ps.dpad-down': 'بلايستيشن سهم لأسفل',
    'controls.ps.dpad-left': 'بلايستيشن سهم لليسار',
    'controls.ps.dpad-right': 'بلايستيشن سهم لليمين',
    'controls.ps.l-stick-up': 'بلايستيشن العصا اليسرى لأعلى',
    'controls.ps.l-stick-down': 'بلايستيشن العصا اليسرى لأسفل',
    'controls.ps.l-stick-left': 'بلايستيشن العصا اليسرى لليسار',
    'controls.ps.l-stick-right': 'بلايستيشن العصا اليسرى لليمين',
    'controls.ps.r-stick-up': 'بلايستيشن العصا اليمنى لأعلى',
    'controls.ps.r-stick-down': 'بلايستيشن العصا اليمنى لأسفل',
    'controls.ps.r-stick-left': 'بلايستيشن العصا اليمنى لليسار',
    'controls.ps.r-stick-right': 'بلايستيشن العصا اليمنى لليمين',

    // Screen-reader row summary template
    'controls.row.aria': '{action}. زر اللعبة: Xbox {xbox}. التحكم الفعّال: {active}.',

    // PC Keymap editor (Ticket 05 — Arabic copy ready for native speaker review)
    'controls.editor.resetDefaults': 'استعادة الافتراضي',
    'controls.editor.resetDone': 'تمت استعادة ملف الأزرار إلى الإعدادات الافتراضية.',
    'controls.editor.clickToBind': 'اضغط لتعيين مفتاح {slot} لأمر {action}',
    'controls.editor.clearSlot': 'مسح تعيين {slot} لأمر {action}',
    'controls.editor.capturingShort': 'اضغط مفتاحاً…',
    'controls.editor.capturingBanner':
      'بانتظار تعيين {action} ({slot}): اضغط مفتاحاً أو زر فأرة… اضغط Esc للإلغاء.',
    'controls.editor.cancelCapture': 'إلغاء',
    'controls.editor.swapped':
      'تم التبديل: {action} أصبح {key}؛ وانتقل {otherAction} إلى {replacedWith}.',
    'controls.editor.swappedCleared':
      'تم التبديل: {action} أصبح {key}؛ وتم تفريغ {otherAction}.',
    'controls.editor.refusedHotkey':
      'المفتاح {key} محجوز لاختصارات NoHitch (F1 / F9 / F10) ولا يمكن تعيينه.',
    'controls.editor.refusedChord':
      'اختصار Alt+Enter محجوز لتبديل ملء الشاشة ولا يمكن تعيينه. يمكنك تعيين Alt أو Enter كلٌّ على حدة.',
    'controls.editor.refusedDiagnostics':
      'المفتاح {key} محجوز لإصدارات التشخيص (F7 / F8) ولا يمكن تعيينه.',
    'controls.editor.refusedInvalid':
      'لا يمكن تعيين هذا المفتاح داخل NoHitch.',

    // Mouse & Movement Feel panel (Ticket 05 — Arabic copy ready for native speaker review)
    'controls.feel.heading': 'إحساس الفأرة والحركة',
    'controls.feel.subtitle':
      'تُطبَّق التعديلات مباشرة داخل اللعبة خلال ثانية (ما عدا التصويب الأصلي الذي يتطلب إعادة تشغيل اللعبة).',
    'controls.feel.aimSensitivity': 'حساسية تحريك الكاميرا بالفأرة',
    'controls.feel.aimSensitivityHint':
      'سرعة الكاميرا المباشرة 1:1 (AimSensitivity بوحدة راديان لكل حركة فأرة).',
    'controls.feel.aimSensitivityRaw': '{raw} rad/count',
    'controls.feel.wheelSensitivity': 'حساسية الفأرة للعجلة والعصا',
    'controls.feel.wheelSensitivityHint':
      'سرعة الفأرة في عجلة الأسلحة أو في الإصدارات دون التصويب الأصلي (Sensitivity).',
    'controls.feel.wheelSensitivityRaw': 'القيمة {raw}',
    'controls.feel.invertY': 'عكس المحور العمودي (Invert Y)',
    'controls.feel.invertYHint':
      'يعكس حركة الفأرة للأعلى والأسفل في التصويب الأصلي ومحاكاة العصا معاً.',
    'controls.feel.sprintMode': 'نمط الركض السريع',
    'controls.feel.sprintModeHint':
      'اختر الطريقة التي يفعّل بها مفتاح الركض السريع داخل اللعبة.',
    'controls.feel.sprint.click': 'ضغطة للركض',
    'controls.feel.sprint.hold': 'الضغط المستمر للركض',
    'controls.feel.sprint.tap': 'النقر للركض',
    'controls.feel.sprint.holda': 'الضغط المستمر على A للركض',
    'controls.feel.menuMouse': 'فأرة القوائم',
    'controls.feel.menuMouseHint':
      'تتيح التأشير والنقر والتمرير داخل القوائم والخريطة (منفصلة عن أزرار اللعب).',
    'controls.feel.nativeAim': 'التصويب الأصلي بالفأرة (Native Aim)',
    'controls.feel.nativeAimHint':
      'يستخدم تحريك كاميرا مباشر 1:1. يتطلب إعادة تشغيل الـ Runtime لتفعيل التغيير.',
    'controls.feel.profileIndicator': 'إشعار تبديل ملف الأيقونات',
    'controls.feel.profileIndicatorHint':
      'يعرض إشعاراً هادئاً لمدة ثانيتين في الزاوية داخل اللعبة عند تبديل ملف الأيقونات.',

    // Quick Guide Controls card contract (`quickGuide.controls.*`)
    'quickGuide.controls.title': 'التحكم',
    'quickGuide.controls.headline': 'أدوات التحكم: PS5 وإكس بوكس والحاسب',
    'quickGuide.controls.summary':
      'بدّل بسلاسة بين التلقائي وبلايستيشن وإكس بوكس ولوحة المفاتيح والفأرة، واضغط F1 داخل اللعبة لمعاينة سريعة للأزرار، واختبر كل زر مباشرة في تبويب التحكم.',
    'quickGuide.controls.cta': 'افتح التحكم',
    'quickGuide.controls.highlight1':
      'الوضع التلقائي يتبع آخر يد تحكم أو لوحة مفاتيح وفأرة استخدمتها، ويمكنك تثبيت بلايستيشن أو إكس بوكس أو الحاسب في أي وقت.',
    'quickGuide.controls.highlight2':
      'اضغط F1 أثناء اللعب لمعاينة سريعة للأزرار، أو F10 لفتح صفحة التحكم الكاملة.',
    'quickGuide.controls.highlight3':
      'استخدم أداة الاختبار المباشر للأزرار في تبويب التحكم للتأكد من استجابة اليد والمفاتيح والفأرة قبل اللعب.',
  },
} as const;

export type ControlsStringKey = keyof typeof CONTROLS_STRINGS.en;

export function isRtlLocale(locale: ControlsLocale): boolean {
  return locale === 'ar';
}

export function tControls(
  locale: ControlsLocale,
  key: ControlsStringKey,
  params?: Record<string, string | number>
): string {
  const dict = CONTROLS_STRINGS[locale] ?? CONTROLS_STRINGS.en;
  let text: string = dict[key] ?? CONTROLS_STRINGS.en[key];
  if (params) {
    for (const [k, v] of Object.entries(params)) {
      text = text.replaceAll(`{${k}}`, String(v));
    }
  }
  return text;
}

/**
 * Ready-to-drop-in Quick Guide Controls card descriptor.
 * When `dev/quick-guide` and `feat/multi-language` merge, wire this card directly
 * into the Quick Guide card list with zero structural conflicts.
 */
export interface QuickGuideCardDescriptor {
  readonly id: 'controls';
  readonly tab: 'controls';
  readonly titleKey: ControlsStringKey;
  readonly headlineKey: ControlsStringKey;
  readonly summaryKey: ControlsStringKey;
  readonly ctaKey: ControlsStringKey;
  readonly highlightKeys: readonly ControlsStringKey[];
}

export const QUICK_GUIDE_CONTROLS_CARD: QuickGuideCardDescriptor = {
  id: 'controls',
  tab: 'controls',
  titleKey: 'quickGuide.controls.title',
  headlineKey: 'quickGuide.controls.headline',
  summaryKey: 'quickGuide.controls.summary',
  ctaKey: 'quickGuide.controls.cta',
  highlightKeys: [
    'quickGuide.controls.highlight1',
    'quickGuide.controls.highlight2',
    'quickGuide.controls.highlight3',
  ],
};

export interface LocalizedQuickGuideCard {
  id: 'controls';
  tab: 'controls';
  dir: 'ltr' | 'rtl';
  title: string;
  headline: string;
  summary: string;
  cta: string;
  highlights: string[];
}

export function getQuickGuideControlsCard(locale: ControlsLocale = 'en'): LocalizedQuickGuideCard {
  return {
    id: QUICK_GUIDE_CONTROLS_CARD.id,
    tab: QUICK_GUIDE_CONTROLS_CARD.tab,
    dir: isRtlLocale(locale) ? 'rtl' : 'ltr',
    title: tControls(locale, QUICK_GUIDE_CONTROLS_CARD.titleKey),
    headline: tControls(locale, QUICK_GUIDE_CONTROLS_CARD.headlineKey),
    summary: tControls(locale, QUICK_GUIDE_CONTROLS_CARD.summaryKey),
    cta: tControls(locale, QUICK_GUIDE_CONTROLS_CARD.ctaKey),
    highlights: QUICK_GUIDE_CONTROLS_CARD.highlightKeys.map((k) => tControls(locale, k)),
  };
}
