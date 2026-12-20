//! Exercise the CLI with a disposable evidence file and no network calls.
use dualbook_engine::real::{EVIDENCE_FILE, settings};
use dualbook_evidence::Evidence;
use dualbook_types::WalletKind;
use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Output};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("dualbook-cli-{name}-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_dualbook"))
            .arg("--books")
            .arg(&self.0)
            .args(args)
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert!(out.status.success(), "{:?}", out);
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn empty_books_do_not_return_sample_equity_or_passing_checks() {
    let books = Scratch::new("empty");
    assert_eq!(
        books.json(&["view", "setup"])["wallets"],
        serde_json::json!([])
    );
    for args in [
        &["view", "reports"][..],
        &["view", "reports", "us-gaap", "presentation"],
        &["view", "close"],
        &["view", "ai"],
        &["answer", "q-1", "deposit"],
    ] {
        let out = books.run(args);
        assert!(!out.status.success(), "{args:?} returned simulated data");
        assert!(out.stdout.is_empty(), "{args:?}");
        let error = String::from_utf8(out.stderr).unwrap();
        assert!(
            error.contains("sync") && error.contains("--stand-in"),
            "{error}"
        );
    }
}

#[test]
fn adding_a_wallet_does_not_make_sample_reports_real() {
    let books = Scratch::new("unsynced");
    {
        let evidence = Evidence::open(&books.0.join(EVIDENCE_FILE)).unwrap();
        settings::add_wallet_decision(
            &evidence,
            &settings::WalletDecision::Add {
                address: "0x1111111111111111111111111111111111111111".into(),
                label: "Test".into(),
                kind: WalletKind::Ordinary,
                checked_at_block: 1,
                by: None,
            },
        )
        .unwrap();
    }
    assert_eq!(
        books.json(&["view", "setup"])["wallets"][0]["label"],
        "Test"
    );
    for args in [
        &["view", "reports", "ifrs"][..],
        &["view", "close"],
        &["export"],
        &["lock", "--by", "Reviewer", "--reviewed-alone"],
    ] {
        let out = books.run(args);
        assert!(!out.status.success() && out.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn explicit_demo_still_previews_the_published_example() {
    let books = Scratch::new("demo");
    let report = books.json(&["--stand-in", "view", "reports", "ifrs"]);
    assert_eq!(report["demo"], true);
    assert_eq!(report["bridge"]["ifrs_equity"], "121510");
    assert_eq!(report["bridge"]["us_gaap_equity"], "139560");
    let close = books.json(&["--stand-in", "view", "close"]);
    assert_eq!(close["demo"], true);
    assert_eq!(books.json(&["--stand-in", "view", "ai"])["demo"], true);
    assert!(
        close["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["status"]["status"] == "fail")
    );
    assert!(!books.0.join(EVIDENCE_FILE).exists());
}

#[test]
fn demo_commands_never_open_real_evidence() {
    let books = Scratch::new("isolated");
    for command in [
        "events", "journals", "checks", "verify", "sync", "harvest", "classify",
    ] {
        let result = books.run(&["--stand-in", command]);
        assert!(!result.status.success(), "{command}");
        assert!(result.stdout.is_empty());
        assert!(!books.0.join(EVIDENCE_FILE).exists());
    }
}
