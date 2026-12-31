//! A running program, as its host sees it.

use crate::draw::Point;
use crate::mac::{Event, Order, Shared};
use crate::rsrc::Forks;
use crate::sound::Music;
use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

/// A program and what its host needs to run it.
pub struct App {
    /// What the program and the host share.
    pub host: Shared,
    /// The music, for the host to take samples from with [`Music::fill`].
    pub music: Rc<RefCell<Music>>,
    /// The program itself, which waits with `Mac::tick`.
    pub task: Pin<Box<dyn Future<Output = ()>>>,
    /// Set once the program has quit. Then `tick` does nothing.
    pub done: bool,
    /// The least that the screen can be, wide and tall.
    pub smallest: (i32, i32),
    /// For its cursors.
    pub forks: Forks,
    /// The samples that `Order::Play` means.
    pub sound: fn(i32) -> &'static [u8],
}

impl App {
    /// To be called sixty times a second.
    pub fn tick(&mut self) {
        if self.done {
            return;
        }
        self.host.borrow_mut().ticks += 1;
        self.done = matches!(
            self.task
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop())),
            Poll::Ready(())
        );
    }

    /// Changes the size of the screen at the next tick, and centers the windows on it.
    pub fn resize(&mut self, wide: i32, tall: i32) {
        self.host.borrow_mut().screen = (wide.max(self.smallest.0), tall.max(self.smallest.1));
    }

    /// The mouse button goes down at this point of the screen. `other` is whether Option or Shift is held.
    pub fn mouse_down(&mut self, h: i32, v: i32, other: bool) {
        let mut host = self.host.borrow_mut();
        host.mouse = Point { h, v };
        host.down = true;
        let at = host.mouse;
        host.events.push_back(Event::Mouse { at, other });
    }
    /// The mouse button comes up.
    pub fn mouse_up(&mut self) {
        self.host.borrow_mut().down = false;
    }
    /// The mouse is at this point of the screen.
    pub fn mouse_move(&mut self, h: i32, v: i32) {
        self.host.borrow_mut().mouse = Point { h, v };
    }
    /// `code` is a Macintosh virtual key code and `ch` its character.
    pub fn key(&mut self, code: u8, ch: u8, down: bool, again: bool, other: bool) {
        let mut host = self.host.borrow_mut();
        let bit = 1 << (code & 127);
        host.held &= !bit;
        if down {
            host.held |= bit;
            host.events.push_back(Event::Key {
                code,
                ch,
                again,
                other,
            });
        }
    }
    /// Puts any other event in the queue.
    pub fn event(&mut self, e: Event) {
        self.host.borrow_mut().events.push_back(e);
    }
    /// The next thing for the host to do. Ask until there is none, after each tick.
    pub fn next_order(&mut self) -> Option<Order> {
        self.host.borrow_mut().orders.pop_front()
    }
}
