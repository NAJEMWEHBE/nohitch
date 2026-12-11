//! The overlay's font: our own glyphs for the printable ASCII characters,
//! five pixels wide and nine high (seven above the baseline, two below
//! it), drawn here by hand. `#` is a pixel set; rows top to bottom, split
//! by `/`. [`glyph`] smooths them to ten by eighteen (Scale2x), which
//! rounds the diagonals.

/// Glyphs from 0x20 (space) to 0x7E (tilde).
const GLYPHS: [&str; 95] = [
    "...../...../...../...../...../...../...../...../.....", // space
    "..#../..#../..#../..#../..#../...../..#../...../.....", // !
    ".#.#./.#.#./...../...../...../...../...../...../.....", // "
    ".#.#./.#.#./#####/.#.#./#####/.#.#./.#.#./...../.....", // #
    "..#../.####/#.#../.###./..#.#/####./..#../...../.....", // $
    "##.../##..#/...#./..#../.#.../#..##/...##/...../.....", // %
    ".##../#..#./#.#../.#.../#.#.#/#..#./.##.#/...../.....", // &
    "..#../..#../...../...../...../...../...../...../.....", // '
    "...#./..#../.#.../.#.../.#.../..#../...#./...../.....", // (
    ".#.../..#../...#./...#./...#./..#../.#.../...../.....", // )
    "...../..#../#.#.#/.###./#.#.#/..#../...../...../.....", // *
    "...../..#../..#../#####/..#../..#../...../...../.....", // +
    "...../...../...../...../...../..#../..#../.#.../.....", // ,
    "...../...../...../#####/...../...../...../...../.....", // -
    "...../...../...../...../...../...../..#../...../.....", // .
    "...../....#/...#./..#../.#.../#..../...../...../.....", // /
    ".###./#...#/#..##/#.#.#/##..#/#...#/.###./...../.....", // 0
    "..#../.##../..#../..#../..#../..#../.###./...../.....", // 1
    ".###./#...#/....#/...#./..#../.#.../#####/...../.....", // 2
    "#####/...#./..#../...#./....#/#...#/.###./...../.....", // 3
    "...#./..##./.#.#./#..#./#####/...#./...#./...../.....", // 4
    "#####/#..../####./....#/....#/#...#/.###./...../.....", // 5
    "..##./.#.../#..../####./#...#/#...#/.###./...../.....", // 6
    "#####/....#/...#./..#../.#.../.#.../.#.../...../.....", // 7
    ".###./#...#/#...#/.###./#...#/#...#/.###./...../.....", // 8
    ".###./#...#/#...#/.####/....#/...#./.##../...../.....", // 9
    "...../...../..#../...../...../..#../...../...../.....", // :
    "...../...../..#../...../...../..#../.#.../...../.....", // ;
    "...#./..#../.#.../#..../.#.../..#../...#./...../.....", // <
    "...../...../#####/...../#####/...../...../...../.....", // =
    ".#.../..#../...#./....#/...#./..#../.#.../...../.....", // >
    ".###./#...#/....#/...#./..#../...../..#../...../.....", // ?
    ".###./#...#/....#/.##.#/#.#.#/#.#.#/.###./...../.....", // @
    ".###./#...#/#...#/#####/#...#/#...#/#...#/...../.....", // A
    "####./#...#/#...#/####./#...#/#...#/####./...../.....", // B
    ".###./#...#/#..../#..../#..../#...#/.###./...../.....", // C
    "###../#..#./#...#/#...#/#...#/#..#./###../...../.....", // D
    "#####/#..../#..../####./#..../#..../#####/...../.....", // E
    "#####/#..../#..../####./#..../#..../#..../...../.....", // F
    ".###./#...#/#..../#.###/#...#/#...#/.####/...../.....", // G
    "#...#/#...#/#...#/#####/#...#/#...#/#...#/...../.....", // H
    ".###./..#../..#../..#../..#../..#../.###./...../.....", // I
    "..###/...#./...#./...#./...#./#..#./.##../...../.....", // J
    "#...#/#..#./#.#../##.../#.#../#..#./#...#/...../.....", // K
    "#..../#..../#..../#..../#..../#..../#####/...../.....", // L
    "#...#/##.##/#.#.#/#.#.#/#...#/#...#/#...#/...../.....", // M
    "#...#/#...#/##..#/#.#.#/#..##/#...#/#...#/...../.....", // N
    ".###./#...#/#...#/#...#/#...#/#...#/.###./...../.....", // O
    "####./#...#/#...#/####./#..../#..../#..../...../.....", // P
    ".###./#...#/#...#/#...#/#.#.#/#..#./.##.#/...../.....", // Q
    "####./#...#/#...#/####./#.#../#..#./#...#/...../.....", // R
    ".####/#..../#..../.###./....#/....#/####./...../.....", // S
    "#####/..#../..#../..#../..#../..#../..#../...../.....", // T
    "#...#/#...#/#...#/#...#/#...#/#...#/.###./...../.....", // U
    "#...#/#...#/#...#/#...#/#...#/.#.#./..#../...../.....", // V
    "#...#/#...#/#...#/#.#.#/#.#.#/#.#.#/.#.#./...../.....", // W
    "#...#/#...#/.#.#./..#../.#.#./#...#/#...#/...../.....", // X
    "#...#/#...#/#...#/.#.#./..#../..#../..#../...../.....", // Y
    "#####/....#/...#./..#../.#.../#..../#####/...../.....", // Z
    ".###./.#.../.#.../.#.../.#.../.#.../.###./...../.....", // [
    "...../#..../.#.../..#../...#./....#/...../...../.....", // backslash
    ".###./...#./...#./...#./...#./...#./.###./...../.....", // ]
    "..#../.#.#./#...#/...../...../...../...../...../.....", // ^
    "...../...../...../...../...../...../#####/...../.....", // _
    ".#.../..#../...../...../...../...../...../...../.....", // `
    "...../...../.###./....#/.####/#...#/.####/...../.....", // a
    "#..../#..../#.##./##..#/#...#/#...#/####./...../.....", // b
    "...../...../.###./#..../#..../#...#/.###./...../.....", // c
    "....#/....#/.##.#/#..##/#...#/#...#/.####/...../.....", // d
    "...../...../.###./#...#/#####/#..../.###./...../.....", // e
    "..##./.#..#/.#.../###../.#.../.#.../.#.../...../.....", // f
    "...../...../.####/#...#/#...#/#...#/.####/....#/.###.", // g
    "#..../#..../#.##./##..#/#...#/#...#/#...#/...../.....", // h
    "..#../...../.##../..#../..#../..#../.###./...../.....", // i
    "...#./...../..##./...#./...#./...#./...#./#..#./.##..", // j
    "#..../#..../#..#./#.#../##.../#.#../#..#./...../.....", // k
    ".##../..#../..#../..#../..#../..#../.###./...../.....", // l
    "...../...../##.#./#.#.#/#.#.#/#.#.#/#.#.#/...../.....", // m
    "...../...../#.##./##..#/#...#/#...#/#...#/...../.....", // n
    "...../...../.###./#...#/#...#/#...#/.###./...../.....", // o
    "...../...../####./#...#/#...#/#...#/####./#..../#....", // p
    "...../...../.####/#...#/#...#/#...#/.####/....#/....#", // q
    "...../...../#.##./##..#/#..../#..../#..../...../.....", // r
    "...../...../.###./#..../.###./....#/####./...../.....", // s
    ".#.../.#.../###../.#.../.#.../.#..#/..##./...../.....", // t
    "...../...../#...#/#...#/#...#/#..##/.##.#/...../.....", // u
    "...../...../#...#/#...#/#...#/.#.#./..#../...../.....", // v
    "...../...../#...#/#...#/#.#.#/#.#.#/.#.#./...../.....", // w
    "...../...../#...#/.#.#./..#../.#.#./#...#/...../.....", // x
    "...../...../#...#/#...#/#...#/#...#/.####/....#/.###.", // y
    "...../...../#####/...#./..#../.#.../#####/...../.....", // z
    "...#./..#../..#../.#.../..#../..#../...#./...../.....", // {
    "..#../..#../..#../..#../..#../..#../..#../...../.....", // |
    ".#.../..#../..#../...#./..#../..#../.#.../...../.....", // }
    "...../...../.#.../#.#.#/...#./...../...../...../.....", // ~
];

