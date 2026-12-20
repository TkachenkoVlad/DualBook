//! Evidence-backed books for the desktop and command-line clients.
//!
//! One set of books is a folder holding its evidence file. The books are
//! rebuilt from the evidence file when opened, never from the network; a sync
//! runs in the background, fetches only what the evidence file lacks, and
//! swaps in the recomputed books when it finishes.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Days, Utc};
use dualbook_chain::fetch::check_etherscan_key;
use dualbook_chain::transport::Http;
use dualbook_chain::{EtherscanConfig, Fetcher, NodeConfig, abi, etherscan, node};
use dualbook_evidence::Evidence;
use dualbook_types::*;

use crate::Books;
use crate::standin::StandIn;

pub mod accounts;
pub mod ai;
pub mod books;
pub mod checks;
pub mod close;
pub mod compute;
pub mod currency;
pub mod days;
pub mod decide;
pub mod events;
pub mod hand;
pub mod harvest;
pub mod ledger;
pub mod measure;
pub mod notes;
pub mod prices;
pub mod reports;
pub mod rules;
pub mod settings;

use compute::{Computed, SyncRecordView, day_end};
use settings::{SyncRecord, WalletDecision};

pub const EVIDENCE_FILE: &str = "evidence.sqlite";

/// The parts still on sample figures once the books are drawn up: none
/// since milestone 4.
const SAMPLE: [Part; 0] = [];

/// Before the first sync with prices, the reports have nothing real to show.
const SAMPLE_UNTIL_BOOKED: [Part; 5] = [
    Part::Statements,
    Part::Bridge,
    Part::Judgments,
    Part::AiDecisions,
    Part::Close,
];

#[derive(Default)]
struct Shared {
    computed: Computed,
    view: SyncRecordView,
    last_sync: Option<DateTime<Utc>>,
    running: Option<SyncProgress>,
    failed: Option<String>,
    history: Option<Connection>,
    archive: Option<Connection>,
}

pub struct RealBooks {
    path: PathBuf,
    evidence: Evidence,
    key: Option<String>,
    node: NodeConfig,
    standin: StandIn,
    shared: Arc<Mutex<Shared>>,
    /// The lock being made, while its report pack is drawn up: the pack
    /// shows the period as locked before the lock's record is kept.
    pending_lock: Mutex<Option<close::LockRecord>>,
}

