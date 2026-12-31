//! Events, windows, and the menus and alerts of a resource fork.
//!
//! The old code waits in place (for the mouse button, for an alert, for the next tick). Here such a wait is an
//! `.await` on `tick`, so a web page can run the same code: the host polls it once for every sixtieth of a second.

use crate::draw::*;
use crate::rsrc::{be16, be32, pstr, roman, Forks};
use std::cell::{RefCell, RefMut};
use std::collections::VecDeque;
use std::future::poll_fn;
use std::ops::{Index, IndexMut};
use std::rc::Rc;
use std::task::Poll;

const BAR: i32 = 20;
const DIM: u32 = 0x888888;

/// What the host tells the program.
#[derive(Clone, Copy, Debug)]
pub enum Event {
    /// The mouse button went down.
    Mouse {
        /// Where, on the screen.
        at: Point,
        /// Whether Option or Shift was down.
        other: bool,
    },
    /// A key went down.
    Key {
        /// Its virtual key code.
        code: u8,
        /// Its character in Mac OS Roman. The arrows are 28 to 31: left, right, up and down.
        ch: u8,
        /// Whether it repeats because it is held.
        again: bool,
        /// Whether Option or Shift was down.
        other: bool,
    },
    /// A choice from the host's own menu bar, if it has one.
    Menu {
        /// The number of the menu.
        id: i32,
        /// The item, from 1.
        item: i32,
    },
    /// Whether the program can no longer be seen, as when a browser tab is hidden.
    Away(bool),
    /// The host would like it to quit.
    Quit,
}

/// What the host should do.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Order {
    /// Play the sound of this number, once.
    Play(i32),
    /// Stop the sound, if there is one. Music goes on.
    Hush,
    /// Keep [`Host::saved`] somewhere.
    Save,
    /// Put [`Host::copied`] on the clipboard.
    Copy,
}

/// What the program and its host share.
#[derive(Default)]
pub struct Host {
    /// TickCount: sixtieths of a second since the start.
    pub ticks: u32,
    /// Where the mouse is on the screen.
    pub mouse: Point,
    /// Whether the mouse button is down.
    pub down: bool,
    /// A bit for each key code.
    pub held: u128,
    /// What the program has not seen yet.
    pub events: VecDeque<Event>,
    /// What the host has not done yet.
    pub orders: VecDeque<Order>,
    /// Wide and tall. The host may change it.
    pub screen: (i32, i32),
    /// RGBA, as large as the screen. Kept up to date unless `unseen`.
    pub frame: Vec<u8>,
    /// Set it to leave `frame` alone, which is a lot faster. For tests.
    pub unseen: bool,
    /// 0 for the arrow, the number of a 'CURS', or -1 for none.
    pub cursor: i32,
    /// The progress to keep. See [`Mac::save`].
    pub saved: Vec<u8>,
    /// The most bytes of memory that an original program has had, out of 4 MB.
    pub used: u32,
    /// Why the program stopped, if something went wrong.
    pub trouble: String,
    /// A picture for the clipboard: how wide it is, and its RGBA.
    pub copied: (usize, Vec<u8>),
}
/// The host's side and the program's side each have one of these. Do not keep it borrowed over an `.await`.
pub type Shared = Rc<RefCell<Host>>;

impl Host {
    /// GetKeys: whether the key with this code is down.
    pub fn holds(&self, code: u8) -> bool {
        self.held >> (code & 127) & 1 != 0
    }
}

/// A window's place in `Mac::windows`.
pub type Win = usize;

/// A window with a title bar and a close box.
#[derive(Clone)]
pub struct Window {
    /// Its contents, to draw in at any time.
    pub s: Surface,
    /// The top left of its contents, on the screen.
    pub at: Point,
    /// The words in its title bar.
    pub title: String,
    /// Whether it is on the screen.
    pub shown: bool,
    /// An alert, with a thick frame and no title.
    alert: bool,
}

