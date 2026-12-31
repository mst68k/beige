//! Reads a HyperCard 2 stack: the pictures, buttons, fields and scripts of its cards.
//!
//! A stack is the data fork of its file. Of the backgrounds only the scripts are read, and the picture of a card must be as
//! large as the card. [`Stack::read`] panics if that is not so, or if the file is damaged.

use crate::draw::Rect;
use crate::hypertalk::{self, Script, Tune};
use crate::rsrc::{be16, be32, roman};
use std::sync::OnceLock;

/// A button or a field.
pub struct Part {
    /// Or else a field.
    pub button: bool,
    /// Whether it is visible at first.
    pub shown: bool,
    /// Where it is on the card.
    pub r: Rect,
    /// The number of its 'ICON', or 0.
    pub icon: i32,
    /// Its name.
    pub name: String,
    /// The words in a field.
    pub words: String,
    /// Its script.
    pub script: Script,
}

/// One card.
pub struct Card {
    /// Its name.
    pub name: String,
    /// Its script.
    pub script: Script,
    /// The place of its background in the stack.
    pub background: usize,
    /// One bit for each dot, `row` bytes to a line.
    pub picture: Vec<u8>,
    /// Bytes in a row of `picture`.
    pub row: usize,
    /// Its buttons and fields, from the back to the front.
    pub parts: Vec<Part>,
}

/// A whole stack. The scripts are read already.
pub struct Stack {
    /// The width of the cards.
    pub wide: i32,
    /// The height of the cards.
    pub tall: i32,
    /// The script of the stack.
    pub script: Script,
    /// The scripts of the backgrounds.
    pub backgrounds: Vec<Script>,
    /// The cards.
    pub cards: Vec<Card>,
    tunes: Vec<(Tune, OnceLock<Vec<u8>>)>,
}

/// Up to the next zero.
fn text(b: &[u8], at: usize) -> String {
    let end = b[at..].iter().position(|&c| c == 0).unwrap_or(b.len() - at);
    roman(&b[at..at + end])
}

/// A name and a script, as they stand at the end of cards, backgrounds, buttons and fields.
fn name_and_script(b: &[u8], at: usize, gap: usize, tunes: &mut Vec<Tune>) -> (String, Script) {
    let name = text(b, at);
    let script = at + b[at..].iter().position(|&c| c == 0).unwrap_or(0) + 1 + gap;
    (
        name,
        hypertalk::read(
            &if script < b.len() {
                text(b, script)
            } else {
                String::new()
            },
            tunes,
        ),
    )
}

/// Kind, number and contents of every block.
fn blocks(b: &[u8]) -> impl Iterator<Item = (&[u8], i32, &[u8])> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let size = if at + 12 <= b.len() {
            be32(b, at) as usize
        } else {
            0
        };
        let block = (size >= 12).then(|| b.get(at..at + size)).flatten()?;
        at += size;
        Some((&block[4..8], be32(block, 8) as i32, block))
    })
}

impl Stack {
    /// The cards come in the order of the file. (Their proper order is in its 'LIST'; the two can differ.)
    pub fn read(b: &[u8]) -> Stack {
        let find = |kind: &[u8; 4], id: i32| {
            blocks(b)
                .find(|x| x.0 == kind && x.1 == id)
                .expect("a block of the stack")
                .2
        };
        let head = find(b"STAK", -1);
        let (tall, wide) = (be16(head, 0x1B8), be16(head, 0x1BA));
        let mut tunes = vec![];
        let script = hypertalk::read(&text(head, 0x600), &mut tunes);
        let grounds: Vec<_> = blocks(b).filter(|x| x.0 == b"BKGD").collect();
        // parts and contents of a background are not read, only passed over
        let backgrounds = grounds
            .iter()
            .map(|(_, _, g)| {
                name_and_script(
                    g,
                    0x32 + be32(g, 0x28) as usize + be32(g, 0x2E) as usize,
                    0,
                    &mut tunes,
                )
                .1
            })
            .collect();
        let cards = blocks(b)
            .filter(|x| x.0 == b"CARD")
            .map(|(_, _, c)| {
                let mut at = 0x36;
                let mut parts = vec![];
                let mut ids = vec![];
                for _ in 0..be16(c, 0x28) {
                    let p = &c[at..at + be16(c, at) as usize];
                    let (name, script) = name_and_script(p, 30, 1, &mut tunes);
                    let (button, shown) = (p[4] == 1, p[5] & 0x80 == 0);
                    parts.push(Part {
                        button,
                        shown,
                        r: Rect::read(p, 6),
                        icon: be16(p, 18),
                        name,
                        words: String::new(),
                        script,
                    });
                    ids.push(be16(p, 2));
                    at += p.len();
                }
                let end = at + be32(c, 0x32) as usize;
                for _ in 0..be16(c, 0x30) {
                    // the number of a part, with a minus if it is the card's own; a size; a zero; the words
                    let size = be16(c, at + 2) as usize;
                    if let Some(i) = ids.iter().position(|id| -id == be16(c, at)) {
                        parts[i].words = text(&c[..at + 4 + size], at + 5);
                    }
                    at += 4 + size + size % 2;
                }
                let (name, script) = name_and_script(c, end, 0, &mut tunes);
                let background = grounds
                    .iter()
                    .position(|g| g.1 == be32(c, 0x24) as i32)
                    .expect("a background");
                let row = (wide as usize).div_ceil(32) * 4;
                let picture = picture(find(b"BMAP", be32(c, 16) as i32), row, tall as usize);
                Card {
                    name,
                    script,
                    background,
                    picture,
                    row,
                    parts,
                }
            })
            .collect();
        let tunes = tunes.into_iter().map(|t| (t, OnceLock::new())).collect();
        Stack {
            wide,
            tall,
            script,
            backgrounds,
            cards,
            tunes,
        }
    }

