//! Panels of text the layer draws over the frame it presents: the settings
//! menu (`larp_hle::settings`) or quick controls card in the middle, the
//! performance panel ([`perf`]) in the top left corner, the pipelines'
//! progress (`crate::pipeline`) in the middle of the top, and the input
//! switch notice ([`show_notice`]) in the bottom right corner, each shown
//! and hidden on its own.
//! Drawn on the host side, at the output size, after the title's frame is
//! copied into the swap chain's buffer.
//!
//! A panel is opaque. It is drawn into pixels on the processor once per
//! change of its content, into an upload buffer of its own, and each
//! present while it shows copies that buffer into the back buffer
//! (`CopyTextureRegion`), on either path a picture reaches the swap chain
//! by (`Host::present`, and frame generation's own presents). With none
//! shown, the present reads one flag and nothing else is done; nothing runs
//! on the recording threads.
//!
//! The performance overlay ([`hud`]) is drawn by the same rasteriser but
//! shown its own way: translucent, blended over the final picture by a
//! pass of its own before these panels are copied in.

mod font;
pub mod hud;
pub mod perf;

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The colour of a span of text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Heading,
    Text,
    Dim,
    /// A value as it stands.
    Value,
    /// A value fixed elsewhere (by the environment).
    Fixed,
    /// "Takes effect at once".
    Now,
    /// "Takes effect at the next start".
    Later,
    /// A colour of its own (the performance panel's memory pools).
    Rgb([u8; 3]),
}

/// What a row is, which sets its height and its background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Band {
    Plain,
    /// The panel's title row.
    Title,
    /// The row the cursor is on.
    Selected,
    /// A thin row with a line across.
    Rule,
    /// A bar graph across the row, oldest bar first, the newest against
    /// the right margin: each bar's height (255 the row's) and colour.
    /// Its spans are not drawn.
    Bars(Vec<(u8, Tone)>),
    /// A row of two lines' height whose first span is drawn at twice the
    /// size (each of its characters takes two columns); the other spans
    /// stand on its baseline.
    Head,
    /// A thin bar across the row, `thick` pixels high before scaling, a
    /// pixel below the row's top: a dim track, the parts laid on it from
    /// the left (each's length in 65,535ths of the track, and its colour),
    /// and a light mark across the row's height at `mark` (the same
    /// scale). The row is three pixels higher than the bar. Its spans are
    /// not drawn.
    Meter { parts: Vec<(u16, [u8; 3])>, mark: Option<u16>, thick: u8 },
}

/// Text at a column of the panel's grid.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub column: u16,
    pub text: String,
    pub tone: Tone,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub band: Band,
    pub spans: Vec<Span>,
}

/// A panel: rows of spans on a grid `columns` characters wide (what is
/// past the edge is cut).
#[derive(Debug, Clone, PartialEq)]
pub struct Panel {
    pub columns: u16,
    pub rows: Vec<Row>,
}

/// A place a panel is drawn at, each with a panel of its own: the middle
/// of the output (the menu's, [`show`]), its top left corner
/// ([`show_in_corner`]), the middle of its top ([`show_at_top`]), and its
/// bottom right corner ([`show_notice`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Middle = 0,
    Corner = 1,
    Top = 2,
    Notice = 3,
}

const PLACES: [Place; 4] = [Place::Middle, Place::Corner, Place::Top, Place::Notice];

/// A place's panel: whether it shows, and the panel with its number (one
/// more at each show, over all places).
struct Slot {
    shown: AtomicBool,
    panel: Mutex<Option<(u64, Panel)>>,
}

static SLOTS: [Slot; 4] = [const { Slot { shown: AtomicBool::new(false), panel: Mutex::new(None) } }; 4];
/// Whether any panel shows: the one thing the present reads while none does.
static SHOWN: AtomicBool = AtomicBool::new(false);
/// Held while a place's flag and [`SHOWN`] change together, so that one
/// place hiding does not clear [`SHOWN`] while the other is being shown.
static CHANGING: Mutex<()> = Mutex::new(());
static NUMBER: AtomicU64 = AtomicU64::new(0);

fn put(place: Place, panel: Panel) {
    let slot = &SLOTS[place as usize];
    let number = NUMBER.fetch_add(1, Ordering::Relaxed) + 1;
    *slot.panel.lock().unwrap_or_else(|e| e.into_inner()) = Some((number, panel));
    let _changing = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    slot.shown.store(true, Ordering::Release);
    SHOWN.store(true, Ordering::Release);
}

fn take_away(place: Place) {
    let _changing = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    SLOTS[place as usize].shown.store(false, Ordering::Release);
    SHOWN.store(SLOTS.iter().any(|s| s.shown.load(Ordering::Acquire)), Ordering::Release);
}

/// Shows `panel` in the middle from the next present on, in place of the
/// one shown there.
pub fn show(panel: Panel) {
    put(Place::Middle, panel);
}

/// Shows no panel in the middle from the next present on.
pub fn hide() {
    take_away(Place::Middle);
}

/// Shows `panel` in the top left corner from the next present on, in place
/// of the one shown there.
pub(crate) fn show_in_corner(panel: Panel) {
    put(Place::Corner, panel);
}

/// Shows no panel in the corner from the next present on.
pub(crate) fn hide_corner() {
    take_away(Place::Corner);
}

