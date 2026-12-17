//! The WebRTC stack builds without C: no `cc` or `cmake` build step and no `*-sys` crate
//! other than `libc` anywhere in denrei-rtc's dependency tree, on the Mac and on iOS
//! (docs/adr/0012-webrtc-with-str0m.md).

use std::process::Command;

fn packages(target: &str) -> Vec<String> {
    let out = Command::new(env!("CARGO"))
        .args([
            "tree",
            "--package",
            "denrei-rtc",
            "--edges",
            "normal,build",
            "--prefix",
            "none",
            "--format",
            "{p}",
            "--target",
            target,
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo tree runs");
    assert!(
        out.status.success(),
        "cargo tree failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .map(str::to_owned)
        .collect()
}

#[test]
fn no_c_in_the_dependency_tree() {
    for target in [
        "aarch64-apple-darwin",
        "aarch64-apple-ios",
        "aarch64-apple-ios-sim",
    ] {
        let pkgs = packages(target);
        assert!(pkgs.iter().any(|p| p == "str0m"), "{target}: {pkgs:?}");
        let c: Vec<&String> = pkgs
            .iter()
            .filter(|p| *p == "cc" || *p == "cmake" || (p.ends_with("-sys") && *p != "libc"))
            .collect();
        assert!(c.is_empty(), "{target}: C in the tree: {c:?}");
    }
}
