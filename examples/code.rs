//! Runs a program for some ticks and saves its screen: `cargo run --features code --example code Program.rsrc 120 out.ppm`

use beige::{code::Program, rsrc::Forks};

fn main() {
    let given: Vec<String> = std::env::args().collect();
    let fork = std::fs::read(&given[1]).expect("a resource fork").leak();
    let program = Program {
        forks: Forks(vec![fork]),
        progress: "",
        smallest: (512, 342),
        sound: |_| &[],
        stacks: vec![],
        may_keep: |_, _| false,
    };
    let mut app = program.app(&[]);
    for _ in 0..given[2].parse().expect("a number of ticks") {
        app.tick();
    }
    let host = app.host.borrow();
    println!("tick {}, done: {} {}", host.ticks, app.done, host.trouble);
    let mut out = format!("P6 {} {} 255\n", host.screen.0, host.screen.1).into_bytes();
    out.extend(host.frame.chunks(4).flat_map(|p| [p[0], p[1], p[2]]));
    std::fs::write(&given[3], out).expect("a file for the screen");
}