/// Shows `panel` in the middle of the top from the next present on, in
/// place of the one shown there.
pub(crate) fn show_at_top(panel: Panel) {
    put(Place::Top, panel);
}

/// Shows no panel at the top from the next present on.
pub(crate) fn hide_top() {
    take_away(Place::Top);
}

/// Shows `panel` in the bottom right corner from the next present on, in
/// place of the one shown there. Isolated from the top-left performance
/// panel ([`Place::Corner`]) and the middle menu ([`Place::Middle`]).
pub fn show_notice(panel: Panel) {
    put(Place::Notice, panel);
}

/// Shows no panel in the bottom right corner from the next present on.
pub fn hide_notice() {
    take_away(Place::Notice);
}

fn snapshot(place: Place) -> Option<Panel> {
    let slot = &SLOTS[place as usize];
    if !slot.shown.load(Ordering::Acquire) {
        return None;
    }
    slot.panel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|(_, panel)| panel.clone())
}

/// Returns a clone of the panel currently shown in the middle place, if any.
pub fn middle_panel() -> Option<Panel> {
    snapshot(Place::Middle)
}

/// Returns a clone of the panel currently shown in the bottom-right notice place, if any.
pub fn notice_panel() -> Option<Panel> {
    snapshot(Place::Notice)
}

/// Returns `true` when every character in every span of `panel` is printable
/// English ASCII (`0x20..=0x7E`), matching `overlay::font`'s glyph table.
pub fn is_printable_ascii(panel: &Panel) -> bool {
    panel.rows.iter().all(|row| {
        row.spans
            .iter()
            .all(|span| span.text.chars().all(|c| (0x20..=0x7E).contains(&(c as u32))))
    })
}

/// Whether a panel is to be drawn.
pub(crate) fn shown() -> bool {
    SHOWN.load(Ordering::Acquire)
}

/// A cell of the grid before scaling: the smoothed glyph (10 x 18) and a
/// pixel of space on either side and below it.
const CELL_W: u32 = 12;
const GLYPH_H: u32 = 18;
/// Rows' heights before scaling, and the panel's margin.
const ROW_H: u32 = 26;
const TITLE_H: u32 = 34;
const RULE_H: u32 = 12;
const MARGIN: u32 = 20;

/// How a panel is drawn: the scale of its pixels, and its spacing before
/// scaling.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Look {
    /// Pixels of the picture for one before scaling; need not be whole.
    scale: f32,
    /// Around the rows, and between the panel's sides and its text.
    margin: u32,
    /// A plain row's height.
    row: u32,
    /// A line around the panel.
    border: bool,
    /// How opaque the panel's ground is (255: wholly); text, bands, bars
    /// and meters are drawn opaque over it.
    ground: u8,
    /// Text at whole pixels, the font's pixels this many across
    /// (`font::crisp`), with a black outline; `scale` is then half this.
    /// None: the smoothed glyphs at `scale`, laid by their cover.
    crisp: Option<u32>,
    /// The margin is from the text's ink, not from its grid ([`frame`]).
    ink_edges: bool,
    /// The least width before scaling, wider than the panel's own: the
    /// space past its text is at the right.
    least_width: u32,
}

impl Look {
    /// The settings menu's, at a whole scale.
    fn menu(scale: u32) -> Look {
        Look {
            scale: scale as f32,
            margin: MARGIN,
            row: ROW_H,
            border: true,
            ground: 255,
            crisp: None,
            ink_edges: false,
            least_width: 0,
        }
    }

    /// The corner panel's: closer set, with no line around it.
    fn corner(scale: f32) -> Look {
        Look { scale, margin: 12, row: 22, border: false, ground: 255, crisp: None, ink_edges: false, least_width: 0 }
    }

    /// The performance overlay's ([`hud`]): close set, no line around it,
    /// a ground the picture shows through, text at whole pixels, the font's
    /// pixels `k` across, outlined, and the margin the same on all four
    /// sides from the text's ink, `least_width` wide at least.
    fn hud(k: u32, least_width: u32) -> Look {
        let k = k.max(1);
        Look {
            scale: k as f32 / 2.0,
            margin: 8,
            row: 22,
            border: false,
            ground: hud::GROUND_ALPHA,
            crisp: Some(k),
            ink_edges: true,
            least_width,
        }
    }

    /// A length before scaling, in the picture's pixels.
    fn px(&self, v: u32) -> u32 {
        (v as f32 * self.scale).round() as u32
    }
}

const BACKGROUND: [u8; 3] = [16, 18, 24];
const BORDER: [u8; 3] = [58, 74, 102];
const TITLE_BAND: [u8; 3] = [26, 32, 46];
const SELECTED_BAND: [u8; 3] = [36, 54, 86];
const RULE: [u8; 3] = [46, 54, 70];
const MARK: [u8; 3] = [238, 241, 246];

fn tone(tone: Tone) -> [u8; 3] {
    match tone {
        Tone::Heading => [238, 241, 246],
        Tone::Text => [214, 220, 230],
        Tone::Dim => [128, 138, 152],
        Tone::Value => [146, 210, 255],
        Tone::Fixed => [228, 182, 100],
        Tone::Now => [132, 204, 148],
        Tone::Later => [212, 170, 112],
        Tone::Rgb(colour) => colour,
    }
}