impl Window {
    pub(crate) fn new(s: Surface, alert: bool, screen: (i32, i32)) -> Window {
        let mut w = Window {
            s,
            at: Point::default(),
            title: String::new(),
            shown: alert,
            alert,
        };
        w.center(screen);
        w
    }
    /// Where the Window Manager would put a new one: centered, and a third of the way down.
    fn center(&mut self, (wide, tall): (i32, i32)) {
        let top = if self.alert { BAR } else { 41 };
        let v = top + (tall - top - self.s.tall) / 3;
        self.at = Point {
            h: (wide - self.s.wide) / 2,
            v: if self.alert {
                v
            } else {
                v.min(tall - 3 - self.s.tall)
            },
        };
    }
    /// Its contents, on the screen.
    pub fn port(&self) -> Rect {
        self.s.bounds().offset(self.at.h, self.at.v)
    }
    fn structure(&self) -> Rect {
        let r = self.port();
        rect(r.left - 1, r.top - 19, r.right + 1, r.bottom + 1)
    }
    fn go_away(&self) -> Rect {
        rect(8, -15, 19, -4).offset(self.at.h, self.at.v)
    }
}

/// A line of a menu.
#[derive(Clone)]
pub struct Item {
    /// Its words, or "-" for a line across.
    pub text: String,
    /// The command key, for a host with its own menu bar. A browser keeps most of these, so ours does not show them.
    pub key: u8,
    /// Whether it has a check mark.
    pub checked: bool,
    /// Whether it can be chosen, or is gray.
    pub enabled: bool,
}
/// A menu, from a 'MENU' resource.
#[derive(Clone)]
pub struct Menu {
    /// The number of the resource.
    pub id: i32,
    /// The word in the menu bar.
    pub title: String,
    /// From the top. In [`Event::Menu`] and `menu_select` they count from 1.
    pub items: Vec<Item>,
}

impl Menu {
    pub(crate) fn read(b: &[u8]) -> Menu {
        let (flags, title) = (be32(b, 10), pstr(b, 14));
        let (mut at, mut items) = (15 + title.len(), vec![]);
        while b[at] != 0 {
            let text = pstr(b, at);
            at += 1 + text.len();
            let enabled = text != b"-" && flags >> (items.len() + 1).min(31) & 1 != 0;
            items.push(Item {
                text: roman(text),
                key: b[at + 1],
                checked: false,
                enabled,
            });
            at += 4;
        }
        Menu {
            id: be16(b, 0),
            title: roman(title),
            items,
        }
    }
}

/// A push button.
#[derive(Clone)]
pub struct Button {
    /// Where it is in its window.
    pub r: Rect,
    /// The words on it.
    pub title: String,
    /// Whether it is there at all.
    pub shown: bool,
    /// Whether it can be pressed, or is gray. [`Mac::track`] does not ask; that is for the caller.
    pub enabled: bool,
}

impl Button {
    /// One that is shown and enabled.
    pub fn new(r: Rect, title: &str) -> Button {
        Button {
            r,
            title: title.into(),
            shown: true,
            enabled: true,
        }
    }
    /// Draws it, black if it is pressed.
    pub fn draw(&self, s: &mut Surface, pressed: bool) {
        if !self.shown {
            return;
        }
        let was = s.face;
        s.normal();
        s.with(Pen::Ink(WHITE), |s| s.paint_round(self.r, 10));
        s.frame_round(self.r, 10);
        s.face = Face::CHICAGO;
        if !self.enabled {
            s.pen = Pen::Ink(DIM);
        }
        s.centered(
            &self.title,
            (self.r.left + self.r.right) / 2,
            (self.r.top + self.r.bottom) / 2 + 5,
        );
        s.normal();
        s.face = was;
        if pressed {
            s.invert_round(self.r, 10);
        }
    }
    /// Draws the thick ring of a default button around it.
    pub fn ring(&self, s: &mut Surface) {
        s.normal();
        s.size = (3, 3);
        s.frame_round(self.r.inset(-4, -4), 16);
        s.normal();
    }
}

/// The icon of an alert.
#[derive(Clone, Copy, PartialEq)]
pub enum Icon {
    /// Alert: no icon.
    None,
    /// StopAlert.
    Stop,
    /// NoteAlert.
    Note,
    /// CautionAlert.
    Caution,
}

/// HyperCard's visual effects.
#[derive(Clone, Copy)]
pub enum Effect {
    /// Barn door open: from the middle to the sides.
    BarnOpen,
    /// Barn door close: from the sides to the middle.
    BarnClose,
    /// From the right to the left.
    WipeLeft,
    /// From the left to the right.
    WipeRight,
}

