//! Shows a HyperCard stack in a window, and runs its scripts.
//!
//! Messages go from the button to the card, its background and the stack. The ones that are sent are `openStack`,
//! `openCard`, `closeStack`, `idle`, `mouseDown` and `mouseUp`. Numbers are whole numbers of 32 bits.
//!
//! `play` becomes an [`Order::Play`] of [`Show::first_tune`] plus the place of the tune in the stack, so the
//! [`App::sound`](crate::app::App::sound) of the program has to answer those numbers with [`Stack::tune`].
//!
//! `the mouseH` and `the mouseV` stay within the card, and while a click is answered they say where it was. On an old
//! Mac, scripts had to stop when the mouse was over the menus, or HyperCard never saw the click; here they need not.

use crate::draw::*;
use crate::hypertalk::{Expr, Object, Op, Script, Statement, Times};
use crate::mac::*;
use crate::rsrc::Forks;
use crate::stack::{Card, Stack};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

/// Where and how to show a stack.
pub struct Show {
    /// The stack itself.
    pub stack: &'static Stack,
    /// Its resource fork, for the icons.
    pub forks: Forks,
    /// A window of the size of the stack.
    pub window: Win,
    /// The title of the window.
    pub title: &'static str,
    /// Whether `play` is heard.
    pub sound: bool,
    /// What `Order::Play` calls the first of its tunes.
    pub first_tune: i32,
    /// The menu and item that close the stack. This and `quit` are the only ones that work while it is up.
    pub close: (i32, i32),
    /// The menu and item that quit the whole program.
    pub quit: (i32, i32),
    /// The icons of the buttons that the left and right arrow keys press. A card with no button for the right one
    /// gets a click instead.
    pub arrows: [i32; 2],
}

/// What a script may change about a button or field.
#[derive(Clone)]
struct Part {
    r: Rect,
    icon: i32,
    shown: bool,
    hilite: bool,
}

/// How a statement went.
#[derive(PartialEq)]
enum Flow {
    On,
    NextRepeat,
    ExitRepeat,
    Exit,
    Pass,
    /// The stack was closed, or went to another card, in the middle of a script.
    Stop,
}

#[derive(Default)]
struct Names {
    local: BTreeMap<String, String>,
    global: Vec<String>,
}

struct Player<'a> {
    m: &'a mut Mac,
    show: Show,
    at: usize,
    parts: Vec<Vec<Part>>,
    /// Whether something changed since the card was drawn.
    stale: bool,
    globals: BTreeMap<String, String>,
    lock_messages: bool,
    effect: Option<Effect>,
    /// A click that no script has seen.
    click: Option<Point>,
    click_at: Point,
    /// While a click is answered, until the next tick.
    mouse_was: Option<Point>,
    random: u32,
    away: bool,
    /// Set when it is over: true if that was by Quit.
    over: Option<bool>,
}

/// Runs a stack in front of everything else until it is closed. Returns true if that was by Quit.
pub async fn run(m: &mut Mac, show: Show) -> bool {
    let window = show.window;
    m.center(window);
    m[window].title = show.title.into();
    m[window].shown = true;
    m.host().cursor = 0;
    let part = |p: &crate::stack::Part| Part {
        r: p.r,
        icon: p.icon,
        shown: p.shown,
        hilite: false,
    };
    let parts = show
        .stack
        .cards
        .iter()
        .map(|c| c.parts.iter().map(part).collect())
        .collect();
    let random = m.ticks() | 1;
    let (globals, click_at) = Default::default();
    let mut player = Player {
        m,
        show,
        at: 0,
        parts,
        stale: true,
        globals,
        lock_messages: false,
        effect: None,
        click: None,
        click_at,
        mouse_was: None,
        random,
        away: false,
        over: None,
    };
    player.send("openstack", None).await;
    player.send("opencard", None).await;
    let quit = player.play().await;
    player.send("closestack", None).await;
    if player.away {
        player.m.host().events.push_front(Event::Away(true));
    }
    m[window].shown = false;
    quit
}