fn row_height(band: &Band, look: &Look) -> u32 {
    match band {
        Band::Title => TITLE_H,
        Band::Rule => RULE_H,
        Band::Bars(_) | Band::Head => 2 * look.row,
        Band::Meter { thick, .. } => u32::from(*thick) + 3,
        Band::Plain | Band::Selected => look.row,
    }
}

/// Where the first row starts before scaling: a title row against the
/// border, any other a margin below it.
fn top(panel: &Panel, look: &Look) -> u32 {
    if panel.rows.first().is_some_and(|r| r.band == Band::Title) { 1 } else { look.margin }
}

/// The panel's size in pixels before scaling.
fn size(panel: &Panel, look: &Look) -> (u32, u32) {
    let width = 2 * look.margin + u32::from(panel.columns) * CELL_W;
    let height = top(panel, look) + look.margin + panel.rows.iter().map(|r| row_height(&r.band, look)).sum::<u32>();
    (width, height)
}

/// Where a panel's grid stands in its picture, before scaling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Frame {
    /// The left edge of the grid's first column.
    x: u32,
    /// The top of the first row.
    y: u32,
    /// The picture's width and height.
    w: u32,
    h: u32,
    /// Where a band across the panel (the graph's, a meter's) starts and
    /// ends.
    left: u32,
    right: u32,
}

/// A glyph's rows above its baseline before scaling, at size 1.
const GLYPH_ABOVE: u32 = (font::ABOVE * 2) as u32;

/// Where `panel` stands in its picture as `look` has it. Most looks: the
/// margin from the grid (its columns' cells, its rows' heights). A look
/// with [`Look::ink_edges`]: the margin from the text's ink, the same on
/// all four sides ([`ink_frame`]).
fn frame(panel: &Panel, look: &Look) -> Frame {
    if look.ink_edges {
        return ink_frame(panel, look);
    }
    let (w, h) = size(panel, look);
    Frame { x: look.margin, y: top(panel, look), w, h, left: look.margin, right: w - look.margin }
}

/// The margin from the text's ink, before scaling:
/// - at the left, from the first glyph's first pixel of each row that has
///   text at its first column (a head row's rate counts only with two
///   digits or more there; with one, or none yet, its first two columns
///   are kept for them);
/// - at the right, from the grid's last column's glyph's last pixel (a
///   glyph fills its cell but for a pixel's width at either side);
/// - at the top, from the first row's capitals' height (the title's band
///   stays against the top, as it does with a border);
/// - at the bottom, from the last row's baseline, or its descenders' foot
///   where it has any (a head row's "fps" has).
///
/// A graph row spans the width the text's ink does. Where the panel is
/// held wider ([`Look::least_width`]), the space is at the right.
fn ink_frame(panel: &Panel, look: &Look) -> Frame {
    let m = look.margin;
    let lead = panel
        .rows
        .iter()
        .filter_map(|row| {
            let first = row.spans.first().filter(|s| s.column == 0).and_then(|s| s.text.chars().next());
            match (&row.band, first) {
                (Band::Head, Some(c)) if c != ' ' => Some(2 + 4 * font::lead(c) as u32),
                // The rate's two columns, kept for it.
                (Band::Head, _) => Some(2),
                (Band::Plain, Some(c)) if c != ' ' => Some(1 + 2 * font::lead(c) as u32),
                _ => None,
            }
        })
        .min()
        .unwrap_or(1);
    let x = m.saturating_sub(lead);
    let grid = u32::from(panel.columns) * CELL_W;
    // A glyph that stops short of its cell ("1", "l", ")") at the text's
    // right end would leave the right side wider: pull the edge in by how
    // far the drawn ink ends before where full-width glyphs would end.
    let ends = |trailing: bool| {
        panel
            .rows
            .iter()
            .filter(|row| matches!(row.band, Band::Head | Band::Plain))
            .flat_map(|row| {
                let head = row.band == Band::Head;
                row.spans.iter().enumerate().flat_map(move |(n, span)| {
                    let big = if head && n == 0 { 2 } else { 1 };
                    span.text.chars().enumerate().filter_map(move |(i, c)| {
                        let column = u32::from(span.column) + i as u32 * big;
                        let trail = if trailing { font::trail(c) } else { 0 };
                        (c != ' ' && column + big <= u32::from(panel.columns))
                            .then(|| column * CELL_W + big + (2 * (font::WIDTH - trail) as u32) * big)
                    })
                })
            })
            .max()
    };
    let short = match (ends(false), ends(true)) {
        (Some(full), Some(drawn)) => full - drawn,
        _ => 0,
    };
    let right = grid - 1 - short;
    let w = (x + right + m).max(look.least_width);
    let y = match panel.rows.first() {
        Some(row) if row.band == Band::Title => 1,
        Some(row) => m.saturating_sub(ink_rows(row, look).0),
        None => m,
    };
    let rows: u32 = panel.rows.iter().map(|r| row_height(&r.band, look)).sum();
    let below = panel.rows.last().map_or(0, |row| row_height(&row.band, look) - ink_rows(row, look).1);
    let h = y + rows + m.saturating_sub(below);
    Frame { x, y, w, h, left: x + lead, right: x + right }
}

