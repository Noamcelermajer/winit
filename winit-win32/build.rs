//! Only for `src/dead_key_check.rs`: makes instrumented copies of `keyboard_layout.rs` before and
//! after the fix. The only change is that `ToUnicodeEx` is imported from the check.

use std::path::Path;
use std::process::Command;
use std::{env, fs};

/// The commit that the fix is based on.
const BASE: &str = "f786fb28c6d60e4f189971676629fa0f2d5b0861";

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=src/keyboard_layout.rs");

    let git = Command::new("git")
        .args(["show", &format!("{BASE}:winit-win32/src/keyboard_layout.rs")])
        .output()
        .expect("failed to run git");
    assert!(git.status.success(), "{}", String::from_utf8_lossy(&git.stderr));
    let old = String::from_utf8(git.stdout).unwrap();
    let fixed = fs::read_to_string("src/keyboard_layout.rs").unwrap();

    // Make sure that these really are the two versions.
    assert!(!old.contains("TO_UNICODE_KEEP_STATE"));
    assert!(fixed.contains("TO_UNICODE_KEEP_STATE"));

    let out_dir = env::var("OUT_DIR").unwrap();
    for (name, source) in [("old.rs", old), ("fixed.rs", fixed)] {
        let source = source.replace("\r\n", "\n");
        let import = " ToUnicodeEx,\n";
        assert_eq!(source.matches(import).count(), 1);
        let source = source.replace(import, "\n");
        let source = format!("use crate::dead_key_check::probe::ToUnicodeEx;\n{source}");
        fs::write(Path::new(&out_dir).join(name), source).unwrap();
    }
}
