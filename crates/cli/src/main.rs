//! `dualbook`: the command-line tool, on the same engine and the same books as
//! the app. It prints each screen's view as JSON, adds wallets and syncs.

use std::path::PathBuf;
use std::process::ExitCode;

mod bridge;
mod holdout;
mod score;

use dualbook_engine::real::RealBooks;
use dualbook_engine::{Books, standin::StandIn};
use dualbook_types::{Basis, NewWallet, Presenting, ReportsRequest};

const USAGE: &str = "\
usage: dualbook [options] <command>

commands:
  view setup
  view ai
  view reports [ifrs|us-gaap] [functional|presentation]
  view close
  answer <tx> <answer> [reason]
                       answer an open question on the AI decisions screen
  review --by <name>   record, under the reviewer's own name, that they
                       reviewed the close pack as it stands now
  lock --by <name> (--reviewed-by <name> | --reviewed-alone)
                       lock the period once every close check passes, in the
                       name on Setup and of who reviewed the close pack (their
                       review of this pack recorded first) or the owner
                       alone: freezes its numbered journals in the
                       evidence file and writes the ERP-ready journal files,
                       the gas sub-ledgers, the control record, the manifest,
                       the close pack and the report pack to the close folder
  hand <input.json>    before the lock, enter the owner's journal by hand for
                       a transaction answered with no Lite rule (a
                       HandJournalInput: tx, reason, lines per basis of code,
                       debit, credit, coming to what it leaves in suspense);
                       no lines on either basis takes it out
  adjust <input.json>  after the lock, post an adjustment journal (an
                       AdjustmentInput: basis, date, reason, lines of code,
                       debit, credit), numbered on from the locked journals
  user <name>          the name decisions are recorded under
  export               write the report pack as one HTML file, in the books'
                       export folder
  journals [ifrs|us-gaap]   every journal line, as tab-separated text
  events               every transaction as the rules read it
  checks               each period-end price against Chainlink
  harvest <address>... development: each public wallet's transactions no
                       rule books, as JSON lines (use a scratch --books)
  classify [--helper <path>] <cases.jsonl>
                       development: each case in words and, with the
                       helper, the on-device model's verdict, as JSON lines
  holdout-score <labels.xlsx|labels.tsv> <verdicts.jsonl>
                [--selected <selected.jsonl>] [--seed <n>]
                [--cases <cases.jsonl> --wallets <wallets.tsv>]
                       report label agreement. Provide --selected to split
                       by wallet and evaluate automatic booking eligibility
  labelling-sheet <selected.jsonl> <out.xlsx> <wallets>
                       development: the holdout's labelling workbook
  wallet add <address> [label]
  wallet remove <address>
  sync                 fetch what the evidence file lacks, then recompute
  verify [--expect <seq>:<fingerprint>]
                       check the evidence file's chain of fingerprints; with
                       --expect, also that record <seq> (the lock's, as the
                       close screen gives it) still has that fingerprint
  bridge               development: serve the books to the screens in a browser

