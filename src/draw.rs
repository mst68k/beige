//! QuickDraw, as much of it as has been needed: rectangles, lines, one-bit art and bitmap fonts, on a [`Surface`].

use crate::rsrc::{be16, Forks};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Black, as 0xRRGGBB.
pub const BLACK: u32 = 0x000000;
/// White, as 0xRRGGBB.
pub const WHITE: u32 = 0xFFFFFF;

/// A place, in dots.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Point {
    /// Across, from the left.
    pub h: i32,
    /// Down, from the top.
    pub v: i32,
}

/// A rectangle. The dots at `right` and `bottom` are outside it.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Rect {
    /// The first dot across.
    pub left: i32,
    /// The first dot down.
    pub top: i32,
    /// One past the last dot across.
    pub right: i32,
    /// One past the last dot down.
    pub bottom: i32,
}

impl std::ops::Sub for Point {
    type Output = Point;
    fn sub(self, o: Point) -> Point {
        Point {
            h: self.h - o.h,
            v: self.v - o.v,
        }
    }
}

/// SetRect.
pub fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

impl Rect {
    /// As stored in a resource: top, left, bottom, right.
    pub fn read(b: &[u8], at: usize) -> Rect {
        rect(
            be16(b, at + 2),
            be16(b, at),
            be16(b, at + 6),
            be16(b, at + 4),
        )
    }
    /// OffsetRect: moved right by `h` and down by `v`.
    pub fn offset(self, h: i32, v: i32) -> Rect {
        rect(self.left + h, self.top + v, self.right + h, self.bottom + v)
    }
    /// InsetRect: smaller by `h` at the left and right, and by `v` at the top and bottom.
    pub fn inset(self, h: i32, v: i32) -> Rect {
        rect(self.left + h, self.top + v, self.right - h, self.bottom - v)
    }
    /// PtInRect.
    pub fn has(self, p: Point) -> bool {
        p.h >= self.left && p.h < self.right && p.v >= self.top && p.v < self.bottom
    }
    /// The width.
    pub fn wide(self) -> i32 {
        self.right - self.left
    }
    /// The height.
    pub fn tall(self) -> i32 {
        self.bottom - self.top
    }
}

/// How far the pen moves for a letter, and where its dots are, from the pen and the top of the font.
#[derive(Clone, Default)]
struct Letter {
    width: i32,
    dots: Vec<(i32, i32)>,
}

/// A bitmap font.
pub struct Font {
    /// How far the letters rise above the line they stand on.
    pub ascent: i32,
    /// How tall it is, from the top of the tallest letters to the bottom of the lowest.
    pub tall: i32,
    /// By their Mac Roman codes. The last one, [`MISSING`], stands in for those that are not there.
    letters: Vec<Option<Letter>>,
}

const MISSING: usize = 256;
/// The title of the Apple menu.
const APPLE: &str = "\u{14}";

/// The program's own icon, as a letter: its small one, or else the large one at half the size.
fn icon(forks: &Forks) -> Option<Letter> {
    let (icon, by) = match forks.get(b"ics#", 128) {
        Some(small) => (small, 1),
        None => (forks.get(b"ICN#", 128)?, 2),
    };
    let ink = |x: i32, y: i32| icon.data[(y * 2 * by + x / 8) as usize] >> (7 - x % 8) & 1 != 0;
    let any = |x: i32, y: i32| (0..by * by).any(|i| ink(x * by + i % by, y * by + i / by));
    let dots = (0..256)
        .map(|i| (i % 16, i / 16))
        .filter(|&(x, y)| any(x, y));
    // as wide as the apple was, so that the other menus are where they were
    let width = 11;
    Some(Letter {
        width,
        dots: dots.map(|(x, y)| (x - (16 - width + 1) / 2, y)).collect(),
    })
}

