use std::process::Command;

/// Runs a command and returns its trimmed output, if it succeeded.
fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    // Which build this is, for the window title: the commit it was built
    // from, "+" when built with uncommitted changes, and the date.
    let commit = run("git", &["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let dirty = run("git", &["status", "--porcelain"]).is_some_and(|s| !s.is_empty());
    let date = run("date", &["+%Y-%m-%d"]).unwrap_or_default();
    println!(
        "cargo:rustc-env=DUALBOOK_BUILD=build {commit}{}, {date}",
        if dirty { "+" } else { "" }
    );
    // Rebuilt whenever the code, the rules, the screens or the commit change.
    for path in [
        "../../.git/HEAD",
        "../../.git/index",
        "../../crates",
        "../../rules",
        "../ui/src",
        "../ui/index.html",
        "../ui/styles.css",
        "src",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    // A working WASM module can still leave an entirely unstyled window.
    // Check Trunk's actual output before Tauri embeds the page.
    if !tauri_build::is_dev() {
        println!("cargo:rerun-if-changed=../ui/dist/index.html");
        let page = std::fs::read_to_string("../ui/dist/index.html")
            .expect("Build the frontend with Trunk before packaging DualBook");
        let css = std::fs::read_to_string("../ui/styles.css").expect("Read DualBook stylesheet");
        assert!(
            !css.trim().is_empty() && page.contains(css.trim()),
            "DualBook's stylesheet is missing or stale. Rebuild the frontend with inline CSS."
        );
    }
    tauri_build::build()
}