/// The AI decisions screen from the books: open questions first, then what
/// the AI or the user booked.
fn ai_view_of(
    b: &books::Booked,
    currency: &str,
    hand_records: &std::collections::BTreeMap<String, hand::HandRecord>,
) -> AiView {
    let rules = &*rules::RULES;
    // What a transaction leaves in suspense on each basis: what a journal by
    // hand must take.
    let held = |tx: &str| -> ByBasis<Money> {
        let on = |basis: Basis| Money {
            amount: b
                .books
                .as_ref()
                .and_then(|m| m.get(basis).unbooked.get(tx).copied())
                .unwrap_or_default(),
            currency: currency.to_string(),
        };
        ByBasis {
            ifrs: on(Basis::Ifrs),
            us_gaap: on(Basis::UsGaap),
        }
    };
    let runs = rules.prompt.runs;
    let flows = |c: &decide::AiCase, out: bool| -> Vec<Flow> {
        c.case
            .legs
            .iter()
            .filter(|g| g.amount.starts_with('-') == out)
            .filter(|g| {
                g.counterparty.as_deref() != Some("0x0000000000000000000000000000000000000000")
                    || !out
                    || c.case.review_only
            })
            .map(|g| {
                let text = g.amount.trim_start_matches('-');
                let decimals = text.split('.').nth(1).map(|d| d.len() as u8).unwrap_or(0);
                Flow {
                    token: g.symbol.chars().take(16).collect(),
                    contract: (g.token != rules::NATIVE).then(|| g.token.clone()),
                    units: Units::parse(text, decimals).unwrap_or_else(|| Units::zero(0)),
                }
            })
            .collect()
    };
    // What a booked case moved out of the books, on each basis, gas aside;
    // when nothing went out (a token with no price sold), what came in.
    let amount = |tx: &str, basis: Basis| -> Money {
        let side = |out: bool| -> rust_decimal::Decimal {
            b.books
                .as_ref()
                .map(|m| m.get(basis))
                .map(|m| {
                    m.journals
                        .iter()
                        .filter(|j| j.tx.as_deref() == Some(tx) && j.rule != "call 4")
                        .flat_map(|j| &j.lines)
                        .filter(|l| {
                            matches!(l.account, measure::Account::Holding(_))
                                && l.amount.is_sign_negative() == out
                        })
                        .map(|l| l.amount.abs())
                        .sum::<rust_decimal::Decimal>()
                })
                .unwrap_or_default()
        };
        let total = match side(true) {
            x if x.is_zero() => side(false),
            x => x,
        };
        Money {
            amount: total,
            currency: currency.to_string(),
        }
    };
    let tx_ref = |c: &decide::AiCase| TxRef {
        chain: "ethereum".into(),
        hash: c.case.tx.clone(),
        block: c.case.block,
        date: measure::date_of(c.case.time),
    };
    // What moved, in words: "0.18 aEthWETH for 404.51 USDT, through
    // AggregationRouterV5".
    let what = |c: &decide::AiCase| {
        let side = |out: bool| {
            c.case
                .legs
                .iter()
                .filter(|g| g.amount.starts_with('-') == out)
                .map(|g| {
                    let n: rust_decimal::Decimal =
                        g.amount.trim_start_matches('-').parse().unwrap_or_default();
                    format!(
                        "{} {}",
                        n.round_dp(4).normalize(),
                        g.symbol.chars().take(16).collect::<String>()
                    )
                })
                .collect::<Vec<_>>()
                .join(" and ")
        };
        let (out, inn) = (side(true), side(false));
        let through = c
            .facts
            .lines()
            .next()
            .and_then(|l| l.rsplit(" on ").next())
            .map(|t| {
                t.split(" (")
                    .next()
                    .unwrap_or(t)
                    .trim_end_matches('.')
                    .to_string()
            })
            .unwrap_or_default();
        let moved = match (out.is_empty(), inn.is_empty()) {
            (false, false) => format!("{out} for {inn}"),
            (false, true) => format!("{out} out, nothing back"),
            (true, false) => format!("{inn} in, nothing given"),
            (true, true) => "nothing moved".into(),
        };
        if through.is_empty() {
            moved
        } else {
            format!("{moved}, through {through}")
        }
    };
    let mut questions = Vec::new();
    let mut booked = Vec::new();
    let mut waiting = 0;
    let mut answered_open = 0;
    for c in &b.ai {
        let agreement = Agreement {
            agreed: c.verdict.as_ref().map(|v| v.agreement).unwrap_or(0),
            runs: c.verdict.as_ref().map(|v| v.runs).unwrap_or(runs),
        };
        if !c.case.review_only && c.verdict.is_none() && c.user.is_none() {
            waiting += 1;
        }
        match (&c.booked, &c.user) {
            (Some(a), _) => booked.push(Booking {
                id: c.case.tx.clone(),
                tx: tx_ref(c),
                what_happened: what(c),
                booked_as: ai::choice(rules, a),
                why: match &c.user {
                    Some(u) => u
                        .reason
                        .clone()
                        .unwrap_or_else(|| "Your answer: the AI's".into()),
                    None => "The AI's answer, with enough runs agreeing and the code check passed"
                        .into(),
                },
                decided_by: match &c.user {
                    Some(u) => DecidedBy::User {
                        reason: u.reason.clone(),
                        name: u.by.clone(),
                    },
                    None => DecidedBy::Ai {
                        agreement,
                        model: c
                            .verdict
                            .as_ref()
                            .map(|v| v.model.clone())
                            .unwrap_or_default(),
                    },
                },
                amount: ByBasis {
                    ifrs: amount(&c.case.tx, Basis::Ifrs),
                    us_gaap: amount(&c.case.tx, Basis::UsGaap),
                },
                open: false,
                in_suspense: None,
                by_hand: None,
            }),
            // Answered, but the books can't take it: open, as the close
            // calls it, held in suspense with the reason the close waits;
            // unless, for an answer with no Lite rule, the owner's journal
            // by hand books it.
            (None, Some(u)) => {
                let no_rule = rules
                    .answers
                    .iter()
                    .any(|r| r.id == u.answer && r.books != "rule");
                let cleared = hand::cleared(b, &c.case.tx);
                let record = hand_records.get(&c.case.tx).filter(|_| no_rule);
                if !cleared {
                    answered_open += 1;
                }
                let why = match (&u.reason, cleared, record) {
                    (_, true, Some(h)) => format!(
                        "Booked by hand by {}: {}",
                        h.by,
                        h.input.reason.trim_end().trim_end_matches('.')
                    ),
                    (Some(r), _, _) => format!("{}. {}", r.trim_end().trim_end_matches('.'), c.why),
                    (None, _, _) => c.why.clone(),
                };
                let why = match (cleared, record) {
                    (false, Some(_)) => format!(
                        "{why}. The journal by hand no longer takes what the transaction leaves in suspense, drawn up again: enter it again."
                    ),
                    (false, None) if no_rule => format!(
                        "{why}. Enter a journal by hand to book it: where what it leaves in suspense goes, with a reason."
                    ),
                    _ => why,
                };
                booked.push(Booking {
                    id: c.case.tx.clone(),
                    tx: tx_ref(c),
                    what_happened: what(c),
                    booked_as: ai::choice(rules, &u.answer),
                    why,
                    decided_by: DecidedBy::User {
                        reason: u.reason.clone(),
                        name: u.by.clone(),
                    },
                    amount: ByBasis {
                        ifrs: amount(&c.case.tx, Basis::Ifrs),
                        us_gaap: amount(&c.case.tx, Basis::UsGaap),
                    },
                    open: !cleared,
                    in_suspense: no_rule.then(|| held(&c.case.tx)),
                    by_hand: record.map(|h| h.view(cleared)),
                })
            }
            (None, None) => questions.push(Question {
                id: c.case.tx.clone(),
                tx: tx_ref(c),
                counterparty: c
                    .facts
                    .lines()
                    .next()
                    .and_then(|l| l.rsplit(" on ").next())
                    .or_else(|| c.facts.lines().next().and_then(|l| l.rsplit(" to ").next()))
                    .or(c.case.contract.as_deref())
                    .unwrap_or("a contract")
                    .trim_end_matches('.')
                    .to_string(),
                function: if c.case.function.starts_with("0x") || c.case.function.is_empty() {
                    "an unnamed function".into()
                } else {
                    c.case.function.split('(').next().unwrap_or("").to_string()
                },
                went_out: flows(c, true),
                came_back: flows(c, false),
                kind: c.verdict.as_ref().and_then(|v| v.kind.clone()),
                most_likely: c
                    .verdict
                    .as_ref()
                    .and_then(|v| v.answer.clone())
                    .filter(|a| a != "unsure"),
                agreement,
                why_asked: c.why.clone(),
                allowed: ai::choices(rules)
                    .into_iter()
                    .filter(|choice| !c.case.review_only || choice.id == "other")
                    .collect(),
            }),
        }
    }
    let model =
        b.ai.iter()
            .find_map(|c| c.verdict.as_ref().map(|v| v.model.clone()));
    let n = b.ai.len();
    let status = if n == 0 {
        "The rules booked every transaction: nothing for the AI.".to_string()
    } else {
        let open = questions.len() + answered_open;
        let mut s = format!(
            "{} the rules couldn't book: {} booked, {} open.",
            fmt_plural(n, "transaction"),
            booked.len() - answered_open,
            open
        );
        if answered_open > 0 {
            s.push_str(&format!(
                " {} answered, but the books can't take {}: held in suspense, the close waits.",
                if answered_open == 1 {
                    "1 is".to_string()
                } else {
                    format!("{answered_open} are")
                },
                if answered_open == 1 { "it" } else { "them" }
            ));
        }
        let by_hand = booked
            .iter()
            .filter(|k| k.by_hand.as_ref().is_some_and(|h| h.in_force))
            .count();
        if by_hand > 0 {
            s.push_str(&format!(
                " {} booked by the owner's journal by hand.",
                if by_hand == 1 {
                    "1 is".to_string()
                } else {
                    format!("{by_hand} are")
                }
            ));
        }
        if waiting > 0 {
            s.push_str(&format!(
                " {waiting} not asked yet: the next sync asks the on-device AI."
            ));
        }
        s
    };
    AiView {
        bar: bar_sentence(rules),
        model,
        status,
        questions,
        booked,
        hand_accounts: hand::accounts(rules)
            .into_iter()
            .map(|(code, (name, _))| AccountCode { code, name })
            .collect(),
    }
}

/// When the AI books on its own, in one sentence: the answers whose bar the
/// blind test set, each with its agreement.
fn bar_sentence(rules: &rules::Rules) -> String {
    let runs = rules.prompt.runs;
    let alone: Vec<String> = rules
        .answers
        .iter()
        .filter(|a| rules.bar(&a.id) <= runs)
        .map(|a| {
            let what = match a.id.as_str() {
                "swap" => "swaps".to_string(),
                "deposit" => "deposits".to_string(),
                "withdrawal" => "withdrawals".to_string(),
                other => other.replace('_', " "),
            };
            format!("{what} when {} of {runs} runs agree", rules.bar(&a.id))
                + &rules
                    .tested_model(&a.id)
                    .map(|m| format!(" on the model the bar was measured on ({m})"))
                    .unwrap_or_default()
        })
        .collect();
    if alone.is_empty() {
        "Nothing is booked by the AI alone: the blind test found no answer it gets right often enough. Every decision is listed in the close pack.".into()
    } else {
        format!(
            "Without asking, the AI books {}, each only if the code check passes; with any other model, and about everything else, it asks. Every AI decision is listed in the close pack.",
            alone.join("; ")
        )
    }
}

