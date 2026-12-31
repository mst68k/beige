# beige

A reimplementation of the parts of the classic Mac OS Toolbox that old programs need, for running them in a web page or
any other host. It uses no ROM and no System file.

There are two ways to bring a program over:

- **Run the original binary.** `beige` loads the 68k code from the program's `CODE` resources, executes it on an emulated
  68020 ([core68k](https://github.com/mst68k/core68k)), and answers its A-line traps in Rust. All you need is the resource
  fork. This is the `code` feature.
- **Port the source.** You translate the program's Pascal or C to Rust against an API shaped like the Toolbox, and keep
  its resource fork unchanged. Calls that blocked on a Mac, such as `Alert`, `MenuSelect` and `TrackControl`, become
  `.await`s.

Either way the result is an `App`: a state machine that a host advances sixty times a second, feeding it input and taking
back an RGBA frame, sound and data to save. A host for web pages is included.

`beige` implements what the programs brought over so far have needed, not the whole Toolbox. Check
[Compatibility](#compatibility) before you plan around it.

## Features

| Feature | Default | Adds | Extra dependencies |
| --- | --- | --- | --- |
| `code` | no | `beige::code`, the 68k loader and trap handlers | `core68k` |
| `fetch` | no | `beige::fetch` and `beige::unpack`, for downloading and unpacking a program in `build.rs` | `ureq`, `stuffit` |

Everything else is always available and depends only on `mac-encoding`.

## Quick start: run an original program in a browser

This needs the `wasm32-unknown-unknown` target:

```sh
rustup target add wasm32-unknown-unknown
cargo new --lib hello && cd hello && mkdir web
```

In `Cargo.toml`, replace the empty `[dependencies]` with:

```toml
[lib]
crate-type = ["cdylib", "rlib"]

[dependencies]
beige = { version = "0.1", features = ["code"] }

[build-dependencies]
beige = { version = "0.1", features = ["fetch"] }
```

`build.rs` downloads the archive, finds the file named `Hello` in it, and writes its forks to `rsrc/Hello.rsrc` and
`rsrc/Hello.data`, leaving out an empty one. It does nothing if either exists, so you can also put the files there
yourself. If you may not redistribute the program, add `rsrc/` to `.gitignore`.

```rust,no_run
fn main() {
    beige::fetch::fetch("https://example.com/Hello.sit.hqx", "Hello", "rsrc/Hello");
}
```

To change something in the original, such as an old address, use
[`rsrc::patch`](https://docs.rs/beige/latest/beige/rsrc/fn.patch.html) on the fork there too.

`src/lib.rs` describes the program and exports it to the host:

```rust,ignore
use beige::{app::App, code::Program, rsrc::Forks, sound};

static FORK: &[u8] = include_bytes!("../rsrc/Hello.rsrc");

fn start(saved: &[u8]) -> App {
    Program {
        forks: Forks(vec![FORK]),
        progress: "Hello Preferences", // the file whose contents the host keeps
        smallest: (512, 342),
        sound: |id| sound::snd(&Forks(vec![FORK]), id),
        stacks: vec![],
        may_keep: |_old, _new| true,
    }
    .app(saved)
}

beige::program!(start);
```

`src/main.rs` is the build tool and development server:

```rust,no_run
fn main() {
    beige::web::run();
}
```

`web/index.html` is your page. The wasm file has the name of the library target:

```html
<!doctype html>
<meta charset="utf-8">
<title>Hello</title>
<style>body { margin: 0; overflow: hidden }</style>
<canvas id="screen" tabindex="0"></canvas>
<script type="module">
import { run } from "./beige.js"
run({ canvas: document.getElementById("screen"), program: "hello.wasm", key: "Hello Preferences" })
</script>
```

Then:

```sh
cargo run                        # build web/hello.wasm and web/beige.js, then serve web/ on 127.0.0.1:8196
cargo run build                  # build only
cargo run -- --features extra    # other arguments go to the wasm build
```

The wasm is always a release build. To deploy, upload the `web` folder to any static host.

If the program makes a system call that is not implemented, it stops, and `Host::trouble` names the trap and the address.
The web host does not show this: it starts the program again. To see the reason, run it natively with
[`examples/code.rs`](https://docs.rs/crate/beige/latest/source/examples/code.rs), which also saves the last frame as a PPM.
From a checkout of this crate:

```sh
cargo run --features code --example code Hello.rsrc 600 out.ppm
```

## Porting from source

A port is an `async fn` that owns a `Mac`. It has the shape of the original event loop:

```rust
use beige::mac::{Click, Event, Icon, Mac};

async fn hello(mut m: Mac) {
    m[0].title = "Hello".into();
    m[0].shown = true;
    m[0].s.centered("Hello, world", 150, 50);
    loop {
        let event = m.host().events.pop_front();
        match event {
            Some(Event::Quit) => return,
            Some(Event::Mouse { at, .. }) => match m.click(at).await {
                Click::Menu => {
                    if let Some((128, 1)) = m.menu_select().await {
                        m.alert(128, Icon::Note).await; // 'ALRT' 128
                    }
                }
                Click::Close => return,
                _ => {}
            },
            _ => {}
        }
        m.tick().await; // every loop needs one
    }
}
```

The [crate documentation](https://docs.rs/beige) has the whole program, including the `App` around this function.

### Preferences files

`record!` lays a struct out as a 68000 Pascal compiler would, so files and resources written by the original can be read
unchanged. `i32` and `usize` are a two-byte INTEGER, `bool` is a one-byte BOOLEAN, and `u32` is four bytes. Anything longer
than a byte is aligned to an even address.

```rust
use beige::record::{self, From1};

beige::record! {
    #[derive(Clone, Debug, PartialEq)]
    pub struct Prefs {
        pub version: i32 = 6,
        pub sound: bool = true,
        pub best: From1<i32, 9>, // ARRAY [1..9] OF INTEGER
    }
}

let bytes = record::write(&Prefs::default());
assert_eq!(bytes.len(), 2 + 1 + 1 + 18); // one byte of padding after `sound`
assert_eq!(record::read(&bytes), Some(Prefs::default()));
assert_eq!(record::read::<Prefs>(&[]), None); // wrong size, as on the first run
```

`Mac::save(&prefs)` hands the bytes to the host, which passes them to `start` the next time.

## Modules

| Module | Contents |
| --- | --- |
| [`app`](https://docs.rs/beige/latest/beige/app/) | `App`, the interface between a program and its host |
| [`mac`](https://docs.rs/beige/latest/beige/mac/) | Event queue, windows, menus, alerts, buttons, and `Host`, the shared state |
| [`draw`](https://docs.rs/beige/latest/beige/draw/) | QuickDraw on a 32-bit `Surface`: shapes, bitmaps, text, simple `PICT`s |
| [`rsrc`](https://docs.rs/beige/latest/beige/rsrc/) | Resource fork parser |
| [`record`](https://docs.rs/beige/latest/beige/record/) | Pascal record layout |
| [`sound`](https://docs.rs/beige/latest/beige/sound/) | `snd` resources, looping music, HyperCard's `play` |
| [`code`](https://docs.rs/beige/latest/beige/code/) | 68k `CODE` loader and trap handlers (feature `code`) |
| [`stack`](https://docs.rs/beige/latest/beige/stack/), [`hypertalk`](https://docs.rs/beige/latest/beige/hypertalk/), [`hypercard`](https://docs.rs/beige/latest/beige/hypercard/) | HyperCard 2 stack parser, HyperTalk parser, and player |
| [`web`](https://docs.rs/beige/latest/beige/web/) | wasm build and development server |
| [`ffi`](https://docs.rs/beige/latest/beige/ffi/) | C ABI that the wasm module exports |
| [`fetch`](https://docs.rs/beige/latest/beige/fetch/), [`unpack`](https://docs.rs/beige/latest/beige/unpack/) | Download, and BinHex, MacBinary and StuffIt (feature `fetch`) |

## Compatibility

**Original binaries.** The machine is a 68020 with 4 MB of memory and no FPU. The
[`code` documentation](https://docs.rs/beige/latest/beige/code/) lists the calls that are implemented. Among those that are
not: `ModalDialog`, `GetNewWindow`, `DrawPicture`, TextEdit, scroll bars, non-rectangular regions and SANE.

**Files.** An original program sees one flat, in-memory folder. Only the file named by `Program::progress` outlives the
session.

**Graphics.** Color is limited to solid foreground colors. `PICT` support covers version 1 pictures made of lines,
rectangles and text.

**Text.** These fonts are built in: Chicago 12, New York 12 and 14, Geneva 9, 10 and 12, Monaco 9 and 12, and London 18.
A program's own `FONT` resources come first; `NFNT` and `FOND` are not read. A size that is missing gets the nearest
one, unscaled. There are no styles, such as bold.

**Windows and menus.** All windows of a port have a title bar and a close box. A port's menus come from `MBAR` 128. The
Apple menu's title is the program's own icon, or the Apple logo if it has none.

**Sound.** Effects are 8-bit mono at 11127 Hz, from format 1 `snd` resources.

**HyperCard.** The parts and pictures of backgrounds are not drawn, and HyperTalk is a subset. An unknown command is sent as
a message, which does nothing if no handler has that name.

**Malformed input.** The resource and stack parsers panic on damaged data. Give them only files that you chose yourself.

## License

[MIT](LICENSE).

The bitmap fonts in `fonts/` are Apple's designs, by Susan Kare. In the US, bitmap fonts are not covered by copyright;
elsewhere that may differ. The Apple logo, which is a character of Chicago, is a trademark of Apple. The MIT license covers
neither the fonts nor the programs that you run with `beige`.

`beige` is not affiliated with or endorsed by Apple.
