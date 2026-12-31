//! Runs the original program itself: the 68k code in its 'CODE' resources, on an emulated 68020.
//!
//! There is no ROM and no System. A system call is an A-line instruction, and [`Machine`] answers it in Rust. A call
//! that has to wait does so by being tried again at the next tick. A call that is not here yet stops the program, and
//! [`Host::trouble`] says which, as in `system call A9BD at 012345`.
//!
//! ```no_run
//! use beige::{app::App, code::Program, rsrc::Forks, sound};
//!
//! # const FORK: &[u8] = &[];
//! # #[cfg(any())]
//! static FORK: &[u8] = include_bytes!("../rsrc/Program.rsrc");
//!
//! fn start(saved: &[u8]) -> App {
//!     let program = Program {
//!         forks: Forks(vec![FORK]),
//!         progress: "Program Preferences",
//!         smallest: (512, 342),
//!         sound: |id| sound::snd(&Forks(vec![FORK]), id),
//!         stacks: vec![],
//!         may_keep: |_, _| true,
//!     };
//!     program.app(saved)
//! }
//!
//! beige::program!(start);
//! # fn main() {}
//! ```
//!
//! # The machine
//!
//! - A 68020 without an FPU, and 4 MB of memory with 24-bit addresses. An exception stops the program.
//! - At most 200,000 instructions or system calls in a tick. A tick ends early when the program only waits.
//! - All 'CODE' segments are loaded at the start, through the jump table in 'CODE' 0. Only the classic format of that
//!   table is understood, not the 32-bit one of later compilers.
//! - Memory blocks never move, so handles are always as good as locked.
//! - Gestalt and SysEnvirons say that this is System 7.5.
//!
//! # System calls
//!
//! | Manager | What is here |
//! | --- | --- |
//! | Memory | NewPtr, NewHandle, their Dispose and GetSize calls, BlockMove. HLock and the like do nothing |
//! | Resource | GetResource, Get1Resource, GetNamedResource, Get1NamedResource, GetResInfo. Nothing can be written |
//! | File | Create, Open, OpenRF, Close, Read, Write, GetEOF, SetEOF, all in one folder in memory. No SetFPos or Delete |
//! | Event | WaitNextEvent, GetNextEvent, EventAvail, GetMouse, Button, StillDown, GetKeys, TickCount, Delay |
//! | Menu | GetNewMBar, SetMenuBar, MenuSelect, MenuKey, EnableItem, DisableItem, CheckItem, GetItem, HiliteMenu |
//! | Window | NewWindow, NewCWindow and the calls to show, hide, select, title, drag, find and update them. No GetNewWindow |
//! | Control | Push buttons only |
//! | Dialog | Alert, StopAlert, NoteAlert, CautionAlert, ParamText. No ModalDialog |
//! | QuickDraw | Lines, rectangles, round rectangles, polygons, patterns, text, one-bit CopyBits, RGBForeColor. All regions are rectangles. No DrawPicture |
//! | Sound | SndNewChannel, SndDisposeChannel, SndPlay, and SndDoCommand with bufferCmd and callBackCmd |
//! | Scrap | PutScrap of a 'PICT', which the host copies as an image |
//!
//! To see what a program needs, run it with `examples/code.rs`. [`Machine::calls`] counts the calls that were made.
//!
//! # Files and progress
//!
//! [`Program::progress`] names the one file that the host keeps. It is saved when the program closes it after writing.
//! Many programs do that only when they quit, and a web page can go away without asking, so there is also
//! [`Program::may_keep`].

use crate::app::App;
use crate::draw::{rect, Face, Fonts, Pen, Point, Rect, Surface, BLACK, WHITE};
use crate::hypercard::{self, Show};
use crate::mac::{alert_window, draw_menu_bar, draw_window, menu_picture, send, title_rects};
use crate::mac::{Button, Event, Host, Icon, Item, Mac, Menu, Order, Shared, Window};
use crate::rsrc::{be32, Forks};
use crate::sound::Music;
use core68k::bus::{Bus, BusError};
use core68k::cpu::{Cpu, Fast68020, FpuVariant};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

const SIZE: usize = 4 << 20;
const HEAP: u32 = 0x1_0000;
const STACK: u32 = 0x3F_0000;
/// Where `screenBits` says the screen is. Nothing is there: drawing on it goes to `screen`.
const SCREEN: u32 = 0x3F_8000;
/// Where the program returns to at its end.
const RETURN: u32 = 0x3F_7000;
const UNKNOWN_TRAP: u32 = 0x3F_7100;
/// Where a routine of the program returns to when Rust called it, and then room for its arguments.
const CALLED: u32 = 0x3F_8800;
const BAR: i32 = 20;
const QUIT: &str = "it quit";

/// A program, and what its host has to know about it.
pub struct Program {
    /// Its resource fork.
    pub forks: Forks,
    /// The name of the file that it keeps its progress in.
    pub progress: &'static str,
    /// The least that the screen can be, wide and tall.
    pub smallest: (i32, i32),
    /// The samples that `Order::Play` means.
    pub sound: fn(i32) -> &'static [u8],
    /// HyperCard stacks for the Apple menu, where the desk accessories were. Each is asked for when it is opened, and
    /// gets the menus as they are then. Its window is number 0.
    pub stacks: Vec<(&'static str, fn(&[Menu]) -> Show)>,
    /// A web page can go away without asking. So every now and then a copy of the program is made to quit, with the
    /// default button of any alert, and the host keeps what the copy saved. This says whether that is all right, from
    /// the progress that the program itself saved last and the new one.
    pub may_keep: fn(&[u8], &[u8]) -> bool,
}

impl Program {
    /// Makes it ready to run, with its progress from last time or nothing.
    pub fn app(self, saved: &[u8]) -> App {
        let host = Rc::new(RefCell::new(Host {
            screen: (640, 480),
            saved: saved.to_vec(),
            ..Default::default()
        }));
        let music = Rc::new(RefCell::new(Music::new(vec![])));
        let (smallest, sound, forks) = (self.smallest, self.sound, self.forks.clone());
        let (its_host, its_music, may_keep) = (host.clone(), music.clone(), self.may_keep);
        let mut program = Some(self);
        let mut machine: Option<Machine> = None;
        let task = Box::pin(poll_fn(move |_| {
            if let Some(p) = program.take() {
                // not before the first tick, when the host has said how large the screen is
                machine = Some(Machine::new(
                    its_host.clone(),
                    its_music.clone(),
                    p.forks,
                    p.progress,
                    p.stacks,
                ));
            }
            let Some(m) = &mut machine else {
                return Poll::Ready(());
            };
            m.tick();
            m.keep(may_keep);
            let host = &mut its_host.borrow_mut();
            host.used = m.used();
            if !host.unseen && m.accessory.0.is_none() {
                send(&m.screen, host);
            }
            match &m.stopped {
                None => return Poll::Pending,
                Some(why) if why == QUIT => {}
                Some(why) => host.trouble = why.clone(),
            }
            Poll::Ready(())
        }));
        App {
            host,
            music,
            task,
            done: false,
            smallest,
            forks,
            sound,
        }
    }
}

/// A stack that is open, which returns whether it was closed by Quit. A copy of the machine does not have it.
#[derive(Default)]
struct Accessory(Option<Pin<Box<dyn Future<Output = bool>>>>);

impl Clone for Accessory {
    fn clone(&self) -> Accessory {
        Accessory(None)
    }
}

#[derive(Clone)]
struct Memory(Vec<u8>);

impl Memory {
    fn slice(&self, at: u32, size: usize) -> &[u8] {
        &self.0[at as usize..at as usize + size]
    }
    fn get<const N: usize>(&self, at: u32) -> Result<[u8; N], BusError> {
        let at = at as usize & 0xFF_FFFF;
        self.0
            .get(at..at + N)
            .and_then(|b| b.try_into().ok())
            .ok_or(BusError::bus(at as u32))
    }
    fn set(&mut self, at: u32, b: &[u8]) -> Result<(), BusError> {
        let at = at as usize & 0xFF_FFFF;
        self.0
            .get_mut(at..at + b.len())
            .ok_or(BusError::bus(at as u32))?
            .copy_from_slice(b);
        Ok(())
    }
}

impl Bus for Memory {
    fn read_u8(&mut self, at: u32) -> Result<u8, BusError> {
        self.get(at).map(u8::from_be_bytes)
    }
    fn read_u16(&mut self, at: u32) -> Result<u16, BusError> {
        self.get(at).map(u16::from_be_bytes)
    }
    fn read_u32(&mut self, at: u32) -> Result<u32, BusError> {
        self.get(at).map(u32::from_be_bytes)
    }
    fn write_u8(&mut self, at: u32, v: u8) -> Result<(), BusError> {
        self.set(at, &[v])
    }
    fn write_u16(&mut self, at: u32, v: u16) -> Result<(), BusError> {
        self.set(at, &v.to_be_bytes())
    }
    fn write_u32(&mut self, at: u32, v: u32) -> Result<(), BusError> {
        self.set(at, &v.to_be_bytes())
    }
}

/// How a system call went.
enum Went {
    On,
    /// Try it again at the next tick.
    Again,
    /// It is done, but the program only waits for time to pass, so the rest of this tick is not for it.
    Rest,
    Unknown,
}

/// What a shape does to the dots under it.
#[derive(Clone, Copy)]
enum Verb {
    Frame,
    Paint,
    Erase,
    Invert,
    Fill([u8; 8]),
}

/// An open file: its name, and where in it the next byte is.
#[derive(Clone)]
struct Open {
    name: String,
    at: usize,
    written: bool,
}

/// An alert on the screen.
#[derive(Clone)]
struct Alert {
    window: Window,
    buttons: Vec<(i32, Button)>,
    default: i32,
    /// What it covers.
    under: (Rect, Vec<u32>),
    /// The button under the mouse, by its place in `buttons`, and whether it is black.
    pressed: Option<(usize, bool)>,
    /// The default button is black until then, because of the Return key.
    flash: Option<u32>,
}

/// A menu that is down, while MenuSelect waits.
#[derive(Clone)]
struct Pull {
    start: u32,
    open: Option<usize>,
    hit: Option<usize>,
    shown: Option<(usize, Option<usize>)>,
    under: Option<(Rect, Vec<u32>)>,
    /// A quick click on a title leaves the menu down until the next click.
    stuck: bool,
    /// What was chosen, and when. It blinks for a moment.
    picked: Option<(usize, usize, u32)>,
}

/// A sound channel's callbacks, each with how much music has to be over first.
#[derive(Clone)]
struct Channel {
    routine: u32,
    waiting: VecDeque<(u32, [u8; 8])>,
}

/// A Mac with one program in it.
#[derive(Clone)]
pub struct Machine {
    cpu: Cpu<Fast68020>,
    mem: Memory,
    forks: Forks,
    fonts: Rc<Fonts>,
    /// What is on the screen.
    pub screen: Surface,
    host: Shared,
    music: Rc<RefCell<Music>>,
    /// Files by their names, such as the progress that a program keeps.
    pub files: BTreeMap<String, Vec<u8>>,
    /// Why it stopped, if it did.
    pub stopped: Option<String>,
    /// How often each system call was made.
    pub calls: BTreeMap<u16, u32>,