fn fmt_plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// Where the AI helper is: `DUALBOOK_AI_HELPER`, or beside the app or the
/// tool (in the app bundle's Resources, or the build's helpers folder).
pub fn ai_helper_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("DUALBOOK_AI_HELPER") {
        return Some(PathBuf::from(p));
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [
        dir.join("dualbook-classifier"),
        dir.join("../Resources/dualbook-classifier"),
        dir.join("../helpers/dualbook-classifier"),
    ]
    .into_iter()
    .find(|p| p.exists())
}

fn user_error(e: impl std::fmt::Display) -> UserError {
    UserError::new(e.to_string())
}

impl RealBooks {
    /// Opens (or starts) the books in `dir` and rebuilds them from the
    /// evidence file alone.
    pub fn open(dir: &Path, etherscan_key: Option<String>) -> Result<Self, UserError> {
        std::fs::create_dir_all(dir).map_err(|e| {
            UserError::new(format!(
                "Can't create the books folder {}: {e}",
                dir.display()
            ))
        })?;
        let path = dir.join(EVIDENCE_FILE);
        let evidence = Evidence::open(&path).map_err(user_error)?;
        let company = settings::company(&evidence).map_err(user_error)?;
        days::set_zone(&company.cutoff_time_zone).map_err(UserError::new)?;
        currency::set(&company.functional_currency).map_err(UserError::new)?;
        let books = Self {
            path,
            evidence,
            key: etherscan_key.filter(|k| !k.trim().is_empty()),
            node: NodeConfig::drpc_public(),
            standin: StandIn::new(),
            shared: Arc::new(Mutex::new(Shared::default())),
            pending_lock: Mutex::new(None),
        };
        books.rebuild();
        Ok(books)
    }

    pub fn evidence_path(&self) -> &Path {
        &self.path
    }

    /// The journals on one basis, for the command-line tool.
    pub fn journals(&self, basis: Basis) -> Vec<measure::Journal> {
        let s = self.shared();
        s.computed
            .booked
            .as_ref()
            .and_then(|b| b.books.as_ref())
            .map(|m| m.get(basis).journals.clone())
            .unwrap_or_default()
    }

    /// Every event as the rules read it, for the command-line tool.
    pub fn events(&self) -> Vec<events::Event> {
        let s = self.shared();
        s.computed
            .booked
            .as_ref()
            .map(|b| b.events.clone())
            .unwrap_or_default()
    }

    /// Stage 3 groundwork: the transactions of a public wallet that no rule
    /// books, with the facts the AI would see. Reads through the network up
    /// to the latest finalized block, keeping every answer as evidence in
    /// these books' file (use a scratch folder, not the company's books).
    pub fn harvest(&self, address: &str, max_txs: usize) -> Result<Vec<harvest::Case>, UserError> {
        if self.key.is_none() {
            return Err(UserError::new("Harvesting needs the Etherscan key."));
        }
        let mut f = self.fetcher()?;
        let (to_block, _) = node::finalized(&mut f).map_err(user_error)?;
        harvest::harvest(&mut f, &rules::RULES, address, to_block, max_txs).map_err(user_error)
    }

    /// Stage 3: each case in words and, with the helper, the model's verdict.
    /// Contract names and address kinds are read through the network and
    /// kept as evidence in these books' file.
    pub fn classify(
        &self,
        cases: &[(String, harvest::Case)],
        helper: Option<&Path>,
        each: &mut dyn FnMut(ai::Verdict),
    ) -> Result<(), UserError> {
        let rules = &*rules::RULES;
        let mut f = self.fetcher()?;
        let mut h = match helper {
            Some(p) => Some(ai::Helper::start(p).map_err(UserError::new)?),
            None => None,
        };
        let mut names = ai::Names::new(&mut f);
        for (id, case) in cases {
            let moved = ai::Moved::of(rules, case);
            if case.review_only {
                let mut abstain = ai::tally(rules, id, "", &moved, &serde_json::Value::Null);
                abstain.facts = case.why.clone();
                each(abstain);
                continue;
            }
            let d = ai::describe(&mut names, rules, case).map_err(user_error)?;
            let mut verdict = match h.as_mut() {
                Some(h) => h
                    .ask(rules, id, &d.for_model, &moved)
                    .map_err(UserError::new)?,
                None => ai::tally(rules, id, &d.for_model, &moved, &serde_json::Value::Null),
            };
            verdict.facts = d.facts;
            each(verdict);
        }
        Ok(())
    }

    /// The Chainlink cross-check of every reporting-date price.
    pub fn price_checks(&self) -> Vec<checks::PriceCheck> {
        let s = self.shared();
        s.computed
            .booked
            .as_ref()
            .map(|b| b.checks.clone())
            .unwrap_or_default()
    }

    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Recomputes from the evidence file only.
    fn rebuild(&self) {
        let result = (|| -> Result<_, String> {
            let ev = Evidence::open(&self.path).map_err(|e| e.to_string())?;
            let wallets = settings::wallets(&ev).map_err(|e| e.to_string())?;
            let syncs = settings::syncs(&ev).map_err(|e| e.to_string())?;
            let company = settings::company(&ev).map_err(|e| e.to_string())?;
            days::set_zone(&company.cutoff_time_zone)?;
            currency::set(&company.functional_currency)?;
            let last = syncs.last().map(|s| s.finished_at);
            let mut f =
                Fetcher::new(ev, Box::new(Http::default()), None, self.node.clone()).offline();
            let (c, v) = compute::compute(
                &mut f,
                &wallets,
                &syncs,
                &company.presentation_currency,
                None,
                &mut |_, _, _| {},
            )
            .map_err(|e| e.to_string())?;
            Ok((c, v, last))
        })();
        let mut s = self.shared();
        match result {
            Ok((c, v, last)) => {
                s.failed = c
                    .book_error
                    .as_ref()
                    .map(|e| format!("The books couldn't be drawn up from the evidence file: {e}"));
                s.computed = c;
                s.view = v;
                s.last_sync = last;
                // Both sources answered at the last sync.
                if last.is_some() {
                    s.history = Some(Connection::Connected);
                    s.archive = Some(Connection::Connected);
                }
            }
            Err(e) => {
                s.failed = Some(format!(
                    "The books couldn't be rebuilt from the evidence file: {e}"
                ))
            }
        }
    }

    /// Runs a whole sync on this thread, for the command-line tool.
    pub fn sync_now(&mut self, progress: &mut dyn FnMut(&str, u64, u64)) -> Result<(), UserError> {
        let out = run_sync(&self.path, self.key.clone(), self.node.clone(), progress);
        finish_sync(&self.shared, out).map_err(UserError::new)
    }

