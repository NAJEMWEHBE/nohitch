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

    // Quick Guide Controls card contract (`quickGuide.controls.*`)
    'quickGuide.controls.title': 'Controls & Controller Prompts',
    'quickGuide.controls.summary':
      'View side-by-side PlayStation, Xbox, and PC Keyboard & Mouse controls, and lock your preferred Prompt Profile in one click.',
    'quickGuide.controls.cta': 'Open Controls Guide',
    'quickGuide.controls.highlight1': 'Xbox in-game prompts shown beside PlayStation symbols or PC keys',
    'quickGuide.controls.highlight2': 'Switch between Auto, PlayStation, Xbox, or PC Keyboard & Mouse anytime',
    'quickGuide.controls.highlight3': 'Optional keyboard camera keys stay hidden until you need them',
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

    // Quick Guide Controls card contract (`quickGuide.controls.*`)
    'quickGuide.controls.title': 'التحكم وأيقونات اليد',
    'quickGuide.controls.summary':
      'استعرض أزرار بلايستيشن وإكس بوكس ولوحة المفاتيح والفأرة جنباً إلى جنب، وثبّت ملف الأيقونات المفضّل بضغطة واحدة.',
    'quickGuide.controls.cta': 'افتح دليل التحكم',
    'quickGuide.controls.highlight1': 'أيقونات Xbox الأصلية بجانب رموز بلايستيشن أو مفاتيح الحاسب',
    'quickGuide.controls.highlight2': 'بدّل بين التلقائي وبلايستيشن وإكس بوكس ولوحة المفاتيح في أي وقت',
    'quickGuide.controls.highlight3': 'أزرار تحريك الكاميرا بلوحة المفاتيح مخفية افتراضياً حتى تحتاجها',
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
  readonly summaryKey: ControlsStringKey;
  readonly ctaKey: ControlsStringKey;
  readonly highlightKeys: readonly ControlsStringKey[];
}

export const QUICK_GUIDE_CONTROLS_CARD: QuickGuideCardDescriptor = {
  id: 'controls',
  tab: 'controls',
  titleKey: 'quickGuide.controls.title',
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
    summary: tControls(locale, QUICK_GUIDE_CONTROLS_CARD.summaryKey),
    cta: tControls(locale, QUICK_GUIDE_CONTROLS_CARD.ctaKey),
    highlights: QUICK_GUIDE_CONTROLS_CARD.highlightKeys.map((k) => tControls(locale, k)),
  };
}