fn yes(b: bool) -> String {
    b.to_string()
}
fn number(s: &str) -> i32 {
    s.parse().unwrap_or(0)
}
fn point(p: Point) -> String {
    format!("{},{}", p.h, p.v)
}
fn numbers(s: &str) -> Vec<i32> {
    s.split(',').map(number).collect()
}

impl Player<'_> {
    fn card(&self) -> &'static Card {
        &self.show.stack.cards[self.at]
    }

    fn draw(&mut self) {
        if !std::mem::take(&mut self.stale) {
            return;
        }
        let card = self.card();
        let s = &mut self.m[self.show.window].s;
        s.normal();
        let all = s.bounds();
        s.bits(&card.picture, card.row, all, all, true);
        for (part, now) in card
            .parts
            .iter()
            .zip(&self.parts[self.at])
            .filter(|(_, now)| now.shown)
        {
            if now.icon != 0 {
                s.bits(
                    self.show.forks.need(b"ICON", now.icon),
                    4,
                    rect(0, 0, 32, 32),
                    now.r,
                    false,
                );
            } else if now.hilite {
                s.paint(now.r);
            } else if !part.button {
                s.face = Face::CHICAGO;
                s.centered(&part.words, (now.r.left + now.r.right) / 2, now.r.top + 14);
            }
        }
    }

    async fn tick(&mut self) {
        self.draw();
        self.mouse_was = None;
        self.m.tick().await;
    }

    // ---- messages

    /// The scripts that get a message, first to last.
    fn scripts(&self, button: Option<usize>) -> impl Iterator<Item = &'static Script> {
        let (stack, card) = (self.show.stack, self.card());
        button.map(|b| &card.parts[b].script).into_iter().chain([
            &card.script,
            &stack.backgrounds[card.background],
            &stack.script,
        ])
    }

    async fn send(&mut self, message: &str, button: Option<usize>) -> Flow {
        for script in self.scripts(button) {
            if let Some(handler) = script.get(message) {
                match self.block(handler, &mut Names::default()).await {
                    Flow::Pass => {}
                    Flow::Stop => return Flow::Stop,
                    _ => break,
                }
            }
        }
        Flow::On
    }

    /// Takes one event from the host. False if the script that is running, if any, should stop.
    async fn event(&mut self) -> bool {
        let (e, was) = (self.m.host().events.pop_front(), self.at);
        self.draw();
        let mut picked = None;
        match e {
            Some(Event::Quit) => self.over = Some(true),
            Some(Event::Away(on)) => {
                self.away = on;
                if on {
                    self.m.order(Order::Hush);
                }
            }
            Some(Event::Menu { id, item }) => picked = Some((id, item)),
            Some(Event::Mouse { at, .. }) => match self.m.click(at).await {
                Click::Menu => picked = self.menus().await,
                Click::Close => self.over = Some(false),
                Click::Inside(p) => (self.click, self.click_at) = (Some(p), p),
                _ => {}
            },
            Some(Event::Key {
                ch: ch @ (28 | 29 | 3 | 13),
                again: false,
                ..
            }) => {
                let icon = self.show.arrows[(ch == 29) as usize];
                let button = self.parts[self.at]
                    .iter()
                    .position(|p| p.icon == icon)
                    .filter(|_| ch >= 28);
                if button.is_some() || ch != 28 {
                    self.send("mouseup", button).await;
                }
            }
            _ => {}
        }
        if picked == Some(self.show.close) {
            self.over = Some(false);
        } else if picked == Some(self.show.quit) {
            self.over = Some(true);
        }
        self.over.is_none() && self.at == was
    }

    async fn menus(&mut self) -> Option<(i32, i32)> {
        let was = self.m.menus.clone();
        for m in &mut self.m.menus {
            for (i, item) in (1..).zip(&mut m.items) {
                item.enabled = [self.show.close, self.show.quit].contains(&(m.id, i));
            }
        }
        let picked = self.m.menu_select().await;
        self.m.menus = was;
        picked
    }

    async fn play(&mut self) -> bool {
        loop {
            self.event().await;
            // a script that asks for `the mouseClick` gets it from there
            if !self
                .scripts(None)
                .any(|s| s.get("idle").is_some_and(|b| asks_for_clicks(b)))
            {
                if let Some(p) = self.click.take() {
                    self.press(p).await;
                }
            }
            if self.over.is_none() {
                self.send("idle", None).await;
            }
            if let Some(quit) = self.over {
                return quit;
            }
            self.tick().await;
        }
    }

    async fn press(&mut self, p: Point) {
        let parts = self.card().parts.iter().zip(&self.parts[self.at]);
        let hit = parts
            .enumerate()
            .filter(|(_, (part, now))| part.button && now.shown && now.r.has(p))
            .last();
        let (button, r) = match hit {
            Some((i, (_, now))) => (Some(i), now.r),
            None => (None, self.m[self.show.window].s.bounds()),
        };
        self.mouse_was = Some(p);
        self.send("mousedown", button).await;
        self.mouse_was = None;
        if self.scripts(button).any(|s| s.contains_key("mouseup")) {
            self.draw();
            if self.m.press(self.show.window, r, p, |_, _| {}).await {
                self.send("mouseup", button).await;
            }
        }
    }

    async fn go(&mut self, to: usize) {
        self.draw();
        let window = self.show.window;
        let old = self.m[window].s.px.clone();
        self.at = to;
        self.stale = true;
        if !self.lock_messages {
            self.send("opencard", None).await;
        }
        if let Some(effect) = self.effect.take() {
            self.draw();
            self.m.reveal(window, old, effect).await;
        }
    }

    // ---- statements

    fn block<'b>(
        &'b mut self,
        all: &'static [Statement],
        names: &'b mut Names,
    ) -> Pin<Box<dyn Future<Output = Flow> + 'b>> {
        Box::pin(async move {
            for s in all {
                let flow = self.statement(s, names).await;
                if flow != Flow::On {
                    return flow;
                }
            }
            Flow::On
        })
    }

    fn put(&mut self, name: &str, value: String, names: &mut Names) {
        let global = names.global.iter().any(|g| g == name);
        if global {
            &mut self.globals
        } else {
            &mut names.local
        }
        .insert(name.into(), value);
    }

    async fn statement(&mut self, s: &'static Statement, names: &mut Names) -> Flow {
        match s {
            Statement::Global(all) => names.global.extend(all.iter().cloned()),
            Statement::Put(what, name) => {
                let value = self.value(what, names);
                self.put(name, value, names);
            }
            Statement::Add(what, name) | Statement::Subtract(what, name) => {
                let by = number(&self.value(what, names));
                let was = number(&self.word(name, names));
                let sum = if matches!(s, Statement::Add(..)) {
                    was + by
                } else {
                    was - by
                };
                self.put(name, sum.to_string(), names);
            }
            Statement::Set(name, of, to) => {
                let value = self.value(to, names);
                match of {
                    None if name == "lockmessages" => self.lock_messages = value == "true",
                    Some(object) => {
                        if let Some(part) = self.part(object, names, true) {
                            part.set(name, &value);
                        }
                    }
                    _ => {}
                }
            }
            Statement::Show(object, on) => {
                if let Some(part) = self.part(object, names, true) {
                    part.shown = *on;
                }
            }
            Statement::Repeat(times, all) => return self.repeat(times, all, names).await,
            Statement::If(when, yes, no) => {
                let on = self.value(when, names) == "true";
                // a script that looks at the button again and again waits for it to come up
                if self.m.down()
                    && matches!(when, Expr::Pair(a, ..) if matches!(&**a, Expr::The(name, None) if name == "mouse"))
                {
                    self.tick().await;
                }
                return self.block(if on { yes } else { no }, names).await;
            }
            Statement::ExitRepeat => return Flow::ExitRepeat,
            Statement::NextRepeat => return Flow::NextRepeat,
            Statement::Exit => return Flow::Exit,
            Statement::Pass => return Flow::Pass,
            Statement::Play(tune) => {
                self.m.order(Order::Hush);
                if let (Some(i), true) = (tune, self.show.sound) {
                    self.m.order(Order::Play(self.show.first_tune + *i as i32));
                }
            }
            Statement::Effect(effect) => self.effect = Some(*effect),
            Statement::Go(card) => {
                let card = self.value(card, names);
                if let Some(to) = self.find_card(&card) {
                    self.go(to).await;
                }
            }
            Statement::WaitUntil(when) => {
                // a click ends the wait, for a script that will ask about it next
                while self.value(when, names) != "true" && self.click.is_none() {
                    self.tick().await;
                    if !self.event().await {
                        return Flow::Stop;
                    }
                }
            }
            Statement::Message(name) => return self.send(name, None).await,
        }
        Flow::On
    }

    async fn repeat(
        &mut self,
        times: &'static Times,
        all: &'static [Statement],
        names: &mut Names,
    ) -> Flow {
        let mut range = match times {
            Times::With(_, from, to) => {
                number(&self.value(from, names))..=number(&self.value(to, names))
            }
            _ => 0..=i32::MAX,
        };
        loop {
            match (times, range.next()) {
                (_, None) => return Flow::On,
                (Times::While(when), _) if self.value(when, names) != "true" => return Flow::On,
                (Times::With(name, ..), Some(i)) => self.put(name, i.to_string(), names),
                _ => {}
            }
            match self.block(all, names).await {
                Flow::On | Flow::NextRepeat => {}
                Flow::ExitRepeat => return Flow::On,
                flow => return flow,
            }
        }
    }

    // ---- values, which are all text

    fn find_card(&self, name: &str) -> Option<usize> {
        let cards = &self.show.stack.cards;
        match name.parse::<usize>() {
            Ok(n) => n.checked_sub(1).filter(|&n| n < cards.len()),
            Err(_) => cards.iter().position(|c| c.name.eq_ignore_ascii_case(name)),
        }
    }

    /// `change` if it is about to change.
    fn part(&mut self, object: &Object, names: &Names, change: bool) -> Option<&mut Part> {
        let (which, card, button) = match object {
            Object::Button(which, card) => (which, card.as_ref(), true),
            Object::Field(which) => (which, None, false),
            _ => return None,
        };
        let which = self.value(which, names);
        let card = match card {
            Some(card) => {
                let card = self.value(card, names);
                self.find_card(&card)?
            }
            None => self.at,
        };
        let mut parts = self.show.stack.cards[card]
            .parts
            .iter()
            .enumerate()
            .filter(|(_, p)| p.button == button);
        let (i, _) = match which.parse::<usize>() {
            Ok(n) => parts.nth(n.checked_sub(1)?)?,
            Err(_) => parts.find(|(_, p)| p.name.eq_ignore_ascii_case(&which))?,
        };
        self.stale |= change && card == self.at;
        Some(&mut self.parts[card][i])
    }

    fn word(&self, name: &str, names: &Names) -> String {
        if names.global.iter().any(|g| g == name) {
            self.globals.get(name).cloned().unwrap_or_default()
        } else {
            names.local.get(name).map_or(name, String::as_str).into()
        }
    }

    fn value(&mut self, e: &Expr, names: &Names) -> String {
        match e {
            Expr::Text(t) => t.clone(),
            Expr::Word(name) => self.word(name, names),
            Expr::Not(a) => yes(self.value(a, names) != "true"),
            Expr::List(all) => all
                .iter()
                .map(|a| self.value(a, names))
                .collect::<Vec<_>>()
                .join(","),
            Expr::Pair(a, op, b) => {
                let a = self.value(a, names);
                pair(&a, *op, &self.value(b, names))
            }
            Expr::Item(n, of) | Expr::Char(n, of) => {
                let (n, of) = (
                    number(&self.value(n, names)) as usize,
                    self.value(of, names),
                );
                let Some(n) = n.checked_sub(1) else {
                    return String::new();
                };
                match e {
                    Expr::Item(..) => of.split(',').nth(n).unwrap_or_default().into(),
                    _ => of.chars().nth(n).map(String::from).unwrap_or_default(),
                }
            }
            Expr::Call(name, given) => {
                let given: Vec<i32> = given
                    .iter()
                    .flat_map(|a| numbers(&self.value(a, names)))
                    .collect();
                match name.as_str() {
                    "abs" => given[0].abs(),
                    "max" => given.into_iter().max().unwrap_or(0),
                    "min" => given.into_iter().min().unwrap_or(0),
                    "random" => self.random(given[0]) + 1,
                    _ => 0,
                }
                .to_string()
            }
            Expr::The(name, of) => match of.as_deref() {
                None => self.the(name),
                Some(Object::Card) if name == "number" => (self.at + 1).to_string(),
                Some(Object::Card) => {
                    format!("0,0,{},{}", self.show.stack.wide, self.show.stack.tall)
                }
                Some(Object::Window) => point(self.m[self.show.window].at),
                Some(object) => self
                    .part(object, names, false)
                    .map(|p| p.get(name))
                    .unwrap_or_default(),
            },
        }
    }

    fn the(&mut self, name: &str) -> String {
        let now = self.m.mouse(self.show.window);
        let (wide, tall) = (self.show.stack.wide, self.show.stack.tall);
        let near = self.mouse_was.unwrap_or(Point {
            h: now.h.clamp(0, wide - 1),
            v: now.v.clamp(0, tall - 1),
        });
        match name {
            "ticks" => self.m.ticks().to_string(),
            "mouseh" => near.h.to_string(),
            "mousev" => near.v.to_string(),
            "mouseloc" => point(now),
            "clickloc" => point(self.click_at),
            "mouse" => if self.m.down() { "down" } else { "up" }.into(),
            "mouseclick" => yes(self.click.take().is_some()),
            "commandkey" => "up".into(), // the host keeps it
            _ => String::new(),
        }
    }

    fn random(&mut self, below: i32) -> i32 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 17;
        self.random ^= self.random << 5;
        (self.random % below.max(1) as u32) as i32
    }
}