    /// The period's lock, once it is locked (or the one being made). A lock
    /// record that can't be read counts as a lock, as does an evidence file
    /// that can't be read.
    fn lock_found(&self) -> Option<close::Found> {
        let pending = self
            .pending_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(record) = pending {
            return Some(close::Found::Locked {
                record: Box::new(record),
                seq: 0,
                hash: String::new(),
            });
        }
        let period = settings::period();
        match close::locks(&self.evidence) {
            Ok(mut l) => l.remove(&close::lock_key(&period)),
            Err(_) => Some(close::Found::Unreadable {
                year: period.end.format("%Y").to_string(),
            }),
        }
    }

    /// Refuses a change to anything that feeds the books once a period is
    /// locked: syncs, wallets, answers and company settings.
    fn refuse_if_locked(&self) -> Result<(), UserError> {
        match close::frozen_by(&self.evidence) {
            Some(why) => Err(UserError::new(why)),
            None => Ok(()),
        }
    }

    /// The sync's state, for the close checks.
    fn sync_state(&self) -> close::SyncState {
        let s = self.shared();
        close::SyncState {
            running: s.running.is_some(),
            // A failed sync, not books that couldn't be drawn up (those
            // fail the other checks).
            failed: s.failed.clone().filter(|_| s.computed.book_error.is_none()),
        }
    }

    /// Where the lock writes its files: the close folder next to the
    /// evidence file, by year.
    fn lock_dir(&self, period: &Period) -> PathBuf {
        self.path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
            .join("close")
            .join(period.end.format("%Y").to_string())
    }

    fn functional_currency(&self) -> String {
        settings::company(&self.evidence)
            .map(|c| c.functional_currency)
            .unwrap_or_else(|_| "EUR".into())
    }

    fn fetcher(&self) -> Result<Fetcher, UserError> {
        let ev = Evidence::open(&self.path).map_err(user_error)?;
        Ok(Fetcher::new(
            ev,
            Box::new(Http::default()),
            self.key.clone().map(EtherscanConfig::mainnet),
            self.node.clone(),
        ))
    }

    fn roll_forward_range(&self, view: SyncRecordView) -> RollForwardRange {
        let p = settings::period();
        let period_end = day_end(p.end);
        match view.as_of.or(view.to_time) {
            Some(t) => RollForwardRange {
                from: p.start,
                to: if t >= period_end {
                    p.end
                } else {
                    days::date_of(t)
                },
                to_block: view.to_block,
                period_over: t >= period_end,
            },
            None => RollForwardRange {
                from: p.start,
                to: p.end,
                to_block: None,
                period_over: false,
            },
        }
    }
}

/// Puts a finished sync's books in place, or records why it failed and which
/// source failed.
fn finish_sync(
    shared: &Mutex<Shared>,
    out: Result<(Computed, SyncRecordView), String>,
) -> Result<(), String> {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.running = None;
    match out {
        Ok((c, v)) => {
            s.failed = c
                .book_error
                .as_ref()
                .map(|e| format!("The units are synced, but the books couldn't be drawn up: {e}"));
            s.computed = c;
            s.view = v;
            s.last_sync = Some(Utc::now());
            s.history = Some(Connection::Connected);
            s.archive = Some(Connection::Connected);
            Ok(())
        }
        Err(e) => {
            let failing = Some(Connection::Failing { reason: e.clone() });
            if e.starts_with("Etherscan") || e.contains("Etherscan key") {
                s.history = failing;
            } else if e.starts_with("Archive node") || e.starts_with("Receipt") {
                s.archive = failing;
            }
            s.failed = Some(e.clone());
            Err(e)
        }
    }
}

/// A sync: the latest finalized block (or the period-end block once the
/// period is over), each wallet's new history, then the books recomputed.
fn run_sync(
    path: &Path,
    key: Option<String>,
    node_cfg: NodeConfig,
    progress: &mut dyn FnMut(&str, u64, u64),
) -> Result<(Computed, SyncRecordView), String> {
    let ev = Evidence::open(path).map_err(|e| e.to_string())?;
    let wallets = settings::wallets(&ev).map_err(|e| e.to_string())?;
    if wallets.is_empty() {
        return Err("Add a wallet first.".into());
    }
    if key.is_none() {
        return Err("No Etherscan key is saved. Enter it on the Setup screen.".into());
    }
    let mut syncs = settings::syncs(&ev).map_err(|e| e.to_string())?;
    let company = settings::company(&ev).map_err(|e| e.to_string())?;
    days::set_zone(&company.cutoff_time_zone)?;
    currency::set(&company.functional_currency)?;
    let mut f = Fetcher::new(
        ev,
        Box::new(Http::default()),
        key.map(EtherscanConfig::mainnet),
        node_cfg,
    );
    let e = |x: dualbook_chain::FetchError| x.message;
    progress("Finding the latest finalized block", 0, 1);
    let (fin_block, fin_time) = node::finalized(&mut f).map_err(e)?;
    let p = settings::period();
    let end_ts = day_end(p.end);
    let start_ts = day_end(p.start - Days::new(1));
    // Up to the period's last block once the period is over; while it is
    // open, up to the last block of the last full day in the cut-off zone,
    // so that the books' date, that day's rate and the day's computed
    // interest agree. The next block's time shows the block is the last.
    let cut = if end_ts < fin_time {
        end_ts
    } else {
        day_end(days::date_of(fin_time) - Days::new(1))
    };
    let to_block = etherscan::block_at(&mut f, cut).map_err(e)?;
    let to_time = node::block_time(&mut f, to_block).map_err(e)?;
    let next_time = if to_block < fin_block {
        Some(node::block_time(&mut f, to_block + 1).map_err(e)?)
    } else {
        None
    };
    let before = if start_ts < to_time {
        Some(etherscan::block_at(&mut f, start_ts).map_err(e)?)
    } else {
        None
    };
    let coverage =
        compute::fetch_history(&mut f, &wallets, &syncs, to_block, progress).map_err(e)?;
    let mut record = SyncRecord {
        finished_at: Utc::now(),
        to_block,
        to_time,
        before_period_block: before,
        coverage,
        next_time,
    };
    syncs.push(record.clone());
    // The on-device AI, when its helper is on this Mac: it classifies what
    // the rules can't book. Without it the cases wait for a sync that has it.
    let mut helper = ai_helper_path().and_then(|p| ai::Helper::start(&p).ok());
    let out = compute::compute(
        &mut f,
        &wallets,
        &syncs,
        &company.presentation_currency,
        helper.as_mut(),
        progress,
    )
    .map_err(e)?;
    record.finished_at = Utc::now();
    settings::add_sync(&f.evidence, &record).map_err(|x| x.to_string())?;
    Ok(out)
}