options:
  --books <folder>     the books (default: the app's own books)
  --etherscan-key-file <file>
                       read the Etherscan key from a file (it is never saved)
  --stand-in           use the stand-in engine's sample figures";

/// Where the app keeps its books, so the tool and the app share them.
pub fn default_books() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("app.dualbook.desktop")
        .join("books")
        .join("demo")
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut books_dir = default_books();
    let mut key = None;
    let mut stand_in = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--books" if i + 1 < args.len() => {
                books_dir = PathBuf::from(args.remove(i + 1));
                args.remove(i);
            }
            "--etherscan-key-file" if i + 1 < args.len() => {
                let file = args.remove(i + 1);
                args.remove(i);
                match std::fs::read_to_string(&file) {
                    Ok(text) => key = Some(text.trim().to_string()),
                    Err(e) => return fail(&format!("can't read {file}: {e}")),
                }
            }
            "--stand-in" => {
                stand_in = true;
                args.remove(i);
            }
            _ => i += 1,
        }
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

    // These commands bypass the Books trait and open the evidence file directly.
    if stand_in
        && matches!(
            args.first().copied(),
            Some("classify" | "harvest" | "events" | "journals" | "checks" | "verify" | "sync")
        )
    {
        return fail("This command requires real books. Remove --stand-in to continue.");
    }

    if let ["classify", rest @ ..] = args.as_slice() {
        let (helper, file) = match rest {
            [flag, path, file] if *flag == "--helper" => (Some(PathBuf::from(path)), file),
            [file] => (None, file),
            _ => return fail("classify [--helper <path>] <cases.jsonl>"),
        };
        let text = match std::fs::read_to_string(file) {
            Ok(t) => t,
            Err(e) => return fail(&format!("{file}: {e}")),
        };
        let mut cases = Vec::new();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let v: serde_json::Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(e) => return fail(&format!("{file}: {e}")),
            };
            let id = v["case"]
                .as_str()
                .or(v["tx"].as_str())
                .unwrap_or("")
                .to_string();
            match serde_json::from_value(v) {
                Ok(c) => cases.push((id, c)),
                Err(e) => return fail(&format!("{file}: {e}")),
            }
        }
        let real = match RealBooks::open(&books_dir, key) {
            Ok(b) => b,
            Err(e) => return fail(&e.message),
        };
        let total = cases.len();
        let mut done = 0;
        let result = real.classify(&cases, helper.as_deref(), &mut |v| {
            done += 1;
            eprint!("\r{done} of {total}   ");
            if let Ok(line) = serde_json::to_string(&v) {
                println!("{line}");
            }
        });
        eprintln!();
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail(&e.message),
        };
    }

    if let ["holdout-score", labels_path, verdicts_path, rest @ ..] = args.as_slice() {
        let mut seed = 20_261_130u64;
        let (mut cases, mut wallets, mut selected) = (None, None, None);
        let mut i = 0;
        while i + 1 < rest.len() {
            match rest[i] {
                "--seed" => seed = rest[i + 1].parse().unwrap_or(seed),
                "--cases" => cases = Some(rest[i + 1]),
                "--selected" => selected = Some(rest[i + 1].as_ref()),
                "--wallets" => wallets = Some(rest[i + 1]),
                other => return fail(&format!("holdout-score: unknown option {other}")),
            }
            i += 2;
        }
        if i != rest.len() || cases.is_some() != wallets.is_some() {
            return fail("Provide a value for each option and use --cases with --wallets.");
        }
        let labels = match score::labels(labels_path.as_ref()) {
            Ok(l) => l,
            Err(e) => return fail(&e),
        };
        let population = match (cases, wallets) {
            (Some(c), Some(w)) => match population(&books_dir, c, w) {
                Ok(p) => Some(p),
                Err(e) => return fail(&e),
            },
            _ => None,
        };
        return match score::score(
            &labels,
            verdicts_path.as_ref(),
            seed,
            population.as_ref(),
            selected,
        ) {
            Ok((report, _)) => {
                println!("{report}");
                ExitCode::SUCCESS
            }
            Err(e) => fail(&e),
        };
    }

    if let ["labelling-sheet", selected, out, wallets] = args.as_slice() {
        let wallets = wallets.parse().unwrap_or(0);
        return match holdout::sheet(selected.as_ref(), out.as_ref(), wallets) {
            Ok(n) => {
                eprintln!("{n} cases written to {out}");
                ExitCode::SUCCESS
            }
            Err(e) => fail(&e),
        };
    }

    if let ["harvest", addresses @ ..] = args.as_slice() {
        if addresses.is_empty() {
            return fail("harvest needs at least one address");
        }
        let real = match RealBooks::open(&books_dir, key) {
            Ok(b) => b,
            Err(e) => return fail(&e.message),
        };
        for a in addresses {
            match real.harvest(a, 400) {
                Ok(cases) => {
                    eprintln!("{a}: {} cases", cases.len());
                    for c in cases {
                        match serde_json::to_string(&c) {
                            Ok(line) => println!("{line}"),
                            Err(e) => return fail(&e.to_string()),
                        }
                    }
                }
                // One wallet failing (too busy, a source down) doesn't stop
                // the others.
                Err(e) => eprintln!("{a}: {}", e.message),
            }
        }
        return ExitCode::SUCCESS;
    }

    if args.as_slice() == ["sync"] {
        return sync(&books_dir, key);
    }

    if let ["journals", rest @ ..] | ["events", rest @ ..] | ["checks", rest @ ..] = args.as_slice()
    {
        let real = match RealBooks::open(&books_dir, key) {
            Ok(b) => b,
            Err(e) => return fail(&e.message),
        };
        if args[0] == "checks" {
            println!(
                "moment\tblock\ttoken\tokx_eur\tchainlink_eur\tgap\tpassed\tchainlink_updated\terror"
            );
            for c in real.price_checks() {
                println!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    c.t,
                    c.block,
                    c.token,
                    c.okx,
                    c.chainlink.map(|x| x.to_string()).unwrap_or_default(),
                    c.gap.map(|x| x.to_string()).unwrap_or_default(),
                    c.passed,
                    c.updated.map(|u| u.to_string()).unwrap_or_default(),
                    c.error.unwrap_or_default()
                );
            }
            return ExitCode::SUCCESS;
        }
        if args[0] == "events" {
            for e in real.events() {
                let legs: Vec<String> = e
                    .legs
                    .iter()
                    .map(|l| format!("{} {}", l.units, l.pool))
                    .collect();
                println!(
                    "{}\t{}\t{}\t{:?}\t{}\tfee {}",
                    e.block,
                    e.time,
                    e.tx.as_deref().unwrap_or("-"),
                    e.kind,
                    legs.join(", "),
                    e.fee
                );
            }
            return ExitCode::SUCCESS;
        }
        let basis = match rest.first().copied().unwrap_or("ifrs") {
            "ifrs" => Basis::Ifrs,
            "us-gaap" => Basis::UsGaap,
            other => return fail(&format!("unknown basis: {other}")),
        };
        println!("id\tdate\trule\tdriver\twhat\taccount\tamount\ttx");
        for j in real.journals(basis) {
            for l in &j.lines {
                println!(
                    "{}\t{}\t{}\t{:?}\t{}\t{:?}\t{}\t{}",
                    j.id,
                    j.date,
                    j.rule,
                    j.driver,
                    j.what,
                    l.account,
                    l.amount,
                    j.tx.as_deref().unwrap_or("")
                );
            }
        }
        return ExitCode::SUCCESS;
    }

    let mut books: Box<dyn Books> = if stand_in {
        Box::new(StandIn::new())
    } else {
        match RealBooks::open(&books_dir, key) {
            Ok(b) => Box::new(b),
            Err(e) => return fail(&e.message),
        }
    };

    // The desktop displays a banner alongside preview views. CLI consumers
    // receive only one JSON document and cannot see that banner.
    if !stand_in
        && matches!(
            args.as_slice(),
            ["view", "reports" | "ai" | "close", ..] | ["answer", ..]
        )
    {
        let setup = books.setup_view();
        if !setup.sample.is_empty() {
            if let Some(reason) = setup.sync.failed {
                eprintln!("dualbook: {reason}");
            }
            eprintln!(
                "dualbook: No computed books available. Run sync with wallet activity or use --stand-in for sample data."
            );
            return ExitCode::FAILURE;
        }
    }

    let json = match args.as_slice() {
        ["view", "setup"] => serde_json::to_string_pretty(&books.setup_view()),
        ["view", "ai"] => view_json(&books.ai_view(), stand_in),
        ["answer", tx, answer, reason @ ..] if reason.len() <= 1 => {
            match books.answer(dualbook_types::Answer {
                question: tx.to_string(),
                booked_as: answer.to_string(),
                reason: reason.first().map(|r| r.to_string()),
            }) {
                Ok(v) => view_json(&v, stand_in),
                Err(e) => return fail(&e.message),
            }
        }
        ["view", "close"] => view_json(&books.close_view(), stand_in),
        ["lock", rest @ ..] => {
            let mut sign = dualbook_types::LockSign::default();
            let mut i = 0;
            while i < rest.len() {
                match (rest[i], rest.get(i + 1)) {
                    ("--by", Some(n)) => {
                        sign.locked_by = n.to_string();
                        i += 2;
                    }
                    ("--reviewed-by", Some(n)) => {
                        sign.reviewed_by = Some(n.to_string());
                        i += 2;
                    }
                    ("--reviewed-alone", _) => {
                        sign.reviewed_alone = true;
                        i += 1;
                    }
                    (other, _) => return fail(&format!("lock: unknown option {other}")),
                }
            }
            match books.lock(sign) {
                Ok(v) => serde_json::to_string_pretty(&v),
                Err(e) => return fail(&e.message),
            }
        }
        ["review", "--by", name] => match books.review(name.to_string()) {
            Ok(v) => serde_json::to_string_pretty(&v),
            Err(e) => return fail(&e.message),
        },
        ["adjust", file] => {
            let input: dualbook_types::AdjustmentInput = match std::fs::read(file)
                .map_err(|e| e.to_string())
                .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()))
            {
                Ok(i) => i,
                Err(e) => return fail(&format!("adjust: {e}")),
            };
            match books.adjust(input) {
                Ok(v) => serde_json::to_string_pretty(&v),
                Err(e) => return fail(&e.message),
            }
        }
        ["hand", file] => {
            let input: dualbook_types::HandJournalInput = match std::fs::read(file)
                .map_err(|e| e.to_string())
                .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()))
            {
                Ok(i) => i,
                Err(e) => return fail(&format!("hand: {e}")),
            };
            match books.journal_by_hand(input) {
                Ok(v) => serde_json::to_string_pretty(&v),
                Err(e) => return fail(&e.message),
            }
        }
        ["user", name @ ..] if !name.is_empty() => match books.set_user_name(name.join(" ")) {
            Ok(v) => serde_json::to_string_pretty(&v.user_name),
            Err(e) => return fail(&e.message),
        },
        ["export"] => match books.export_report() {
            Ok(path) => serde_json::to_string_pretty(&serde_json::json!({ "report": path })),
            Err(e) => return fail(&e.message),
        },
        ["view", "reports", rest @ ..] if rest.len() <= 2 => {
            let basis = match rest.first().copied().unwrap_or("ifrs") {
                "ifrs" => Basis::Ifrs,
                "us-gaap" => Basis::UsGaap,
                other => return fail(&format!("unknown basis: {other}")),
            };
            let presenting = match rest.get(1).copied().unwrap_or("functional") {
                "functional" => Presenting::Functional,
                "presentation" => Presenting::Presentation,
                other => return fail(&format!("unknown currency choice: {other}")),
            };
            match books.reports_view(ReportsRequest { basis, presenting }) {
                Ok(view) => view_json(&view, stand_in),
                Err(e) => return fail(&e.message),
            }
        }
        ["wallet", "add", address, label @ ..] => {
            let wallet = NewWallet {
                address: address.to_string(),
                label: label.join(" "),
            };
            match books.add_wallet(wallet) {
                Ok(v) => serde_json::to_string_pretty(&v.wallets),
                Err(e) => return fail(&e.message),
            }
        }
        ["wallet", "remove", address] => match books.remove_wallet(address.to_string()) {
            Ok(v) => serde_json::to_string_pretty(&v.wallets),
            Err(e) => return fail(&e.message),
        },
        ["verify", rest @ ..] => {
            let expect = match rest {
                [] => None,
                ["--expect", e] => match e
                    .split_once(':')
                    .and_then(|(s, h)| Some((s.parse::<i64>().ok()?, h.to_string())))
                {
                    Some(x) => Some(x),
                    None => return fail("verify --expect takes <seq>:<fingerprint>"),
                },
                _ => return fail("verify takes only --expect <seq>:<fingerprint>"),
            };
            let path = books_dir.join(dualbook_engine::real::EVIDENCE_FILE);
            let ev = match dualbook_evidence::Evidence::open(&path) {
                Ok(e) => e,
                Err(e) => return fail(&e.to_string()),
            };
            return match ev.verify() {
                Ok(n) => {
                    if let Some((seq, hash)) = expect {
                        match ev.record_hash(seq) {
                            Ok(Some(h)) if h == hash => println!(
                                "The evidence file's chain holds: {n} records, none changed, and record {seq} is the one expected."
                            ),
                            Ok(Some(_)) => {
                                return fail(&format!(
                                    "Record {seq} isn't the one expected: the evidence file was rebuilt or changed."
                                ));
                            }
                            Ok(None) => {
                                return fail(&format!(
                                    "The evidence file has no record {seq}: it was cut short or rebuilt."
                                ));
                            }
                            Err(e) => return fail(&e.to_string()),
                        }
                    } else {
                        println!("The evidence file's chain holds: {n} records, none changed.");
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(&e.to_string()),
            };
        }
        ["bridge"] => {
            return match bridge::serve(books) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(&format!("bridge: {e}")),
            };
        }
        _ => return fail("unknown command"),
    };

    match json {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => fail(&e.to_string()),
    }
}

