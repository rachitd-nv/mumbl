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
    let build = match git(&["describe", "--tags", "--always", "--match", "v[0-9]*"]) {
        Some(described) if described.starts_with('v') => described,
        Some(commit) => format!("v{version} ({commit})"),
        // Source tarballs have no git: fall back to the crate version.
        None => format!("v{version}"),
    };
    println!("cargo:rustc-env=MUMBL_BUILD={build}");

    // Re-stamp when the checked-out commit or the tags change.
    let mut watched = vec![
        "HEAD".to_owned(),
        "packed-refs".to_owned(),
        "refs/tags".to_owned(),
    ];
    watched.extend(git(&["symbolic-ref", "-q", "HEAD"]));
    for name in watched {
        if let Some(path) = git(&["rev-parse", "--git-path", &name])
            && Path::new(&path).exists()
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }
}
