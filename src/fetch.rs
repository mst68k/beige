//! For a `build.rs`: gets the original program from where it is published, so that it need not be in your repo.

use crate::unpack::unpack;
use std::{fs, path::Path};

/// Downloads `url`, finds the file `name` in it, and saves its forks as `to`.rsrc and `to`.data, whichever it has.
/// Does nothing if they are there already. Panics if it can't, which stops the build.
pub fn fetch(url: &str, name: &str, to: &str) {
    let files = ["rsrc", "data"].map(|fork| format!("{to}.{fork}"));
    if !files.iter().any(|f| Path::new(f).exists()) {
        let read = |url| {
            ureq::get(url)
                .call()?
                .body_mut()
                .with_config()
                .limit(1 << 28)
                .read_to_vec()
        };
        let packed = read(url).unwrap_or_else(|e: ureq::Error| panic!("{url}: {e}"));
        let found =
            unpack(&packed).unwrap_or_else(|| panic!("{url} is damaged, or of an unknown kind"));
        let file = found
            .into_iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("{url} has no {name:?} in it"));
        fs::create_dir_all(Path::new(to).parent().expect("a folder")).expect("a folder to save in");
        for (path, fork) in files
            .iter()
            .zip([file.rsrc, file.data])
            .filter(|(_, fork)| !fork.is_empty())
        {
            fs::write(path, fork).unwrap_or_else(|e| panic!("{path}: {e}"));
        }
    }
    // Cargo runs a build.rs again when one of these is gone
    files
        .iter()
        .filter(|f| Path::new(f).exists())
        .for_each(|f| println!("cargo:rerun-if-changed={f}"));
}