/// A glyph's size before smoothing.
pub(crate) const WIDTH: usize = 5;
pub(crate) const HEIGHT: usize = 9;

/// The glyph of `c` as rows of bits (bit 4 the left column), a box for
/// what the font does not have.
fn rows(c: char) -> [u8; HEIGHT] {
    let code = c as u32;
    let text = match c {
        // The three the performance overlay writes beyond ASCII: a middle
        // dot between figures, an arrow from one size or rate to another,
        // and the times sign of frame generation's multiple.
        '·' => "...../...../...../..#../...../...../...../...../.....",
        '→' => "...../..#../...#./#####/...#./..#../...../...../.....",
        '×' => "...../...../#...#/.#.#./..#../.#.#./#...#/...../.....",
        _ if (0x20..0x7F).contains(&code) => GLYPHS[(code - 0x20) as usize],
        _ => return [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F, 0, 0],
    };
    let mut out = [0u8; HEIGHT];
    for (row, text) in text
        .split('/')
        .enumerate()
        .take(HEIGHT)
    {
        out[row] = text
            .bytes()
            .fold(0, |bits, b| (bits << 1) | u8::from(b == b'#'));
    }
    out
}

/// The font's rows of `c` above its baseline (its capitals' and figures'
/// height); the rest are its descender's.
pub(crate) const ABOVE: usize = 7;

