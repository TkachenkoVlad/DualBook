use std::process::Command;

/// Runs a command and returns its trimmed output, if it succeeded.
fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    // The commit the engine was built from, for the lock's manifest: "+"
    // when built with uncommitted changes, "unknown" outside a checkout.
    let commit = run("git", &["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let dirty = run("git", &["status", "--porcelain"]).is_some_and(|s| !s.is_empty());
    println!(
        "cargo:rustc-env=DUALBOOK_ENGINE_BUILD=commit {commit}{}",
        if dirty { "+" } else { "" }
    );
    for path in ["../../.git/HEAD", "../../.git/index", "src", "../../rules"] {
        println!("cargo:rerun-if-changed={path}");
    }
}