impl Books for RealBooks {
    fn setup_view(&self) -> SetupView {
        let company =
            settings::company(&self.evidence).unwrap_or_else(|_| settings::demo_company());
        let choices = settings::choices(&company);
        let euro_books = company.functional_currency == "EUR";
        let wallets = settings::wallets(&self.evidence).unwrap_or_default();
        let records = self.evidence.count().unwrap_or(0);
        let user_name = settings::user_name(&self.evidence);
        let locked = close::frozen_by(&self.evidence);
        let s = self.shared();
        SetupView {
            sample: if s.computed.booked.is_some() {
                SAMPLE.to_vec()
            } else {
                SAMPLE_UNTIL_BOOKED.to_vec()
            },
            company,
            period: settings::period(),
            wallets,
            sources: Sources {
                history: Source {
                    name: "Etherscan API V2".into(),
                    key: if self.key.is_some() {
                        KeyState::Saved
                    } else {
                        KeyState::Missing
                    },
                    connection: s.history.clone().unwrap_or(Connection::NotSet),
                },
                archive: Source {
                    name: "dRPC public archive node".into(),
                    key: KeyState::NotNeeded,
                    connection: s.archive.clone().unwrap_or(Connection::NotSet),
                },
                prices: if euro_books {
                    "OKX one-minute candles, cross-checked with Chainlink at reporting dates; ECB reference rates for the presentation currency"
                } else {
                    "Coinbase one-minute candles (USDC from Bitstamp, stETH from OKX), cross-checked with Chainlink at reporting dates; ECB reference rates for the presentation currency"
                }
                .into(),
            },
            sync: SyncStatus {
                last_sync: s.last_sync,
                to_block: s.view.to_block,
                transactions: s.computed.transactions,
                prices: s
                    .computed
                    .booked
                    .as_ref()
                    .map(|b| b.prices.used)
                    .unwrap_or(0),
                evidence_records: records,
                running: s.running.clone().map(|mut p| {
                    p.waiting = dualbook_chain::waiting();
                    p
                }),
                failed: s.failed.clone(),
            },
            choices,
            user_name,
            locked,
        }
    }

    fn sync(&mut self) -> Result<SetupView, UserError> {
        self.refuse_if_locked()?;
        {
            let mut s = self.shared();
            if s.running.is_some() {
                return Err(UserError::new("A sync is already running."));
            }
            s.running = Some(SyncProgress {
                step: "Starting".into(),
                done: 0,
                total: 1,
                waiting: None,
            });
            s.failed = None;
        }
        let (path, key, node_cfg, shared) = (
            self.path.clone(),
            self.key.clone(),
            self.node.clone(),
            Arc::clone(&self.shared),
        );
        std::thread::spawn(move || {
            let progress_shared = Arc::clone(&shared);
            let mut progress = move |step: &str, done: u64, total: u64| {
                let mut s = progress_shared.lock().unwrap_or_else(|p| p.into_inner());
                s.running = Some(SyncProgress {
                    step: step.to_string(),
                    done,
                    total,
                    waiting: None,
                });
            };
            let out = run_sync(&path, key, node_cfg, &mut progress);
            let _ = finish_sync(&shared, out);
        });
        Ok(self.setup_view())
    }

    fn add_wallet(&mut self, wallet: NewWallet) -> Result<SetupView, UserError> {
        self.refuse_if_locked()?;
        let address = abi::address(&wallet.address).ok_or_else(|| {
            UserError::new("That isn't an Ethereum address: it should be 0x and 40 hex characters.")
        })?;
        let existing = settings::wallets(&self.evidence).map_err(user_error)?;
        if existing.iter().any(|w| w.address == address) {
            return Err(UserError::new("That wallet is already in the books."));
        }
        let label = match wallet.label.trim() {
            "" => format!("Wallet {}", existing.len() + 1),
            l => l.to_string(),
        };
        let mut f = self.fetcher()?;
        let (block, _) = node::finalized(&mut f).map_err(user_error)?;
        let code = node::code(&mut f, &address, block).map_err(user_error)?;
        // An EIP-7702 delegation (code 0xef0100...) is still an ordinary address.
        let kind = if code == "0x" || code.starts_with("0xef0100") {
            WalletKind::Ordinary
        } else {
            match node::uint_call(&mut f, &address, &abi::call("getThreshold()", &[]), block)
                .map_err(user_error)?
            {
                Some(n) if n > 0u32.into() => WalletKind::Safe,
                _ => {
                    return Err(UserError::new(
                        "That address is a contract that isn't a Safe. The Lite version reads ordinary wallets and Safes.",
                    ));
                }
            }
        };
        settings::add_wallet_decision(
            &self.evidence,
            &WalletDecision::Add {
                address,
                label,
                kind,
                checked_at_block: block,
                by: settings::user_name(&self.evidence),
            },
        )
        .map_err(user_error)?;
        Ok(self.setup_view())
    }

    fn remove_wallet(&mut self, address: String) -> Result<SetupView, UserError> {
        self.refuse_if_locked()?;
        let address = address.to_ascii_lowercase();
        let existing = settings::wallets(&self.evidence).map_err(user_error)?;
        if !existing.iter().any(|w| w.address == address) {
            return Err(UserError::new("That wallet isn't in the books."));
        }
        let by = settings::user_name(&self.evidence);
        settings::add_wallet_decision(&self.evidence, &WalletDecision::Remove { address, by })
            .map_err(user_error)?;
        self.rebuild();
        Ok(self.setup_view())
    }