    free: u32,
    sizes: HashMap<u32, u32>,
    freed: HashMap<u32, Vec<u32>>,
    resources: HashMap<([u8; 4], i32), u32>,
    globals: u32,
    /// The pen's and the background's patterns of color ports, which have no room for them.
    patterns: HashMap<u32, ([u8; 8], [u8; 8])>,
    /// From the front to the back.
    windows: Vec<u32>,
    updates: HashMap<u32, bool>,
    activate: Option<u32>,
    screen_port: u32,
    device: u32,
    menus: Vec<Menu>,
    wake: Option<u32>,
    /// The points of a polygon, while one is open.
    polygon: Option<Vec<Point>>,
    /// The file that the host keeps.
    progress: String,
    stacks: Vec<(&'static str, fn(&[Menu]) -> Show)>,
    accessory: Accessory,
    /// The screen as it is behind a stack.
    behind: Rc<RefCell<Option<Surface>>>,
    /// Whether the mouse or a key was used since the progress was last looked at, and when that was.
    used: (bool, u32),
    /// It has just gone out of sight.
    away: bool,
    alert: Option<Alert>,
    params: Vec<String>,
    pull: Option<Pull>,
    /// The menu whose title is black, by its place.
    lit: Option<usize>,
    /// A choice from the host's own menu bar, which the program sees as a command key.
    chosen: Option<(i32, i32)>,
    channels: HashMap<u32, Channel>,
    /// The mouse has not moved since ObscureCursor was called with it here.
    obscured: Option<Point>,
    /// While a picture is open, what is drawn goes here. Then it is the last one that was made.
    picture: Option<(bool, Surface)>,
    open: Vec<Option<Open>>,
    /// While a call follows the mouse: whether what was pressed is black, or where a window was dragged to.
    tracking: Option<(bool, Point)>,
    /// When the clock was last read, and how often since it changed.
    asked: (u32, u32),
    poly_handle: u32,
}

/// How much memory something of this size takes.
fn room(size: u32) -> u32 {
    (size.max(1) + 15) & !15
}

const GRAY: [u8; 8] = [0xAA, 0x55, 0xAA, 0x55, 0xAA, 0x55, 0xAA, 0x55];

impl Machine {
    /// Loads the program in the first of `forks`, ready to run. The host keeps the file named `progress`, and has it
    /// in `saved` if there is one yet.
    pub fn new(
        host: Shared,
        music: Rc<RefCell<Music>>,
        forks: Forks,
        progress: &str,
        stacks: Vec<(&'static str, fn(&[Menu]) -> Show)>,
    ) -> Machine {
        let (wide, tall) = host.borrow().screen;
        let saved = host.borrow().saved.clone();
        let fonts = Rc::new(Fonts::load(&forks));
        let screen = Surface::new(wide, tall, &fonts);
        let mut m = Machine {
            cpu: Cpu::fast_68020(FpuVariant::None),
            mem: Memory(vec![0; SIZE]),
            forks,
            fonts,
            screen,
            host,
            music,
            stopped: None,
            calls: BTreeMap::new(),
            free: HEAP,
            sizes: HashMap::new(),
            freed: HashMap::new(),
            resources: HashMap::new(),
            globals: 0,
            patterns: HashMap::new(),
            windows: vec![],
            updates: HashMap::new(),
            activate: None,
            screen_port: 0,
            device: 0,
            menus: vec![],
            wake: None,
            polygon: None,
            files: if saved.is_empty() {
                BTreeMap::new()
            } else {
                BTreeMap::from([(progress.to_string(), saved)])
            },
            progress: progress.into(),
            stacks,
            accessory: Accessory(None),
            behind: Rc::default(),
            used: (false, 0),
            away: false,
            alert: None,
            params: vec![],
            pull: None,
            lit: None,
            chosen: None,
            channels: HashMap::new(),
            obscured: None,
            picture: None,
            open: vec![],
            tracking: None,
            asked: (0, 0),
            poly_handle: 0,
        };
        m.load();
        m
    }

    // ---- memory

    fn r8(&self, at: u32) -> u8 {
        self.mem.get(at).map_or(0, |[b]| b)
    }
    fn r16(&self, at: u32) -> i32 {
        self.mem.get(at).map_or(0, i16::from_be_bytes) as i32
    }
    fn r32(&self, at: u32) -> u32 {
        self.mem.get(at).map_or(0, u32::from_be_bytes)
    }
    fn w(&mut self, at: u32, b: &[u8]) {
        let _ = self.mem.set(at, b); // like a Mac, which does not mind
    }
    fn w8(&mut self, at: u32, v: u8) {
        self.w(at, &[v]);
    }
    fn w16(&mut self, at: u32, v: i32) {
        self.w(at, &(v as i16).to_be_bytes());
    }
    fn w32(&mut self, at: u32, v: u32) {
        self.w(at, &v.to_be_bytes());
    }
    fn rect_at(&self, at: u32) -> Rect {
        rect(
            self.r16(at + 2),
            self.r16(at),
            self.r16(at + 6),
            self.r16(at + 4),
        )
    }
    fn set_rect(&mut self, at: u32, r: Rect) {
        for (i, v) in (0..).zip([r.top, r.left, r.bottom, r.right]) {
            self.w16(at + 2 * i, v);
        }
    }
    fn string(&self, at: u32) -> String {
        crate::rsrc::roman(self.mem.slice(at + 1, self.r8(at) as usize))
    }
    fn pattern(&self, at: u32) -> [u8; 8] {
        self.mem.get(at).unwrap_or_default()
    }

    /// NewPtrClear. Nothing ever moves. What is given back is used again for something of about the same size.
    fn new_ptr(&mut self, size: u32) -> u32 {
        let room = room(size);
        let at = match self.freed.get_mut(&room).and_then(Vec::pop) {
            Some(at) => {
                self.mem.0[at as usize..(at + room) as usize].fill(0);
                at
            }
            None if self.free + room > STACK - 0x1_0000 => return 0,
            None => {
                self.free += room;
                self.free - room
            }
        };
        self.sizes.insert(at, size);
        at
    }
    fn dispose(&mut self, at: u32) {
        if let Some(size) = self.sizes.remove(&at) {
            self.freed.entry(room(size)).or_default().push(at);
        }
    }
    fn dispose_handle(&mut self, h: u32) {
        if self.sizes.contains_key(&h) {
            self.dispose(self.r32(h));
            self.dispose(h);
        }
    }
    fn new_handle(&mut self, size: u32) -> u32 {
        let (h, p) = (self.new_ptr(4), self.new_ptr(size.max(1)));
        self.sizes.insert(p, size);
        self.w32(h, p);
        h
    }
    fn new_region(&mut self, r: Rect) -> u32 {
        let h = self.new_handle(10);
        self.set_region(h, r);
        h
    }
    fn set_region(&mut self, h: u32, r: Rect) {
        let p = self.r32(h);
        self.w16(p, 10);
        self.set_rect(p + 2, r);
    }
    fn region(&self, h: u32) -> Rect {
        self.rect_at(self.r32(h) + 2)
    }
    fn resource(&mut self, kind: u32, id: i32) -> u32 {
        let kind = kind.to_be_bytes();
        if let Some(&h) = self.resources.get(&(kind, id)) {
            return h;
        }
        let Some(found) = self.forks.get(&kind, id) else {
            return 0;
        };
        let h = self.new_handle(found.data.len() as u32);
        self.w(self.r32(h), found.data);
        self.resources.insert((kind, id), h);
        h
    }

    // ---- the program

    fn load(&mut self) {
        let table = self.forks.need(b"CODE", 0);
        let (above, below, size) = (be32(table, 0), be32(table, 4), be32(table, 8));
        let world = self.new_ptr(above + below + 64);
        let a5 = world + below;
        self.w(a5 + 32, &table[16..16 + size as usize]);
        // all segments at once, with the jump table as it is when they are in memory
        for entry in (0..size).step_by(8) {
            let at = a5 + 32 + entry;
            let (offset, segment) = (self.r16(at) as u16 as u32, self.r16(at + 4));
            let code = self.resource(u32::from_be_bytes(*b"CODE"), segment);
            let start = self.r32(code) + 4 + offset;
            self.w16(at, segment);
            self.w16(at + 2, 0x4EF9);
            self.w32(at + 4, start);
        }
        for (at, v) in [
            (0x904, a5),
            (0x908, STACK),
            (0x108, SIZE as u32),
            (0x824, SCREEN),
            (0x130, STACK - 0x8000),
            (0x02AE, 0x40_0000),
        ] {
            self.w32(at, v);
        }
        self.w16(0xBAA, BAR);
        self.w16(0x28E, 0x3FFF);
        self.w16(0x900, 2);
        self.w16(0xA5A, 2);
        self.w8(0x12F, 2);
        self.w(0x910, b"\x07Program");
        self.w32(a5 + 16, 0);
        let r = self.cpu.registers_mut();
        r.a[5] = a5;
        r.a[7] = STACK - 4;
        r.pc = a5 + 34;
        self.w32(STACK - 4, RETURN);
        self.w16(RETURN, 0xA9F4u16 as i16 as i32); // ExitToShell

        let all = self.screen.bounds();
        self.screen_port = self.new_ptr(170);
        self.open_port(self.screen_port, true);
        self.w32(0x9DE, self.screen_port);
        let gray = self.new_region(rect(0, BAR, all.right, all.bottom));
        self.w32(0x9EE, gray);
        // a GDevice with a PixMap, for programs that ask how many colors there are
        self.device = self.new_handle(62);
        let (device, map) = (self.r32(self.device), self.r32(self.screen_port + 2));
        self.w32(device + 22, map);
        self.set_rect(device + 34, all);
        self.desktop(all);
        self.menu_bar();
    }

    /// To be called sixty times a second, after the host has counted the tick.
    pub fn tick(&mut self) {
        self.w32(0x16A, self.ticks());
        let size = self.host.borrow().screen;
        if size != (self.screen.wide, self.screen.tall) && !self.is_modal() {
            self.resize(size);
        }
        self.sound_callbacks();
        // about what a fast 68030 did, so that a program that waits for the clock does not take the whole host with it
        for _ in 0..200_000 {
            if self.stopped.is_some() || matches!(self.step(), Went::Again | Went::Rest) {
                break;
            }
        }
        if self.obscured.is_some_and(|p| p != self.mouse()) {
            self.obscured = None;
        }
    }

    /// Runs one instruction, or answers one system call.
    fn step(&mut self) -> Went {
        let pc = self.cpu.registers().pc;
        let op = self.r16(pc) as u16;
        if op >> 12 == 0xA {
            *self.calls.entry(op).or_default() += 1;
            self.cpu.registers_mut().pc = pc + 2;
            let sp = self.cpu.registers().a[7];
            let went = self.trap(op);
            match went {
                Went::Again => {
                    let r = self.cpu.registers_mut();
                    (r.pc, r.a[7]) = (pc, sp);
                }
                Went::Unknown => self.stopped = Some(format!("system call {op:04X} at {pc:06X}")),
                _ => {}
            }
            return went;
        }
        let mut raised = None;
        let done = self.cpu.step_fetched(&mut self.mem, op, |_, _, exception| {
            raised = Some(exception);
            true
        });
        if raised.is_some() || done.is_err() {
            self.stopped = Some(format!("{raised:?} from {op:04X} at {pc:06X}"));
        }
        Went::On
    }

    /// Calls a Pascal routine of the program with pointers or handles for arguments, in the middle of anything else.
    /// It must not wait for anything.
    fn call(&mut self, routine: u32, answers: bool, arguments: &[u32]) {
        let was = *self.cpu.registers();
        // well below what a call that is tried again still has on the stack
        let mut sp = was.a[7] - 64 - 2 * answers as u32;
        for &a in arguments.iter().chain([&CALLED]) {
            sp -= 4;
            self.w32(sp, a);
        }
        let r = self.cpu.registers_mut();
        (r.a[7], r.pc) = (sp, routine);
        let mut left = 1_000_000;
        while self.cpu.registers().pc != CALLED && self.stopped.is_none() {
            left -= 1;
            if left == 0 || matches!(self.step(), Went::Again) {
                self.stopped = Some(format!("the routine at {routine:06X} does not return"));
            }
        }
        *self.cpu.registers_mut() = was;
    }

    /// Whether a call is in the middle of something with the screen or the mouse.
    fn is_modal(&self) -> bool {
        self.alert.is_some() || self.pull.is_some() || self.tracking.is_some()
    }

    /// See [`Program::may_keep`]. When the program goes out of sight, or five seconds after it was used.
    fn keep(&mut self, may_keep: fn(&[u8], &[u8]) -> bool) {
        let (now, away) = (self.ticks(), self.away);
        let due = away || self.used.0 && now >= self.used.1 + 300;
        if !due || self.is_modal() || self.accessory.0.is_some() || self.stopped.is_some() {
            return;
        }
        (self.used, self.away) = ((false, now), false);
        let Some(new) = self.quit_a_copy() else {
            return;
        };
        let old = self.files.get(&self.progress).map_or(&[][..], |f| f);
        if new != self.host.borrow().saved && may_keep(old, &new) {
            self.host.borrow_mut().saved = new;
            self.order(Order::Save);
        }
    }
    /// What the program would save if it were told to quit now.
    fn quit_a_copy(&self) -> Option<Vec<u8>> {
        let (id, item) = self.quit_item()?;
        let mut m = self.clone();
        let host = Host {
            screen: self.host.borrow().screen,
            ticks: self.ticks(),
            mouse: self.mouse(),
            ..Default::default()
        };
        m.host = Rc::new(RefCell::new(host));
        m.music = Rc::new(RefCell::new(Music::new(vec![])));
        m.host
            .borrow_mut()
            .events
            .push_back(Event::Menu { id, item });
        for _ in 0..600 {
            m.host.borrow_mut().ticks += 1;
            m.tick();
            if m.alert.as_ref().is_some_and(|a| a.flash.is_none()) {
                let key = Event::Key {
                    code: 36,
                    ch: 13,
                    again: false,
                    other: false,
                };
                m.host.borrow_mut().events.push_back(key);
            }
            if m.stopped.is_some() {
                break;
            }
        }
        let saved = std::mem::take(&mut m.host.borrow_mut().saved);
        (m.stopped.as_deref() == Some(QUIT) && !saved.is_empty()).then_some(saved)
    }

    /// OpenDeskAcc, one tick of it: true once the stack is closed.
    fn run_stack(&mut self, name: &str) -> bool {
        if self.accessory.0.is_none() {
            let Some((title, show)) = self.stacks.iter().find(|s| s.0 == name) else {
                return true;
            };
            let show = show(&self.menus);
            let mut mac = Mac::new(
                self.host.clone(),
                self.forks.clone(),
                &[(show.stack.wide, show.stack.tall)],
            );
            mac.menus = self.menus.clone();
            mac[0].title = title.to_string();
            mac.behind = self.behind.clone();
            self.music.borrow_mut().stop();
            self.accessory.0 = Some(Box::pin(
                async move { hypercard::run(&mut mac, show).await },
            ));
            let front = self.front();
            if front != 0 {
                self.draw_frame(front); // it is not active now
            }
            *self.behind.borrow_mut() = Some(self.screen.clone());
        } else if self.behind.borrow().as_ref().map(|s| (s.wide, s.tall))
            != Some((self.screen.wide, self.screen.tall))
        {
            *self.behind.borrow_mut() = Some(self.screen.clone());
        }
        let Some(task) = &mut self.accessory.0 else {
            return true;
        };
        let Poll::Ready(quit) = task.as_mut().poll(&mut Context::from_waker(Waker::noop())) else {
            return false;
        };
        self.accessory.0 = None;
        let front = self.front();
        if front != 0 {
            self.draw_frame(front);
            self.activate = Some(front);
        }
        self.menu_bar();
        if let (true, Some((id, item))) = (quit, self.quit_item()) {
            self.host
                .borrow_mut()
                .events
                .push_back(Event::Menu { id, item });
        }
        true
    }
    /// The menu and item with the key Q.
    fn quit_item(&self) -> Option<(i32, i32)> {
        let mut all = self
            .menus
            .iter()
            .flat_map(|m| (1..).zip(&m.items).map(|(item, t)| (m.id, item, t.key)));
        all.find(|q| q.2 == b'Q').map(|q| (q.0, q.1))
    }

    /// The screen has another size: the windows go to the middle of it, and the program draws them again.
    fn resize(&mut self, (wide, tall): (i32, i32)) {
        let front = self.front();
        let shown = (front != 0).then(|| (self.content(front), self.dots(self.content(front))));
        self.screen = Surface::new(wide, tall, &self.fonts);
        let all = self.screen.bounds();
        let map = self.r32(self.r32(self.screen_port + 2));
        self.set_rect(map + 6, all);
        self.set_rect(self.screen_port + 16, all);
        if self.globals != 0 {
            self.set_rect(self.globals - 116, all);
        }
        for w in self.windows.clone() {
            let r = self.content(w);
            let top = (41 + (tall - 41 - r.tall()) / 3).min(tall - 3 - r.tall());
            self.place(w, r.offset((wide - r.wide()) / 2 - r.left, top - r.top));
        }
        self.uncover(all, None);
        if let Some((_, dots)) = shown {
            self.put(&(self.content(front), dots));
        }
        self.menu_bar();
    }
    /// Says where a window is, and draws nothing.
    fn place(&mut self, w: u32, to: Rect) {
        let map = if self.is_color(w) {
            self.r32(self.r32(w + 2))
        } else {
            w + 2
        };
        self.set_rect(map + 6, self.screen.bounds().offset(-to.left, -to.top));
        self.set_region(self.r32(w + 118), to);
        self.set_region(self.r32(w + 114), self.structure(w));
    }

    /// The most bytes of memory that the program has had.
    pub fn used(&self) -> u32 {
        self.free - HEAP
    }

    fn ticks(&self) -> u32 {
        self.host.borrow().ticks
    }
    fn mouse(&self) -> Point {
        self.host.borrow().mouse
    }
    fn down(&self) -> bool {
        self.host.borrow().down
    }
    fn order(&self, o: Order) {
        self.host.borrow_mut().orders.push_back(o);
    }

    // ---- the stack: a Pascal call pushes room for the result, and then its arguments from the left

    fn pop32(&mut self) -> u32 {
        let sp = self.cpu.registers().a[7];
        self.cpu.registers_mut().a[7] = sp + 4;
        self.r32(sp)
    }
    fn pop16(&mut self) -> i32 {
        let sp = self.cpu.registers().a[7];
        self.cpu.registers_mut().a[7] = sp + 2;
        self.r16(sp)
    }
    fn pop8(&mut self) -> bool {
        self.pop16() >> 8 & 1 != 0
    }
    fn answer32(&mut self, v: u32) {
        self.w32(self.cpu.registers().a[7], v);
    }
    fn answer16(&mut self, v: i32) {
        self.w16(self.cpu.registers().a[7], v);
    }
    fn answer8(&mut self, v: bool) {
        self.w8(self.cpu.registers().a[7], v as u8);
    }

    fn trap(&mut self, op: u16) -> Went {
        if op & 0x0800 != 0 {
            let back = (op & 0x0400 != 0).then(|| self.pop32());
            let went = self.toolbox(op & !0x0400);
            if let (Some(back), Went::On | Went::Rest) = (back, &went) {
                self.cpu.registers_mut().pc = back;
            }
            return went;
        }
        let went = self.system(op);
        if matches!(went, Went::On) {
            let r = self.cpu.registers_mut();
            let low = r.d[0] as i16;
            let mut flags = r.sr.ccr();
            flags.set_n(low < 0);
            flags.set_z(low == 0);
            r.sr.set_ccr(flags);
        }
        went
    }

    /// Calls with their arguments in registers.
    fn system(&mut self, op: u16) -> Went {
        let (d0, a0, a1) = (
            self.cpu.registers().d[0],
            self.cpu.registers().a[0],
            self.cpu.registers().a[1],
        );
        let mut answer = 0u32;
        let mut a = a0;
        match op & 0xFF {
            0x1E => a = self.new_ptr(d0),
            0x1F => self.dispose(a0),
            0x23 => self.dispose_handle(a0),
            0x29 | 0x2A | 0x2B | 0x49 | 0x4A | 0x36 | 0x63 | 0x64 | 0x2C | 0x2D => {}
            0x32 => self.host.borrow_mut().events.clear(), // FlushEvents, whatever the mask
            0x22 => a = self.new_handle(d0),
            0x25 => answer = self.sizes.get(&self.r32(a0)).copied().unwrap_or(0),
            0x21 => answer = self.sizes.get(&a0).copied().unwrap_or(0),
            0x2E => self
                .mem
                .0
                .copy_within(a0 as usize..(a0 + d0) as usize, a1 as usize),
            0x3B => {
                let until = *self.wake.get_or_insert(self.host.borrow().ticks + a0);
                if self.ticks() < until {
                    return Went::Again;
                }
                self.wake = None;
                answer = self.ticks();
            }
            0x46 => {
                let missing = d0 & 0xFFFF == 0xA89F;
                a = if missing {
                    UNKNOWN_TRAP
                } else {
                    UNKNOWN_TRAP + 0x100 + (d0 & 0xFFF)
                };
            }
            0x90 => {
                self.w(
                    a0,
                    &[0, 1, 0, 17, 7, 0x50, 0, 4, 0, 1, 0, 3, 0, 0, 0xFF, 0xFF],
                );
            }
            0xAD => match &d0.to_be_bytes() {
                b"fold" => a = 1,
                b"sysv" => a = 0x0750,
                b"snd " => a = 1 << 11, // it can mix
                _ => answer = -5551i32 as u32,
            },
            0x00..=0x03 | 0x08 | 0x0A | 0x0C | 0x0D | 0x11..=0x13 => {
                let result = self.file(op & 0xFF, a0);
                self.w16(a0 + 16, result);
                answer = result as u32;
            }
            _ => return Went::Unknown,
        }
        let r = self.cpu.registers_mut();
        r.d[0] = answer;
        r.a[0] = a;
        Went::On
    }

    /// The File Manager, with a parameter block at `p`. All folders are the same one.
    fn file(&mut self, call: u16, p: u32) -> i32 {
        const NOT_FOUND: i32 = -43;
        const THERE: i32 = -48;
        const NOT_OPEN: i32 = -38;
        const END: i32 = -39;
        let by_name = |m: &Machine| m.string(m.r32(p + 18));
        match call {
            0x00 | 0x0A => {
                let name = by_name(self);
                if !self.files.contains_key(&name) {
                    return NOT_FOUND;
                }
                self.open.push(Some(Open {
                    name,
                    at: 0,
                    written: false,
                }));
                self.w16(p + 24, self.open.len() as i32);
                return 0;
            }
            0x08 => {
                let name = by_name(self);
                if self.files.contains_key(&name) {
                    return THERE;
                }
                self.files.insert(name, vec![]);
                return 0;
            }
            // what type a file has, and FlushVol
            0x0C | 0x0D | 0x13 => return 0,
            _ => {}
        }
        let number = self.r16(p + 24) as usize;
        let Some(open) = number.checked_sub(1).and_then(|i| self.open.get_mut(i)) else {
            return NOT_OPEN;
        };
        if call == 0x01 {
            let Some(open) = open.take() else {
                return NOT_OPEN;
            };
            if open.written && open.name == self.progress {
                self.host.borrow_mut().saved = self.files[&open.name].clone();
                self.order(Order::Save);
            }
            return 0;
        }
        let Some((name, at)) = open.as_ref().map(|o| (o.name.clone(), o.at)) else {
            return NOT_OPEN;
        };
        let (buffer, count) = (self.r32(p + 32), self.r32(p + 36) as usize);
        let mut data = self.files.remove(&name).unwrap_or_default();
        let (mut result, mut done) = (0, 0);
        match call {
            0x02 => {
                done = count.min(data.len().saturating_sub(at));
                self.w(buffer, &data[at.min(data.len())..][..done]);
                result = if done < count { END } else { 0 };
            }
            0x03 => {
                done = count;
                data.resize(data.len().max(at + count), 0);
                data[at..at + count].copy_from_slice(self.mem.slice(buffer, count));
            }
            0x11 => self.w32(p + 28, data.len() as u32),
            _ => data.resize(self.r32(p + 28) as usize, 0),
        }
        self.files.insert(name, data);
        if matches!(call, 0x02 | 0x03) {
            self.w32(p + 40, done as u32);
        }
        if let Some(open) = &mut self.open[number - 1] {
            open.at += done;
            open.written |= matches!(call, 0x03 | 0x12);
        }
        result
    }

    // ---- QuickDraw

    fn port(&self) -> u32 {
        self.r32(self.globals)
    }
    fn is_color(&self, port: u32) -> bool {
        self.r16(port + 6) as u16 & 0xC000 == 0xC000
    }
    /// The address of its bitmap, bytes in a row, and the bounds that give its coordinates.
    fn bitmap(&self, bits: u32) -> (u32, u32, Rect) {
        let map = if self.r16(bits + 4) as u16 & 0xC000 == 0xC000 {
            self.r32(self.r32(bits))
        } else {
            bits
        };
        (
            self.r32(map),
            self.r16(map + 4) as u32 & 0x3FFF,
            self.rect_at(map + 6),
        )
    }
    fn open_port(&mut self, port: u32, color: bool) {
        let all = self.screen.bounds();
        self.mem.0[port as usize..port as usize + 108].fill(0);
        if color {
            let h = self.new_handle(50);
            let map = self.r32(h);
            self.w32(map, SCREEN);
            self.w16(map + 4, 0x8000u16 as i16 as i32 | all.right);
            self.set_rect(map + 6, all);
            self.w16(map + 32, 8);
            self.w32(port + 2, h);
            self.w16(port + 6, 0xC000u16 as i16 as i32);
        } else {
            self.w32(port + 2, SCREEN);
            self.w16(port + 6, (all.right + 15) / 16 * 2);
            self.set_rect(port + 8, all);
        }
        self.set_rect(port + 16, all);
        let (vis, clip) = (
            self.new_region(all),
            self.new_region(rect(-32767, -32767, 32767, 32767)),
        );
        self.w32(port + 24, vis);
        self.w32(port + 28, clip);
        self.set_patterns(port, Some([0xFF; 8]), Some([0; 8]));
        self.w16(port + 52, 1);
        self.w16(port + 54, 1);
        self.w16(port + 56, 8);
        self.w16(port + 72, 1);
        self.w32(port + 80, 33);
        self.w32(port + 84, 30);
    }
    fn set_patterns(&mut self, port: u32, pen: Option<[u8; 8]>, back: Option<[u8; 8]>) {
        if self.is_color(port) {
            let now = self.patterns.entry(port).or_insert(([0xFF; 8], [0; 8]));
            *now = (pen.unwrap_or(now.0), back.unwrap_or(now.1));
        } else {
            pen.inspect(|p| self.w(port + 58, p));
            back.inspect(|p| self.w(port + 32, p));
        }
    }
    fn patterns(&self, port: u32) -> ([u8; 8], [u8; 8]) {
        self.patterns
            .get(&port)
            .copied()
            .unwrap_or_else(|| (self.pattern(port + 58), self.pattern(port + 32)))
    }
    fn ink(&self, port: u32) -> u32 {
        let part = |i: u32| self.r8(port + 36 + 2 * i) as u32;
        if self.is_color(port) {
            part(0) << 16 | part(1) << 8 | part(2)
        } else {
            BLACK
        }
    }

    /// Whether a window in front of this port's own covers a dot of the screen.
    fn covered(&self, port: u32, p: Point) -> bool {
        self.windows
            .iter()
            .take_while(|&&w| w != port)
            .any(|&w| self.r8(w + 110) != 0 && self.has_dot(w, p))
    }

    /// Draws a shape: `draw` makes it in black on white in a surface the size of `r`, and this puts it into the port
    /// with its patterns, mode and clipping.
    fn shape(&mut self, r: Rect, verb: Verb, draw: impl FnOnce(&mut Surface)) {
        if r.wide() <= 0 || r.tall() <= 0 {
            return;
        }
        let port = self.port();
        let mut mask = Surface::new(r.wide(), r.tall(), &self.fonts);
        draw(&mut mask);
        let ((pen, back), ink, mode) = (self.patterns(port), self.ink(port), self.r16(port + 56));
        let (pattern, mode) = match verb {
            Verb::Frame | Verb::Paint => (pen, mode - 8),
            Verb::Erase => (back, 0),
            Verb::Invert => ([0xFF; 8], 2),
            Verb::Fill(p) => (p, 0),
        };
        for (i, _) in mask.px.iter().enumerate().filter(|(_, &c)| c == BLACK) {
            let (h, v) = (r.left + i as i32 % mask.wide, r.top + i as i32 / mask.wide);
            let on = pattern[(v & 7) as usize] >> (7 - (h & 7)) & 1 != 0;
            self.dot(port, h, v, on, mode, ink);
        }
    }
    /// Text and bitmaps have no pattern, but a mode of their own.
    fn dot(&mut self, port: u32, h: i32, v: i32, on: bool, mode: i32, ink: u32) {
        let p = Point { h, v };
        let clip = |r: Rect| r.has(p);
        if !clip(self.rect_at(port + 16)) || !clip(self.region(self.r32(port + 28))) {
            return;
        }
        // modes 4 to 7 use the source turned over
        let (on, kind) = (on ^ (mode & 4 != 0), mode & 3);
        if let Some((true, s)) = &mut self.picture {
            if s.bounds().has(p) {
                s.px[(v * s.wide + h) as usize] = if on { BLACK } else { WHITE };
            }
            return;
        }
        let (base, row, bounds) = self.bitmap(port + 2);
        let (x, y) = (h - bounds.left, v - bounds.top);
        if x < 0 || y < 0 || x >= bounds.wide() || y >= bounds.tall() {
            return;
        }
        if base == SCREEN {
            if port != self.screen_port && self.covered(port, Point { h: x, v: y })
                || x >= self.screen.wide
                || y >= self.screen.tall
            {
                return;
            }
            let dot = &mut self.screen.px[(y * self.screen.wide + x) as usize];
            match (kind, on) {
                (0, _) => *dot = if on { ink } else { WHITE },
                (1, true) => *dot = ink,
                (2, true) => *dot ^= WHITE,
                (3, true) => *dot = WHITE,
                _ => {}
            }
        } else {
            let at = base + y as u32 * row + x as u32 / 8;
            let bit = 0x80 >> (x & 7);
            let was = self.r8(at);
            let set = match kind {
                0 => on,
                1 => was & bit != 0 || on,
                2 => (was & bit != 0) ^ on,
                _ => was & bit != 0 && !on,
            };
            self.w8(at, if set { was | bit } else { was & !bit });
        }
    }

    fn rectangle(&mut self, r: Rect, verb: Verb) {
        let size = self.pen_size();
        self.shape(r, verb, |s| {
            s.size = size;
            if matches!(verb, Verb::Frame) {
                s.frame(s.bounds())
            } else {
                s.paint(s.bounds())
            }
        });
    }
    fn round(&mut self, r: Rect, oval: i32, verb: Verb) {
        let size = self.pen_size();
        self.shape(r, verb, |s| {
            s.size = size;
            if matches!(verb, Verb::Frame) {
                s.frame_round(s.bounds(), oval)
            } else {
                s.paint_round(s.bounds(), oval)
            }
        });
    }
    fn pen_size(&self) -> (i32, i32) {
        let port = self.port();
        (self.r16(port + 54), self.r16(port + 52))
    }
    fn line_to(&mut self, h: i32, v: i32) {
        let port = self.port();
        let (v0, h0, size) = (self.r16(port + 48), self.r16(port + 50), self.pen_size());
        if let Some(points) = &mut self.polygon {
            if points.is_empty() {
                points.push(Point { h: h0, v: v0 });
            }
            points.push(Point { h, v });
            return self.move_to(h, v);
        }
        let r = rect(h.min(h0), v.min(v0), h.max(h0) + size.0, v.max(v0) + size.1);
        self.shape(r, Verb::Paint, |s| {
            s.size = size;
            s.line(h0 - r.left, v0 - r.top, h - r.left, v - r.top);
        });
        self.move_to(h, v);
    }
    fn move_to(&mut self, h: i32, v: i32) {
        let port = self.port();
        self.w16(port + 48, v);
        self.w16(port + 50, h);
    }
    fn draw_polygon(&mut self, handle: u32, verb: Verb) {
        let p = self.r32(handle);
        let count = (self.r16(p) - 10) / 4;
        let points: Vec<_> = (0..count as u32)
            .map(|i| Point {
                v: self.r16(p + 10 + 4 * i),
                h: self.r16(p + 12 + 4 * i),
            })
            .collect();
        if matches!(verb, Verb::Frame) {
            if let Some(first) = points.first() {
                self.move_to(first.h, first.v);
            }
            return points.iter().skip(1).for_each(|p| self.line_to(p.h, p.v));
        }
        let r = self.rect_at(p + 2);
        self.shape(r, verb, |s| {
            for v in 0..s.tall {
                let middle = (r.top + v) as f32 + 0.5;
                let ends = points.iter().zip(points.iter().cycle().skip(1));
                let mut cuts: Vec<f32> = ends
                    .filter(|(a, b)| (a.v as f32 > middle) != (b.v as f32 > middle))
                    .map(|(a, b)| {
                        a.h as f32 + (middle - a.v as f32) * (b.h - a.h) as f32 / (b.v - a.v) as f32
                            - r.left as f32
                    })
                    .collect();
                cuts.sort_by(f32::total_cmp);
                cuts.chunks_exact(2).for_each(|c| {
                    s.paint(rect(c[0].round() as i32, v, c[1].round() as i32, v + 1))
                });
            }
        });
    }
    fn face(&self) -> Face {
        Face::new(self.r16(self.port() + 68), self.r16(self.port() + 74))
    }
    fn width(&self, s: &str) -> i32 {
        self.fonts.get(self.face()).width(s)
    }
    fn draw_text(&mut self, s: &str) {
        let port = self.port();
        let (v, h, wide, face) = (
            self.r16(port + 48),
            self.r16(port + 50),
            self.width(s),
            self.face(),
        );
        let font = self.fonts.get(face);
        let mut mask = Surface::new(wide + 8, font.tall, &self.fonts);
        mask.face = face;
        mask.text(s, 4, font.ascent);
        let (mode, ink) = (self.r16(port + 72), self.ink(port));
        for (i, _) in mask.px.iter().enumerate().filter(|(_, &c)| c == BLACK) {
            self.dot(
                port,
                h - 4 + i as i32 % mask.wide,
                v - font.ascent + i as i32 / mask.wide,
                true,
                mode,
                ink,
            );
        }
        self.move_to(h + wide, v);
    }

    fn copy_bits(&mut self, from: u32, to: u32, src: Rect, dst: Rect, mode: i32) {
        let (base, row, bounds) = self.bitmap(from);
        let port = if to == self.port() + 2 {
            self.port()
        } else {
            return;
        };
        let ink = self.ink(port);
        for v in 0..dst.tall() {
            for h in 0..dst.wide() {
                let (x, y) = (
                    src.left + h * src.wide() / dst.wide() - bounds.left,
                    src.top + v * src.tall() / dst.tall() - bounds.top,
                );
                let on = self.r8(base + y as u32 * row + x as u32 / 8) >> (7 - (x & 7)) & 1 != 0;
                self.dot(port, dst.left + h, dst.top + v, on, mode, ink);
            }
        }
    }

    // ---- windows

    fn content(&self, w: u32) -> Rect {
        self.region(self.r32(w + 118))
    }
    fn structure(&self, w: u32) -> Rect {
        let r = self.content(w);
        rect(r.left - 1, r.top - 19, r.right + 2, r.bottom + 2)
    }
    fn new_window(&mut self, color: bool) {
        let (ref_con, go_away, behind, kind) =
            (self.pop32(), self.pop8(), self.pop32(), self.pop16());
        let (visible, title, r, at) = (self.pop8(), self.pop32(), self.pop32(), self.pop32());
        let (title, r) = (
            self.mem.slice(title, 1 + self.r8(title) as usize).to_vec(),
            self.rect_at(r),
        );
        let w = if at == 0 { self.new_ptr(156) } else { at };
        self.open_port(w, color);
        // its own coordinates start at its top left
        let map = if color {
            self.r32(self.r32(w + 2))
        } else {
            w + 2
        };
        let screen = self.screen.bounds();
        self.set_rect(map + 6, screen.offset(-r.left, -r.top));
        let own = rect(0, 0, r.wide(), r.tall());
        self.set_rect(w + 16, own);
        let vis = self.r32(w + 24);
        self.set_region(vis, own);
        self.w16(w + 108, 8);
        self.w8(w + 110, visible as u8);
        self.w8(w + 112, go_away as u8);
        let (outer, inner, update) = (
            self.new_region(rect(r.left - 1, r.top - 19, r.right + 2, r.bottom + 2)),
            self.new_region(r),
            self.new_region(own),
        );
        self.w32(w + 114, outer);
        self.w32(w + 118, inner);
        self.w32(w + 122, update);
        self.w32(w + 126, kind as u32);
        let name = self.new_handle(256);
        self.w(self.r32(name), &title);
        self.w32(w + 134, name);
        self.w32(w + 152, ref_con);
        if behind == u32::MAX {
            self.windows.insert(0, w)
        } else {
            self.windows.push(w)
        }
        self.link_windows();
        if visible {
            self.show(w);
        }
        self.answer32(w);
    }
    fn link_windows(&mut self) {
        for i in 0..self.windows.len() {
            self.w32(
                self.windows[i] + 144,
                self.windows.get(i + 1).copied().unwrap_or(0),
            );
        }
        self.w32(0x9D6, self.windows.first().copied().unwrap_or(0));
    }
    fn front(&self) -> u32 {
        self.windows
            .iter()
            .copied()
            .find(|&w| self.r8(w + 110) != 0)
            .unwrap_or(0)
    }
    fn show(&mut self, w: u32) {
        let before = self.front();
        self.w8(w + 110, 1);
        if self.front() == w {
            self.activate = Some(w);
            if before != 0 && before != w {
                self.draw_frame(before);
            }
        }
        self.uncover(self.structure(w), Some(w));
    }
    fn hide(&mut self, w: u32) {
        let (r, was) = (self.structure(w), self.front());
        self.w8(w + 110, 0);
        self.uncover(r, None);
        let front = self.front();
        if front != 0 && front != was {
            self.draw_frame(front);
            self.activate = Some(front);
        }
    }
    fn window_at(&self, p: Point) -> Option<u32> {
        self.windows
            .iter()
            .copied()
            .find(|&w| self.r8(w + 110) != 0 && self.has_dot(w, p))
    }
    /// Whether a window covers a dot. Its shadow leaves out two corners.
    fn has_dot(&self, w: u32, p: Point) -> bool {
        let r = self.structure(w);
        let corner = (p.h == r.right - 1 && p.v == r.top) || (p.h == r.left && p.v == r.bottom - 1);
        r.has(p) && !corner
    }
    /// Draws again what can be seen in a part of the screen, or only what is `one` window's. The contents are up to the
    /// program, which gets update events.
    fn uncover(&mut self, r: Rect, one: Option<u32>) {
        let mut seen = vec![];
        for v in r.top.max(BAR)..r.bottom.min(self.screen.tall) {
            for h in r.left.max(0)..r.right.min(self.screen.wide) {
                let p = Point { h, v };
                match self.window_at(p) {
                    None if one.is_none() => self.desktop(rect(h, v, h + 1, v + 1)),
                    Some(w) if one.is_none_or(|x| x == w) => {
                        if !seen.contains(&w) {
                            seen.push(w);
                        }
                        if self.content(w).has(p) {
                            self.screen.px[(v * self.screen.wide + h) as usize] = WHITE;
                        }
                    }
                    _ => {}
                }
            }
        }
        for w in seen {
            self.draw_frame(w);
            self.updates.insert(w, true);
        }
    }
    fn dots(&self, r: Rect) -> Vec<u32> {
        let at = |h, v| {
            if self.screen.bounds().has(Point { h, v }) {
                self.screen.px[(v * self.screen.wide + h) as usize]
            } else {
                WHITE
            }
        };
        (0..r.wide() * r.tall())
            .map(|i| at(r.left + i % r.wide(), r.top + i / r.wide()))
            .collect()
    }
    /// Moves the front window, with what is in it.
    fn move_window(&mut self, w: u32, by: Point) {
        let (whole, r) = (self.structure(w), self.content(w));
        let was = self.dots(r);
        let to = r.offset(by.h, by.v);
        self.place(w, to);
        self.uncover(whole, None);
        self.uncover(self.structure(w), Some(w));
        let inside = self.screen.bounds();
        for (i, c) in was.into_iter().enumerate() {
            let (h, v) = (to.left + i as i32 % r.wide(), to.top + i as i32 / r.wide());
            if inside.has(Point { h, v }) {
                self.screen.px[(v * self.screen.wide + h) as usize] = c;
            }
        }
        // what was off the screen has to be drawn
        self.updates.insert(
            w,
            r.right > inside.right || r.bottom > inside.bottom || r.left < 0,
        );
    }

    fn draw_frame(&mut self, w: u32) {
        let (whole, r, title) = (
            self.structure(w),
            self.content(w),
            self.string(self.r32(self.r32(w + 134))),
        );
        let (active, close) = (
            self.front() == w && self.alert.is_none() && self.accessory.0.is_none(),
            self.r8(w + 112) != 0,
        );
        let mut s = Surface::new(whole.wide(), whole.tall(), &self.fonts);
        let all = rect(0, 0, whole.wide() - 1, whole.tall() - 1);
        s.line(1, all.bottom, all.right, all.bottom);
        s.line(all.right, 1, all.right, all.bottom);
        s.frame(all);
        s.line(0, 18, all.right - 1, 18);
        if active {
            (0..6).for_each(|i| s.line(2, 4 + 2 * i, all.right - 3, 4 + 2 * i));
            if close {
                let b = rect(9, 4, 20, 15);
                s.erase(b.inset(-1, 0));
                s.frame(b);
            }
        }
        let (middle, half) = (all.right / 2, s.width(&title) / 2 + 7);
        s.erase(rect(middle - half, 1, middle + half, 18));
        s.pen = Pen::Ink(if active { BLACK } else { 0x888888 });
        s.centered(&title, middle, 14);
        for (i, &c) in s.px.iter().enumerate() {
            let (x, y) = (i as i32 % s.wide, i as i32 / s.wide);
            let p = Point {
                h: whole.left + x,
                v: whole.top + y,
            };
            if p.v >= BAR
                && self.screen.bounds().has(p)
                && !r.has(p)
                && self.window_at(p) == Some(w)
            {
                self.screen.px[(p.v * self.screen.wide + p.h) as usize] = c;
            }
        }
    }
    fn desktop(&mut self, r: Rect) {
        for v in r.top.max(BAR)..r.bottom {
            for h in r.left..r.right {
                self.screen.px[(v * self.screen.wide + h) as usize] =
                    if (h + v) & 1 == 0 { 0xA4A4AC } else { 0x9494A0 };
            }
        }
    }
    fn menu_bar(&mut self) {
        draw_menu_bar(&mut self.screen, &self.menus, self.lit, &self.fonts);
    }

    fn put(&mut self, (r, dots): &(Rect, Vec<u32>)) {
        for (i, &c) in dots.iter().enumerate() {
            let (h, v) = (r.left + i as i32 % r.wide(), r.top + i as i32 / r.wide());
            if self.screen.bounds().has(Point { h, v }) {
                self.screen.px[(v * self.screen.wide + h) as usize] = c;
            }
        }
    }

    /// MenuSelect, one tick of it. The answer has the menu above the item.
    fn pull_down(&mut self) -> Option<u32> {
        let (now, p, down) = (self.ticks(), self.mouse(), self.down());
        let titles = title_rects(&self.menus, &self.fonts);
        let first = self.pull.is_none();
        let mut m = self.pull.take().unwrap_or(Pull {
            start: now,
            open: None,
            hit: None,
            shown: None,
            under: None,
            stuck: false,
            picked: None,
        });
        if let Some((i, n, since)) = m.picked {
            let blink = (now - since) / 3;
            if blink >= 4 {
                if let Some(under) = &m.under {
                    self.put(under);
                }
                return Some((self.menus[i].id as u32) << 16 | (n as u32 + 1));
            }
            self.show_menu(&mut m, i, (blink % 2 == 1).then_some(n));
            self.pull = Some(m);
            return None;
        }
        if !first {
            let clicked = {
                let mut host = self.host.borrow_mut();
                let found = host.events.iter().any(|e| matches!(e, Event::Mouse { .. }));
                host.events
                    .retain(|e| matches!(e, Event::Away(_) | Event::Quit));
                found
            };
            let done = if m.stuck {
                m.stuck = !clicked;
                clicked && !down
            } else {
                m.stuck = !down && m.open.is_some() && m.hit.is_none() && now - m.start < 20;
                !down && !m.stuck
            };
            if done {
                if let (Some(i), Some(n)) = (m.open, m.hit) {
                    m.picked = Some((i, n, now));
                    self.pull = Some(m);
                    return None;
                }
                if let Some(under) = &m.under {
                    self.put(under);
                }
                self.lit = None;
                self.menu_bar();
                return Some(0);
            }
        }
        m.open = titles.iter().position(|r| r.has(p)).or(m.open);
        if let Some(i) = m.open {
            m.hit = None;
            if let (Some((r, _)), true) = (&m.under, m.shown.is_some_and(|x| x.0 == i)) {
                let inside = rect(r.left + 1, r.top + 1, r.right - 2, r.bottom - 2);
                let n = ((p.v - inside.top) / 16) as usize;
                m.hit = Some(n).filter(|_| {
                    inside.has(p) && self.menus[i].items.get(n).is_some_and(|t| t.enabled)
                });
            }
            let hit = m.hit;
            self.show_menu(&mut m, i, hit);
        }
        self.pull = Some(m);
        None
    }
    fn show_menu(&mut self, m: &mut Pull, i: usize, hit: Option<usize>) {
        if m.shown == Some((i, hit)) {
            return;
        }
        m.shown = Some((i, hit));
        if let Some(under) = m.under.take() {
            self.put(&under);
        }
        let s = menu_picture(&self.menus[i], hit, &self.fonts);
        let left = title_rects(&self.menus, &self.fonts)[i].left - 1;
        if self.lit != Some(i) {
            self.lit = Some(i);
            self.menu_bar();
        }
        let r = s.bounds().offset(left, BAR - 1);
        m.under = Some((r, self.dots(r)));
        self.screen.copy_from(&s, r.left, r.top);
    }

    /// Alert, one tick of it: the number of the button once one is chosen.
    fn run_alert(&mut self, id: i32, icon: Icon, filter: u32) -> Option<i32> {
        let Some(mut a) = self.alert.take() else {
            let params: Vec<&str> = self.params.iter().map(String::as_str).collect();
            let size = (self.screen.wide, self.screen.tall);
            let (window, buttons, default) =
                alert_window(&self.forks, &self.fonts, id, icon, &params, size);
            let r = window.port().inset(-8, -8);
            let front = self.front();
            let a = Alert {
                window,
                buttons,
                default,
                under: (r, vec![]),
                pressed: None,
                flash: None,
            };
            self.alert = Some(a);
            if front != 0 {
                self.draw_frame(front); // it is not active now
            }
            let mut a = self.alert.take()?;
            a.under.1 = self.dots(r);
            draw_window(&mut self.screen, &a.window, true);
            self.alert = Some(a);
            self.host.borrow_mut().cursor = 0;
            return None;
        };
        if filter != 0 {
            // a null event, so that the program can keep its music going
            self.w(CALLED + 16, &[0; 20]);
            self.call(filter, true, &[0, CALLED + 16, CALLED + 32]);
        }
        let (now, down, p) = (self.ticks(), self.down(), self.mouse() - a.window.at);
        let mut hit = None;
        if let Some(until) = a.flash {
            hit = (now >= until).then_some(a.default);
        } else if let Some((i, was)) = a.pressed {
            let (number, b) = &a.buttons[i];
            let on = if down { b.r.has(p) } else { was };
            if on != was || !down {
                b.draw(&mut a.window.s, on && down);
                draw_window(&mut self.screen, &a.window, true);
            }
            hit = (on && !down).then_some(*number);
            a.pressed = down.then_some((i, on));
        } else {
            let event = {
                let events = &mut self.host.borrow_mut().events;
                let at = events
                    .iter()
                    .position(|e| matches!(e, Event::Key { .. } | Event::Mouse { .. }));
                at.and_then(|i| events.remove(i))
            };
            let button = match event {
                Some(Event::Key {
                    ch: 3 | 13,
                    again: false,
                    ..
                }) => {
                    a.flash = Some(now + 8);
                    a.buttons.iter().position(|b| b.0 == a.default)
                }
                Some(Event::Mouse { at, .. }) => {
                    let i = a.buttons.iter().position(|b| b.1.r.has(at - a.window.at));
                    a.pressed = i.map(|i| (i, true));
                    i
                }
                _ => None,
            };
            if let Some(i) = button {
                a.buttons[i].1.draw(&mut a.window.s, true);
                draw_window(&mut self.screen, &a.window, true);
            }
        }
        if hit.is_none() {
            self.alert = Some(a);
            return None;
        }
        self.put(&a.under);
        let front = self.front();
        if front != 0 {
            self.draw_frame(front);
            self.activate = Some(front);
        }
        hit
    }

    /// Tells the program about the music that is over.
    fn sound_callbacks(&mut self) {
        let played = self.music.borrow().played;
        let mut due = vec![];
        for (&at, c) in &mut self.channels {
            while c.routine != 0 && c.waiting.front().is_some_and(|w| w.0 <= played) {
                due.extend(c.waiting.pop_front().map(|w| (c.routine, at, w.1)));
            }
        }
        for (routine, channel, command) in due {
            self.w(CALLED + 16, &command);
            self.call(routine, false, &[channel, CALLED + 16]);
        }
    }

    fn close_box(&self, w: u32) -> Rect {
        let r = self.content(w);
        if self.r8(w + 112) != 0 {
            rect(8, -15, 19, -4).offset(r.left, r.top)
        } else {
            Rect::default()
        }
    }
    /// Draws a gray outline, or takes it away again.
    fn outline(&mut self, r: Rect) {
        for (h, v) in (r.left..r.right)
            .flat_map(|h| [(h, r.top), (h, r.bottom - 1)])
            .chain((r.top + 1..r.bottom - 1).flat_map(|v| [(r.left, v), (r.right - 1, v)]))
        {
            if (h + v) & 1 == 0 && self.screen.bounds().has(Point { h, v }) {
                self.screen.px[(v * self.screen.wide + h) as usize] ^= WHITE;
            }
        }
    }

    // ---- controls: the record is nextControl, owner, rect, visible, hilite, value, minimum, maximum, ..., title

    fn draw_control(&mut self, c: u32) {
        let p = self.r32(c);
        if self.r8(p + 16) == 0 {
            return;
        }
        let (r, state, title) = (self.rect_at(p + 8), self.r8(p + 17), self.string(p + 40));
        let port = std::mem::replace(&mut self.globals, 0);
        self.globals = port;
        let was = self.port();
        self.w32(self.globals, self.r32(p + 4));
        self.shape(r, Verb::Fill([0; 8]), |s| s.paint_round(s.bounds(), 10));
        self.shape(r, Verb::Fill([0xFF; 8]), |s| s.frame_round(s.bounds(), 10));
        let (port, middle) = (
            self.port(),
            (r.left + r.right) / 2 - self.fonts.chicago.width(&title) / 2,
        );
        let mut words = Surface::new(r.wide(), r.tall(), &self.fonts);
        words.text(&title, middle - r.left, (r.top + r.bottom) / 2 + 5 - r.top);
        let ink = if state == 255 { 0x888888 } else { BLACK };
        for (i, _) in words.px.iter().enumerate().filter(|(_, &c)| c == BLACK) {
            self.dot(
                port,
                r.left + i as i32 % words.wide,
                r.top + i as i32 / words.wide,
                true,
                1,
                ink,
            );
        }
        if state == 1 {
            self.shape(r, Verb::Invert, |s| s.paint_round(s.bounds(), 10));
        }
        self.w32(self.globals, was);
    }

    // ---- events

    fn first_event(&self) -> Option<Event> {
        self.host.borrow().events.front().copied()
    }
    /// GetNextEvent. Fills in the record, and returns whether there was one.
    fn next_event(&mut self, record: u32, take: bool) -> bool {
        let (mut what, mut message, mut at, mut modifiers) =
            (0, 0, self.mouse(), if self.down() { 0 } else { 0x80 });
        if let Some(w) = self.activate {
            (what, message, modifiers) = (8, w, modifiers | 1);
            if take {
                self.activate = None;
            }
        } else if let Some(e) = self.first_event() {
            match e {
                Event::Mouse { at: p, other } => {
                    (what, at, modifiers) = (1, p, if other { 0x800 } else { 0 })
                }
                Event::Key {
                    code,
                    ch,
                    again,
                    other,
                } => {
                    (what, message) = (if again { 5 } else { 3 }, (code as u32) << 8 | ch as u32);
                    modifiers |= if other { 0x800 } else { 0 };
                }
                // app4Evt: suspend or resume
                Event::Away(away) => (what, message) = (15, 0x100_0000 | !away as u32),
                Event::Menu { id, item } => {
                    (what, modifiers) = (3, 0x100);
                    self.chosen = Some((id, item));
                }
                Event::Quit => {}
            }
            if take {
                self.host.borrow_mut().events.pop_front();
                self.used.0 |= matches!(e, Event::Mouse { .. } | Event::Key { .. });
                self.away |= matches!(e, Event::Away(true));
            }
        } else if let Some(&w) = self
            .windows
            .iter()
            .find(|w| self.r8(**w + 110) != 0 && self.updates.get(w) == Some(&true))
        {
            (what, message) = (6, w);
        }
        self.w16(record, what);
        self.w32(record + 2, message);
        self.w32(record + 6, self.ticks());
        self.w16(record + 10, at.v);
        self.w16(record + 12, at.h);
        self.w16(record + 14, modifiers);
        what != 0
    }

    /// Calls with their arguments on the stack.
    fn toolbox(&mut self, op: u16) -> Went {
        match op {
            // InitGraf: the pointer is to thePort, and the other globals are below it
            0xA86E => {
                let g = self.pop32();
                self.globals = g;
                self.w32(self.cpu.registers().a[5], g);
                self.w32(g, self.screen_port);
                for (at, p) in [
                    (8, [0; 8]),
                    (16, [0xFF; 8]),
                    (24, GRAY),
                    (32, [0x88, 0x22, 0x88, 0x22, 0x88, 0x22, 0x88, 0x22]),
                    (40, [0x77, 0xDD, 0x77, 0xDD, 0x77, 0xDD, 0x77, 0xDD]),
                ] {
                    self.w(g - at, &p);
                }
                self.w32(g - 122, SCREEN);
                self.w16(g - 118, (self.screen.wide + 15) / 16 * 2);
                self.set_rect(g - 116, self.screen.bounds());
                self.w32(g - 126, 1);
            }
            // InitFonts, InitWindows, InitMenus, TEInit, SystemTask, ShowCursor, HideCursor
            0xA8FE | 0xA912 | 0xA930 | 0xA9CC | 0xA9B4 | 0xA853 | 0xA852 => {}
            0xA97B => drop(self.pop32()), // InitDialogs
            0xA850 => {
                self.obscured = None;
                self.host.borrow_mut().cursor = 0;
            }
            0xA856 => self.obscured = Some(self.mouse()),
            0xA851 => {
                // SetCursor: the host wants the number of the resource
                let at = self.pop32();
                let found = self
                    .resources
                    .iter()
                    .find(|((kind, _), &h)| kind == b"CURS" && self.r32(h) == at);
                let id = found.map_or(0, |((_, id), _)| *id);
                self.host.borrow_mut().cursor = if self.obscured.is_some() { -1 } else { id };
            }
            0xA9F4 => self.stopped = Some(QUIT.into()),

            // resources
            0xA9A0 | 0xA81F => {
                let (id, kind) = (self.pop16(), self.pop32());
                let h = self.resource(kind, id);
                self.answer32(h);
            }
            0xA820 | 0xA9A1 => {
                let (name, kind) = (self.pop32(), self.pop32());
                let name = self.mem.slice(name + 1, self.r8(name) as usize).to_vec();
                let named = |id: &i32| {
                    self.forks
                        .get(&kind.to_be_bytes(), *id)
                        .is_some_and(|r| r.name.eq_ignore_ascii_case(&name))
                };
                let h = (-32768..32768)
                    .find(named)
                    .map_or(0, |id| self.resource(kind, id));
                self.answer32(h);
            }
            0xA9B9 => {
                let id = self.pop16();
                let h = self.resource(u32::from_be_bytes(*b"CURS"), id);
                self.answer32(h);
            }
            0xA9A3 | 0xA9A2 => drop(self.pop32()), // ReleaseResource, LoadResource
            0xA9AF => self.answer16(0),

            // menus
            0xA9C0 => {
                let id = self.pop16();
                let h = self.resource(u32::from_be_bytes(*b"MBAR"), id);
                self.answer32(h);
            }
            0xA93C => {
                let bar = self.pop32();
                let b = self.r32(bar);
                for i in 1..=self.r16(b) as u32 {
                    let id = self.r16(b + 2 * i);
                    self.menus.push(Menu::read(self.forks.need(b"MENU", id)));
                }
            }
            0xA949 => {
                let id = self.pop16();
                let h = if self.menus.iter().any(|m| m.id == id) {
                    self.resource(u32::from_be_bytes(*b"MENU"), id)
                } else {
                    0
                };
                self.answer32(h);
            }
            0xA94D => {
                // AddResMenu: the stacks, in place of the desk accessories
                let (kind, m) = (self.pop32(), self.pop32());
                let id = self.r16(self.r32(m));
                if let (b"DRVR", Some(m)) = (
                    &kind.to_be_bytes(),
                    self.menus.iter_mut().find(|m| m.id == id),
                ) {
                    m.items.extend(self.stacks.iter().map(|s| Item {
                        text: s.0.into(),
                        key: 0,
                        checked: false,
                        enabled: true,
                    }));
                }
            }
            0xA937 => self.menu_bar(),
            0xA938 => {
                let id = self.pop16();
                self.lit = self.menus.iter().position(|m| m.id == id);
                self.menu_bar();
            }
            // EnableItem, DisableItem, CheckItem
            0xA939 | 0xA93A | 0xA945 => {
                let checked = op == 0xA945 && self.pop8();
                let (item, m) = (self.pop16(), self.pop32());
                let id = self.r16(self.r32(m));
                let menu = self.menus.iter_mut().find(|m| m.id == id);
                if let Some(t) = menu.and_then(|m| m.items.get_mut((item - 1) as usize)) {
                    if op == 0xA945 {
                        t.checked = checked
                    } else {
                        t.enabled = op == 0xA939
                    }
                }
            }
            0xA93D => {
                self.pop32();
                let Some(choice) = self.pull_down() else {
                    return Went::Again;
                };
                self.answer32(choice);
            }
            0xA93E => {
                let ch = (self.pop16() as u8).to_ascii_uppercase();
                let mut all = self
                    .menus
                    .iter()
                    .flat_map(|m| (1..).zip(&m.items).map(|(i, t)| (m.id, i, t)));
                let chosen = self.chosen.take();
                let found = all.find(|&(id, i, t)| {
                    t.enabled && chosen.map_or(t.key == ch && ch > 32, |c| c == (id, i))
                });
                let choice = found.map_or(0, |(id, i, _)| (id as u32) << 16 | i as u32);
                self.answer32(choice);
            }

            0xA946 => {
                // GetItem: each item has its text and four more bytes
                let (to, item, m) = (self.pop32(), self.pop16(), self.pop32());
                let id = self.r16(self.r32(m));
                let menu = self.menus.iter().find(|m| m.id == id);
                let text = menu
                    .and_then(|m| m.items.get((item - 1) as usize))
                    .map(|t| t.text.as_str());
                let added = self
                    .stacks
                    .iter()
                    .map(|s| s.0)
                    .find(|&name| Some(name) == text);
                if let Some(name) = added {
                    self.w8(to, name.len() as u8);
                    self.w(to + 1, name.as_bytes());
                    return Went::On;
                }
                let mut at = self.r32(m) + 14;
                at += 1 + self.r8(at) as u32;
                for _ in 1..item {
                    at += if self.r8(at) == 0 {
                        0
                    } else {
                        5 + self.r8(at) as u32
                    };
                }
                let b = self.mem.slice(at, 1 + self.r8(at) as usize).to_vec();
                self.w(to, &b);
            }

            // ports and pens
            0xA873 => {
                let port = self.pop32();
                self.w32(self.globals, port);
            }
            0xA874 => {
                let to = self.pop32();
                self.w32(to, self.port());
            }
            0xA910 => {
                let to = self.pop32();
                self.w32(to, self.screen_port);
            }
            0xA86F => {
                let port = self.pop32();
                self.open_port(port, false);
                self.w32(self.globals, port);
            }
            0xA87D => drop(self.pop32()), // ClosePort
            0xA875 => {
                let (bits, port) = (self.pop32(), self.port());
                let b = self.mem.slice(bits, 14).to_vec();
                self.w(port + 2, &b);
            }
            0xA876 => {
                let (tall, wide, port) = (self.pop16(), self.pop16(), self.port());
                let r = self.rect_at(port + 16);
                self.set_rect(port + 16, rect(r.left, r.top, r.left + wide, r.top + tall));
            }
            0xA87B => {
                let r = self.pop32();
                let (r, clip) = (self.rect_at(r), self.r32(self.port() + 28));
                self.set_region(clip, r);
            }
            0xA89E => {
                let port = self.port();
                self.w32(port + 52, 0x1_0001);
                self.w16(port + 56, 8);
                self.set_patterns(port, Some([0xFF; 8]), None);
            }
            0xA89B => {
                let (tall, wide, port) = (self.pop16(), self.pop16(), self.port());
                self.w16(port + 52, tall);
                self.w16(port + 54, wide);
            }
            0xA89C => {
                let (mode, port) = (self.pop16(), self.port());
                self.w16(port + 56, mode);
            }
            0xA89D | 0xA87C => {
                let p = self.pop32();
                let (p, port) = (Some(self.pattern(p)), self.port());
                if op == 0xA89D {
                    self.set_patterns(port, p, None)
                } else {
                    self.set_patterns(port, None, p)
                }
            }
            0xAA14 => {
                let (c, port) = (self.pop32(), self.port());
                let c = self.mem.slice(c, 6).to_vec();
                if self.is_color(port) {
                    self.w(port + 36, &c);
                }
            }
            0xAA27 => {
                self.pop32();
                self.answer32(self.device);
            }
            0xA887 | 0xA888 | 0xA889 | 0xA88A => {
                let (v, port) = (self.pop16(), self.port());
                let at = [68, 70, 72, 74][op as usize - 0xA887];
                if at == 70 {
                    self.w8(port + at, v as u8)
                } else {
                    self.w16(port + at, v)
                }
            }

            // drawing
            0xA893 | 0xA891 | 0xA892 | 0xA894 => {
                let (v, h, port) = (self.pop16(), self.pop16(), self.port());
                let (v0, h0) = (self.r16(port + 48), self.r16(port + 50));
                match op {
                    0xA893 => self.move_to(h, v),
                    0xA891 => self.line_to(h, v),
                    0xA892 => self.line_to(h0 + h, v0 + v),
                    _ => self.move_to(h0 + h, v0 + v),
                }
            }
            0xA8A1..=0xA8A4 => {
                let r = self.pop32();
                let verb =
                    [Verb::Frame, Verb::Paint, Verb::Erase, Verb::Invert][op as usize - 0xA8A1];
                self.rectangle(self.rect_at(r), verb);
            }
            0xA8A5 => {
                let (p, r) = (self.pop32(), self.pop32());
                self.rectangle(self.rect_at(r), Verb::Fill(self.pattern(p)));
            }
            0xA8B0..=0xA8B3 => {
                let (_, oval, r) = (self.pop16(), self.pop16(), self.pop32());
                let verb =
                    [Verb::Frame, Verb::Paint, Verb::Erase, Verb::Invert][op as usize - 0xA8B0];
                self.round(self.rect_at(r), oval, verb);
            }
            0xA884 => {
                let s = self.pop32();
                self.draw_text(&self.string(s));
            }
            0xA883 => {
                let c = self.pop16() as u8;
                self.draw_text(&crate::rsrc::roman(&[c]));
            }
            0xA88C => {
                let s = self.pop32();
                let wide = self.width(&self.string(s));
                self.answer16(wide);
            }
            0xA88D => {
                let c = self.pop16() as u8;
                let wide = self.width(&crate::rsrc::roman(&[c]));
                self.answer16(wide);
            }
            0xA8EC => {
                let (_, mode, dst, src, to, from) = (
                    self.pop32(),
                    self.pop16(),
                    self.pop32(),
                    self.pop32(),
                    self.pop32(),
                    self.pop32(),
                );
                self.copy_bits(from, to, self.rect_at(src), self.rect_at(dst), mode);
            }

            // rectangles and points
            0xA8A7 => {
                let (bottom, right, top, left, r) = (
                    self.pop16(),
                    self.pop16(),
                    self.pop16(),
                    self.pop16(),
                    self.pop32(),
                );
                self.set_rect(r, rect(left, top, right, bottom));
            }
            0xA8A8 | 0xA8A9 => {
                let (v, h, r) = (self.pop16(), self.pop16(), self.pop32());
                let was = self.rect_at(r);
                self.set_rect(
                    r,
                    if op == 0xA8A8 {
                        was.offset(h, v)
                    } else {
                        was.inset(h, v)
                    },
                );
            }
            0xA8AD => {
                let (r, h, v) = (self.pop32(), 0, 0);
                let _ = (h, v);
                let (v, h) = (self.pop16(), self.pop16());
                let inside = self.rect_at(r).has(Point { h, v });
                self.answer8(inside);
            }
            0xA870 | 0xA871 => {
                let p = self.pop32();
                let b = self.bitmap(self.port() + 2).2;
                let sign = if op == 0xA870 { -1 } else { 1 };
                let (v, h) = (self.r16(p) + sign * b.top, self.r16(p + 2) + sign * b.left);
                self.w16(p, v);
                self.w16(p + 2, h);
            }

            0xA8AA | 0xA8AB => {
                let (to, b, a) = (self.pop32(), self.pop32(), self.pop32());
                let (a, b) = (self.rect_at(a), self.rect_at(b));
                let r = if op == 0xA8AA {
                    rect(
                        a.left.max(b.left),
                        a.top.max(b.top),
                        a.right.min(b.right),
                        a.bottom.min(b.bottom),
                    )
                } else {
                    rect(
                        a.left.min(b.left),
                        a.top.min(b.top),
                        a.right.max(b.right),
                        a.bottom.max(b.bottom),
                    )
                };
                let some = r.wide() > 0 && r.tall() > 0;
                self.set_rect(to, if some { r } else { Rect::default() });
                if op == 0xA8AA {
                    self.answer8(some);
                }
            }
            0xA8AE => {
                let r = self.pop32();
                let r = self.rect_at(r);
                self.answer8(r.wide() <= 0 || r.tall() <= 0);
            }

            0xA865 => {
                let (v, h) = (self.pop16(), self.pop16());
                let (base, row, bounds) = self.bitmap(self.port() + 2);
                let (x, y) = (h - bounds.left, v - bounds.top);
                let black = if x < 0 || y < 0 || x >= bounds.wide() || y >= bounds.tall() {
                    false
                } else if base == SCREEN {
                    self.screen.px[(y * self.screen.wide + x) as usize] == BLACK
                } else {
                    self.r8(base + y as u32 * row + x as u32 / 8) >> (7 - (x & 7)) & 1 != 0
                };
                self.answer8(black);
            }

            0xA8FA => {
                let (dst, src, r) = (self.pop32(), self.pop32(), self.pop32());
                let (to, from, was) = (self.rect_at(dst), self.rect_at(src), self.rect_at(r));
                let across = |h: i32| to.left + (h - from.left) * to.wide() / from.wide().max(1);
                let down = |v: i32| to.top + (v - from.top) * to.tall() / from.tall().max(1);
                self.set_rect(
                    r,
                    rect(
                        across(was.left),
                        down(was.top),
                        across(was.right),
                        down(was.bottom),
                    ),
                );
            }

            // regions, which are all rectangles so far, and polygons
            0xA8D8 => {
                let h = self.new_region(Rect::default());
                self.answer32(h);
            }
            0xA8D9 | 0xA8CD => {
                let h = self.pop32();
                self.dispose_handle(h);
            }
            0xA8DF => {
                let (r, region) = (self.pop32(), self.pop32());
                self.set_region(region, self.rect_at(r));
            }
            0xA8CB => {
                self.polygon = Some(vec![]);
                let h = self.new_handle(10);
                self.answer32(h);
                self.poly_handle = h;
            }
            0xA8CC => {
                let points = self.polygon.take().unwrap_or_default();
                let size = 10 + 4 * points.len() as u32;
                let p = self.new_ptr(size);
                self.w16(p, size as i32);
                let ends = |f: fn(&Point) -> i32| {
                    (
                        points.iter().map(f).min().unwrap_or(0),
                        points.iter().map(f).max().unwrap_or(0),
                    )
                };
                let ((left, right), (top, bottom)) = (ends(|p| p.h), ends(|p| p.v));
                self.set_rect(p + 2, rect(left, top, right, bottom));
                for (i, q) in (0..).zip(&points) {
                    self.w16(p + 10 + 4 * i, q.v);
                    self.w16(p + 12 + 4 * i, q.h);
                }
                self.dispose(self.r32(self.poly_handle));
                self.w32(self.poly_handle, p);
            }
            0xA8C6..=0xA8C9 => {
                let h = self.pop32();
                self.draw_polygon(
                    h,
                    [Verb::Frame, Verb::Paint, Verb::Erase, Verb::Invert][op as usize - 0xA8C6],
                );
            }

            // windows
            0xA913 => self.new_window(false),
            0xAA45 => self.new_window(true),
            0xA91F => {
                let w = self.pop32();
                if self.front() != w && self.windows.contains(&w) {
                    self.windows.retain(|&x| x != w);
                    self.windows.insert(0, w);
                    self.link_windows();
                    if self.r8(w + 110) != 0 {
                        self.show(w);
                    }
                }
            }
            0xA915 => {
                let w = self.pop32();
                if self.r8(w + 110) == 0 {
                    self.show(w);
                }
            }
            0xA924 => self.answer32(self.front()),
            0xA91A => {
                let (title, w) = (self.pop32(), self.pop32());
                let b = self.mem.slice(title, 1 + self.r8(title) as usize).to_vec();
                self.w(self.r32(self.r32(w + 134)), &b);
                if self.r8(w + 110) != 0 {
                    self.draw_frame(w);
                }
            }
            0xA922 => {
                let w = self.pop32();
                self.updates.insert(w, false);
            }
            0xA923 => drop(self.pop32()),
            0xA928 => {
                let r = self.pop32();
                let _ = r;
                self.updates.insert(self.port(), true);
            }

            0xA916 => {
                let w = self.pop32();
                if self.r8(w + 110) != 0 {
                    self.hide(w);
                }
            }
            0xA919 | 0xA95E => {
                // GetWTitle, GetCTitle
                let (to, from) = (self.pop32(), self.pop32());
                let title = if op == 0xA919 {
                    self.r32(self.r32(from + 134))
                } else {
                    self.r32(from) + 40
                };
                let b = self.mem.slice(title, 1 + self.r8(title) as usize).to_vec();
                self.w(to, &b);
            }
            0xA92A => {
                self.pop32();
                self.updates.insert(self.port(), false);
            }
            0xA92C => {
                let (to, v, h) = (self.pop32(), self.pop16(), self.pop16());
                let p = Point { h, v };
                let w = self.window_at(p).filter(|_| v >= BAR);
                self.w32(to, w.unwrap_or(0));
                self.answer16(match w {
                    None => (v < BAR) as i32,
                    Some(w) if self.content(w).has(p) => 3,
                    Some(w) if self.front() == w && self.close_box(w).has(p) => 6,
                    Some(_) => 4,
                });
            }
            0xA91E => {
                let (_, w) = (self.pop32(), self.pop32());
                if self.down() {
                    return Went::Again;
                }
                self.answer8(self.close_box(w).has(self.mouse()));
            }
            0xA925 => {
                let (_, v, h, w) = (self.pop32(), self.pop16(), self.pop16(), self.pop32());
                let whole = self.structure(w);
                if let Some((_, by)) = self.tracking {
                    self.outline(whole.offset(by.h, by.v));
                }
                let by = Point {
                    h: self.mouse().h.clamp(4, self.screen.wide - 4) - h,
                    v: (self.mouse().v.clamp(BAR + 4, self.screen.tall - 4) - v)
                        .max(BAR - whole.top),
                };
                if self.down() {
                    self.outline(whole.offset(by.h, by.v));
                    self.tracking = Some((false, by));
                    return Went::Again;
                }
                self.tracking = None;
                if (by.h, by.v) != (0, 0) {
                    self.move_window(w, by);
                }
            }

            // controls
            0xA95F => {
                let (title, c) = (self.pop32(), self.pop32());
                let b = self.mem.slice(title, 1 + self.r8(title) as usize).to_vec();
                let p = self.r32(c);
                self.w(p + 40, &b);
                if self.r8(self.r32(p + 4) + 110) != 0 {
                    self.draw_control(c);
                }
            }
            0xA96C => {
                let (to, w, v, h) = (self.pop32(), self.pop32(), self.pop16(), self.pop16());
                let mut c = self.r32(w + 140);
                while c != 0 {
                    let p = self.r32(c);
                    if self.r8(p + 16) != 0
                        && self.r8(p + 17) != 255
                        && self.rect_at(p + 8).has(Point { h, v })
                    {
                        break;
                    }
                    c = self.r32(p);
                }
                self.w32(to, c);
                self.answer16(if c != 0 { 10 } else { 0 });
            }
            0xA968 => {
                let (_, v, h, c) = (self.pop32(), self.pop16(), self.pop16(), self.pop32());
                let p = self.r32(c);
                let r = self.content(self.r32(p + 4));
                // the first point is the click's own, so that a click quicker than a tick still counts
                let (was, at) = match self.tracking {
                    None => (false, Point { h, v }),
                    Some((was, _)) => (
                        was,
                        Point {
                            h: self.mouse().h - r.left,
                            v: self.mouse().v - r.top,
                        },
                    ),
                };
                let ended = self.tracking.is_some() && !self.down();
                let now = if ended {
                    was
                } else {
                    self.rect_at(p + 8).has(at)
                };
                if (now && !ended) != was {
                    self.w8(p + 17, (now && !ended) as u8);
                    self.draw_control(c);
                }
                self.tracking = (!ended).then_some((now, at));
                if !ended {
                    return Went::Again;
                }
                self.answer16(if now { 10 } else { 0 });
            }
            0xA954 => {
                let (con, kind, most, least, value) = (
                    self.pop32(),
                    self.pop16(),
                    self.pop16(),
                    self.pop16(),
                    self.pop16(),
                );
                let (visible, title, r, w) =
                    (self.pop8(), self.pop32(), self.pop32(), self.pop32());
                let (r, title) = (
                    self.rect_at(r),
                    self.mem.slice(title, 1 + self.r8(title) as usize).to_vec(),
                );
                let c = self.new_handle(296);
                let p = self.r32(c);
                self.w32(p, self.r32(w + 140));
                self.w32(w + 140, c);
                self.w32(p + 4, w);
                self.set_rect(p + 8, r);
                self.w8(p + 16, visible as u8 * 255);
                for (at, v) in [(18, value), (20, least), (22, most), (24, kind)] {
                    self.w16(p + at, v);
                }
                self.w32(p + 36, con);
                self.w(p + 40, &title);
                if visible && self.r8(w + 110) != 0 {
                    self.draw_control(c);
                }
                self.answer32(c);
            }
            0xA95D => {
                let (state, c) = (self.pop16(), self.pop32());
                let p = self.r32(c);
                if self.r8(p + 17) != state as u8 {
                    self.w8(p + 17, state as u8);
                    if self.r8(self.r32(p + 4) + 110) != 0 {
                        self.draw_control(c);
                    }
                }
            }
            0xA957 | 0xA958 => {
                let c = self.pop32();
                let p = self.r32(c);
                self.w8(p + 16, if op == 0xA957 { 255 } else { 0 });
                if self.r8(self.r32(p + 4) + 110) != 0 {
                    self.draw_control(c);
                }
            }
            0xA969 | 0xA953 => {
                // DrawControls, UpdtControl
                if op == 0xA953 {
                    self.pop32();
                }
                let w = self.pop32();
                let mut c = self.r32(w + 140);
                while c != 0 {
                    self.draw_control(c);
                    c = self.r32(self.r32(c));
                }
            }

            // events and time
            0xA975 => {
                self.answer32(self.ticks());
                let now = self.ticks();
                self.asked = (
                    now,
                    if self.asked.0 == now {
                        self.asked.1 + 1
                    } else {
                        1
                    },
                );
                if self.asked.1 > 20 {
                    return Went::Rest; // it only waits for the next one
                }
            }
            0xA974 | 0xA973 => {
                self.answer8(self.down());
                return if self.down() { Went::Rest } else { Went::On };
            }
            0xA972 => {
                let to = self.pop32();
                let b = self.bitmap(self.port() + 2).2;
                self.w16(to, self.mouse().v + b.top);
                self.w16(to + 2, self.mouse().h + b.left);
            }
            0xA976 => {
                let to = self.pop32();
                let held = self.host.borrow().held;
                self.w(to, &held.to_le_bytes());
            }
            0xA860 => {
                // WaitNextEvent: the arguments stay on the stack until there is an answer
                let sp = self.cpu.registers().a[7];
                let (sleep, record) = (self.r32(sp + 4), self.r32(sp + 8));
                let found = self.next_event(record, true);
                let until = *self
                    .wake
                    .get_or_insert(self.host.borrow().ticks + sleep.max(1));
                if !found && self.ticks() < until {
                    return Went::Again;
                }
                self.wake = None;
                self.cpu.registers_mut().a[7] = sp + 14;
                self.answer8(found);
            }
            0xA970 | 0xA971 => {
                let (record, _) = (self.pop32(), self.pop16());
                let found = self.next_event(record, op == 0xA970);
                self.answer8(found);
            }

            // Pack-like calls that say in D0 which one
            0xA823 => {
                // FindFolder
                let (dir, vol, _, _, _) = (
                    self.pop32(),
                    self.pop32(),
                    self.pop8(),
                    self.pop32(),
                    self.pop16(),
                );
                self.w16(vol, -1);
                self.w32(dir, 2);
                self.answer16(0);
            }

            // Alert, StopAlert, NoteAlert, CautionAlert
            0xA985..=0xA988 => {
                let (filter, id) = (self.pop32(), self.pop16());
                let icon =
                    [Icon::None, Icon::Stop, Icon::Note, Icon::Caution][op as usize - 0xA985];
                let Some(hit) = self.run_alert(id, icon, filter) else {
                    return Went::Again;
                };
                self.answer16(hit);
            }
            0xA98B => {
                let last: Vec<u32> = (0..4).map(|_| self.pop32()).collect();
                self.params = last.iter().rev().map(|&p| self.string(p)).collect();
            }

            // sound
            0xA807 => {
                let (routine, _, _, to) = (self.pop32(), self.pop32(), self.pop16(), self.pop32());
                if self.r32(to) == 0 {
                    let channel = self.new_ptr(1060);
                    self.w32(to, channel);
                }
                self.channels.insert(
                    self.r32(to),
                    Channel {
                        routine,
                        waiting: VecDeque::new(),
                    },
                );
                self.answer16(0);
            }
            0xA801 => {
                let (_, c) = (self.pop8(), self.pop32());
                // the one with a routine to call is the music
                match self.channels.remove(&c) {
                    Some(Channel { routine: 0, .. }) => self.order(Order::Hush),
                    Some(_) => self.music.borrow_mut().stop(),
                    None => {}
                }
                self.dispose(c);
                self.answer16(0);
            }
            0xA805 => {
                let (_, sound, _) = (self.pop8(), self.pop32(), self.pop32());
                if let Some(((_, id), _)) = self.resources.iter().find(|(_, &h)| h == sound) {
                    self.order(Order::Play(*id));
                }
                self.answer16(0);
            }
            0xA803 => {
                let (_, command, c) = (self.pop8(), self.pop32(), self.pop32());
                let mut music = self.music.borrow_mut();
                match self.r16(command) {
                    // bufferCmd, with a header: pointer, length, rate, loop, encoding, note, samples
                    81 => {
                        let header = self.r32(command + 4);
                        let samples = self.mem.slice(header + 22, self.r32(header + 4) as usize);
                        if !samples.is_empty() {
                            music.queue.push_back((
                                samples.to_vec(),
                                self.r32(header + 8) as f32 / 65536.0,
                            ));
                        }
                    }
                    // callBackCmd
                    13 => {
                        let after = music.played + music.queue.len() as u32;
                        if let Some(c) = self.channels.get_mut(&c) {
                            c.waiting
                                .push_back((after, self.mem.get(command).unwrap_or_default()));
                        }
                    }
                    _ => {}
                }
                drop(music);
                self.answer16(0);
            }

            // pictures and the clipboard
            0xA8F3 => {
                let r = self.pop32();
                let r = self.rect_at(r);
                self.picture = Some((true, Surface::new(r.wide(), r.tall(), &self.fonts)));
                let h = self.new_handle(10);
                self.answer32(h);
            }
            0xA8F4 => drop(self.picture.as_mut().map(|p| p.0 = false)),
            0xA8F5 => {
                let h = self.pop32();
                self.dispose_handle(h);
            }
            0xA9FC => self.answer32(0),
            0xA9FE => {
                let (_, kind, _) = (self.pop32(), self.pop32(), self.pop32());
                if let (b"PICT", Some((_, s))) = (&kind.to_be_bytes(), &self.picture) {
                    let dots =
                        s.px.iter()
                            .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255])
                            .collect();
                    self.host.borrow_mut().copied = (s.wide as usize, dots);
                    self.order(Order::Copy);
                }
                self.answer32(0);
            }

            // odds and ends
            0xA994 => self.answer16(2), // CurResFile
            0xA9A4 => {
                self.pop32();
                self.answer16(2);
            }
            0xA9A8 => {
                let (name, kind, id, h) = (self.pop32(), self.pop32(), self.pop32(), self.pop32());
                if let Some((&(k, i), _)) = self.resources.iter().find(|(_, &x)| x == h) {
                    let n = self.forks.get(&k, i).map_or(&b""[..], |r| r.name);
                    self.w16(id, i);
                    self.w(kind, &k);
                    self.w8(name, n.len() as u8);
                    self.w(name + 1, n);
                }
            }
            0xA9C2 => {
                self.pop16();
                self.answer8(false); // SystemEdit: there are no desk accessories
            }
            // SysBeep, CloseDeskAcc, OpenDeskAcc, SystemClick
            0xA9C8 | 0xA9B7 => drop(self.pop16()),
            0xA9B6 => {
                let name = self.pop32();
                if !self.run_stack(&self.string(name)) {
                    return Went::Again;
                }
                self.answer16(0);
            }
            0xA9B3 => drop((self.pop32(), self.pop32())),
            0xA9EE => {
                let (which, number, to) = (
                    self.pop16(),
                    self.cpu.registers().d[0] as i32,
                    self.cpu.registers().a[0],
                );
                if which != 0 {
                    return Went::Unknown;
                }
                let digits = number.to_string();
                self.w8(to, digits.len() as u8);
                self.w(to + 1, digits.as_bytes());
            }
            0xA861 => {
                let seed = self.r32(self.globals - 126) as u64 * 16807 % 0x7FFF_FFFF;
                self.w32(self.globals - 126, seed as u32);
                self.answer16(if seed as i16 == i16::MIN {
                    0
                } else {
                    seed as i16 as i32
                });
            }
            _ => return Went::Unknown,
        }
        Went::On
    }
}
