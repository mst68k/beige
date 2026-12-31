//! Sampled sounds, music that is strung together from them, and HyperCard's notes.

use crate::rsrc::{be32, Forks};
use std::collections::VecDeque;

/// 11127 Hz, as in the sound headers.
pub const RATE: f32 = 11127.273;

/// A sampled sound header: pointer, length, rate, loop, encoding, note, samples.
pub fn sampled(b: &'static [u8], at: usize) -> &'static [u8] {
    &b[at + 22..at + 22 + be32(b, at + 4) as usize]
}

/// A format 1 'snd ' with one synthesizer and one bufferCmd.
pub fn snd(forks: &Forks, id: i32) -> &'static [u8] {
    let b = forks.need(b"snd ", id);
    sampled(b, be32(b, 16) as usize)
}

/// Plays one tune at a time, over and over.
pub struct Music {
    /// Each with its number and its bars.
    tunes: Vec<(i32, Vec<&'static [u8]>)>,
    /// The number of the tune that plays. A number that is not in the list is silence.
    pub tune: i32,
    /// Whether it can be heard. See [`Music::turn`].
    pub on: bool,
    /// Plays an eighth faster, and higher, while it is set.
    pub hurry: bool,
    /// Goes up whenever samples already handed out should not be heard any more.
    pub cut: u32,
    /// Bars that the program hands over one by one, each with its rate. They play when there are no tunes.
    pub queue: VecDeque<(Vec<u8>, f32)>,
    /// How many of those have been played.
    pub played: u32,
    bar: usize,
    at: f32,
}

impl Music {
    /// Tunes, each with a number of its own and the samples of its bars.
    pub fn new(tunes: Vec<(i32, Vec<&'static [u8]>)>) -> Music {
        Music {
            tunes,
            tune: 0,
            on: true,
            hurry: false,
            cut: 0,
            queue: VecDeque::new(),
            played: 0,
            bar: 0,
            at: 0.0,
        }
    }
    /// Changes the tune, from its start. Nothing happens if it is the one that plays.
    pub fn set_tune(&mut self, tune: i32) {
        if tune != self.tune {
            self.tune = tune;
            self.bar = 0;
            self.at = 0.0;
            self.cut += 1;
        }
    }
    /// Turns the music on or off.
    pub fn turn(&mut self, on: bool) {
        self.on = on;
        self.cut += 1;
    }
    /// The next samples for the speaker, at its own rate.
    pub fn fill(&mut self, out: &mut [f32], rate: f32) {
        if self.tunes.is_empty() {
            return self.fill_from_queue(out, rate);
        }
        let bars = self.tunes.iter().find(|t| t.0 == self.tune).map(|t| &t.1);
        let (Some(bars), true) = (bars, self.on) else {
            return out.fill(0.0);
        };
        let step = RATE / rate * if self.hurry { 1.125 } else { 1.0 };
        for o in out {
            let b = bars[self.bar];
            let i = self.at as usize;
            let next = if i + 1 < b.len() {
                b[i + 1]
            } else {
                bars[(self.bar + 1) % bars.len()][0]
            };
            let (a, z) = (b[i] as f32 - 128.0, next as f32 - 128.0);
            *o = (a + (z - a) * self.at.fract()) / 128.0;
            self.at += step;
            if self.at >= b.len() as f32 {
                self.at -= b.len() as f32;
                self.bar = (self.bar + 1) % bars.len();
            }
        }
    }
}

impl Music {
    /// Throws away what is in the queue, as if it had been played.
    pub fn stop(&mut self) {
        self.played += self.queue.len() as u32;
        self.queue.clear();
        self.at = 0.0;
        self.cut += 1;
    }
    fn fill_from_queue(&mut self, out: &mut [f32], rate: f32) {
        for o in out {
            let Some((b, own)) = self.queue.front() else {
                *o = 0.0;
                continue;
            };
            let i = self.at as usize;
            let after = || self.queue.get(1).and_then(|n| n.0.first()).unwrap_or(&128);
            let (a, z) = (
                b[i] as f32 - 128.0,
                *b.get(i + 1).unwrap_or_else(after) as f32 - 128.0,
            );
            *o = (a + (z - a) * self.at.fract()) / 128.0;
            self.at += own / rate;
            if self.at >= b.len() as f32 {
                self.at -= b.len() as f32;
                self.queue.pop_front();
                self.played += 1;
            }
        }
    }
}

/// HyperCard's `play "harpsichord"`, with notes like "g4q f#4e c5q.". The real harpsichord belongs to HyperCard, so
/// this one is made from plucked strings.
pub fn play(tempo: f32, notes: &str) -> Vec<u8> {
    use std::f32::consts::PI;
    let rate = RATE;
    let (mut octave, mut beats) = (4, 1.0);
    let (mut start, mut out) = (0.0, vec![]);
    for note in notes.split_whitespace() {
        let mut c = note.chars();
        let mut key = c
            .next()
            .and_then(|c| "c d ef g a b".find(c))
            .map(|k| k as i32);
        for c in c {
            match c {
                '#' => key = key.map(|k| k + 1),
                'b' => key = key.map(|k| k - 1),
                '0'..='9' => octave = c as i32 - '0' as i32,
                '.' => beats *= 1.5,
                _ => {
                    beats = "seqhw"
                        .find(c)
                        .map_or(beats, |i| [0.25, 0.5, 1.0, 2.0, 4.0][i])
                }
            }
        }
        let long = beats * 60.0 / tempo;
        if let Some(key) = key {
            let pitch = 440.0 * 2f32.powf((key - 9 + 12 * (octave - 4)) as f32 / 12.0);
            let first = (start * rate) as usize;
            let count = ((long + 0.06) * rate) as usize;
            if out.len() < first + count {
                out.resize(first + count, 0.0f32);
            }
            for n in (1..24).take_while(|&n| n as f32 * pitch < rate * 0.45) {
                let n = n as f32;
                let loud = (n * PI * 0.14).sin() / n.powf(0.8) * 0.3;
                for (i, o) in out[first..first + count].iter_mut().enumerate() {
                    let t = i as f32 / rate;
                    let damp = ((long + 0.06 - t) / 0.06).clamp(0.0, 1.0) * (t / 0.002).min(1.0);
                    *o += loud
                        * damp
                        * (-t * (1.6 + 0.7 * n)).exp()
                        * (2.0 * PI * n * pitch * t).sin();
                }
            }
        }
        start += long;
        if note.contains('.') {
            beats /= 1.5; // a dot is for its own note only
        }
    }
    out.iter()
        .map(|v| (128.0 + v.clamp(-1.0, 1.0) * 127.0) as u8)
        .collect()
}