    fn set_etherscan_key(&mut self, key: String) -> Result<SetupView, UserError> {
        let key = key.trim().to_string();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(UserError::new(
                "An Etherscan key is letters and digits only.",
            ));
        }
        let cfg = EtherscanConfig::mainnet(key.clone());
        check_etherscan_key(&Http::default(), &cfg)
            .map_err(|m| UserError::new(format!("Etherscan refused the key: {m}")))?;
        self.key = Some(key);
        {
            let mut s = self.shared();
            s.history = Some(Connection::Connected);
            // A sync that stopped for want of a key no longer applies.
            if s.failed
                .as_deref()
                .is_some_and(|f| f.contains("No Etherscan key"))
            {
                s.failed = None;
            }
        }
        Ok(self.setup_view())
    }

    fn set_company(&mut self, edit: CompanyEdit) -> Result<SetupView, UserError> {
        // Once a period is locked, nothing that feeds its books changes: a
        // later change of the books currency would apply only from its date,
        // and the Lite version books no period after the locked one.
        self.refuse_if_locked()?;
        let before = settings::company(&self.evidence).map_err(user_error)?;
        let data = edit.functional_currency.trim().to_ascii_uppercase()
            != before.functional_currency
            || edit.presentation_currency.trim().to_ascii_uppercase()
                != before.presentation_currency
            || edit.cutoff_time_zone.trim() != before.cutoff_time_zone;
        if data && self.shared().running.is_some() {
            return Err(UserError::new(
                "A sync is running: change the currency or time zone once it has finished.",
            ));
        }
        let by = settings::user_name(&self.evidence);
        let (c, changed) =
            settings::edit_company(&self.evidence, &edit, by.as_deref()).map_err(UserError::new)?;
        if changed.data {
            days::set_zone(&c.cutoff_time_zone).map_err(UserError::new)?;
            currency::set(&c.functional_currency).map_err(UserError::new)?;
            // New dates or rates are needed: a sync reads them and draws the
            // books up again. Without a wallet or a key there is nothing to
            // read, so the books are drawn up from what is kept.
            let wallets = settings::wallets(&self.evidence).map_err(user_error)?;
            if !wallets.is_empty() && self.key.is_some() {
                return self.sync();
            }
            self.rebuild();
        }
        Ok(self.setup_view())
    }

    fn set_user_name(&mut self, name: String) -> Result<SetupView, UserError> {
        settings::set_user_name(&self.evidence, &name).map_err(UserError::new)?;
        Ok(self.setup_view())
    }

    fn ai_view(&self) -> AiView {
        let s = self.shared();
        match &s.computed.booked {
            Some(b) => ai_view_of(
                b,
                &self.functional_currency(),
                &hand::records(&self.evidence),
            ),
            None => self.standin.ai_view(),
        }
    }

    fn answer(&mut self, answer: Answer) -> Result<AiView, UserError> {
        let rules = &*rules::RULES;
        if self.refuse_if_locked().is_err() {
            return Err(UserError::new(
                "The period is locked, so its answers can't change. An error found after the lock is corrected with an adjustment journal on the Close screen.",
            ));
        }
        if self.shared().computed.booked.is_none() {
            return self.standin.answer(answer);
        }
        let (tx, likely) = {
            let s = self.shared();
            let Some(b) = &s.computed.booked else {
                return Err(UserError::new("The books aren't drawn up yet."));
            };
            let Some(c) =
                b.ai.iter()
                    .find(|c| c.case.tx == answer.question && c.booked.is_none())
            else {
                return Err(UserError::new("There's no open question with that ID."));
            };
            if c.case.review_only && answer.booked_as != "other" {
                return Err(UserError::new(c.case.why.clone()));
            }
            (
                c.case.tx.clone(),
                c.verdict
                    .as_ref()
                    .and_then(|v| v.answer.clone())
                    .filter(|a| a != "unsure"),
            )
        };
        if !rules.answers.iter().any(|a| a.id == answer.booked_as) {
            return Err(UserError::new("That answer isn't on the rules' list."));
        }
        let reason = answer
            .reason
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty());
        if likely.as_deref() != Some(answer.booked_as.as_str()) && reason.is_none() {
            return Err(UserError::new(match likely {
                Some(l) => format!(
                    "Write a reason: your answer differs from the AI's ({}).",
                    ai::choice(rules, &l).label
                ),
                None => "Write a reason: it's kept with the decision.".into(),
            }));
        }
        let body = serde_json::to_vec(&decide::UserAnswer {
            answer: answer.booked_as,
            reason,
            by: settings::user_name(&self.evidence),
        })
        .map_err(user_error)?;
        self.evidence
            .add(
                dualbook_evidence::Kind::Decision,
                decide::USER_SOURCE,
                &decide::answer_key(&tx),
                &body,
            )
            .map_err(user_error)?;
        self.rebuild();
        Ok(self.ai_view())
    }

    fn journal_by_hand(&mut self, input: HandJournalInput) -> Result<AiView, UserError> {
        if self.refuse_if_locked().is_err() {
            return Err(UserError::new(
                "The period is locked, so no journal by hand can be entered. An error found after the lock is corrected with an adjustment journal on the Close screen.",
            ));
        }
        let Some(by) = settings::user_name(&self.evidence) else {
            return Err(UserError::new(
                "Type your name on the Setup screen first: the journal is recorded under it.",
            ));
        };
        let rules = &*rules::RULES;
        let currency = self.functional_currency();
        let checked = {
            let s = self.shared();
            let Some(b) = &s.computed.booked else {
                return Err(UserError::new("The books aren't drawn up yet: sync first."));
            };
            let answered =
                b.ai.iter()
                    .find(|c| c.case.tx == input.tx && c.booked.is_none());
            let Some(u) = answered.and_then(|c| c.user.as_ref()) else {
                return Err(UserError::new(
                    "A journal by hand is for a transaction answered on AI decisions that the Lite version has no rule for; this one isn't.",
                ));
            };
            let Some(r) = rules.answers.iter().find(|r| r.id == u.answer) else {
                return Err(UserError::new(
                    "That transaction's answer isn't on the rules' list.",
                ));
            };
            if r.books == "rule" {
                return Err(UserError::new(format!(
                    "{} has a rule in the Lite version: answer again if the code check refused it, rather than book it by hand.",
                    r.label
                )));
            }
            let held = |basis: Basis| {
                b.books
                    .as_ref()
                    .and_then(|m| m.get(basis).unbooked.get(&input.tx).copied())
                    .unwrap_or_default()
            };
            let held = ByBasis {
                ifrs: held(Basis::Ifrs),
                us_gaap: held(Basis::UsGaap),
            };
            hand::check(rules, &input, &held, &currency).map_err(UserError::new)?
        };
        let record = hand::HandRecord {
            input: checked,
            by,
            at: Utc::now(),
        };
        let body = serde_json::to_vec(&record).map_err(user_error)?;
        self.evidence
            .add(
                dualbook_evidence::Kind::Decision,
                settings::USER,
                &hand::key(&record.input.tx),
                &body,
            )
            .map_err(user_error)?;
        self.rebuild();
        Ok(self.ai_view())
    }

    fn reports_view(&self, request: ReportsRequest) -> Result<ReportsView, UserError> {
        let mut v = self.standin.reports_view(request)?;
        let s = self.shared();
        let period = settings::period();
        if let Some(b) = &s.computed.booked {
            let rules = &*rules::RULES;
            let company =
                settings::company(&self.evidence).unwrap_or_else(|_| settings::demo_company());
            let built = reports::statements(rules, b, request.basis, request.presenting, &period)
                .ok_or_else(|| UserError::new("The books have no journals yet."))?;
            v.statements = built.statements;
            v.bridge = reports::bridge(rules, b, request.presenting, &period)
                .ok_or_else(|| UserError::new("The books have no journals yet."))?;
            v.judgments = reports::judgments(rules, b, request.presenting);
            v.open_items = reports::open_items(rules, b);
            v.price_check = reports::price_check(rules, b);
            v.currency = match request.presenting {
                Presenting::Functional => company.functional_currency.clone(),
                Presenting::Presentation => company.presentation_currency.clone(),
            };
            v.rates_note = reports::rates_note(b, request.presenting, &company.functional_currency);
            let dust = b
                .books
                .as_ref()
                .map(|m| {
                    m.ifrs
                        .dust_times
                        .iter()
                        .filter(|t| **t > b.opening && **t <= b.as_of)
                        .count() as u32
                })
                .unwrap_or(0);
            // The notes in the currency the statements are shown in: the
            // presentation currency translates every amount (IAS 21.38-39).
            v.notes = if v.currency == company.functional_currency {
                notes::notes(
                    rules,
                    b,
                    request.basis,
                    &company,
                    &company.functional_currency,
                    dust,
                )
            } else {
                notes::notes(
                    rules,
                    &notes::translated(rules, b),
                    request.basis,
                    &company,
                    &v.currency,
                    dust,
                )
            };
            v.trial_balance = b.books.as_ref().map(|m| {
                accounts::trial_balance(
                    rules,
                    m.get(request.basis),
                    b.opening,
                    b.as_of,
                    &company.functional_currency,
                    days::date_of(b.as_of),
                )
            });
        }
        v.period = period;
        v.roll_forward_range = self.roll_forward_range(s.view);
        v.roll_forward = s.computed.rows.clone();
        v.scam_list = ScamList {
            tokens: s.computed.scam.len() as u32,
            note: "Unsolicited tokens with no price: units only, no value; listed, never blocks the close".into(),
            items: s.computed.scam.clone(),
        };
        Ok(v)
    }

    fn close_view(&self) -> CloseView {
        let currency = self.functional_currency();
        let company =
            settings::company(&self.evidence).unwrap_or_else(|_| settings::demo_company());
        let found = self.lock_found();
        let sync = self.sync_state();
        let period = settings::period();
        let s = self.shared();
        let rules = &*rules::RULES;
        let Some(b) = &s.computed.booked else {
            // The books can't be drawn up (such as an adjustment record this
            // version can't read): every check fails with why, and a lock
            // found stays in force.
            let Some(err) = &s.computed.book_error else {
                return self.standin.close_view();
            };
            let lock = match found {
                None => LockState::Open,
                Some(_) => LockState::Unreadable {
                    detail: format!(
                        "{} is locked, but the books can't be drawn up, so nothing that feeds them can change: {err}",
                        period.end.format("%Y")
                    ),
                },
            };
            return CloseView {
                checks: close::checks(rules, &s.computed, &[], &period, &sync, &company),
                period,
                lock,
                reviews: Vec::new(),
            };
        };
        let ai = ai_view_of(b, &currency, &hand::records(&self.evidence));
        let questions: Vec<String> = ai.questions.iter().map(|q| q.id.clone()).collect();
        // The reviewers' marks, each saying whether it is of the close pack
        // as it stands now.
        let reviews = if found.is_none() {
            let now = dualbook_evidence::sha256_hex(
                close::close_pack_text(rules, &s.computed, &ai.booked, &currency).as_bytes(),
            );
            close::review_records(&self.evidence, &period)
                .into_iter()
                .map(|r| PackReview {
                    current: r.close_pack_sha256 == now,
                    by: r.by,
                    at: r.at,
                })
                .collect()
        } else {
            Vec::new()
        };
        let lock = match found {
            None => LockState::Open,
            Some(close::Found::Unreadable { year }) => LockState::Unreadable {
                detail: format!(
                    "{year} is locked, but its lock record can't be read by this version, so nothing that feeds the books can change."
                ),
            },
            Some(close::Found::Locked {
                record: r,
                seq,
                hash,
            }) => {
                let accounts = b
                    .books
                    .as_ref()
                    .map(|m| {
                        let mut all = close::account_codes(rules, &m.ifrs);
                        all.extend(close::account_codes(rules, &m.us_gaap));
                        all.into_iter()
                            .map(|(code, (name, _))| AccountCode { code, name })
                            .collect()
                    })
                    .unwrap_or_default();
                // Readable here: one that isn't stops the books above.
                let adjustments = close::adjustment_records(&self.evidence, &period)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|a| Adjustment {
                        numbers: a.numbers,
                        date: a.input.date,
                        reason: a.input.reason,
                        by: a.by,
                        at: a.at,
                        lines: a.input.lines,
                        currency: r.manifest.currency.clone(),
                    })
                    .collect();
                let still_matches = close::still_matches(rules, &s.computed, &r);
                let rows = |journals: &[close::FrozenJournal]| {
                    close::locked_movements(journals)
                        .into_iter()
                        .map(|((code, name), x)| TrialBalanceRow {
                            code,
                            name,
                            debit: x.max(rust_decimal::Decimal::ZERO),
                            credit: (-x).max(rust_decimal::Decimal::ZERO),
                        })
                        .collect()
                };
                let locked_movements = (still_matches == Some(false)).then(|| ByBasis {
                    ifrs: rows(&r.journals.ifrs),
                    us_gaap: rows(&r.journals.us_gaap),
                });
                LockState::Locked(Box::new(LockedPeriod {
                    at: r.manifest.locked_at,
                    manifest_fingerprint: r.manifest_fingerprint.clone(),
                    journal_file: Some(self.lock_dir(&period).display().to_string()),
                    control: close::control_record(&r),
                    close_pack: r.manifest.close_pack.clone(),
                    still_matches,
                    locked_by: r.manifest.locked_by.clone(),
                    reviewed: r.manifest.reviewed(),
                    evidence_record: (seq > 0).then_some((seq, hash)),
                    adjustments,
                    accounts,
                    locked_movements,
                }))
            }
        };
        CloseView {
            checks: close::checks(rules, &s.computed, &questions, &period, &sync, &company),
            period,
            lock,
            reviews,
        }
    }

    fn review(&mut self, by: String) -> Result<CloseView, UserError> {
        let period = settings::period();
        if self.lock_found().is_some() {
            return Err(UserError::new(format!(
                "{} is locked: its close pack was reviewed before the lock.",
                period.end.format("%Y")
            )));
        }
        let by = by.split_whitespace().collect::<Vec<_>>().join(" ");
        if by.is_empty() {
            return Err(UserError::new(
                "Type your name: the review is recorded under it.",
            ));
        }
        if by.chars().count() > 80 {
            return Err(UserError::new("A name is at most 80 characters."));
        }
        let currency = self.functional_currency();
        let sha = {
            let s = self.shared();
            let Some(b) = &s.computed.booked else {
                return Err(UserError::new("The books aren't drawn up yet: sync first."));
            };
            let ai = ai_view_of(b, &currency, &hand::records(&self.evidence));
            dualbook_evidence::sha256_hex(
                close::close_pack_text(&rules::RULES, &s.computed, &ai.booked, &currency)
                    .as_bytes(),
            )
        };
        let record = close::ReviewRecord {
            by,
            close_pack_sha256: sha,
            at: Utc::now(),
        };
        let body = serde_json::to_vec(&record).map_err(user_error)?;
        self.evidence
            .add(
                dualbook_evidence::Kind::Decision,
                settings::USER,
                &close::review_key(&period),
                &body,
            )
            .map_err(user_error)?;
        Ok(self.close_view())
    }

    fn lock(&mut self, sign: LockSign) -> Result<CloseView, UserError> {
        let period = settings::period();
        let year = period.end.format("%Y").to_string();
        match self.lock_found() {
            Some(close::Found::Locked { .. }) => {
                return Err(UserError::new(format!("{year} is already locked.")));
            }
            Some(close::Found::Unreadable { .. }) => {
                return Err(UserError::new(format!(
                    "{year} is already locked (its lock record can't be read by this version)."
                )));
            }
            None => {}
        }
        let company = settings::company(&self.evidence).map_err(user_error)?;
        let user_name = settings::user_name(&self.evidence);
        let reviews = close::review_records(&self.evidence, &period);
        let sync = self.sync_state();
        let (seq, head) = self
            .evidence
            .head()
            .map_err(user_error)?
            .unwrap_or((0, String::new()));
        let lock = {
            let s = self.shared();
            let Some(b) = &s.computed.booked else {
                return Err(UserError::new("The books aren't drawn up yet: sync first."));
            };
            let ai = ai_view_of(
                b,
                &company.functional_currency,
                &hand::records(&self.evidence),
            );
            let questions: Vec<String> = ai.questions.iter().map(|q| q.id.clone()).collect();
            close::build_lock(close::LockInput {
                rules: &rules::RULES,
                computed: &s.computed,
                questions: &questions,
                period: &period,
                sync: &sync,
                company: &company,
                sign: &sign,
                user_name: user_name.as_deref(),
                reviews: &reviews,
                booked: &ai.booked,
                evidence_seq: seq,
                evidence_head: &head,
                now: Utc::now(),
            })
            .map_err(UserError::new)?
        };
        let mut record = lock.record;
        // The report pack as locked: drawn up with the lock in place, so it
        // shows the period as locked; its print goes in the lock's record.
        *self.pending_lock.lock().unwrap_or_else(|p| p.into_inner()) = Some(record.clone());
        let html = crate::export::report_html(self, Utc::now());
        *self.pending_lock.lock().unwrap_or_else(|p| p.into_inner()) = None;
        let html = html?;
        let report_name = format!("report-{year}.html");
        record.files.push(close::FileRef {
            file: report_name.clone(),
            sha256: dualbook_evidence::sha256_hex(html.as_bytes()),
        });
        let control = close::control_file(&record).map_err(UserError::new)?;
        // The files first: if writing them fails, nothing is locked.
        let dir = self.lock_dir(&period);
        std::fs::create_dir_all(&dir).map_err(user_error)?;
        for (name, text) in lock.files.iter().chain(
            [
                (report_name, html),
                (format!("control-{year}.json"), control),
            ]
            .iter(),
        ) {
            std::fs::write(dir.join(name), text).map_err(user_error)?;
        }
        let body = serde_json::to_vec(&record).map_err(user_error)?;
        self.evidence
            .add(
                dualbook_evidence::Kind::Decision,
                settings::USER,
                &close::lock_key(&period),
                &body,
            )
            .map_err(user_error)?;
        Ok(self.close_view())
    }

    fn adjust(&mut self, input: AdjustmentInput) -> Result<CloseView, UserError> {
        let period = settings::period();
        let year: i32 = period.end.format("%Y").to_string().parse().unwrap_or(0);
        let record = match self.lock_found() {
            Some(close::Found::Locked { record, seq, .. }) if seq > 0 => *record,
            Some(_) => {
                return Err(UserError::new(
                    "The lock record can't be read by this version, so no adjustment can be numbered on from it.",
                ));
            }
            None => {
                return Err(UserError::new(
                    "Adjustments are for after the lock. Before it, answer the question or fix the setting instead.",
                ));
            }
        };
        let Some(by) = settings::user_name(&self.evidence) else {
            return Err(UserError::new(
                "Type your name on the Setup screen first: the adjustment is recorded under it.",
            ));
        };
        let rules = &*rules::RULES;
        let (checked, numbers) = {
            let s = self.shared();
            let books = s
                .computed
                .booked
                .as_ref()
                .and_then(|b| b.books.as_ref())
                .ok_or_else(|| UserError::new("The books aren't drawn up."))?;
            let checked =
                close::check_adjustment(rules, &input, &period, books).map_err(UserError::new)?;
            let before =
                close::adjustment_records(&self.evidence, &period).map_err(UserError::new)?;
            let numbers = close::next_numbers(&record, &before, checked.basis);
            (checked, numbers)
        };
        let adj = close::AdjustmentRecord {
            input: checked,
            by,
            at: Utc::now(),
            numbers,
        };
        let body = serde_json::to_vec(&adj).map_err(user_error)?;
        self.evidence
            .add(
                dualbook_evidence::Kind::Decision,
                settings::USER,
                &close::adjustment_key(&period),
                &body,
            )
            .map_err(user_error)?;
        self.rebuild();
        // The adjustment files, next to the locked journals: every
        // adjustment so far, numbered on from the lock, with their control.
        let company = settings::company(&self.evidence).map_err(user_error)?;
        let dir = self.lock_dir(&period);
        std::fs::create_dir_all(&dir).map_err(user_error)?;
        let mut controls = Vec::new();
        {
            let s = self.shared();
            if let Some(books) = s.computed.booked.as_ref().and_then(|b| b.books.as_ref()) {
                for (basis, m, name) in [
                    (
                        Basis::Ifrs,
                        &books.ifrs,
                        format!("adjustments-ifrs-{year}.csv"),
                    ),
                    (
                        Basis::UsGaap,
                        &books.us_gaap,
                        format!("adjustments-us-gaap-{year}.csv"),
                    ),
                ] {
                    let (frozen, text) = close::adjustment_file(rules, &company, basis, m, year);
                    if frozen.is_empty() {
                        continue;
                    }
                    controls.push(close::file_control(&name, &frozen, &text));
                    std::fs::write(dir.join(&name), text).map_err(user_error)?;
                }
            }
        }
        let control = serde_json::to_string_pretty(&serde_json::json!({
            "locked_manifest_fingerprint": record.manifest_fingerprint,
            "adjustments": controls,
        }))
        .map_err(user_error)?;
        std::fs::write(
            dir.join(format!("adjustments-control-{year}.json")),
            control,
        )
        .map_err(user_error)?;
        Ok(self.close_view())
    }

    fn export_report(&self) -> Result<String, UserError> {
        if self.shared().computed.booked.is_none() {
            return Err(UserError::new("The books aren't drawn up yet: sync first."));
        }
        let period = settings::period();
        let dir = self
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
            .join("export");
        std::fs::create_dir_all(&dir).map_err(user_error)?;
        let file = dir.join(format!("report-{}.html", period.end.format("%Y")));
        let html = crate::export::report_html(self, Utc::now())?;
        std::fs::write(&file, html).map_err(user_error)?;
        Ok(file.display().to_string())
    }
}