/// Of a row, where its text's ink starts and ends from its top before
/// scaling: from its capitals' top to its baseline, or its descenders'
/// foot where any of its characters has one. A row without text (a graph,
/// a band): its whole height.
fn ink_rows(row: &Row, look: &Look) -> (u32, u32) {
    let rh = row_height(&row.band, look);
    let head = row.band == Band::Head;
    if !matches!(row.band, Band::Head | Band::Plain) || row.spans.iter().all(|s| s.text.trim().is_empty()) {
        return (0, rh);
    }
    let first = rh.saturating_sub(GLYPH_H * if head { 2 } else { 1 }) / 2;
    let foot = |n: usize, span: &Span| {
        let (big, at) = if head && n == 0 { (2, first) } else if head { (1, first + GLYPH_ABOVE) } else { (1, first) };
        let below = if span.text.chars().any(font::descends) { GLYPH_H - GLYPH_ABOVE } else { 0 };
        at + big * (GLYPH_ABOVE + below)
    };
    let bottom =
        row.spans.iter().enumerate().filter(|(_, s)| !s.text.trim().is_empty()).map(|(n, s)| foot(n, s)).max().unwrap_or(rh);
    (first, bottom.min(rh))
}

/// The largest whole scale at which the menu's panel fits the output, from
/// one for each 1080 rows of it; 0 if it does not fit at 1.
fn scale(panel: &Panel, width: u32, height: u32) -> u32 {
    let (w, h) = size(panel, &Look::menu(1));
    let mut s = (height / 1080).max(1);
    while s > 0 && (w * s > width || h * s > height) {
        s -= 1;
    }
    s
}

/// A panel drawn: `width` x `height` pixels, RGB, rows top to bottom, and
/// how opaque each is (straight, not premultiplied; 255 everywhere for a
/// look whose ground is opaque).
pub(crate) struct Picture {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<[u8; 3]>,
    pub(crate) alpha: Vec<u8>,
}

/// Draws `panel` as `look` has it. An edge is its place before scaling
/// times the look's scale, rounded to a pixel. A glyph's pixels are laid
/// over the picture by how much of each of the picture's they cover, so
/// text keeps its shape at a scale that is not whole; at a whole scale
/// every pixel is covered wholly or not at all.
fn raster(panel: &Panel, look: Look) -> Picture {
    let placed = frame(panel, &look);
    let (w, h) = (placed.w, placed.h);
    let px = |v: u32| look.px(v);
    let (width, height) = (px(w).max(1), px(h).max(1));
    let one = px(1).max(1);
    let mut pixels = vec![BACKGROUND; (width * height) as usize];
    let mut alpha = vec![look.ground; (width * height) as usize];
    let mut fill = |x0: u32, y0: u32, x1: u32, y1: u32, colour: [u8; 3]| {
        let (x0, x1) = (x0.min(width), x1.min(width));
        for y in y0..y1.min(height) {
            let row = (y * width) as usize;
            if x0 < x1 {
                pixels[row + x0 as usize..row + x1 as usize].fill(colour);
                alpha[row + x0 as usize..row + x1 as usize].fill(255);
            }
        }
    };
    if look.border {
        fill(0, 0, width, one, BORDER);
        fill(0, height - one, width, height, BORDER);
        fill(0, 0, one, height, BORDER);
        fill(width - one, 0, width, height, BORDER);
    }
    let mut y = placed.y;
    // Text, drawn once the bands are down: column, top before scaling, the
    // glyphs' size (1, or 2 for a head row's first span), text, colour.
    let mut texts: Vec<(u32, u32, u32, &str, [u8; 3])> = Vec::new();
    for row in &panel.rows {
        let rh = row_height(&row.band, &look);
        let (y0, y1) = (px(y), px(y + rh));
        match &row.band {
            Band::Title => fill(one, y0, width - one, y1, TITLE_BAND),
            Band::Selected => fill(px(look.margin / 2), y0, width - px(look.margin / 2), y1, SELECTED_BAND),
            Band::Rule => {
                let line = px(y + rh / 2);
                fill(px(look.margin), line, width - px(look.margin), line + one, RULE);
            }
            Band::Bars(bars) => {
                // A baseline, and the bars standing on it in slots of three
                // (two of bar, one of gap) before scaling.
                let (left, right) = (placed.left, placed.right);
                let base = y + rh - 1;
                fill(px(left), px(base), px(right), y1, RULE);
                let shown = bars.len().min(((right - left) / 3) as usize);
                let mut x = right - shown as u32 * 3;
                for &(tall, tone_of) in &bars[bars.len() - shown..] {
                    let bar = (u32::from(tall) * (rh - 2) / 255).max(u32::from(tall > 0));
                    fill(px(x), px(base - bar), px(x + 2), px(base), tone(tone_of));
                    x += 3;
                }
                y += rh;
                continue;
            }
            Band::Meter { parts, mark, thick } => {
                let (left, right) = (px(placed.left), px(placed.right));
                let (top, bottom) = (px(y + 1), px(y + 1 + u32::from(*thick)));
                let bottom = bottom.max(top + 1);
                fill(left, top, right, bottom, RULE);
                let along = |at: u64| left + (at * u64::from(right - left) / u64::from(u16::MAX)) as u32;
                let mut at = 0u64;
                for &(len, colour) in parts {
                    let next = (at + u64::from(len)).min(u64::from(u16::MAX));
                    fill(along(at), top, along(next), bottom, colour);
                    at = next;
                }
                if let Some(mark) = mark {
                    let x = along(u64::from(*mark)).min(right - one);
                    fill(x, y0, x + one, y1, MARK);
                }
                y += rh;
                continue;
            }
            Band::Plain | Band::Head => {}
        }
        // Glyphs sit in the middle of their row. In a head row the first
        // span's are twice the size and the others stand on its baseline (a
        // glyph's is 14 of its 18 rows down).
        let head = row.band == Band::Head;
        let first = y + rh.saturating_sub(GLYPH_H * if head { 2 } else { 1 }) / 2;
        for (n, span) in row.spans.iter().enumerate() {
            let (big, at) = match (head, n) {
                (true, 0) => (2, first),
                (true, _) => (1, first + 14),
                (false, _) => (1, first),
            };
            texts.push((u32::from(span.column), at, big, span.text.as_str(), tone(span.tone)));
        }
        y += rh;
    }
    if let Some(k) = look.crisp {
        crisp_texts(&texts, panel.columns, placed.x, &look, k, width, height, &mut pixels, &mut alpha);
        return Picture { width, height, pixels, alpha };
    }
    for (column, top, big, text, colour) in texts {
        for (i, c) in text.chars().enumerate() {
            let column = column + i as u32 * big;
            if column + big > u32::from(panel.columns) {
                break;
            }
            if c == ' ' {
                continue;
            }
            let glyph = font::glyph(c);
            let left = placed.x + column * CELL_W + big;
            // The picture's pixels for one of the glyph's.
            let k = look.scale * big as f32;
            let (x0, y0) = (px(left), px(top));
            let x1 = px(left + glyph[0].len() as u32 * big).min(width);
            let y1 = px(top + GLYPH_H * big).min(height);
            for y in y0..y1 {
                let (v0, v1) = ((y - y0) as f32 / k, (y + 1 - y0) as f32 / k);
                for x in x0..x1 {
                    let (u0, u1) = ((x - x0) as f32 / k, (x + 1 - x0) as f32 / k);
                    let mut cover = 0.0f32;
                    for gy in (v0 as usize)..glyph.len().min(v1.ceil() as usize) {
                        let tall = v1.min(gy as f32 + 1.0) - v0.max(gy as f32);
                        for gx in (u0 as usize)..glyph[gy].len().min(u1.ceil() as usize) {
                            if glyph[gy][gx] {
                                cover += tall * (u1.min(gx as f32 + 1.0) - u0.max(gx as f32));
                            }
                        }
                    }
                    let cover = (cover / ((u1 - u0) * (v1 - v0))).clamp(0.0, 1.0);
                    if cover > 0.0 {
                        let at = (y * width + x) as usize;
                        let under = pixels[at];
                        pixels[at] = std::array::from_fn(|n| {
                            (f32::from(under[n]) + (f32::from(colour[n]) - f32::from(under[n])) * cover).round() as u8
                        });
                        let a = f32::from(alpha[at]);
                        alpha[at] = (a + (255.0 - a) * cover).round() as u8;
                    }
                }
            }
        }
    }
    Picture {
        width,
        height,
        pixels,
        alpha,
    }
}