    /// The samples of a tune that the scripts play, counted from 0 in the order of the file.
    pub fn tune(&self, i: usize) -> &[u8] {
        let (tune, played) = &self.tunes[i];
        played.get_or_init(|| crate::sound::play(tune.tempo, &tune.notes))
    }
}

/// Unpacks a 'BMAP' whose picture covers the whole card.
fn picture(b: &[u8], row: usize, tall: usize) -> Vec<u8> {
    let frame = Rect::read(b, 40);
    assert_eq!(
        (frame.left, frame.top, frame.bottom),
        (0, 0, tall as i32),
        "a picture as large as its card"
    );
    let mut p = &b[64 + be32(b, 56) as usize..];
    let mut out: Vec<u8> = Vec::with_capacity(row * tall);
    let mut line: Vec<u8> = vec![];
    let (mut dh, mut dv) = (0, 0);
    let mut fills = [0xAA, 0x55, 0xAA, 0x55, 0xAA, 0x55, 0xAA, 0x55];
    while out.len() < row * tall {
        let mut times = 1;
        if p[0] & 0xE0 == 0xA0 {
            times = p[0] & 31;
            p = &p[1..];
        }
        let (op, rest) = (p[0], &p[1..]);
        let mut used = 0;
        for _ in 0..times {
            let v = out.len() / row;
            let back = |n: usize| out[(v - n) * row..(v - n + 1) * row].to_vec();
            let whole = match op {
                0..=0x7F => {
                    used = (op >> 4) as usize;
                    line.resize(line.len() + (op & 15) as usize, 0);
                    line.extend(&rest[..used]);
                    None
                }
                0xC0..=0xDF => {
                    used = (op & 31) as usize * 8;
                    line.extend(&rest[..used]);
                    None
                }
                0xE0..=0xFF => {
                    line.resize(line.len() + (op & 31) as usize * 16, 0);
                    None
                }
                0x80 => {
                    used = row;
                    Some(rest[..row].to_vec())
                }
                0x81 => Some(vec![0; row]),
                0x82 => Some(vec![0xFF; row]),
                0x83 => {
                    used = 1;
                    fills[v % 8] = rest[0];
                    Some(vec![rest[0]; row])
                }
                0x84 => Some(vec![fills[v % 8]; row]),
                0x85..=0x87 => Some(back(op as usize - 0x84)),
                0x88..=0x8F => {
                    (dh, dv) = [
                        (16, 0),
                        (0, 0),
                        (0, 1),
                        (0, 2),
                        (1, 0),
                        (1, 1),
                        (2, 2),
                        (8, 0),
                    ][op as usize - 0x88];
                    None
                }
                _ => panic!("no such code in a picture: {op:#x}"),
            };
            if let Some(whole) = whole {
                out.extend(whole);
            } else if line.len() >= row {
                assert_eq!(line.len(), row, "a line of the right length");
                // packed as the difference from the dots to the left, and then from a line above
                if dh > 0 {
                    for i in dh..row * 8 {
                        let bit = line[(i - dh) / 8] >> (7 - (i - dh) % 8) & 1;
                        line[i / 8] ^= bit << (7 - i % 8);
                    }
                }
                if dv > 0 && v >= dv {
                    for (a, z) in line.iter_mut().zip(&out[(v - dv) * row..]) {
                        *a ^= z;
                    }
                }
                out.append(&mut line);
            }
        }
        p = &rest[used..];
    }
    out
}