impl Font {
    /// Reads a 'FONT' (or 'NFNT') resource.
    fn from_resource(data: &[u8]) -> Font {
        let word = |at: i32| be16(data, at as usize);
        let (first, last, kern, tall) = (word(2), word(4), word(8), word(14));
        let row = word(24) * 2;
        let (locs, widths) = (26 + row * tall, 16 + word(16) * 2);
        let mut letters = vec![None; MISSING + 1];
        for i in 0..=last - first + 1 {
            let ow = widths + 2 * i;
            if word(ow) == -1 {
                continue;
            }
            let left = data[ow as usize] as i32 + kern;
            let (from, to) = (word(locs + 2 * i), word(locs + 2 * i + 2));
            let ink =
                |x: i32, y: i32| data[(26 + y * row + x / 8) as usize] >> (7 - x % 8) & 1 != 0;
            let all = (0..tall).flat_map(|y| (from..to).map(move |x| (x, y)));
            let dots = all
                .filter(|&(x, y)| ink(x, y))
                .map(|(x, y)| (left + x - from, y))
                .collect();
            let code = if i > last - first {
                MISSING
            } else {
                (first + i) as usize
            };
            letters[code] = Some(Letter {
                width: data[ow as usize + 1] as i32,
                dots,
            });
        }
        Font {
            ascent: word(18),
            tall,
            letters,
        }
    }
    fn letter(&self, c: u8) -> &Letter {
        let letter = self.letters[c as usize]
            .as_ref()
            .or(self.letters[MISSING].as_ref());
        letter.expect("a font has a letter for the missing ones")
    }
    /// StringWidth.
    pub fn width(&self, s: &str) -> i32 {
        bytes(s).iter().map(|&c| self.letter(c).width).sum()
    }
}

fn bytes(s: &str) -> Vec<u8> {
    mac_encoding::macroman::encode(s).unwrap_or_else(|_| s.bytes().filter(u8::is_ascii).collect())
}

/// The fonts that come with this crate, each a 'FONT' resource.
const OURS: [(Face, &[u8]); 9] = [
    (Face::CHICAGO, include_bytes!("../fonts/Chicago-12.FONT")),
    (
        Face::new(2, 12),
        include_bytes!("../fonts/New-York-12.FONT"),
    ),
    (
        Face::new(2, 14),
        include_bytes!("../fonts/New-York-14.FONT"),
    ),
    (Face::GENEVA, include_bytes!("../fonts/Geneva-9.FONT")),
    (Face::new(3, 10), include_bytes!("../fonts/Geneva-10.FONT")),
    (Face::new(3, 12), include_bytes!("../fonts/Geneva-12.FONT")),
    (Face::new(4, 9), include_bytes!("../fonts/Monaco-9.FONT")),
    (Face::new(4, 12), include_bytes!("../fonts/Monaco-12.FONT")),
    (Face::new(6, 18), include_bytes!("../fonts/London-18.FONT")),
];

/// The fonts that text can be in: the program's own, and the ones that come with this crate.
pub struct Fonts {
    /// Chicago 12, the font of menus, titles and buttons.
    pub chicago: Rc<Font>,
    /// The program's icon, for the title of the Apple menu.
    icon: Option<Letter>,
    forks: Forks,
    /// Those that were asked for so far.
    read: RefCell<HashMap<Face, Rc<Font>>>,
}

impl Fonts {
    /// For a program with these resources.
    pub fn load(forks: &Forks) -> Fonts {
        let chicago = Rc::new(Font::from_resource(find(forks, Face::CHICAGO)));
        let read = RefCell::new(HashMap::from([(Face::CHICAGO, chicago.clone())]));
        Fonts {
            chicago,
            icon: icon(forks),
            forks: forks.clone(),
            read,
        }
    }
    /// The font for a face. If there is none of that size, it is the nearest size that comes with this crate, and
    /// Geneva if the family does not. Nothing is scaled.
    pub fn get(&self, face: Face) -> Rc<Font> {
        let mut read = self.read.borrow_mut();
        let font = read.entry(face).or_insert_with(|| {
            if self.forks.get(b"FONT", face.id()).is_none() && nearest(face) == Face::CHICAGO {
                return self.chicago.clone();
            }
            Rc::new(Font::from_resource(find(&self.forks, face)))
        });
        font.clone()
    }
}