impl Part {
    fn get(&self, name: &str) -> String {
        match name {
            "hilite" => yes(self.hilite),
            "icon" => self.icon.to_string(),
            "loc" => point(Point {
                h: (self.r.left + self.r.right) / 2,
                v: (self.r.top + self.r.bottom) / 2,
            }),
            "visible" => yes(self.shown),
            _ => String::new(),
        }
    }
    fn set(&mut self, name: &str, value: &str) {
        match (name, &numbers(value)[..]) {
            ("hilite", _) => self.hilite = value == "true",
            ("visible", _) => self.shown = value == "true",
            ("icon", [icon]) => self.icon = *icon,
            ("loc", [h, v]) => {
                self.r = self.r.offset(
                    h - (self.r.left + self.r.right) / 2,
                    v - (self.r.top + self.r.bottom) / 2,
                )
            }
            _ => {}
        }
    }
}

fn pair(a: &str, op: Op, b: &str) -> String {
    let order = match (a.parse::<i32>(), b.parse::<i32>()) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        _ => a.to_lowercase().cmp(&b.to_lowercase()),
    };
    let (x, y) = (number(a), number(b));
    yes(match op {
        Op::Or => a == "true" || b == "true",
        Op::And => a == "true" && b == "true",
        Op::Is => order.is_eq(),
        Op::IsNot => order.is_ne(),
        Op::Less => order.is_lt(),
        Op::More => order.is_gt(),
        Op::AtMost => order.is_le(),
        Op::AtLeast => order.is_ge(),
        Op::Within => match (&numbers(a)[..], &numbers(b)[..]) {
            ([h, v], [left, top, right, bottom]) => {
                rect(*left, *top, *right, *bottom).has(Point { h: *h, v: *v })
            }
            _ => false,
        },
        Op::Plus => return (x + y).to_string(),
        Op::Minus => return (x - y).to_string(),
        Op::Times => return (x * y).to_string(),
        Op::Div => return x.checked_div(y).unwrap_or(0).to_string(),
        Op::Mod => return x.checked_rem(y).unwrap_or(0).to_string(),
    })
}

/// Whether some `if` in these statements is about `the mouseClick`.
fn asks_for_clicks(all: &[Statement]) -> bool {
    all.iter().any(|s| match s {
        Statement::If(Expr::The(name, None), ..) if name == "mouseclick" => true,
        Statement::If(_, a, b) => asks_for_clicks(a) || asks_for_clicks(b),
        Statement::Repeat(_, all) => asks_for_clicks(all),
        _ => false,
    })
}