/// What came of a click.
pub enum Click {
    /// In the menu bar. Set the menus up, and call [`Mac::menu_select`].
    Menu,
    /// In the close box, and let go there.
    Close,
    /// In the title bar. The window is where it was dragged to.
    Dragged,
    /// In the front window, at this point of it.
    Inside(Point),
    /// Anywhere else, or let go outside the close box.
    Nothing,
}

/// The Macintosh, as the program sees it.
pub struct Mac {
    /// What it shares with the host. [`Mac::host`] is shorter.
    pub host: Shared,
    /// The open resource forks.
    pub forks: Forks,
    /// The program's own, and the ones that come with this crate.
    pub fonts: Rc<Fonts>,
    /// The menu bar, from the left.
    pub menus: Vec<Menu>,
    /// From the back to the front.
    pub windows: Vec<Window>,
    /// Zooming and dragging outlines, drawn over everything.
    pub outlines: Vec<Rect>,
    open_menu: Option<usize>,
    drop: Option<(Surface, Point)>,
    /// What is behind the windows, if it is not the desktop.
    pub(crate) behind: Rc<RefCell<Option<Surface>>>,
    /// The whole screen, which every tick draws anew.
    pub screen: Surface,
}

impl Index<Win> for Mac {
    type Output = Window;
    fn index(&self, w: Win) -> &Window {
        &self.windows[w]
    }
}
impl IndexMut<Win> for Mac {
    fn index_mut(&mut self, w: Win) -> &mut Window {
        &mut self.windows[w]
    }
}

impl Mac {
    /// With the menus of 'MBAR' 128, and hidden windows of these sizes.
    pub fn new(host: Shared, forks: Forks, windows: &[(i32, i32)]) -> Mac {
        let fonts = Rc::new(Fonts::load(&forks));
        let (wide, tall) = host.borrow().screen;
        let windows = windows
            .iter()
            .map(|&(w, t)| Window::new(Surface::new(w, t, &fonts), false, (wide, tall)))
            .collect();
        let bar = forks.need(b"MBAR", 128);
        let menus = (1..=be16(bar, 0) as usize)
            .map(|i| Menu::read(forks.need(b"MENU", be16(bar, 2 * i))))
            .collect();
        let screen = Surface::new(wide, tall, &fonts);
        Mac {
            host,
            forks,
            fonts,
            menus,
            windows,
            outlines: vec![],
            open_menu: None,
            drop: None,
            behind: Rc::default(),
            screen,
        }
    }