/// The text of a crisp look ([`Look::crisp`]): each glyph at whole pixels,
/// the font's pixels `k` across (twice that for a head row's first span),
/// its top left corner at its place rounded to a pixel. Every glyph's
/// outline goes down first, then every glyph over the outlines, so that
/// no outline covers a neighbour's text. The outline is black and opaque,
/// a pixel wide (two from `k` 4 on), all round the glyph's pixels. The
/// grid's first column's left edge is at `grid_x` before scaling.
#[allow(clippy::too_many_arguments)]
fn crisp_texts(
    texts: &[(u32, u32, u32, &str, [u8; 3])],
    columns: u16,
    grid_x: u32,
    look: &Look,
    k: u32,
    width: u32,
    height: u32,
    pixels: &mut [[u8; 3]],
    alpha: &mut [u8],
) {
    const OUTLINE: [u8; 3] = [0, 0, 0];
    let ring = if k >= 4 { 2i64 } else { 1 };
    let mut placed: Vec<(i64, i64, (usize, usize, Vec<bool>), [u8; 3])> = Vec::new();
    for &(column, top, big, text, colour) in texts {
        for (i, c) in text.chars().enumerate() {
            let column = column + i as u32 * big;
            if column + big > u32::from(columns) {
                break;
            }
            if c == ' ' {
                continue;
            }
            let left = grid_x + column * CELL_W + big;
            placed.push((i64::from(look.px(left)), i64::from(look.px(top)), font::crisp(c, (k * big) as usize), colour));
        }
    }
    let mut put = |x: i64, y: i64, colour: [u8; 3]| {
        if (0..i64::from(width)).contains(&x) && (0..i64::from(height)).contains(&y) {
            let at = (y as u32 * width + x as u32) as usize;
            pixels[at] = colour;
            alpha[at] = 255;
        }
    };
    for (x0, y0, (w, h, set), _) in &placed {
        let set_at = |x: i64, y: i64| {
            (0..*w as i64).contains(&x) && (0..*h as i64).contains(&y) && set[y as usize * w + x as usize]
        };
        for y in -ring..*h as i64 + ring {
            for x in -ring..*w as i64 + ring {
                if set_at(x, y) {
                    continue;
                }
                let near = (-ring..=ring).any(|dy| (-ring..=ring).any(|dx| set_at(x + dx, y + dy)));
                if near {
                    put(x0 + x, y0 + y, OUTLINE);
                }
            }
        }
    }
    for (x0, y0, (w, h, set), colour) in &placed {
        for y in 0..*h {
            for x in 0..*w {
                if set[y * w + x] {
                    put(x0 + x as i64, y0 + y as i64, *colour);
                }
            }
        }
    }
}

