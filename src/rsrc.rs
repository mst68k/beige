//! The Resource Manager, as much of it as has been needed: finds resources in classic resource forks.

/// The INTEGER at a place in some bytes.
pub fn be16(b: &[u8], at: usize) -> i32 {
    i16::from_be_bytes([b[at], b[at + 1]]) as i32
}
/// The four bytes at a place.
pub fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
/// Text in Mac OS Roman.
pub fn roman(b: &[u8]) -> String {
    mac_encoding::macroman::decode(b)
}

/// One resource.
#[derive(Clone, Copy)]
pub struct Resource {
    /// Its name in Mac OS Roman, or nothing.
    pub name: &'static [u8],
    /// What is in it.
    pub data: &'static [u8],
}

/// Open resource forks, the one to look in first in front. Each is a whole fork, as in the data of an old Mac file.
#[derive(Clone)]
pub struct Forks(pub Vec<&'static [u8]>);

impl Forks {
    /// GetResource: looks in each open fork in turn.
    pub fn get(&self, kind: &[u8; 4], id: i32) -> Option<Resource> {
        self.0.iter().find_map(|f| find(f, kind, id))
    }
    /// For the resources that the program cannot run without.
    pub fn need(&self, kind: &[u8; 4], id: i32) -> &'static [u8] {
        match self.get(kind, id) {
            Some(r) => r.data,
            None => panic!("resource {} {id} is missing", roman(kind)),
        }
    }
}

fn find(f: &'static [u8], kind: &[u8; 4], id: i32) -> Option<Resource> {
    let (data, map) = (be32(f, 0) as usize, be32(f, 4) as usize);
    let types = map + be16(f, map + 24) as usize;
    let names = map + (be16(f, map + 26) as u16) as usize;
    for t in 0..=be16(f, types) as usize {
        let t = types + 2 + 8 * t;
        if &f[t..t + 4] != kind {
            continue;
        }
        for r in 0..=be16(f, t + 4) as usize {
            let r = types + be16(f, t + 6) as usize + 12 * r;
            if be16(f, r) != id {
                continue;
            }
            let at = data + (be32(f, r + 4) & 0xFF_FFFF) as usize;
            let len = be32(f, at) as usize;
            let name = match be16(f, r + 2) {
                -1 => &[][..],
                n => pstr(f, names + n as u16 as usize),
            };
            return Some(Resource {
                name,
                data: &f[at + 4..at + 4 + len],
            });
        }
    }
    None
}

/// The Str255 at a place: a byte for the length, and then the text.
pub fn pstr(b: &[u8], at: usize) -> &[u8] {
    &b[at + 1..at + 1 + b[at] as usize]
}

/// Changes a resource fork, or any other bytes, before a program uses them: writes `with` over every place that looks
/// like `find`. A `?` in `find` stands for any byte, and a `?` in `with` leaves the byte as it is. Returns how many
/// places there were.
///
/// Both have the same length, because the program knows where everything is. In a `build.rs`, this keeps the original
/// text out of what is published:
///
/// ```
/// let mut fork = b"Send $10 to 12 Main St, Springfield".to_vec();
/// let places = beige::rsrc::patch(&mut fork, b"to ??????????, Spring", b"to (withheld), Spring");
/// assert_eq!(places, 1);
/// assert_eq!(fork, b"Send $10 to (withheld), Springfield");
/// ```
///
/// # Panics
///
/// If `find` and `with` have different lengths, or are empty.
pub fn patch(bytes: &mut [u8], find: &[u8], with: &[u8]) -> usize {
    assert_eq!(find.len(), with.len(), "a patch has to keep the length");
    assert!(!find.is_empty(), "a patch has to look for something");
    let (mut at, mut places) = (0, 0);
    while at + find.len() <= bytes.len() {
        let here = &mut bytes[at..at + find.len()];
        if here.iter().zip(find).all(|(b, f)| *f == b'?' || b == f) {
            for (b, w) in here.iter_mut().zip(with) {
                if *w != b'?' {
                    *b = *w;
                }
            }
            places += 1;
            at += find.len();
        } else {
            at += 1;
        }
    }
    places
}
