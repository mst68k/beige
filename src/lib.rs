//! The parts of the classic Mac OS Toolbox that old programs need: windows, menus, alerts, QuickDraw, sound and HyperCard
//! stacks, with no ROM and no System file.
//!
//! There are two ways to bring a program over:
//!
//! - Run its original 68k code, with the module `code` (feature `code`). Start with the docs of that module.
//! - Port its source to Rust and keep its resource fork as it is. The rest of this page is about that.
//!
//! The [README](https://crates.io/crates/beige) has a quick start with the files of a whole web project, and says what is
//! not supported.
//!
//! # How a program runs
//!
//! Old code waits in place, for the mouse button or for an alert. Here a program is an `async` function around a
//! [`Mac`](mac::Mac), and every such wait is an `.await`. They all come down to [`Mac::tick`](mac::Mac::tick), which draws
//! the screen and gives control back to the host until the next sixtieth of a second. There is no executor: the function is
//! wrapped in an [`App`](app::App), and [`App::tick`](app::App::tick) polls it once. So
//!
//! - every loop needs a `tick` in it, or the host hangs;
//! - futures from elsewhere, such as those of an async runtime, are polled but never woken early;
//! - the borrow from [`Mac::host`](mac::Mac::host) must end before the next `.await`, or the `RefCell` panics. This is why
//!   the example below takes the event out before it matches on it.
//!
//! # A ported program
//!
//! [`Mac::new`](mac::Mac::new) needs an 'MBAR' 128 in the fork, and its 'MENU's.
//!
//! ```no_run
//! use beige::{app::App, draw::Point, mac::*, rsrc::Forks, sound::Music};
//! use std::{cell::RefCell, rc::Rc};
//!
//! # const FORK: &[u8] = &[];
//! # #[cfg(any())]
//! static FORK: &[u8] = include_bytes!("../rsrc/Hello.rsrc"); // with 'MBAR' 128 and its menus
//!
//! async fn hello(mut m: Mac) {
//!     m[0].title = "Hello".into();
//!     m[0].shown = true;
//!     m[0].s.centered("Hello, world", 150, 50);
//!     loop {
//!         let event = m.host().events.pop_front();
//!         match event {
//!             Some(Event::Quit) => return,
//!             Some(Event::Mouse { at, .. }) => match m.click(at).await {
//!                 Click::Menu => drop(m.menu_select().await),
//!                 Click::Close => return,
//!                 Click::Inside(Point { h, v }) => m[0].s.dot(h, v),
//!                 _ => {}
//!             },
//!             _ => {}
//!         }
//!         m.tick().await;
//!     }
//! }
//!
//! fn start(_saved: &[u8]) -> App {
//!     let host = Shared::default();
//!     host.borrow_mut().screen = (640, 480);
//!     let m = Mac::new(host.clone(), Forks(vec![FORK]), &[(300, 100)]);
//!     App {
//!         host,
//!         music: Rc::new(RefCell::new(Music::new(vec![]))),
//!         task: Box::pin(hello(m)),
//!         done: false,
//!         smallest: (512, 342),
//!         forks: Forks(vec![FORK]),
//!         sound: |id| beige::sound::snd(&Forks(vec![FORK]), id),
//!     }
//! }
//!
//! beige::program!(start);
//! # fn main() {}
//! ```
//!
//! `start` gets the bytes that the program last gave to [`Mac::save`](mac::Mac::save), or none on the first run. Read them
//! with [`record::read`]. [`program!`] exports it for the web host.
//!
//! # A host
//!
//! `web/beige.js` is a host for web pages, and [`web::run`] builds and serves one. It talks to the program through [`ffi`].
//! A host in Rust can use the [`App`](app::App) itself:
//!
//! ```no_run
//! use beige::{app::App, mac::Order};
//!
//! fn step(app: &mut App) {
//!     // first pass on what happened: app.mouse_down(h, v, false), app.key(code, ch, true, false, false), ...
//!     app.tick(); // sixty times a second
//!     while let Some(order) = app.next_order() {
//!         match order {
//!             Order::Play(id) => play((app.sound)(id)), // unsigned 8-bit samples at sound::RATE
//!             Order::Hush => play(&[]),
//!             Order::Save => std::fs::write("progress", &app.host.borrow().saved).unwrap(),
//!             Order::Copy => {} // host.copied has the picture
//!         }
//!     }
//!     let host = app.host.borrow();
//!     let (wide, tall) = host.screen;
//!     show(wide, tall, &host.frame); // RGBA
//!     if app.done && !host.trouble.is_empty() {
//!         eprintln!("stopped: {}", host.trouble);
//!     }
//! }
//! # fn play(_: &[u8]) {}
//! # fn show(_: i32, _: i32, _: &[u8]) {}
//! ```
//!
//! Music is apart from this: take samples with [`Music::fill`](sound::Music::fill) whenever the speaker needs more.
//!
//! # Features
//!
//! Neither is on by default.
//!
//! - `code` adds the module `code`, which runs original 68k programs on the emulator core68k.
//! - `fetch` adds the modules `fetch` and `unpack`, for a `build.rs`. They get the original program from the web and take it
//!   out of BinHex, MacBinary and StuffIt.
//!
//! # Panics
//!
//! The parsers of resource forks and stacks expect undamaged files, and panic otherwise. So do the functions that need a
//! resource which is not there, such as [`Forks::need`](rsrc::Forks::need).

#![warn(missing_docs)]

pub mod app;
#[cfg(feature = "code")]
pub mod code;
pub mod draw;
#[cfg(feature = "fetch")]
pub mod fetch;
pub mod ffi;
pub mod hypercard;
pub mod hypertalk;
pub mod mac;
pub mod record;
pub mod rsrc;
pub mod sound;
pub mod stack;
#[cfg(feature = "fetch")]
pub mod unpack;
pub mod web;

// Compiles and runs the examples in the README with the other doc tests.
#[cfg(all(doctest, feature = "fetch"))]
#[doc = include_str!("../README.md")]
struct Readme;
