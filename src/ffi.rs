//! The C interface, for one program at a time on one thread. A web page is its only user so far.
//!
//! The wasm module imports nothing. A host calls its exports in this order:
//!
//! 1. [`room`] with the size of the saved progress, which may be 0. Write the progress to the address it returns.
//! 2. `start`, which [`program!`](crate::program) exports.
//! 3. [`least_wide`] and [`least_tall`], and then [`resize`].
//! 4. Sixty times a second: the input since the last time ([`mouse_move`], [`key`] and so on), [`tick`], and then
//!    [`order`] until it returns 0. After that, [`frame`] has the screen and [`cursor`] the cursor.
//! 5. [`music`] whenever the speaker needs more samples. If [`music_cut`] has changed, first drop those not played yet.
//!
//! When [`tick`] returns 0 the program has quit. Begin again at 1 to restart it.
//!
//! Addresses are good only until the next call. In JavaScript, make a new view of `memory.buffer` each time as well,
//! since the memory may have grown.
//!
//! These are plain `no_mangle` symbols with short names, such as `tick` and `size`. Mind that if you link this crate into
//! a native program that has C symbols of its own.

use crate::app::App;
use crate::mac;
use std::cell::RefCell;

#[derive(Default)]
struct State {
    app: Option<App>,
    input: Vec<u8>,
    audio: Vec<f32>,
    /// The sound of the last order to play one.
    play: i32,
}
thread_local!(static STATE: RefCell<State> = RefCell::default());

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|s| f(&mut s.borrow_mut()))
}
fn app(f: impl FnOnce(&mut App)) {
    with(|s| s.app.as_mut().map(f));
}

/// Room for `size` bytes of saved progress, to be filled in before `start`.
#[no_mangle]
pub extern "C" fn room(size: usize) -> *mut u8 {
    with(|s| {
        s.input = vec![0; size];
        s.input.as_mut_ptr()
    })
}
/// What [`program!`](crate::program) calls. Not for use by itself.
pub fn begin(program: fn(&[u8]) -> App) {
    with(|s| s.app = Some(program(&s.input)))
}
/// Exports `start` for a function that makes the `App` from saved progress.
#[macro_export]
macro_rules! program {
    ($start:expr) => {
        const _: () = {
            #[export_name = "start"]
            pub extern "C" fn begin() {
                $crate::ffi::begin($start)
            }
        };
    };
}
/// The size of the screen, and so of `frame`, from the next tick on. No smaller than `App::smallest`.
#[no_mangle]
pub extern "C" fn resize(wide: i32, tall: i32) {
    app(|a| a.resize(wide, tall));
}
/// Returns 0 once the program has quit.
#[no_mangle]
pub extern "C" fn tick() -> i32 {
    with(|s| {
        let Some(a) = &mut s.app else { return 0 };
        a.tick();
        !a.done as i32
    })
}
/// The screen, as RGBA. It moves, so ask again after every tick.
#[no_mangle]
pub extern "C" fn frame() -> *const u8 {
    with(|s| {
        s.app
            .as_ref()
            .map_or(std::ptr::null(), |a| a.host.borrow().frame.as_ptr())
    })
}
/// See [`App::mouse_down`].
#[no_mangle]
pub extern "C" fn mouse_down(h: i32, v: i32, other: i32) {
    app(|a| a.mouse_down(h, v, other != 0));
}
/// See [`App::mouse_up`].
#[no_mangle]
pub extern "C" fn mouse_up() {
    app(App::mouse_up);
}
/// See [`App::mouse_move`].
#[no_mangle]
pub extern "C" fn mouse_move(h: i32, v: i32) {
    app(|a| a.mouse_move(h, v));
}
/// See [`App::key`].
#[no_mangle]
pub extern "C" fn key(code: i32, ch: i32, down: i32, again: i32, other: i32) {
    app(|a| a.key(code as u8, ch as u8, down != 0, again != 0, other != 0));
}
/// 1 when the program can no longer be seen, and 0 when it can again.
#[no_mangle]
pub extern "C" fn away(on: i32) {
    app(|a| a.event(mac::Event::Away(on != 0)));
}
/// 0 for the arrow, or the number of a 'CURS' resource, or -1 for none.
#[no_mangle]
pub extern "C" fn cursor() -> i32 {
    with(|s| s.app.as_ref().map_or(0, |a| a.host.borrow().cursor))
}
/// What to do next: 1 to stop the sound, 2 to save, 3 to copy the picture, 4 to play the sound `order_id`, or 0 when
/// there is no more to do.
#[no_mangle]
pub extern "C" fn order() -> i32 {
    with(|s| match s.app.as_mut().and_then(App::next_order) {
        None => 0,
        Some(mac::Order::Hush) => 1,
        Some(mac::Order::Save) => 2,
        Some(mac::Order::Copy) => 3,
        Some(mac::Order::Play(id)) => {
            s.play = id;
            4
        }
    })
}
/// The number of the sound that the last `order` was about.
#[no_mangle]
pub extern "C" fn order_id() -> i32 {
    with(|s| s.play)
}

/// Which bytes `bytes` and `size` are about: 0 saved progress, 1 the copied picture (RGBA), 2 the cursor `id`,
/// 3 the samples of the sound `id` (8 bits, 11127 Hz).
fn some_bytes<T>(what: i32, id: i32, f: impl FnOnce(&[u8]) -> T) -> T {
    with(|s| {
        let app = s.app.as_ref().expect("start comes first");
        let host = app.host.borrow();
        match what {
            0 => f(&host.saved),
            1 => f(&host.copied.1),
            2 => f(app.forks.need(b"CURS", id)),
            _ => f((app.sound)(id)),
        }
    })
}
/// Where they are, until the next call.
#[no_mangle]
pub extern "C" fn bytes(what: i32, id: i32) -> *const u8 {
    some_bytes(what, id, <[u8]>::as_ptr)
}
/// How many there are.
#[no_mangle]
pub extern "C" fn size(what: i32, id: i32) -> usize {
    some_bytes(what, id, <[u8]>::len)
}
/// The width of the copied picture.
#[no_mangle]
pub extern "C" fn copied_wide() -> usize {
    with(|s| s.app.as_ref().map_or(0, |a| a.host.borrow().copied.0))
}
/// The least that `resize` allows.
#[no_mangle]
pub extern "C" fn least_wide() -> i32 {
    with(|s| s.app.as_ref().map_or(0, |a| a.smallest.0))
}
/// See `least_wide`.
#[no_mangle]
pub extern "C" fn least_tall() -> i32 {
    with(|s| s.app.as_ref().map_or(0, |a| a.smallest.1))
}
/// The next `count` samples of the music.
#[no_mangle]
pub extern "C" fn music(count: usize, rate: f32) -> *const f32 {
    with(|s| {
        s.audio.resize(count, 0.0);
        if let Some(a) = &s.app {
            a.music.borrow_mut().fill(&mut s.audio, rate);
        }
        s.audio.as_ptr()
    })
}
/// Changes when music that was already fetched should be dropped.
#[no_mangle]
pub extern "C" fn music_cut() -> u32 {
    with(|s| s.app.as_ref().map_or(0, |a| a.music.borrow().cut))
}