/// How a back buffer's texel is laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Texel {
    Rgba8,
    Bgra8,
    Rgb10a2,
    /// Four half floats; the colours are made linear.
    Rgba16f,
}

impl Texel {
    pub(crate) fn bytes(self) -> usize {
        if self == Texel::Rgba16f { 8 } else { 4 }
    }
}

/// An f32 in [0, 1] as an IEEE half (normal values and zero only).
fn half(v: f32) -> u16 {
    if v <= 0.0 {
        return 0;
    }
    let bits = v.to_bits();
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    if exp <= 0 {
        return 0;
    }
    ((exp as u16) << 10) | ((bits >> 13) & 0x3FF) as u16
}

/// Writes `picture` into `to`, rows `pitch` bytes apart, as `texel`s.
/// The colours are display values: stored as they are in the eight- and
/// ten-bit formats (which the title's frame fills with display values),
/// made linear for the float one.
///
/// # Safety
/// `to` must be writable for `pitch * picture.height` bytes, and `pitch`
/// at least `picture.width * texel.bytes()`.
pub(crate) unsafe fn encode(picture: &Picture, texel: Texel, to: *mut u8, pitch: usize) {
    let linear = |v: u8| {
        let c = f32::from(v) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    for y in 0..picture.height as usize {
        let row = &picture.pixels[y * picture.width as usize..(y + 1) * picture.width as usize];
        // SAFETY: inside the caller's rows.
        let out = unsafe { to.add(y * pitch) };
        for (x, &[r, g, b]) in row.iter().enumerate() {
            // SAFETY: as above; `x` is below the width.
            unsafe {
                match texel {
                    Texel::Rgba8 => out
                        .add(4 * x)
                        .cast::<[u8; 4]>()
                        .write_unaligned([r, g, b, 255]),
                    Texel::Bgra8 => out
                        .add(4 * x)
                        .cast::<[u8; 4]>()
                        .write_unaligned([b, g, r, 255]),
                    Texel::Rgb10a2 => {
                        let ten = |v: u8| u32::from(v) * 1023 / 255;
                        let v = ten(r) | ten(g) << 10 | ten(b) << 20 | 3 << 30;
                        out.add(4 * x).cast::<u32>().write_unaligned(v);
                    }
                    Texel::Rgba16f => {
                        let v = [half(linear(r)), half(linear(g)), half(linear(b)), half(1.0)];
                        out.add(8 * x).cast::<[u16; 4]>().write_unaligned(v);
                    }
                }
            }
        }
    }
}

/// The panel to draw at `place`: its number, its picture and the look it
/// was drawn with (`look_of` gives it, or none if the panel does not fit),
/// unless it is the one numbered `drawn`. Drawn outside the place's lock,
/// which [`show`] takes.
fn picture(place: Place, drawn: u64, look_of: impl FnOnce(&Panel) -> Option<Look>) -> Option<(u64, Picture, Look)> {
    let (number, panel) = {
        let panel = SLOTS[place as usize].panel.lock().unwrap_or_else(|e| e.into_inner());
        let (number, panel) = panel.as_ref()?;
        if *number == drawn {
            return None;
        }
        (*number, panel.clone())
    };
    let look = look_of(&panel)?;
    Some((number, raster(&panel, look), look))
}

pub(crate) use copy::record;

/// The copy of the drawn panel into the back buffer (D3D12).
mod copy {
    use std::sync::Mutex;

    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    use super::{Look, PLACES, Panel, Place, SLOTS, Texel, encode, picture, scale, size};

    /// A place's drawn panel: an upload buffer laid out as a texture of the
    /// back buffer's format, for one output, and the number of the panel in
    /// it. A changed panel is drawn into a new buffer; the one before lives
    /// on with the lists that copy from it.
    struct Drawn {
        output: (u32, u32, i32),
        buffer: Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
        number: u64,
        /// How far the picture stands in from the output's edges (the
        /// corner's panel).
        inset: u32,
    }

    /// Between the corner's panel and the output's edges, before scaling.
    const CORNER_INSET: u32 = 16;

    /// The scale the corner's panel is drawn at: the monitor's scale for
    /// text (its DPI over 96) times how much the picture is stretched into
    /// the window, so that the panel is as large on the screen as the
    /// system's setting asks of text. At 96 DPI it is 3/4: the font's lines
    /// are 18 pixels, a little above the system's own text. In eighths, so
    /// that the panel's edges fall the same from one drawing to the next.
    fn corner_scale(back_height: u32) -> f32 {
        const AT_96_DPI: f32 = 0.75;
        let (dpi, client_height) = crate::host::shown_dpi().unwrap_or((96, back_height));
        let stretch = if client_height > 0 { back_height as f32 / client_height as f32 } else { 1.0 };
        ((dpi as f32 / 96.0 * AT_96_DPI * stretch * 8.0).round() / 8.0).clamp(0.5, 4.0)
    }

    static DRAWN: [Mutex<Option<Drawn>>; 4] = [const { Mutex::new(None) }; 4];

    /// Computes the `(x, y)` top-left destination pixel for `place` on a
    /// `width` x `height` back buffer given the performance HUD's corner,
    /// returning `None` if the panel with its inset does not fit.
    /// When the performance HUD occupies `BottomRight`, `Place::Notice`
    /// moves to the opposite free bottom corner (`BottomLeft`).
    pub(super) fn place_origin_for_hud(
        place: Place,
        width: u32,
        height: u32,
        panel_w: u32,
        panel_h: u32,
        inset: u32,
        hud_corner: super::hud::Corner,
    ) -> Option<(u32, u32)> {
        if panel_w.saturating_add(inset) > width || panel_h.saturating_add(inset) > height {
            return None;
        }
        Some(match place {
            Place::Middle => ((width - panel_w) / 2, (height - panel_h) / 2),
            Place::Corner => (inset, inset),
            Place::Top => ((width - panel_w) / 2, inset),
            Place::Notice => match hud_corner {
                super::hud::Corner::BottomRight => (inset, height - panel_h - inset),
                _ => (width - panel_w - inset, height - panel_h - inset),
            },
        })
    }

    /// Computes the `(x, y)` top-left destination pixel for `place` on a
    /// `width` x `height` back buffer, returning `None` if the panel with its
    /// inset does not fit.
    pub(super) fn place_origin(
        place: Place,
        width: u32,
        height: u32,
        panel_w: u32,
        panel_h: u32,
        inset: u32,
    ) -> Option<(u32, u32)> {
        place_origin_for_hud(place, width, height, panel_w, panel_h, inset, super::hud::corner())
    }

    fn texel(format: DXGI_FORMAT) -> Option<Texel> {
        Some(match format {
            DXGI_FORMAT_R8G8B8A8_UNORM => Texel::Rgba8,
            DXGI_FORMAT_B8G8R8A8_UNORM => Texel::Bgra8,
            DXGI_FORMAT_R10G10B10A2_UNORM => Texel::Rgb10a2,
            DXGI_FORMAT_R16G16B16A16_FLOAT => Texel::Rgba16f,
            _ => return None,
        })
    }

    /// Records into `list` the copies of the panels shown into `back` (in
    /// the copy-destination state, `width` x `height` of `format`), drawing
    /// a panel first if it changed. Returns the buffers copied from, which
    /// the caller keeps until the list has run; `None` if nothing was
    /// recorded.
    pub(crate) fn record(
        host: &crate::host::Host,
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        format: DXGI_FORMAT,
        width: u32,
        height: u32,
    ) -> Option<Vec<ID3D12Resource>> {
        let texel = texel(format)?;
        let buffers: Vec<ID3D12Resource> = PLACES
            .iter()
            .filter(|&&place| SLOTS[place as usize].shown.load(std::sync::atomic::Ordering::Acquire))
            .filter_map(|&place| record_one(host, list, back, format, texel, width, height, place))
            .collect();
        (!buffers.is_empty()).then_some(buffers)
    }

    /// [`record`] for the panel at `place`.
    #[allow(clippy::too_many_arguments)]
    fn record_one(
        host: &crate::host::Host,
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        format: DXGI_FORMAT,
        texel: Texel,
        width: u32,
        height: u32,
        place: Place,
    ) -> Option<ID3D12Resource> {
        let mut drawn = DRAWN[place as usize].lock().unwrap_or_else(|e| e.into_inner());
        let output = (width, height, format.0);
        if drawn.as_ref().is_some_and(|d| d.output != output) {
            *drawn = None;
        }
        let d = drawn.get_or_insert_with(|| Drawn { output, buffer: None, number: 0, inset: 0 });
        let look_of = |panel: &Panel| match place {
            Place::Middle => {
                let s = scale(panel, width, height);
                (s > 0).then(|| Look::menu(s))
            }
            Place::Corner | Place::Top | Place::Notice => {
                let look = Look::corner(corner_scale(height));
                let (w, h) = size(panel, &look);
                (look.px(w + 2 * CORNER_INSET) <= width && look.px(h + 2 * CORNER_INSET) <= height).then_some(look)
            }
        };
        if let Some((number, picture, look)) = picture(place, d.number, look_of) {
            let pitch = (picture.width as u64 * texel.bytes() as u64)
                .next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT));
            let (resource, data) = host.upload_buffer(crate::hostmem::Pool::Upload, pitch * u64::from(picture.height))?;
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: format,
                    Width: picture.width,
                    Height: picture.height,
                    Depth: 1,
                    RowPitch: pitch as u32,
                },
            };
            // SAFETY: the new buffer, mapped, is `pitch` bytes a row for the
            // picture's rows, and nothing reads it yet.
            unsafe { encode(&picture, texel, data, pitch as usize) };
            d.buffer = Some((resource, footprint));
            d.number = number;
            d.inset = if place == Place::Middle { 0 } else { look.px(CORNER_INSET) };
        }
        let (buffer, footprint) = d.buffer.as_ref()?;
        let f = footprint.Footprint;
        let inset = d.inset;
        let (x, y) = place_origin(place, width, height, f.Width, f.Height, inset)?;
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(back) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        // SAFETY: an open list; the back buffer is a copy destination and
        // holds the footprint at (x, y); the caller keeps the buffer until
        // the list has run.
        unsafe { list.CopyTextureRegion(&to, x, y, 0, &from, None) };
        Some(buffer.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Serializes tests that touch the global overlay slots.
    static OVERLAY_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn sample_panel(label: &str) -> Panel {
        Panel {
            columns: 24,
            rows: vec![Row {
                band: Band::Plain,
                spans: vec![Span {
                    column: 0,
                    text: label.to_owned(),
                    tone: Tone::Value,
                }],
            }],
        }
    }

    fn clear_all() {
        hide();
        hide_corner();
        hide_top();
        hide_notice();
    }

    #[test]
    fn notice_slot_is_bottom_right_opposite_f9_corner() {
        assert_eq!(Place::Notice as usize, 3);
        assert_eq!(
            copy::place_origin(Place::Corner, 1920, 1080, 300, 120, 16),
            Some((16, 16))
        );
        assert_eq!(
            copy::place_origin(Place::Notice, 1920, 1080, 240, 48, 16),
            Some((1920 - 240 - 16, 1080 - 48 - 16))
        );
        assert_eq!(
            copy::place_origin(Place::Middle, 1920, 1080, 900, 600, 0),
            Some((510, 240))
        );
        assert_eq!(
            copy::place_origin(Place::Top, 1920, 1080, 400, 40, 16),
            Some((760, 16))
        );
        // Oversized panel safely returns None instead of underflowing.
        assert_eq!(
            copy::place_origin(Place::Notice, 200, 100, 200, 48, 16),
            None
        );
    }

    #[test]
    fn notice_slot_is_isolated_from_f9_corner_refresh_and_other_slots() {
        let _guard = OVERLAY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_all();
        assert!(!shown());
        assert!(notice_panel().is_none());

        // Show notice in Place::Notice, plus panels in Middle and Top.
        let notice = sample_panel("Controls: PlayStation");
        let middle = sample_panel("Settings");
        let top = sample_panel("Pipelines");
        show_notice(notice.clone());
        show(middle.clone());
        show_at_top(top.clone());
        assert!(shown());
        assert_eq!(notice_panel(), Some(notice.clone()));
        assert_eq!(middle_panel(), Some(middle.clone()));

        // Simulate F9 turning on, refreshing 4 times (250 ms ticks), and turning off.
        for tick in 0..4 {
            show_in_corner(sample_panel(&format!("FPS 12{tick}")));
            assert_eq!(
                notice_panel(),
                Some(notice.clone()),
                "F9 corner refresh must never overwrite Place::Notice"
            );
            assert_eq!(middle_panel(), Some(middle.clone()));
        }
        hide_corner();
        assert!(shown(), "hiding F9 must not clear global SHOWN while Notice is active");
        assert_eq!(
            notice_panel(),
            Some(notice.clone()),
            "hiding F9 must never clear Place::Notice"
        );

        // Hiding Notice must never disturb Corner, Middle, or Top.
        show_in_corner(sample_panel("FPS 144"));
        hide_notice();
        assert!(notice_panel().is_none());
        assert_eq!(middle_panel(), Some(middle));
        assert!(SLOTS[Place::Corner as usize].shown.load(Ordering::Acquire));
        assert!(SLOTS[Place::Top as usize].shown.load(Ordering::Acquire));
        assert!(shown());

        clear_all();
        assert!(!shown());
    }

    #[test]
    fn notice_moves_to_free_corner_when_hud_is_bottom_right() {
        let (w, h, pw, ph, inset) = (1920, 1080, 240, 48, 16);
        let rects_overlap = |(ax, ay, aw, ah): (u32, u32, u32, u32), (bx, by, bw, bh): (u32, u32, u32, u32)| {
            ax < bx + bw && bx < ax + aw && ay < by + bh && by < ay + ah
        };
        let f9_rect = (inset, inset, 300, 120);
        for hud_corner in [
            hud::Corner::TopLeft,
            hud::Corner::TopRight,
            hud::Corner::BottomLeft,
            hud::Corner::BottomRight,
        ] {
            let (nx, ny) = copy::place_origin_for_hud(Place::Notice, w, h, pw, ph, inset, hud_corner).unwrap();
            let (hx, hy) = hud::place(hud_corner, (300, 120), (w, h), inset).unwrap();
            assert!(
                !rects_overlap((nx, ny, pw, ph), (hx, hy, 300, 120)),
                "Place::Notice at ({nx},{ny}) overlaps HUD at ({hx},{hy}) for {hud_corner:?}"
            );
            assert!(
                !rects_overlap((nx, ny, pw, ph), f9_rect),
                "Place::Notice at ({nx},{ny}) overlaps top-left F9 corner for {hud_corner:?}"
            );
        }
        // Specifically when HUD is BottomRight, Notice sits in the opposite free bottom corner (BottomLeft).
        assert_eq!(
            copy::place_origin_for_hud(Place::Notice, w, h, pw, ph, inset, hud::Corner::BottomRight),
            Some((inset, h - ph - inset))
        );
    }
}