fn view_json(view: &impl serde::Serialize, stand_in: bool) -> serde_json::Result<String> {
    #[derive(serde::Serialize)]
    struct Preview<'a, T> {
        demo: bool,
        #[serde(flatten)]
        view: &'a T,
    }
    if stand_in {
        serde_json::to_string_pretty(&Preview { demo: true, view })
    } else {
        serde_json::to_string_pretty(view)
    }
}

fn sync(books_dir: &std::path::Path, key: Option<String>) -> ExitCode {
    let mut real = match RealBooks::open(books_dir, key) {
        Ok(b) => b,
        Err(e) => return fail(&e.message),
    };
    let mut last = String::new();
    let mut progress = |step: &str, done: u64, total: u64| {
        if step != last {
            eprintln!();
            last = step.to_string();
        }
        eprint!("\r{step}: {done} of {total}        ");
    };
    let result = real.sync_now(&mut progress);
    eprintln!();
    match result {
        Ok(()) => match serde_json::to_string_pretty(&real.setup_view().sync) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(e) => fail(&e.to_string()),
        },
        Err(e) => fail(&e.message),
    }
}

/// The sampled wallets' transactions (every list Etherscan returned for
/// them, as kept in the harvest's evidence file) and how many the rules
/// couldn't book (the harvest's cases).
fn population(
    books_dir: &std::path::Path,
    cases: &str,
    wallets: &str,
) -> Result<score::Population, String> {
    let ev =
        dualbook_evidence::Evidence::open(&books_dir.join(dualbook_engine::real::EVIDENCE_FILE))
            .map_err(|e| e.to_string())?;
    let harvested: Vec<String> = std::fs::read_to_string(wallets)
        .map_err(|e| e.to_string())?
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() >= 3 && f[2].ends_with(" cases")).then(|| f[0].to_string())
        })
        .collect();
    let mut transactions = 0;
    for w in &harvested {
        let mut hashes = std::collections::BTreeSet::new();
        for action in [
            "txlist",
            "txlistinternal",
            "tokentx",
            "tokennfttx",
            "token1155tx",
        ] {
            let prefix = format!("chainid=1&module=account&action={action}&address={w}&");
            for rec in ev
                .find(dualbook_evidence::Kind::Response, "etherscan", &prefix)
                .map_err(|e| e.to_string())?
            {
                let v: serde_json::Value = serde_json::from_slice(&rec.body).unwrap_or_default();
                for row in v["result"].as_array().into_iter().flatten() {
                    if let Some(h) = row["hash"].as_str() {
                        hashes.insert(h.to_ascii_lowercase());
                    }
                }
            }
        }
        transactions += hashes.len();
    }
    let set: std::collections::BTreeSet<&String> = harvested.iter().collect();
    let uncovered = std::fs::read_to_string(cases)
        .map_err(|e| e.to_string())?
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| {
            v["wallet"]
                .as_str()
                .is_some_and(|w| set.contains(&w.to_string()))
        })
        .count();
    Ok(score::Population {
        transactions,
        uncovered,
        wallets: harvested.len(),
    })
}

fn fail(message: &str) -> ExitCode {
    eprintln!("dualbook: {message}\n\n{USAGE}");
    ExitCode::FAILURE
}