fn nearest(face: Face) -> Face {
    let ours = || OURS.iter().map(|f| f.0);
    let family = if ours().any(|f| f.family == face.family) {
        face.family
    } else {
        3
    };
    let sizes = ours().filter(|f| f.family == family);
    sizes
        .min_by_key(|f| (f.size - face.size).abs())
        .unwrap_or(Face::GENEVA)
}

fn find(forks: &Forks, face: Face) -> &'static [u8] {
    let own = |f: Face| forks.get(b"FONT", f.id()).map(|r| r.data);
    let near = nearest(face);
    let ours = OURS.iter().find(|f| f.0 == near).map(|f| f.1);
    own(face)
        .or(own(near))
        .or(ours)
        .expect("a font that comes with this crate")
}

/// A font family by its number, and a size in points.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Face {
    /// 0 is Chicago, 2 New York, 3 Geneva, 4 Monaco and 6 London.
    pub family: i32,
    /// The size.
    pub size: i32,
}

impl Face {
    /// Chicago 12, the system font.
    pub const CHICAGO: Face = Face::new(0, 12);
    /// Geneva 9, for small text.
    pub const GENEVA: Face = Face::new(3, 9);

    /// What TextFont and TextSize ask for. Family 1 is the application font, Geneva, and size 0 is 12.
    pub const fn new(family: i32, size: i32) -> Face {
        Face {
            family: if family == 1 { 3 } else { family },
            size: if size == 0 { 12 } else { size },
        }
    }
    /// The number of its 'FONT' resource.
    fn id(self) -> i32 {
        128 * self.family + self.size
    }
}

/// What drawing does to the dots under it.
#[derive(Clone, Copy, PartialEq)]
pub enum Pen {
    /// Gives them this color, 0xRRGGBB.
    Ink(u32),
    /// Turns each to its opposite.
    Invert,
}

/// A window's pixels, and its pen.
#[derive(Clone)]
pub struct Surface {
    /// The width.
    pub wide: i32,
    /// The height.
    pub tall: i32,
    /// The dots as 0xRRGGBB, row by row from the top left.
    pub px: Vec<u32>,
    /// What drawing does. Black at first.
    pub pen: Pen,
    /// PenSize: the width and height of the pen. 1 by 1 at first.
    pub size: (i32, i32),
    /// The font for text. Chicago at first.
    pub face: Face,
    /// The fonts themselves, which all surfaces share.
    pub fonts: Rc<Fonts>,
}

