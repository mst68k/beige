//! For a `main.rs`: builds the web version of the program, and serves it.
//!
//! The package needs a library with `crate-type = ["cdylib", "rlib"]` that calls [`program!`](crate::program), a folder
//! `web` with an `index.html`, and the target `wasm32-unknown-unknown`.
//!
//! The page imports `run` from `beige.js`, which [`run`] writes next to it:
//!
//! ```js
//! import { run, KEYS } from "./beige.js"
//! run({
//!     canvas: document.getElementById("screen"),
//!     program: "hello.wasm",
//!     key: "Hello Preferences",
//!     keys: { ...KEYS, KeyQ: [12, 113] },
//! })
//! ```
//!
//! - `canvas` is resized to fill the window, in whole multiples of the display's pixels.
//! - `program` is the address of the wasm file.
//! - `key` is where `localStorage` keeps the saved progress.
//! - `keys` are the keys that the program gets, from the browser's `KeyboardEvent.code` to a Macintosh virtual key code and
//!   a Mac Roman character. The default, `KEYS`, has the arrows, Space, Return, Enter, Tab, Option and Shift, and no letters.
//!
//! A program that quits is started again.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{env, fs};

/// `cargo run` puts the wasm file and `beige.js` in the folder `web`, next to your page, and serves it on this computer.
/// The file is named after the library, which has the name of the package if `[lib]` gives no other.
/// `cargo run build` only builds. Anything else goes to cargo, as in `cargo run -- --features extra`.
pub fn run() {
    let var =
        |name| env::var(name).unwrap_or_else(|_| panic!("no {name}: start this with cargo run"));
    let web = Path::new(&var("CARGO_MANIFEST_DIR")).join("web");
    let wasm = build(&var("CARGO"), &var("CARGO_MANIFEST_DIR"));
    fs::copy(&wasm, web.join(wasm.file_name().expect("a name")))
        .expect("the wasm file goes in web");
    fs::write(web.join("beige.js"), include_str!("../web/beige.js")).expect("beige.js goes in web");
    println!("Built {}", web.display());
    if !env::args().any(|a| a == "build") {
        serve(&web);
    }
}

fn build(cargo: &str, folder: &str) -> PathBuf {
    // target/debug/program
    let target = env::current_exe()
        .expect("this program")
        .ancestors()
        .nth(2)
        .expect("a target folder")
        .to_path_buf();
    let mut command = Command::new(cargo);
    command
        .current_dir(folder)
        .args([
            "build",
            "--release",
            "--lib",
            "--target",
            "wasm32-unknown-unknown",
            "--message-format=json-render-diagnostics",
            "--target-dir",
        ])
        .arg(&target)
        .args(env::args().skip(1).filter(|a| a != "build"));
    if let Ok(home) = env::var("HOME") {
        // or your home folder is in the file, in the messages of panics
        command.env(
            "CARGO_ENCODED_RUSTFLAGS",
            format!("--remap-path-prefix={home}=~"),
        );
    }
    command.stderr(Stdio::inherit());
    let output = command.output().expect("cargo runs");
    if !output.status.success() {
        eprintln!("If the wasm32-unknown-unknown target is missing: rustup target add wasm32-unknown-unknown");
        std::process::exit(1);
    }
    // cargo lists the files that it made
    let made = String::from_utf8_lossy(&output.stdout);
    let wasm = made.split('"').rfind(|s| s.ends_with(".wasm"));
    PathBuf::from(wasm.expect("a cdylib in crate-type"))
}

fn serve(web: &Path) {
    // the same address each time, if it is free: a browser keeps saved progress by address
    let server = TcpListener::bind("127.0.0.1:8196")
        .or_else(|_| TcpListener::bind("127.0.0.1:0"))
        .expect("a free port");
    println!(
        "Play at http://{}/ and stop with Control-C",
        server.local_addr().expect("an address")
    );
    for stream in server.incoming().flatten() {
        let _ = answer(stream, web); // the browser may have gone
    }
}

fn answer(mut stream: TcpStream, web: &Path) -> std::io::Result<()> {
    stream.set_read_timeout(Some(std::time::Duration::from_secs(2)))?;
    let mut lines = BufReader::new(&stream).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    while lines.next().transpose()?.is_some_and(|l| !l.is_empty()) {}
    let path = first
        .split(' ')
        .nth(1)
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/")
        .trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    let kind = match path.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("wasm") => "application/wasm",
        Some("png") => "image/png",
        _ => "application/octet-stream",
    };
    let inside = Path::new(path)
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)));
    let (status, body) = match fs::read(web.join(path)) {
        Ok(body) if inside => ("200 OK", body),
        _ => ("404 Not Found", vec![]),
    };
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", body.len())?;
    stream.write_all(&body)
}
