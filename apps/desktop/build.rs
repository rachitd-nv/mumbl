//! Stamps the build with its git position so Settings shows exactly which
//! build is running: `v0.6.0` on a release tag, `v0.6.0-3-g6376b65` three
//! commits after it, or `v0.5.3 (6376b65)` before any tag exists.
use std::{path::Path, process::Command};

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !text.is_empty()).then_some(text)
}

fn main() {
    let version = env!("CARGO_PKG_VERSION");
    let Some(described) = git(&["describe", "--tags", "--always", "--match", "v[0-9]*"]) else {
        // No git (source tarball, missing binary, safe.directory refusal): use
        // the crate version and re-check every build, so the stamp recovers
        // once git works again. The watched path never exists.
        println!("cargo:rustc-env=MUMBL_BUILD=v{version}");
        println!("cargo:rerun-if-changed=.git-unavailable-recheck");
        return;
    };
    let build = if described.starts_with('v') {
        described
    } else {
        format!("v{version} ({described})")
    };
    println!("cargo:rustc-env=MUMBL_BUILD={build}");

    // Re-stamp when the checked-out commit or the tags change. Whole ref
    // folders are watched because git may pack a branch's loose ref away.
    for name in ["HEAD", "packed-refs", "refs/heads", "refs/tags"] {
        if let Some(path) = git(&["rev-parse", "--git-path", name])
            && Path::new(&path).exists()
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }
}