impl Surface {
    /// A white one of this size.
    pub fn new(wide: i32, tall: i32, fonts: &Rc<Fonts>) -> Surface {
        let px = vec![WHITE; (wide * tall) as usize];
        Surface {
            wide,
            tall,
            px,
            pen: Pen::Ink(BLACK),
            size: (1, 1),
            face: Face::CHICAGO,
            fonts: fonts.clone(),
        }
    }
    /// PenNormal: black, and 1 by 1.
    pub fn normal(&mut self) {
        self.pen = Pen::Ink(BLACK);
        self.size = (1, 1);
    }
    /// All of it.
    pub fn bounds(&self) -> Rect {
        rect(0, 0, self.wide, self.tall)
    }
    /// Draws one dot. Like all drawing here, it is cut off at the edges.
    pub fn dot(&mut self, h: i32, v: i32) {
        if h >= 0 && v >= 0 && h < self.wide && v < self.tall {
            let p = &mut self.px[(v * self.wide + h) as usize];
            *p = match self.pen {
                Pen::Ink(c) => c,
                Pen::Invert => *p ^ WHITE,
            };
        }
    }
    /// PaintRect.
    pub fn paint(&mut self, r: Rect) {
        for v in r.top.max(0)..r.bottom.min(self.tall) {
            for h in r.left.max(0)..r.right.min(self.wide) {
                self.dot(h, v);
            }
        }
    }
    /// Draws something with another pen, and then puts the old one back.
    pub fn with(&mut self, pen: Pen, f: impl FnOnce(&mut Surface)) {
        let was = std::mem::replace(&mut self.pen, pen);
        f(self);
        self.pen = was;
    }
    /// Paints a rectangle in a color, whatever the pen is.
    pub fn fill(&mut self, r: Rect, color: u32) {
        self.with(Pen::Ink(color), |s| s.paint(r));
    }
    /// EraseRect.
    pub fn erase(&mut self, r: Rect) {
        self.fill(r, WHITE);
    }
    /// InvertRect.
    pub fn invert(&mut self, r: Rect) {
        self.with(Pen::Invert, |s| s.paint(r));
    }
    /// FrameRect: the outline, inside `r`, as thick as the pen.
    pub fn frame(&mut self, r: Rect) {
        let (w, t) = self.size;
        self.paint(rect(r.left, r.top, r.right, r.top + t));
        self.paint(rect(r.left, r.bottom - t, r.right, r.bottom));
        self.paint(rect(r.left, r.top + t, r.left + w, r.bottom - t));
        self.paint(rect(r.right - w, r.top + t, r.right, r.bottom - t));
    }
    /// The pen hangs below and to the right of the points, as in QuickDraw.
    pub fn line(&mut self, h0: i32, v0: i32, h1: i32, v1: i32) {
        let (w, t) = self.size;
        let steps = (h1 - h0).abs().max((v1 - v0).abs());
        for i in 0..=steps {
            let along = |a: i32, b: i32| {
                if steps == 0 {
                    a
                } else {
                    a + (2 * (b - a) * i + steps * (b - a).signum()) / (2 * steps)
                }
            };
            let (h, v) = (along(h0, h1), along(v0, v1));
            self.paint(rect(h, v, h + w, v + t));
        }
    }
    /// Lines from each point to the next.
    pub fn lines(&mut self, points: &[(i32, i32)]) {
        for p in points.windows(2) {
            self.line(p[0].0, p[0].1, p[1].0, p[1].1);
        }
    }
    fn round_edge(r: Rect, oval: i32, v: i32) -> Option<(i32, i32)> {
        if v < r.top || v >= r.bottom || r.left >= r.right {
            return None;
        }
        let half = oval.min(r.wide()).min(r.tall()) as f32 / 2.0;
        let deep = (v - r.top).min(r.bottom - 1 - v) as f32 + 0.5;
        let cut = if deep >= half {
            0
        } else {
            (half - (half * half - (half - deep) * (half - deep)).sqrt()).round() as i32
        };
        Some((r.left + cut, r.right - cut))
    }
    /// PaintRoundRect. `oval` is the width and height of the corners.
    pub fn paint_round(&mut self, r: Rect, oval: i32) {
        for v in r.top..r.bottom {
            if let Some((a, b)) = Self::round_edge(r, oval, v) {
                self.paint(rect(a, v, b, v + 1));
            }
        }
    }
    /// InvertRoundRect.
    pub fn invert_round(&mut self, r: Rect, oval: i32) {
        self.with(Pen::Invert, |s| s.paint_round(r, oval));
    }
    /// FrameRoundRect.
    pub fn frame_round(&mut self, r: Rect, oval: i32) {
        let (w, t) = self.size;
        let hole = r.inset(w, t);
        for v in r.top..r.bottom {
            let Some((a, b)) = Self::round_edge(r, oval, v) else {
                continue;
            };
            match Self::round_edge(hole, (oval - 2 * w).max(0), v) {
                Some((c, d)) if c < d => {
                    self.paint(rect(a, v, c, v + 1));
                    self.paint(rect(d, v, b, v + 1));
                }
                _ => self.paint(rect(a, v, b, v + 1)),
            }
        }
    }
    /// StringWidth, in the current font.
    pub fn width(&self, s: &str) -> i32 {
        self.fonts.get(self.face).width(s)
    }
    /// DrawString. Returns where the pen ends.
    pub fn text(&mut self, s: &str, mut h: i32, v: i32) -> i32 {
        let fonts = self.fonts.clone();
        let f = fonts.get(self.face);
        for c in bytes(s) {
            let letter = f.letter(c);
            for (x, y) in &letter.dots {
                self.dot(h + x, v - f.ascent + y);
            }
            h += letter.width;
        }
        h
    }
    /// The title of a menu. The Apple menu has the program's icon, or the apple if there is none.
    pub(crate) fn menu_title(&mut self, title: &str, h: i32, v: i32) {
        let fonts = self.fonts.clone();
        match &fonts.icon {
            Some(icon) if title == APPLE => {
                for (x, y) in &icon.dots {
                    self.dot(h + x, v - fonts.chicago.ascent + y);
                }
            }
            _ => _ = self.text(title, h, v),
        }
    }
    /// Text with its middle at `h`, standing on the line at `v`.
    pub fn centered(&mut self, s: &str, h: i32, v: i32) {
        self.text(s, h - self.width(s) / 2, v);
    }
    /// CopyBits from one-bit art: `src` in `bits` onto `dst`. White is drawn only when `copy`.
    pub fn bits(&mut self, bits: &[u8], row: usize, src: Rect, dst: Rect, copy: bool) {
        for v in 0..dst.tall() {
            for h in 0..dst.wide() {
                let (x, y) = (
                    src.left + h * src.wide() / dst.wide(),
                    src.top + v * src.tall() / dst.tall(),
                );
                if bits[y as usize * row + x as usize / 8] >> (7 - x % 8) & 1 != 0 {
                    self.dot(dst.left + h, dst.top + v);
                } else if copy {
                    self.with(Pen::Ink(WHITE), |s| s.dot(dst.left + h, dst.top + v));
                }
            }
        }
    }
    /// CopyBits of a whole surface, with its top left at `h`, `v`.
    pub fn copy_from(&mut self, from: &Surface, h: i32, v: i32) {
        for y in 0..from.tall {
            for x in 0..from.wide {
                let (x1, y1) = (h + x, v + y);
                if x1 >= 0 && y1 >= 0 && x1 < self.wide && y1 < self.tall {
                    self.px[(y1 * self.wide + x1) as usize] = from.px[(y * from.wide + x) as usize];
                }
            }
        }
    }
    /// DrawPicture, for version 1 pictures of lines, rectangles and text. It stops at an opcode it does not know.
    pub fn picture(&mut self, p: &[u8], to: Rect) {
        let frame = Rect::read(p, 2);
        let (dh, dv) = (to.left - frame.left, to.top - frame.top);
        let (mut at, mut last) = (10, Rect::default());
        self.normal();
        self.face = Face::CHICAGO;
        while at < p.len() {
            let op = p[at];
            at += 1;
            match op {
                0x00 => {}
                0x11 => at += 1,
                0x01 => at += be16(p, at) as usize,
                0x03 => {
                    self.face = Face::new(be16(p, at), self.face.size);
                    at += 2;
                }
                0x0D => {
                    self.face = Face::new(self.face.family, be16(p, at));
                    at += 2;
                }
                0x09 | 0x0A | 0x02 => at += 8,
                0x20 => {
                    let r = Rect::read(p, at); // two points, v before h
                    self.line(r.left + dh, r.top + dv, r.right + dh, r.bottom + dv);
                    at += 8;
                }
                0x30..=0x32 | 0x38 | 0x39 => {
                    if op < 0x38 {
                        last = Rect::read(p, at).offset(dh, dv);
                        at += 8;
                    }
                    match op & 7 {
                        0 => self.frame(last),
                        1 => self.paint(last),
                        _ => self.erase(last),
                    }
                }
                0x28 => {
                    let s = crate::rsrc::roman(crate::rsrc::pstr(p, at + 4));
                    self.text(&s, be16(p, at + 2) + dh, be16(p, at) + dv);
                    at += 5 + p[at + 4] as usize;
                }
                _ => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fonts() {
        let fonts = Fonts::load(&Forks(vec![]));
        for (face, _) in OURS {
            let font = fonts.get(face);
            assert!(
                font.ascent < font.tall && font.width("Beige") > 0,
                "{face:?}"
            );
        }
        let width = |family, size| fonts.get(Face::new(family, size)).width("Beige");
        assert_eq!(
            width(1, 0),
            width(3, 12),
            "the application font is Geneva, and size 0 is 12"
        );
        assert_eq!(width(4, 10), width(4, 9), "the nearest size");
        assert_eq!(width(99, 9), width(3, 9), "Geneva for an unknown family");
        assert_eq!(fonts.get(Face::GENEVA).width("\u{1}"), 0);
    }
}