    /// Borrows what it shares with the host.
    pub fn host(&self) -> RefMut<'_, Host> {
        self.host.borrow_mut()
    }
    /// TickCount.
    pub fn ticks(&self) -> u32 {
        self.host().ticks
    }
    /// StillDown.
    pub fn down(&self) -> bool {
        self.host().down
    }
    /// Has the host keep this as the saved progress.
    pub fn save(&self, record: &impl crate::record::Field) {
        self.host().saved = crate::record::write(record);
        self.order(Order::Save);
    }
    /// Has the host do something.
    pub fn order(&self, o: Order) {
        self.host().orders.push_back(o);
    }
    /// FrontWindow. The first window if none is shown.
    pub fn front(&self) -> Win {
        self.windows.iter().rposition(|w| w.shown).unwrap_or(0)
    }
    /// GetMouse, in a window's own coordinates.
    pub fn mouse(&self, w: Win) -> Point {
        self.host().mouse - self[w].at
    }
    /// Puts a window back in the middle of the screen.
    pub fn center(&mut self, w: Win) {
        let screen = self.host().screen;
        self[w].center(screen);
    }

    /// Waits for the next sixtieth of a second, with the screen up to date. Every loop needs this in it.
    pub async fn tick(&mut self) {
        let screen = self.host().screen;
        if screen != (self.screen.wide, self.screen.tall) {
            self.screen = Surface::new(screen.0, screen.1, &self.fonts);
            self.windows.iter_mut().for_each(|w| w.center(screen));
        }
        if !self.host().unseen {
            self.compose();
        }
        let mut again = false;
        poll_fn(|_| {
            if std::mem::replace(&mut again, true) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
    /// Delay.
    pub async fn pause(&mut self, ticks: u32) {
        let until = self.ticks() + ticks;
        while self.ticks() < until {
            self.tick().await;
        }
    }

    /// TrackControl.
    pub async fn track(&mut self, w: Win, b: &Button, at: Point) -> bool {
        self.press(w, b.r, at, |s, on| b.draw(s, on)).await
    }
    /// Follows the mouse from a press in `r` until the button is up; `show` draws `r` pressed or not.
    /// The first point is the event's, so that a click quicker than a tick still counts.
    pub async fn press(
        &mut self,
        w: Win,
        r: Rect,
        mut at: Point,
        show: impl Fn(&mut Surface, bool),
    ) -> bool {
        let mut was = false;
        loop {
            let now = r.has(at);
            if now != was {
                show(&mut self[w].s, now);
                was = now;
            }
            self.tick().await;
            if !self.down() {
                break;
            }
            at = self.mouse(w);
        }
        if was {
            show(&mut self[w].s, false);
        }
        was
    }

    /// Alert, from its 'ALRT' and 'DITL' resources. Returns the number of the button.
    pub async fn alert(&mut self, id: i32, icon: Icon) -> i32 {
        self.alert_about(id, icon, ["", ""]).await
    }
    /// With ParamText.
    pub async fn alert_about(&mut self, id: i32, icon: Icon, params: [&str; 2]) -> i32 {
        let screen = self.host().screen;
        let (w, buttons, default) =
            alert_window(&self.forks, &self.fonts, id, icon, &params, screen);
        let front = self.windows.len();
        self.windows.push(w);
        self.host().cursor = 0;
        self.tick().await;
        let hit = loop {
            let e = self.host().events.pop_front();
            match e {
                None => self.tick().await,
                Some(Event::Key {
                    ch: 3 | 13,
                    again: false,
                    ..
                }) => {
                    if let Some((_, b)) = buttons.iter().find(|b| b.0 == default) {
                        b.draw(&mut self[front].s, true);
                        self.pause(8).await;
                    }
                    break default;
                }
                Some(Event::Mouse { at, .. }) => {
                    let p = at - self[front].at;
                    if let Some((i, b)) = buttons.iter().find(|(_, b)| b.r.has(p)) {
                        if self.track(front, b, p).await {
                            break *i;
                        }
                    }
                }
                Some(_) => {}
            }
        };
        self.windows.pop();
        hit
    }

    /// Shows what was just drawn in a window with an effect, from the dots `old` that were there before.
    pub async fn reveal(&mut self, w: Win, old: Vec<u32>, effect: Effect) {
        const STEPS: i32 = 16;
        let (new, wide) = (self[w].s.px.clone(), self[w].s.wide);
        for step in 1..STEPS {
            let part = wide * step / STEPS;
            for (i, p) in self[w].s.px.iter_mut().enumerate() {
                let h = i as i32 % wide;
                let from_middle = (2 * h + 1 - wide).abs();
                let turned = match effect {
                    Effect::BarnOpen => from_middle < part,
                    Effect::BarnClose => from_middle >= wide - part,
                    Effect::WipeLeft => h >= wide - part,
                    Effect::WipeRight => h < part,
                };
                *p = if turned { new[i] } else { old[i] };
            }
            self.tick().await;
        }
        self[w].s.px = new;
    }

    /// Outlines that fly between two places on the screen, as when the Finder opens or closes a window.
    pub async fn zoom(&mut self, small: Rect, big: Rect, opening: bool) {
        const STEPS: i32 = 12;
        for n in 0..=STEPS + 3 {
            let part = |i: i32| {
                let i = if opening { i } else { STEPS - i };
                let along = |a: i32, b: i32| a + (b - a) * i / STEPS;
                rect(
                    along(small.left, big.left),
                    along(small.top, big.top),
                    along(small.right, big.right),
                    along(small.bottom, big.bottom),
                )
            };
            self.outlines = ((n - 2).max(0)..=n.min(STEPS)).map(part).collect();
            self.tick().await;
        }
        self.outlines.clear();
    }

    /// GetMHandle. Panics if the menu bar has no menu of this number.
    pub fn menu(&mut self, id: i32) -> &mut Menu {
        self.menus
            .iter_mut()
            .find(|m| m.id == id)
            .expect("a menu from the MBAR")
    }

    fn title_rects(&self) -> Vec<Rect> {
        title_rects(&self.menus, &self.fonts)
    }

    fn pull_down(&mut self, i: usize, hit: Option<usize>) {
        let s = menu_picture(&self.menus[i], hit, &self.fonts);
        let left = self.title_rects()[i].left;
        self.open_menu = Some(i);
        self.drop = Some((
            s,
            Point {
                h: left - 1,
                v: BAR - 1,
            },
        ));
    }

    /// MenuSelect. A quick click on a title leaves the menu down until the next click.
    pub async fn menu_select(&mut self) -> Option<(i32, i32)> {
        let start = self.ticks();
        let titles = self.title_rects();
        let (mut open, mut shown, mut stuck) = (None, None, false);
        let picked = loop {
            let p = self.host().mouse;
            if let Some(i) = titles.iter().position(|r| r.has(p)) {
                open = Some(i);
            }
            let Some(i) = open else {
                if !self.down() {
                    break None;
                }
                self.tick().await;
                continue;
            };
            let mut hit = None;
            if let Some((s, at)) = &self.drop {
                let inside = s.bounds().offset(at.h, at.v).inset(1, 1);
                if shown.is_some_and(|x: (usize, _)| x.0 == i) && inside.has(p) {
                    let n = ((p.v - inside.top) / 16) as usize;
                    hit = self.menus[i].items.get(n).filter(|t| t.enabled).map(|_| n);
                }
            }
            if shown != Some((i, hit)) {
                shown = Some((i, hit));
                self.pull_down(i, hit);
            }
            self.tick().await;
            let clicked = {
                let mut host = self.host();
                let found = host.events.iter().any(|e| matches!(e, Event::Mouse { .. }));
                host.events.clear();
                found
            };
            if stuck && clicked {
                stuck = false;
                if !self.down() {
                    break hit.map(|n| (i, n));
                }
            } else if !stuck && !self.down() {
                if hit.is_none() && self.ticks() - start < 20 {
                    stuck = true;
                } else {
                    break hit.map(|n| (i, n));
                }
            }
        };
        if let Some((i, n)) = picked {
            for blink in 0..4 {
                self.pull_down(i, (blink % 2 == 1).then_some(n));
                self.pause(3).await;
            }
        }
        self.drop = None;
        self.open_menu = None;
        picked.map(|(i, n)| (self.menus[i].id, n as i32 + 1))
    }

    /// Handles a click as far as it is about the front window's title bar. The menus are for the caller.
    pub async fn click(&mut self, at: Point) -> Click {
        let w = &self[self.front()];
        let (close, title) = (w.go_away(), w.structure().has(at) && at.v < w.at.v);
        if at.v < BAR {
            Click::Menu
        } else if close.has(at) {
            while self.down() {
                self.tick().await;
            }
            if close.has(self.host().mouse) {
                Click::Close
            } else {
                Click::Nothing
            }
        } else if title {
            self.drag_window(at).await;
            Click::Dragged
        } else if w.port().has(at) {
            Click::Inside(at - w.at)
        } else {
            Click::Nothing
        }
    }
    async fn drag_window(&mut self, from: Point) {
        let front = self.front();
        let (whole, was) = (self[front].structure(), self[front].at);
        let mut by = Point::default();
        while self.down() {
            let p = self.host().mouse;
            by = Point {
                h: (p.h.clamp(4, self.screen.wide - 4) - from.h),
                v: (p.v.clamp(BAR + 4, self.screen.tall - 4) - from.v).max(BAR - whole.top),
            };
            self.outlines = vec![whole.offset(by.h, by.v)];
            self.tick().await;
        }
        self.outlines.clear();
        self[front].at = Point {
            h: was.h + by.h,
            v: was.v + by.v,
        };
    }

    fn compose(&mut self) {
        let front = self.front();
        let s = &mut self.screen;
        s.normal();
        for v in 0..s.tall {
            for h in 0..s.wide {
                s.px[(v * s.wide + h) as usize] =
                    if (h + v) & 1 == 0 { 0xA4A4AC } else { 0x9494A0 };
            }
        }
        if let Some(behind) = &*self.behind.borrow() {
            s.copy_from(behind, 0, 0);
        }
        for (i, w) in self.windows.iter().enumerate().filter(|(_, w)| w.shown) {
            draw_window(s, w, i == front);
        }
        draw_menu_bar(s, &self.menus, self.open_menu, &self.fonts);
        if let Some((d, at)) = &self.drop {
            s.copy_from(d, at.h, at.v);
        }
        s.pen = Pen::Invert;
        for r in &self.outlines {
            let across = (r.left..r.right).flat_map(|h| [(h, r.top), (h, r.bottom - 1)]);
            let down = (r.top + 1..r.bottom - 1).flat_map(|v| [(r.left, v), (r.right - 1, v)]);
            across
                .chain(down)
                .filter(|(h, v)| (h + v) & 1 == 0)
                .for_each(|(h, v)| s.dot(h, v));
        }
        send(&self.screen, &mut self.host.borrow_mut());
    }
}

/// Where the titles are in the menu bar.
pub(crate) fn title_rects(menus: &[Menu], fonts: &Fonts) -> Vec<Rect> {
    let mut h = 10;
    let place = |m: &Menu| {
        let wide = fonts.chicago.width(&m.title) + 16;
        h += wide;
        rect(h - wide, 0, h, BAR - 1)
    };
    menus.iter().map(place).collect()
}

/// A menu that is down, with one item black.
pub(crate) fn menu_picture(m: &Menu, hit: Option<usize>, fonts: &Rc<Fonts>) -> Surface {
    let font = &fonts.chicago;
    let wide = m
        .items
        .iter()
        .map(|t| font.width(&t.text) + 32)
        .max()
        .unwrap_or(0);
    let mut s = Surface::new(wide + 3, m.items.len() as i32 * 16 + 3, fonts);
    s.frame(rect(0, 0, s.wide - 1, s.tall - 1));
    s.line(3, s.tall - 1, s.wide - 1, s.tall - 1);
    s.line(s.wide - 1, 3, s.wide - 1, s.tall - 1);
    for (n, item) in m.items.iter().enumerate() {
        let v = 1 + n as i32 * 16;
        if item.text == "-" {
            s.fill(rect(1, v + 8, wide + 1, v + 9), 0xAAAAAA);
            continue;
        }
        s.pen = Pen::Ink(if item.enabled { BLACK } else { DIM });
        if item.checked {
            s.text("\u{12}", 3, v + 12); // the check mark in Chicago
        }
        s.text(&item.text, 15, v + 12);
        if hit == Some(n) {
            s.invert(rect(1, v, wide + 1, v + 16));
        }
    }
    s
}

/// The menu bar, with one title black.
pub(crate) fn draw_menu_bar(s: &mut Surface, menus: &[Menu], open: Option<usize>, fonts: &Fonts) {
    s.normal();
    s.erase(rect(0, 0, s.wide, BAR - 1));
    s.line(0, BAR - 1, s.wide - 1, BAR - 1);
    s.face = Face::CHICAGO;
    for (i, (m, r)) in menus.iter().zip(title_rects(menus, fonts)).enumerate() {
        s.menu_title(&m.title, r.left + 8, 14);
        if open == Some(i) {
            s.invert(rect(r.left, 1, r.right, BAR - 1));
        }
    }
}

/// Gives the host the screen, with round corners.
pub(crate) fn send(s: &Surface, host: &mut Host) {
    host.frame.clear();
    let bytes = |p: &u32| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255];
    host.frame.extend(s.px.iter().flat_map(bytes));
    for (v, cut) in [5, 3, 2, 1, 1].into_iter().enumerate() {
        for y in [v, s.tall as usize - 1 - v] {
            for h in (0..cut).chain(s.wide as usize - cut..s.wide as usize) {
                let at = (y * s.wide as usize + h) * 4;
                host.frame[at..at + 3].fill(0);
            }
        }
    }
}

/// What an alert looks like, its buttons with their numbers, and the number of the default one.
pub(crate) fn alert_window(
    forks: &Forks,
    fonts: &Rc<Fonts>,
    id: i32,
    icon: Icon,
    params: &[&str],
    screen: (i32, i32),
) -> (Window, Vec<(i32, Button)>, i32) {
    let a = forks.need(b"ALRT", id);
    let size = Rect::read(a, 0);
    let default = if be16(a, 10) & 8 != 0 { 2 } else { 1 };
    let mut s = Surface::new(size.wide(), size.tall(), fonts);
    match icon {
        Icon::None => {}
        Icon::Stop => stop_icon(&mut s),
        Icon::Note => note_icon(&mut s),
        Icon::Caution => caution_icon(&mut s),
    }
    let d = forks.need(b"DITL", be16(a, 8));
    let (mut at, mut buttons) = (2, vec![]);
    for i in 1..=be16(d, 0) + 1 {
        let (r, kind, data) = (Rect::read(d, at + 4), d[at + 12] & 127, pstr(d, at + 13));
        at += 14 + (data.len() + 1) / 2 * 2;
        s.normal();
        match kind {
            4 => {
                let b = Button::new(r, &roman(data));
                b.draw(&mut s, false);
                if i == default {
                    b.ring(&mut s);
                }
                buttons.push((i, b));
            }
            8 => {
                let text = params
                    .iter()
                    .enumerate()
                    .fold(roman(data), |t, (i, p)| t.replace(&format!("^{i}"), p));
                s.face = Face::CHICAGO;
                text_box(&mut s, &text, r);
            }
            32 => s.bits(
                forks.need(b"ICON", be16(data, 0)),
                4,
                rect(0, 0, 32, 32),
                r,
                false,
            ),
            64 => s.picture(forks.need(b"PICT", be16(data, 0)), r),
            _ => {}
        }
    }
    (Window::new(s, true, screen), buttons, default)
}

pub(crate) fn draw_window(s: &mut Surface, w: &Window, active: bool) {
    s.normal();
    if w.alert {
        let r = w.port().inset(-8, -8);
        s.erase(r);
        s.frame(r);
        s.size = (2, 2);
        s.frame(r.inset(3, 3));
        s.normal();
        return s.copy_from(&w.s, w.at.h, w.at.v);
    }
    let r = w.structure();
    s.erase(r);
    s.line(r.left + 1, r.bottom, r.right, r.bottom);
    s.line(r.right, r.top + 1, r.right, r.bottom);
    s.frame(r);
    s.line(r.left, w.at.v - 1, r.right - 1, w.at.v - 1);
    s.face = Face::CHICAGO;
    let middle = (r.left + r.right) / 2;
    if active {
        for i in 0..6 {
            s.line(
                r.left + 2,
                r.top + 4 + 2 * i,
                r.right - 3,
                r.top + 4 + 2 * i,
            );
        }
        let b = w.go_away();
        s.erase(b.inset(-1, 0));
        s.frame(b);
        let half = s.width(&w.title) / 2 + 7;
        s.erase(rect(middle - half, r.top + 1, middle + half, w.at.v - 1));
    } else {
        s.pen = Pen::Ink(DIM);
    }
    s.centered(&w.title, middle, r.top + 14);
    s.normal();
    s.copy_from(&w.s, w.at.h, w.at.v);
}

/// TextBox: words wrapped at the left of `r`.
fn text_box(s: &mut Surface, text: &str, r: Rect) {
    let mut v = r.top + 12;
    for paragraph in text.split(['\r', '\n']) {
        let mut line = String::new();
        for word in paragraph.split(' ') {
            let longer = if line.is_empty() {
                word.to_string()
            } else {
                format!("{line} {word}")
            };
            if s.width(&longer) > r.wide() && !line.is_empty() {
                s.text(&line, r.left, v);
                v += 16;
                line = word.to_string();
            } else {
                line = longer;
            }
        }
        s.text(&line, r.left, v);
        v += 16;
    }
}

// The three alert icons belong to the System, not to the program's fork, so these are drawn here. They go at 23, 13.
fn mark(s: &mut Surface, h: i32, v: i32) {
    s.paint(rect(h, v, h + 4, v + 11));
    s.paint(rect(h, v + 13, h + 4, v + 17));
}
fn caution_icon(s: &mut Surface) {
    s.size = (2, 2);
    s.lines(&[(38, 13), (23, 42), (53, 42), (38, 13)]);
    s.size = (1, 1);
    mark(s, 37, 22);
}
fn note_icon(s: &mut Surface) {
    s.size = (2, 2);
    s.frame_round(rect(23, 13, 55, 37), 12);
    s.lines(&[(30, 35), (28, 43), (38, 36)]);
    s.size = (1, 1);
    mark(s, 37, 16);
}
fn stop_icon(s: &mut Surface) {
    s.size = (2, 2);
    s.lines(&[
        (32, 13),
        (45, 13),
        (53, 21),
        (53, 34),
        (45, 42),
        (32, 42),
        (24, 34),
        (24, 21),
        (32, 13),
    ]);
    s.size = (1, 1);
    mark(s, 37, 20);
}