/// Whether `c` has pixels below the baseline (g, j, p, q, y, the comma).
pub(crate) fn descends(c: char) -> bool {
    rows(c)[ABOVE..].iter().any(|&r| r != 0)
}

/// The font's columns before `c`'s first pixel (0 for most; 1 for "1");
/// 0 for a glyph with none (the space).
pub(crate) fn lead(c: char) -> usize {
    let any = rows(c).iter().fold(0u8, |all, &r| all | r);
    if any == 0 { 0 } else { any.leading_zeros() as usize - (8 - WIDTH) }
}

/// The font's columns after `c`'s last pixel (0 for most; 1 for "1");
/// 0 for a glyph with none (the space).
pub(crate) fn trail(c: char) -> usize {
    let any = rows(c).iter().fold(0u8, |all, &r| all | r);
    if any == 0 { 0 } else { any.trailing_zeros() as usize }
}

/// The glyph of `c` smoothed to twice its size: `2 * HEIGHT` rows of
/// `2 * WIDTH` pixels, true where set.
pub(crate) fn glyph(c: char) -> [[bool; 2 * WIDTH]; 2 * HEIGHT] {
    let rows = rows(c);
    let at = |x: isize, y: isize| {
        (0..WIDTH as isize).contains(&x)
            && (0..HEIGHT as isize).contains(&y)
            && rows[y as usize] >> (WIDTH as isize - 1 - x) & 1 != 0
    };
    let mut out = [[false; 2 * WIDTH]; 2 * HEIGHT];
    for y in 0..HEIGHT as isize {
        for x in 0..WIDTH as isize {
            // Scale2x: each pixel becomes four, a corner taking the colour
            // of the two neighbours beside it when those agree and the two
            // across disagree.
            let p = at(x, y);
            let (up, left, right, down) = (at(x, y - 1), at(x - 1, y), at(x + 1, y), at(x, y + 1));
            let e0 = if left == up && left != down && up != right {
                up
            } else {
                p
            };
            let e1 = if up == right && up != left && right != down {
                right
            } else {
                p
            };
            let e2 = if down == left && down != right && left != up {
                left
            } else {
                p
            };
            let e3 = if right == down && right != up && down != left {
                down
            } else {
                p
            };
            let (ox, oy) = (2 * x as usize, 2 * y as usize);
            out[oy][ox] = e0;
            out[oy][ox + 1] = e1;
            out[oy + 1][ox] = e2;
            out[oy + 1][ox + 1] = e3;
        }
    }
    out
}

