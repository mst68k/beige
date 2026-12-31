//! Gets files out of the wrappers that old Mac files travel in: BinHex, MacBinary and StuffIt.

use crate::rsrc::{be32, roman};

/// A Mac file.
pub struct File {
    /// Without the folder it was in.
    pub name: String,
    /// Its data fork.
    pub data: Vec<u8>,
    /// Its resource fork.
    pub rsrc: Vec<u8>,
}

/// Every file in there, however many wrappers there are around it. None if something is damaged.
pub fn unpack(b: &[u8]) -> Option<Vec<File>> {
    if b.starts_with(b"SIT!") || b.starts_with(b"StuffIt") {
        let archive = stuffit::SitArchive::parse(b).ok()?;
        let files = archive.entries.iter().filter(|e| !e.is_folder);
        return files
            .map(|e| {
                e.decompressed_forks().ok().map(|(data, rsrc)| File {
                    name: e.name.rsplit(['/', ':']).next().unwrap_or_default().into(),
                    data,
                    rsrc,
                })
            })
            .collect();
    }
    let file = binhex(b).or_else(|| macbinary(b))?;
    if file.data.starts_with(b"SIT!") || file.data.starts_with(b"StuffIt") {
        unpack(&file.data)
    } else {
        Some(vec![file])
    }
}

fn macbinary(b: &[u8]) -> Option<File> {
    let fits = b.len() >= 128 && b[0] == 0 && b[74] == 0 && b[82] == 0 && (1..64).contains(&b[1]);
    if !fits {
        return None;
    }
    let (data, rsrc) = (be32(b, 83) as usize, be32(b, 87) as usize);
    let at = 128 + data.next_multiple_of(128);
    Some(File {
        name: roman(&b[2..2 + b[1] as usize]),
        data: b.get(128..128 + data)?.into(),
        rsrc: b.get(at..at + rsrc)?.into(),
    })
}

fn binhex(b: &[u8]) -> Option<File> {
    const CODES: &[u8] = b"!\"#$%&'()*+,-012345689@ABCDEFGHIJKLMNPQRSTUVXYZ[`abcdefhijklmpqr";
    let intro = b"(This file must be converted with BinHex";
    let start = b.windows(intro.len()).position(|w| w == intro)?;
    let start = start + b[start..].iter().position(|&c| c == b':')? + 1;
    // four characters to three bytes
    let (mut packed, mut bits, mut count) = (vec![], 0u32, 0);
    for c in b[start..]
        .iter()
        .take_while(|&&c| c != b':')
        .filter(|c| !c.is_ascii_whitespace())
    {
        bits = bits << 6 | CODES.iter().position(|x| x == c)? as u32;
        count += 6;
        if count >= 8 {
            count -= 8;
            packed.push((bits >> count) as u8);
        }
    }
    // 0x90 and a count repeat the byte before; 0x90 and 0 are 0x90 itself
    let (mut out, mut packed) = (vec![], packed.into_iter());
    while let Some(c) = packed.next() {
        match (c, if c == 0x90 { packed.next()? } else { 0 }) {
            (0x90, n @ 1..) => out.resize(out.len() + n as usize - 1, *out.last()?),
            _ => out.push(c),
        }
    }
    // a header and two forks, each with a checksum behind it
    let mut at = 0;
    let mut part = |size: usize| {
        let (part, sum) = (out.get(at..at + size)?, out.get(at + size..at + size + 2)?);
        at += size + 2;
        (crc(part).to_be_bytes() == sum).then_some(part)
    };
    let long = *out.first()? as usize;
    let head = part(long + 20)?;
    let (data, rsrc) = (
        be32(head, long + 12) as usize,
        be32(head, long + 16) as usize,
    );
    Some(File {
        name: roman(&head[1..1 + long]),
        data: part(data)?.into(),
        rsrc: part(rsrc)?.into(),
    })
}

fn crc(b: &[u8]) -> u16 {
    b.iter().fold(0, |crc, &c| {
        (0..8).fold(crc ^ (c as u16) << 8, |crc, _| {
            if crc & 0x8000 != 0 {
                crc << 1 ^ 0x1021
            } else {
                crc << 1
            }
        })
    })
}
