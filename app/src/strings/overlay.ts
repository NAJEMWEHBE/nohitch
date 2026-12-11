/**
 * English text for the Performance overlay section, kept in one place so it can move into the
 * Deck's translations later. Keys follow the `area.name` shape and `{param}` placeholders.
 * The labels the Runtime draws in game live in contracts/overlay.ts, not here.
 */
export const OVERLAY_STRINGS = {
  'overlay.title': 'Performance overlay',
  'overlay.subtitle':
    'Drawn in game by the Runtime, into the frame itself, so it also appears in screenshots and recordings. A launch sends only what differs from the Runtime defaults (FPS, top left, automatic size), and never over a value you set yourself.',
  'overlay.level': 'Level at start',
  'overlay.levelStart': 'The game starts on this level. Right Shift + F11 changes it in game, for that session only.',
  'overlay.level.off': 'Off',
  'overlay.level.fps': 'FPS',
  'overlay.level.simple': 'Simple',
  'overlay.level.detailed': 'Detailed',
  'overlay.level.custom': 'Custom',
  'overlay.levelHint.off': 'Hidden when the game starts.',
  'overlay.levelHint.fps':
    'One number, coloured against your target FPS. With frame generation on, it shows the shown and the base FPS.',
  'overlay.levelHint.simple': 'FPS, frame time, 1% low, and shader building while it runs.',
  'overlay.levelHint.detailed':
    'Simple plus the frame-time graph, CPU and GPU time, draws, pipelines, the last stall, video memory, upscaler, frame generation and the overlay cost.',
  'overlay.levelHint.custom':
    'Only the lines you tick below. In game, Right Shift + F11 then steps Off, FPS, Simple, Detailed, Custom.',
  'overlay.items': 'Custom lines',
  'overlay.itemsHint': 'At least one line stays ticked.',
  'overlay.item.fps': 'FPS',
  'overlay.item.frametime': 'Frame time',
  'overlay.item.low1': '1% low FPS',
  'overlay.item.shaders': 'Shader building',
  'overlay.item.shaders.onlyWhile': 'shown only while shaders build',
  'overlay.item.graph': 'Frame-time graph',
  'overlay.item.cpu': 'CPU prepare and submit time',
  'overlay.item.gpu': 'GPU time',
  'overlay.item.draws': 'Draws per frame',
  'overlay.item.pipelines': 'Pipelines made, waiting, dropped',
  'overlay.item.stall': 'Last stall and its cause',
  'overlay.item.vram': 'Video memory used and budget',
  'overlay.item.upscaler': 'Upscaler and render size',
  'overlay.item.framegen': 'Frame generation',
  'overlay.item.cost': 'Overlay cost',
  'overlay.onlyWhileNote': '{line}: {note}.',
  'overlay.position': 'Corner',
  'overlay.position.top-left': 'Top left',
  'overlay.position.top-right': 'Top right',
  'overlay.position.bottom-left': 'Bottom left',
  'overlay.position.bottom-right': 'Bottom right',
  'overlay.size': 'Size',
  'overlay.size.auto': 'Auto',
  'overlay.size.percent': '{n}%',
  'overlay.sizeHint':
    'Auto picks a size from the height the game is shown at on your screen, so a 4K game in a 1440p window gets the 1440p size. 125% is drawn as 150%: the Runtime draws its text in whole pixels only.',
  'overlay.keys': "Hotkeys (the Runtime's own)",
  'overlay.keysText': 'Right Shift + F12: show or hide · Right Shift + F11: next level',
  'overlay.keysClash': "Steam's screenshot key is F12 by default, so Steam may save a screenshot as well.",
  'overlay.preview': 'Preview · sample figures',
  'overlay.previewHint': 'Not live data. The Runtime draws the same lines, labels and colours in game.',
  'overlay.previewScale': 'Size {size}. Auto is shown at 100%.',
  'overlay.previewOff': 'Overlay off: nothing drawn in game.',
  'overlay.fpsRule': 'FPS colour: green at {target} or more, amber below, red under {half}.',
  'overlay.sent': 'Sent at launch: {vars}',
  'overlay.sentNone': 'Sent at launch: nothing (the Runtime defaults).',
  'overlay.openAll': 'Corner, size and preview',
} as const;

export type OverlayStringKey = keyof typeof OVERLAY_STRINGS;

/** The English text for `key`, with `{param}` filled in. */
export function overlayText(key: OverlayStringKey, params: Record<string, string | number> = {}): string {
  return OVERLAY_STRINGS[key].replace(/\{(\w+)\}/g, (m, name: string) =>
    Object.hasOwn(params, name) ? String(params[name]) : m
  );
}