/// The glyph of `c` with each of the font's pixels `k` pixels across (`k`
/// at least 1), drawn at whole pixels only, for the performance overlay:
/// `(width, height, set)`, `set` row by row. Smoothed where `k` allows it:
/// Scale3x where `k` is a multiple of three, Scale2x ([`glyph`]) where it
/// is even, each then repeated to the size; at other sizes the pixels are
/// only repeated.
pub(crate) fn crisp(c: char, k: usize) -> (usize, usize, Vec<bool>) {
    let k = k.max(1);
    // The smoothed source and how many times each of its pixels repeats.
    let (sw, sh, source, repeat): (usize, usize, Vec<bool>, usize) = if k.is_multiple_of(3) {
        let (w, h, set) = scale3x(&rows(c));
        (w, h, set, k / 3)
    } else if k.is_multiple_of(2) {
        let set = glyph(c).iter().flatten().copied().collect();
        (2 * WIDTH, 2 * HEIGHT, set, k / 2)
    } else {
        let rows = rows(c);
        let set = (0..HEIGHT)
            .flat_map(|y| (0..WIDTH).map(move |x| rows[y] >> (WIDTH - 1 - x) & 1 != 0))
            .collect();
        (WIDTH, HEIGHT, set, k)
    };
    let (w, h) = (sw * repeat, sh * repeat);
    let mut out = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            out[y * w + x] = source[(y / repeat) * sw + x / repeat];
        }
    }
    (w, h, out)
}

/// Scale3x (AdvMAME3x) of the font's rows: `3 * WIDTH` x `3 * HEIGHT`.
fn scale3x(rows: &[u8; HEIGHT]) -> (usize, usize, Vec<bool>) {
    let at = |x: isize, y: isize| {
        (0..WIDTH as isize).contains(&x)
            && (0..HEIGHT as isize).contains(&y)
            && rows[y as usize] >> (WIDTH as isize - 1 - x) & 1 != 0
    };
    let (w, h) = (3 * WIDTH, 3 * HEIGHT);
    let mut out = vec![false; w * h];
    for y in 0..HEIGHT as isize {
        for x in 0..WIDTH as isize {
            // A B C / D E F / G H I around E.
            let (a, b, c) = (at(x - 1, y - 1), at(x, y - 1), at(x + 1, y - 1));
            let (d, e, f) = (at(x - 1, y), at(x, y), at(x + 1, y));
            let (g, hh, i) = (at(x - 1, y + 1), at(x, y + 1), at(x + 1, y + 1));
            let db = d == b && d != hh && b != f;
            let bf = b == f && b != d && f != hh;
            let dh = d == hh && d != b && hh != f;
            let hf = hh == f && d != hh && b != f;
            let cells = [
                if db { d } else { e },
                if (db && e != c) || (bf && e != a) { b } else { e },
                if bf { f } else { e },
                if (db && e != g) || (dh && e != a) { d } else { e },
                e,
                if (bf && e != i) || (hf && e != c) { f } else { e },
                if dh { d } else { e },
                if (hf && e != g) || (dh && e != i) { hh } else { e },
                if hf { f } else { e },
            ];
            for (n, &set) in cells.iter().enumerate() {
                let (ox, oy) = (3 * x as usize + n % 3, 3 * y as usize + n / 3);
                out[oy * w + ox] = set;
            }
        }
    }
    (w, h, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// At whole sizes the glyph is the font's pixels grown: its size is
    /// the font's times `k`, and a pixel the font sets is set in its
    /// middle at every size (smoothing moves corners only).
    #[test]
    fn crisp_glyphs_are_the_font_grown_at_whole_sizes() {
        for k in 1..=8 {
            let (w, h, set) = crisp('H', k);
            assert_eq!((w, h), (WIDTH * k, HEIGHT * k), "size at {k}");
            // H's left stem: column 0, rows 0 to 6; its middle bar row 3.
            let middle = |x: usize, y: usize| set[(y * k + k / 2) * w + x * k + k / 2];
            for y in 0..7 {
                assert!(middle(0, y), "stem at {k}, row {y}");
                assert!(!middle(2, if y == 3 { 0 } else { y }), "gap at {k}, row {y}");
            }
            assert!(middle(2, 3), "bar at {k}");
        }
    }
}
