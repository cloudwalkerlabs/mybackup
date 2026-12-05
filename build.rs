//! Embeds the built web UI (`frontend/dist`) into the binary.
//!
//! When the UI has not been built, a placeholder page is served instead so that plain
//! `cargo build`/`cargo test` work without Node. Set `BACKUP_MANAGER_REQUIRE_UI=1` (release
//! builds do) to fail instead.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

fn collect(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| e.expect("directory entry").path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            collect(&p, base, out);
        } else {
            let rel = p.strip_prefix(base).expect("below base");
            let rel = rel
                .to_str()
                .unwrap_or_else(|| panic!("non-UTF-8 asset name {}", p.display()))
                .replace('\\', "/");
            out.push((rel, p.canonicalize().expect("canonical path")));
        }
    }
}

fn main() {
    let dist = Path::new("frontend/dist");
    println!("cargo:rerun-if-changed=frontend/dist");
    println!("cargo:rerun-if-env-changed=BACKUP_MANAGER_REQUIRE_UI");
    let mut files = vec![];
    if dist.join("index.html").is_file() {
        collect(dist, dist, &mut files);
    } else if env::var_os("BACKUP_MANAGER_REQUIRE_UI").is_some_and(|v| v == "1") {
        panic!("frontend/dist/index.html is missing: run `npm ci && npm run build` in frontend/");
    }
    let mut code = String::from("pub static ASSETS: &[(&str, &[u8])] = &[\n");
    for (rel, abs) in &files {
        writeln!(
            code,
            "    ({rel:?}, include_bytes!({:?})),",
            abs.display().to_string()
        )
        .expect("write");
    }
    code.push_str("];\n");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    fs::write(out.join("web_assets.rs"), code).expect("write web_assets.rs");
}
