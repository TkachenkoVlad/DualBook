//! The close: the checks that must all pass before the lock, the lock in
//! the names of who locked and who reviewed, and the adjustments posted
//! after it.
//!
//! The journals the lock posts are the period's, per basis, in the order the
//! engine booked them (time, then position in the block): the order the
//! gap-free numbers follow. The checks read the same set, so what is checked
//! is what is posted. Adjustments after the lock are numbered on from the
//! last locked number and go to their own ERP file; the locked journals stay
//! as they were.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use dualbook_evidence::{Evidence, Kind};
use dualbook_types::{Basis, Check, CheckId, CheckStatus, Company, Screen};
use rust_decimal::Decimal;

use super::books::Booked;
use super::compute::{Computed, EMPTIED_NOTE, day_end};
use super::measure::{Account, Driver, GasTx, HAND_RULE, Journal, Measured, round2};
use super::reports;
use super::rules::Rules;
use dualbook_types::{Period, Tie};

/// The rule name an adjustment journal carries.
pub const ADJUSTMENT_RULE: &str = "adjustment";

pub fn is_adjustment(j: &Journal) -> bool {
    j.rule == ADJUSTMENT_RULE
}

/// The journals the lock posts on one basis: those dated in the period, up to
/// the moment the books are drawn up to; adjustments after the lock aren't.
pub fn postable<'a>(m: &'a Measured, b: &Booked) -> Vec<&'a Journal> {
    m.journals
        .iter()
        .filter(|j| j.time > b.opening && j.time <= b.as_of && !is_adjustment(j))
        .collect()
}

/// The adjustments posted after the lock, in their order.
pub fn adjustments(m: &Measured) -> Vec<&Journal> {
    m.journals.iter().filter(|j| is_adjustment(j)).collect()
}

/// Account balances (debit positive) from every journal up to `upto`: the
/// trial balance at that moment.
pub fn trial_balance(m: &Measured, upto: i64) -> BTreeMap<Account, Decimal> {
    let mut out: BTreeMap<Account, Decimal> = BTreeMap::new();
    for j in m.journals.iter().filter(|j| j.time <= upto) {
        for l in &j.lines {
            *out.entry(l.account.clone()).or_default() += l.amount;
        }
    }
    out.retain(|_, v| !v.is_zero());
    out
}

fn pass(id: CheckId, label: &str) -> Check {
    Check {
        id,
        label: label.into(),
        status: CheckStatus::Pass,
    }
}

fn fail(id: CheckId, label: &str, detail: String, go_to: Option<Screen>) -> Check {
    Check {
        id,
        label: label.into(),
        status: CheckStatus::Fail { detail, go_to },
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// The sync's state, which the books alone don't show.
#[derive(Clone, Debug, Default)]
pub struct SyncState {
    pub running: bool,
    /// Why the last sync stopped, if it failed.
    pub failed: Option<String>,
}

pub const ENDED: &str = "The period is over and the books reach its end";
pub const WALLETS: &str = "Every wallet is read to the period end, and the last sync finished";
pub const PRICES: &str = "Every price found";
pub const TIE: &str = "Every token ties to its on-chain balance";
/// Who answered, for an answer given before names were kept:
/// not "you", which would name whoever reads it.
pub const UNNAMED: &str = "a person, name not recorded";
pub const CURRENCY: &str = "The books currency is recorded, with why";
pub const OPEN: &str = "No open questions or events without a rule";
pub const SUSPENSE: &str = "Nothing left in suspense, on both bases";
pub const BALANCE: &str = "Each journal balances";
pub const UNIQUE: &str = "Each journal ID appears once";
pub const TOTALS: &str =
    "The ERP files add up to the trial balance and the statements, on both bases";

/// Every close check, in the order the close screen shows them.
/// `questions` are the transactions whose AI question still waits for an
/// answer; their events are open items too, so they count once.
pub fn checks(
    rules: &Rules,
    c: &Computed,
    questions: &[String],
    period: &Period,
    sync: &SyncState,
    company: &Company,
) -> Vec<Check> {
    let open_questions = questions.len();
    // The books currency and why: a fact the notes and the manifest state,
    // so no year is locked without it.
    let currency = if company.functional_reason.trim().is_empty() {
        fail(
            CheckId::CurrencyRecorded,
            CURRENCY,
            format!(
                "Say on Setup why the books are kept in {}: what the company earns, spends and is funded in (IAS 21.9-12; ASC 830-10-55-3 to 55-5)",
                company.functional_currency
            ),
            Some(Screen::Setup),
        )
    } else {
        pass(CheckId::CurrencyRecorded, CURRENCY)
    };
    let Some(b) = &c.booked else {
        let why = c
            .book_error
            .clone()
            .unwrap_or_else(|| "The books aren't drawn up yet: sync first.".into());
        let all = [
            (CheckId::PeriodEnded, ENDED),
            (CheckId::WalletsComplete, WALLETS),
            (CheckId::PricesComplete, PRICES),
            (CheckId::TokensTie, TIE),
            (CheckId::NoOpenItems, OPEN),
            (CheckId::SuspenseNil, SUSPENSE),
            (CheckId::JournalsBalance, BALANCE),
            (CheckId::IdsUnique, UNIQUE),
            (CheckId::TotalsMatchTrialBalance, TOTALS),
        ];
        let mut out: Vec<Check> = all
            .into_iter()
            .map(|(id, label)| fail(id, label, why.clone(), Some(Screen::Setup)))
            .collect();
        out.insert(4, currency);
        return out;
    };
    let mut out = Vec::new();

    // 1. The period is over and the books are drawn up to its last second:
    // the sync read the period's last block, and the next one is after it.
    let end = day_end(period.end);
    out.push(if b.as_of >= end {
        pass(CheckId::PeriodEnded, ENDED)
    } else {
        let reached = super::days::date_of(b.as_of).to_string();
        fail(
            CheckId::PeriodEnded,
            ENDED,
            format!(
                "The books reach {reached}; the period ends {}. Sync after the period end.",
                period.end
            ),
            Some(Screen::Setup),
        )
    });

    // 2. Every wallet in the books is read up to the last sync's block, and
    // no sync is running or has failed since: otherwise a wallet's history
    // could be missing without a word.
    let mut parts = Vec::new();
    if !c.not_synced.is_empty() {
        let short = |a: &String| {
            format!(
                "{}…{}",
                &a[..6.min(a.len())],
                &a[a.len().saturating_sub(4)..]
            )
        };
        parts.push(format!(
            "{} not read to the last sync's block ({})",
            plural(c.not_synced.len(), "wallet is", "wallets are"),
            c.not_synced
                .iter()
                .map(short)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if sync.running {
        parts.push("a sync is running".into());
    }
    if let Some(f) = &sync.failed {
        parts.push(format!(
            "the last sync failed ({})",
            f.trim_end_matches('.')
        ));
    }
    out.push(if parts.is_empty() {
        pass(CheckId::WalletsComplete, WALLETS)
    } else {
        fail(
            CheckId::WalletsComplete,
            WALLETS,
            format!("{}: sync again", parts.join("; ")),
            Some(Screen::Setup),
        )
    });

    // A token with no price that the company emptied on-chain while the
    // books show less than nothing, on the rules' list: listed in the
    // roll-forward and the close pack, never blocks.
    let emptied = |r: &&dualbook_types::RollForwardRow| r.note.as_deref() == Some(EMPTIED_NOTE);
    // A token with no price, or an NFT, still held at the end.
    let held_unpriced = c
        .rows
        .iter()
        .filter(|r| {
            r.contract
                .as_deref()
                .is_some_and(|a| rules.token(a).is_none())
        })
        .filter(|r| !emptied(r) && r.closing.raw != "0")
        .count();

    // 3. Every price the books need was found, and nothing is held that has
    // no price.
    let measured_missing = b
        .books
        .as_ref()
        .map(|m| {
            m.ifrs
                .missing_prices
                .len()
                .max(m.us_gaap.missing_prices.len())
        })
        .unwrap_or(0);
    let missing = (b.prices.missing as usize).max(measured_missing);
    out.push(if missing == 0 && held_unpriced == 0 {
        pass(CheckId::PricesComplete, PRICES)
    } else {
        let mut parts = Vec::new();
        if missing > 0 {
            parts.push(format!("{} missing", plural(missing, "price", "prices")));
        }
        if held_unpriced > 0 {
            parts.push(format!(
                "{} held at the end with no price",
                plural(held_unpriced, "token", "tokens")
            ));
        }
        fail(
            CheckId::PricesComplete,
            PRICES,
            parts.join("; "),
            Some(Screen::Reports),
        )
    });

    // 4. Every token ties to the chain, and every computed day agrees with
    // the protocol's own rate.
    let differs = c
        .rows
        .iter()
        .filter(|r| r.tie != Tie::Ties && !emptied(r))
        .count();
    let rate_days: u32 = c
        .rows
        .iter()
        .filter_map(|r| r.rate_check.as_ref())
        .map(|k| k.failed)
        .sum();
    out.push(if differs == 0 && rate_days == 0 {
        pass(CheckId::TokensTie, TIE)
    } else {
        let mut parts = Vec::new();
        if differs > 0 {
            parts.push(format!(
                "{} {} tie",
                plural(differs, "token", "tokens"),
                if differs == 1 { "doesn't" } else { "don't" }
            ));
        }
        if rate_days > 0 {
            parts.push(format!(
                "{} against the protocol's rate",
                plural(rate_days as usize, "day fails", "days fail")
            ));
        }
        fail(
            CheckId::TokensTie,
            TIE,
            parts.join("; "),
            Some(Screen::Reports),
        )
    });

    out.push(currency);

    // 5. Nothing waits: no AI question, no event without a rule, no open item.
    let items = reports::open_items(rules, b)
        .iter()
        .filter(|o| o.tx.as_ref().is_none_or(|t| !questions.contains(&t.hash)))
        .count();
    // Of those, the ones answered that the books can't take: an answer with
    // no rule in the Lite version (a liquidity pool, a bridge) waits for the
    // owner's journal by hand; one that journal books isn't open.
    let answered: Vec<&super::decide::AiCase> =
        b.ai.iter()
            .filter(|a| a.booked.is_none() && a.user.is_some())
            .filter(|a| !super::hand::cleared(b, &a.case.tx))
            .collect();
    let mut no_rule: BTreeMap<String, usize> = BTreeMap::new();
    let mut refused = 0;
    for a in &answered {
        let id = a
            .user
            .as_ref()
            .map(|u| u.answer.as_str())
            .unwrap_or_default();
        match rules.answers.iter().find(|r| r.id == id) {
            Some(r) if r.books != "rule" => *no_rule.entry(r.label.clone()).or_default() += 1,
            _ => refused += 1,
        }
    }
    out.push(if items == 0 && open_questions == 0 {
        pass(CheckId::NoOpenItems, OPEN)
    } else {
        let mut parts = Vec::new();
        if open_questions > 0 {
            parts.push(plural(open_questions, "open question", "open questions"));
        }
        if items > 0 {
            parts.push(plural(items, "open item", "open items"));
        }
        let mut detail = parts.join(", ");
        if !no_rule.is_empty() {
            let n: usize = no_rule.values().sum();
            let what = if no_rule.len() == 1 {
                let label = no_rule.keys().next().cloned().unwrap_or_default();
                format!("answered as {label}, which the Lite version has no rule for")
            } else {
                format!(
                    "answered with no rule in the Lite version ({})",
                    no_rule
                        .iter()
                        .map(|(label, k)| format!("{k} as {label}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            detail.push_str(&format!(
                ". {} {what}: enter a journal by hand for {} on AI decisions, with a reason; it is listed in the close pack",
                if n == 1 { "1 is".to_string() } else { format!("{n} are") },
                if n == 1 { "it" } else { "each" }
            ));
        }
        if refused > 0 {
            detail.push_str(&format!(
                ". {} answered, but the code check refused the answer: see why on AI decisions, and answer again if it was wrong",
                if refused == 1 { "1 is".to_string() } else { format!("{refused} are") }
            ));
        }
        fail(
            CheckId::NoOpenItems,
            OPEN,
            detail,
            Some(if open_questions > 0 || !answered.is_empty() {
                Screen::AiDecisions
            } else {
                Screen::Reports
            }),
        )
    });

    let Some(m) = &b.books else {
        let why = "The books have no journals yet.".to_string();
        out.push(fail(CheckId::SuspenseNil, SUSPENSE, why.clone(), None));
        out.push(fail(CheckId::JournalsBalance, BALANCE, why.clone(), None));
        out.push(fail(CheckId::IdsUnique, UNIQUE, why.clone(), None));
        out.push(fail(CheckId::TotalsMatchTrialBalance, TOTALS, why, None));
        return out;
    };
    let bases = [
        ("IFRS", Basis::Ifrs, &m.ifrs),
        ("US GAAP", Basis::UsGaap, &m.us_gaap),
    ];

    // 6. Nothing is left in suspense (1900) at the end, on either basis.
    let in_suspense: Vec<String> = bases
        .iter()
        .filter_map(|(name, _, m)| {
            let x = trial_balance(m, b.as_of).get(&Account::Suspense).copied()?;
            Some(format!("{name} {:.2}", x))
        })
        .collect();
    out.push(if in_suspense.is_empty() {
        pass(CheckId::SuspenseNil, SUSPENSE)
    } else {
        fail(
            CheckId::SuspenseNil,
            SUSPENSE,
            format!("Suspense holds {}", in_suspense.join(", ")),
            Some(Screen::Reports),
        )
    });

    // 7. Each journal the lock will post balances.
    let unbalanced: Vec<String> = bases
        .iter()
        .flat_map(|(name, _, m)| {
            postable(m, b)
                .into_iter()
                .filter(|j| !j.lines.iter().map(|l| l.amount).sum::<Decimal>().is_zero())
                .map(move |j| format!("{} ({name})", j.id))
        })
        .collect();
    out.push(if unbalanced.is_empty() {
        pass(CheckId::JournalsBalance, BALANCE)
    } else {
        fail(
            CheckId::JournalsBalance,
            BALANCE,
            format!(
                "{} {} balance: {}",
                plural(unbalanced.len(), "journal", "journals"),
                if unbalanced.len() == 1 {
                    "doesn't"
                } else {
                    "don't"
                },
                unbalanced
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            None,
        )
    });

    // 8. Each ID appears once, across both bases.
    let mut seen: HashMap<&str, u32> = HashMap::new();
    for (_, _, m) in &bases {
        for j in postable(m, b) {
            *seen.entry(j.id.as_str()).or_default() += 1;
        }
    }
    let twice: Vec<&str> = seen
        .iter()
        .filter(|(_, n)| **n > 1)
        .map(|(id, _)| *id)
        .collect();
    out.push(if twice.is_empty() {
        pass(CheckId::IdsUnique, UNIQUE)
    } else {
        fail(
            CheckId::IdsUnique,
            UNIQUE,
            format!(
                "{} more than once",
                plural(twice.len(), "ID appears", "IDs appear")
            ),
            None,
        )
    });

    // 9. The ERP files as the lock writes them (lines in cents), summed by
    // account code, give the trial balance's movement in the period; their
    // profit-or-loss lines give the statements' result; and the trial
    // balance balances. An independent tie: the files are built from the
    // frozen lines, the trial balance and the statements from the books.
    let year: i32 = period.end.format("%Y").to_string().parse().unwrap_or(0);
    let mut wrong = Vec::new();
    for (name, basis, m) in &bases {
        let mut frozen = freeze_booked(rules, b, m, year, prefix(*basis));
        frozen.extend(freeze(rules, &adjustments(m), year, prefix(*basis)));
        let mut file: BTreeMap<String, Decimal> = BTreeMap::new();
        for j in &frozen {
            if !j
                .lines
                .iter()
                .map(|l| l.debit - l.credit)
                .sum::<Decimal>()
                .is_zero()
            {
                wrong.push(format!("{name}: {} doesn't balance in cents", j.number));
            }
            for l in &j.lines {
                *file.entry(l.code.clone()).or_default() += l.debit - l.credit;
            }
        }
        file.retain(|_, v| !v.is_zero());
        let signed = |tb: dualbook_types::TrialBalance| -> BTreeMap<String, Decimal> {
            tb.rows
                .into_iter()
                .map(|r| (r.code, round2(r.debit - r.credit)))
                .collect()
        };
        let at = super::days::date_of(b.as_of);
        let closing_tb = super::accounts::trial_balance(rules, m, b.opening, b.as_of, "", at);
        if closing_tb.debit != closing_tb.credit {
            wrong.push(format!("{name}: the trial balance doesn't balance"));
        }
        let closing = signed(closing_tb);
        let opening = signed(super::accounts::trial_balance(
            rules, m, b.opening, b.opening, "", at,
        ));
        let codes: BTreeSet<&String> = closing
            .keys()
            .chain(opening.keys())
            .chain(file.keys())
            .collect();
        let off: Vec<String> = codes
            .into_iter()
            .filter(|code| {
                let moved = closing.get(*code).copied().unwrap_or_default()
                    - opening.get(*code).copied().unwrap_or_default();
                moved != file.get(*code).copied().unwrap_or_default()
            })
            .cloned()
            .collect();
        if !off.is_empty() {
            wrong.push(format!(
                "{name}: the file and the trial balance differ on {}",
                off.iter().take(3).cloned().collect::<Vec<_>>().join(", ")
            ));
        }
        let pl_codes: BTreeSet<String> = m
            .journals
            .iter()
            .flat_map(|j| &j.lines)
            .filter(|l| l.account.is_profit_or_loss())
            .map(|l| super::accounts::code(rules, &l.account).0)
            .collect();
        let file_result: Decimal = -file
            .iter()
            .filter(|(c, _)| pl_codes.contains(*c))
            .map(|(_, x)| *x)
            .sum::<Decimal>();
        let stated = reports::statements(
            rules,
            b,
            *basis,
            dualbook_types::Presenting::Functional,
            period,
        )
        .map(|s| s.net_income);
        if stated != Some(file_result) {
            wrong.push(format!(
                "{name}: the file's result {:.2} isn't the statements' {}",
                file_result,
                stated
                    .map(|x| format!("{x:.2}"))
                    .unwrap_or_else(|| "none".into())
            ));
        }
    }
    // The bridge between the bases explains the difference in equity to
    // within rounding, in the books currency and as presented.
    let mut seen = BTreeSet::new();
    for presenting in [
        dualbook_types::Presenting::Functional,
        dualbook_types::Presenting::Presentation,
    ] {
        if let Some(br) = reports::bridge(rules, b, presenting, period) {
            for i in br.items.iter().filter(|i| i.label == reports::UNEXPLAINED) {
                let what = format!(
                    "the bridge between the bases leaves {:.2} unexplained (more than {} of rounding)",
                    i.amount,
                    reports::BRIDGE_ROUNDING
                );
                if seen.insert(what.clone()) {
                    wrong.push(what);
                }
            }
        }
    }
    out.push(if wrong.is_empty() {
        pass(CheckId::TotalsMatchTrialBalance, TOTALS)
    } else {
        fail(
            CheckId::TotalsMatchTrialBalance,
            TOTALS,
            wrong.join("; "),
            None,
        )
    });
    out
}

// ---------------------------------------------------------------------------
// The lock
// ---------------------------------------------------------------------------

use dualbook_types::{Booking, ByBasis, DecidedBy, LockSign, Period as PeriodT};
use serde::{Deserialize, Serialize};

/// The evidence request the lock is kept under.
pub fn lock_key(period: &PeriodT) -> String {
    format!("lock {}", period.end.format("%Y"))
}

/// The evidence request a reviewer's mark on the close pack is kept under.
pub fn review_key(period: &PeriodT) -> String {
    format!("close pack reviewed {}", period.end.format("%Y"))
}

/// A reviewer's own mark, left before the lock, under their name and with
/// the close pack's fingerprint: the lock
/// names a reviewer only when they reviewed the pack it locks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRecord {
    pub by: String,
    pub close_pack_sha256: String,
    pub at: chrono::DateTime<chrono::Utc>,
}

/// The period's review marks, oldest first; one this version can't read is
/// left out (it can only fail to name a reviewer, never lock a pack).
pub fn review_records(ev: &Evidence, period: &PeriodT) -> Vec<ReviewRecord> {
    let key = review_key(period);
    ev.find(Kind::Decision, super::settings::USER, &key)
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.request == key)
        .filter_map(|r| serde_json::from_slice(&r.body).ok())
        .collect()
}

/// The close pack as the lock would write it now: every AI decision and
/// every answer, and any shortfall valued.
pub fn close_pack_text(rules: &Rules, c: &Computed, booked: &[Booking], currency: &str) -> String {
    let mut items = pack(booked);
    items.extend(shortfalls(rules, c, currency));
    pack_file(&items)
}

/// What the evidence file says about locks.
#[derive(Clone, Debug)]
pub enum Found {
    Locked {
        record: Box<LockRecord>,
        /// The lock's own evidence record: its number and fingerprint.
        seq: i64,
        hash: String,
    },
    /// A lock record that can't be read: the period counts as locked, so a
    /// change of format can never unlock it.
    Unreadable { year: String },
}

/// Every lock in the evidence file, by its request ("lock 2026").
pub fn locks(ev: &Evidence) -> Result<BTreeMap<String, Found>, dualbook_evidence::Error> {
    let mut out = BTreeMap::new();
    for r in ev.find(Kind::Decision, super::settings::USER, "lock ")? {
        let Some(year) = r.request.strip_prefix("lock ") else {
            continue;
        };
        if year.len() != 4 || !year.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let found = match serde_json::from_slice::<LockRecord>(&r.body) {
            Ok(record) => Found::Locked {
                record: Box::new(record),
                seq: r.seq,
                hash: r.record_hash.clone(),
            },
            Err(_) => Found::Unreadable {
                year: year.to_string(),
            },
        };
        // The first lock of a year is the one that counts.
        out.entry(r.request.clone()).or_insert(found);
    }
    Ok(out)
}

/// Why nothing that feeds the books may change: a lock exists (or the
/// evidence file can't be read, which counts the same).
pub fn frozen_by(ev: &Evidence) -> Option<String> {
    match locks(ev) {
        Err(e) => Some(format!("The evidence file can't be read ({e}), so it counts as locked.")),
        Ok(l) => l.into_iter().next().map(|(_, f)| match f {
            Found::Locked { record, .. } => format!(
                "{} is locked, so nothing that feeds its books can change. Post an adjustment on the Close screen instead.",
                record.manifest.period.end.format("%Y")
            ),
            Found::Unreadable { year } => format!(
                "{year} is locked (its lock record can't be read, so it counts as locked): nothing that feeds its books can change."
            ),
        }),
    }
}

/// The basis's prefix in journal numbers: IFRS-2026/000001.
pub fn prefix(basis: Basis) -> &'static str {
    match basis {
        Basis::Ifrs => "IFRS",
        Basis::UsGaap => "USGAAP",
    }
}

fn basis_label(basis: Basis) -> &'static str {
    match basis {
        Basis::Ifrs => "IFRS",
        Basis::UsGaap => "US GAAP",
    }
}

/// One line of a frozen journal: an account in the chart's codes, as a debit
/// or a credit, in cents.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenLine {
    pub code: String,
    pub name: String,
    pub debit: Decimal,
    pub credit: Decimal,
}

/// A journal as the lock posts it: its gap-free number, its permanent ID,
/// and its lines in account codes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenJournal {
    pub number: String,
    pub id: String,
    pub date: chrono::NaiveDate,
    pub tx: Option<String>,
    pub rule: String,
    pub what: String,
    pub lines: Vec<FrozenLine>,
}

/// Journals numbered without gaps in the order given, from `first`:
/// IFRS-2026/000001, IFRS-2026/000002, ... Each line is in cents; if
/// rounding leaves a journal a cent out, the cent goes on its largest line,
/// so every journal in the file balances.
pub fn freeze_from(
    rules: &Rules,
    journals: &[&Journal],
    year: i32,
    prefix: &str,
    first: usize,
) -> Vec<FrozenJournal> {
    journals
        .iter()
        .enumerate()
        .map(|(i, j)| {
            let mut amounts: Vec<Decimal> = j.lines.iter().map(|l| round2(l.amount)).collect();
            let residual: Decimal = amounts.iter().sum();
            if let Some(k) = (0..amounts.len())
                .max_by_key(|k| amounts[*k].abs())
                .filter(|_| !residual.is_zero())
            {
                amounts[k] -= residual;
            }
            FrozenJournal {
                number: format!("{prefix}-{year}/{:06}", first + i),
                id: j.id.clone(),
                date: j.date,
                tx: j.tx.clone(),
                rule: j.rule.to_string(),
                what: j.what.clone(),
                lines: j
                    .lines
                    .iter()
                    .zip(amounts)
                    .map(|(l, amount)| {
                        let (code, name) = super::accounts::code(rules, &l.account);
                        let (debit, credit) = if amount.is_sign_negative() {
                            (Decimal::ZERO, -amount)
                        } else {
                            (amount, Decimal::ZERO)
                        };
                        FrozenLine {
                            code,
                            name,
                            debit,
                            credit,
                        }
                    })
                    .collect(),
            }
        })
        .collect()
}

/// The period's postable journals frozen, each one the AI pass booked
/// saying who decided in its rule: "AI alone,
/// 5 of 5: swap" or "answered by <name>: deposit", with the rule that booked
/// it when that isn't the answer's own, such as "AI alone, 5 of 5: swap
/// (row 1)". Network fees keep their rule.
pub fn freeze_booked(
    rules: &Rules,
    b: &Booked,
    m: &Measured,
    year: i32,
    prefix: &str,
) -> Vec<FrozenJournal> {
    let decided: HashMap<&str, String> =
        b.ai.iter()
            .filter_map(|c| {
                let answer = c.booked.as_ref()?;
                let who = match (&c.user, &c.verdict) {
                    (Some(u), _) => match &u.by {
                        Some(n) => format!("answered by {n}"),
                        None => "answered, no name recorded".to_string(),
                    },
                    (None, Some(v)) => format!("AI alone, {} of {}", v.agreement, v.runs),
                    (None, None) => return None,
                };
                Some((c.case.tx.as_str(), format!("{who}: {answer}")))
            })
            .collect();
    // A journal by hand says who entered it, and the answer it books.
    let answered: HashMap<&str, String> =
        b.ai.iter()
            .filter_map(|c| {
                let u = c.user.as_ref()?;
                let who = match &u.by {
                    Some(n) => format!("answered by {n}"),
                    None => "answered, no name recorded".to_string(),
                };
                Some((c.case.tx.as_str(), format!("{who}: {}", u.answer)))
            })
            .collect();
    let mut frozen = freeze(rules, &postable(m, b), year, prefix);
    for j in &mut frozen {
        if j.rule == HAND_RULE {
            if let Some(tx) = j.tx.as_deref() {
                let by = m.by_hand.get(tx).map(String::as_str).unwrap_or(UNNAMED);
                j.rule = match answered.get(tx) {
                    Some(a) => format!("journal by hand by {by} ({a})"),
                    None => format!("journal by hand by {by}"),
                };
            }
            continue;
        }
        let Some(label) = j.tx.as_deref().and_then(|t| decided.get(t)) else {
            continue;
        };
        if j.rule == "call 4" {
            continue;
        }
        j.rule = if j.rule.starts_with("AI: ") {
            label.clone()
        } else {
            format!("{label} ({})", j.rule)
        };
    }
    frozen
}

pub fn freeze(rules: &Rules, journals: &[&Journal], year: i32, prefix: &str) -> Vec<FrozenJournal> {
    freeze_from(rules, journals, year, prefix, 1)
}

/// A CSV field, quoted when it holds a comma, a quote or a line break.
fn field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// The columns of the ERP-ready journal file (docs/erp-journal-file.md).
pub const ERP_COLUMNS: &str = "basis,number,line,journal_id,date,period,entity,account_code,account_name,debit,credit,currency,description,transaction,rule,rules_version";

/// What every row of an ERP file shares.
pub struct ErpHeader<'a> {
    pub basis: Basis,
    pub entity: &'a str,
    pub currency: &'a str,
    pub rules_version: &'a str,
}

/// The ERP-ready journal file for one basis: one row per line, each line
/// numbered within its journal, with its posting period (the month).
pub fn erp_file(h: &ErpHeader, journals: &[FrozenJournal]) -> String {
    let mut out = String::from(ERP_COLUMNS);
    out.push('\n');
    for j in journals {
        for (n, l) in j.lines.iter().enumerate() {
            let row = [
                basis_label(h.basis).to_string(),
                j.number.clone(),
                (n + 1).to_string(),
                j.id.clone(),
                j.date.to_string(),
                j.date.format("%Y-%m").to_string(),
                h.entity.to_string(),
                l.code.clone(),
                l.name.clone(),
                format!("{:.2}", l.debit),
                format!("{:.2}", l.credit),
                h.currency.to_string(),
                j.what.clone(),
                j.tx.clone().unwrap_or_default(),
                j.rule.clone(),
                h.rules_version.to_string(),
            ];
            out.push_str(&row.iter().map(|f| field(f)).collect::<Vec<_>>().join(","));
            out.push('\n');
        }
    }
    out
}

/// The gas sub-ledger for one basis: each transaction behind each daily
/// network-fee journal, so an ERP line traces back to the chain.
pub fn gas_file(
    basis: Basis,
    currency: &str,
    journals: &[FrozenJournal],
    gas: &BTreeMap<String, Vec<GasTx>>,
) -> String {
    let mut out = String::from(
        "basis,number,journal_id,date,transaction,failed,eth,fair_value,carrying_amount,currency\n",
    );
    for j in journals {
        for g in gas.get(&j.id).into_iter().flatten() {
            let row = [
                basis_label(basis).to_string(),
                j.number.clone(),
                j.id.clone(),
                j.date.to_string(),
                g.tx.clone(),
                if g.failed { "yes".into() } else { "no".into() },
                g.eth.normalize().to_string(),
                format!("{:.2}", g.fair_value),
                format!("{:.2}", g.carrying),
                currency.to_string(),
            ];
            out.push_str(&row.iter().map(|f| field(f)).collect::<Vec<_>>().join(","));
            out.push('\n');
        }
    }
    out
}

/// The control record for one journal file, which an ERP import checks
/// before posting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileControl {
    pub file: String,
    pub journals: u32,
    pub lines: u32,
    pub debit: Decimal,
    pub credit: Decimal,
    pub first: String,
    pub last: String,
    pub sha256: String,
}

pub fn file_control(file: &str, journals: &[FrozenJournal], text: &str) -> FileControl {
    let lines: Vec<&FrozenLine> = journals.iter().flat_map(|j| &j.lines).collect();
    FileControl {
        file: file.into(),
        journals: journals.len() as u32,
        lines: lines.len() as u32,
        debit: lines.iter().map(|l| l.debit).sum(),
        credit: lines.iter().map(|l| l.credit).sum(),
        first: journals
            .first()
            .map(|j| j.number.clone())
            .unwrap_or_default(),
        last: journals
            .last()
            .map(|j| j.number.clone())
            .unwrap_or_default(),
        sha256: dualbook_evidence::sha256_hex(text.as_bytes()),
    }
}

/// A file the lock wrote, by name and fingerprint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    pub file: String,
    pub sha256: String,
}

fn file_ref(name: &str, text: &str) -> FileRef {
    FileRef {
        file: name.into(),
        sha256: dualbook_evidence::sha256_hex(text.as_bytes()),
    }
}

/// One entry in the close pack: a transaction the rules couldn't book, and
/// who decided what it was; or a listed difference the close lets pass.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackItem {
    pub tx: String,
    pub date: chrono::NaiveDate,
    pub what: String,
    pub booked_as: String,
    /// "AI, 5 of 5 runs", the name of who answered, or, for an answer given
    /// before names were kept, "a person, name not recorded".
    pub decided_by: String,
    pub reason: Option<String>,
    pub ifrs: Decimal,
    pub us_gaap: Decimal,
    pub currency: String,
    /// The owner's journal by hand that books it, in words: who, when, why
    /// and its lines on each basis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_hand: Option<String>,
}

/// A journal by hand in words, for the close pack: "<name>, 2 Dec 2026: the
/// pool's fees and losses. IFRS: Dr 4400 206.28. US GAAP: Dr 4400 208.39."
pub fn hand_words(h: &dualbook_types::HandJournal) -> String {
    let lines = |ls: &[dualbook_types::AdjustmentLine]| {
        ls.iter()
            .map(|l| {
                if l.credit.is_zero() {
                    format!("Dr {} {:.2}", l.code, l.debit)
                } else {
                    format!("Cr {} {:.2}", l.code, l.credit)
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "{}, {}: {}. IFRS: {}. US GAAP: {}.",
        h.by,
        h.at.format("%-d %b %Y"),
        h.reason.trim_end_matches('.'),
        lines(&h.lines.ifrs),
        lines(&h.lines.us_gaap)
    )
}

pub fn pack(booked: &[Booking]) -> Vec<PackItem> {
    booked
        .iter()
        .map(|b| {
            let by_hand = b.by_hand.as_ref().filter(|h| h.in_force);
            let booked_as = if b.open {
                format!("Open: {}", b.booked_as.label)
            } else if by_hand.is_some() {
                format!("Booked by hand: {}", b.booked_as.label)
            } else {
                b.booked_as.label.clone()
            };
            let (decided_by, reason) = match &b.decided_by {
                DecidedBy::Ai { agreement, .. } => (
                    format!("AI, {} of {} runs", agreement.agreed, agreement.runs),
                    None,
                ),
                DecidedBy::User { reason, name } => (
                    name.clone().unwrap_or_else(|| UNNAMED.to_string()),
                    reason.clone(),
                ),
            };
            PackItem {
                tx: b.tx.hash.clone(),
                date: b.tx.date,
                what: b.what_happened.clone(),
                booked_as,
                decided_by,
                reason,
                ifrs: b.amount.ifrs.amount,
                us_gaap: b.amount.us_gaap.amount,
                currency: b.amount.ifrs.currency.clone(),
                by_hand: by_hand.map(hand_words),
            }
        })
        .collect()
}

/// The close pack as a CSV file, every AI booking and every answer, and
/// any journal by hand.
pub fn pack_file(items: &[PackItem]) -> String {
    let mut out = String::from(
        "date,transaction,what_happened,booked_as,decided_by,reason,ifrs_amount,us_gaap_amount,currency,journal_by_hand\n",
    );
    for i in items {
        let row = [
            i.date.to_string(),
            i.tx.clone(),
            i.what.clone(),
            i.booked_as.clone(),
            i.decided_by.clone(),
            i.reason.clone().unwrap_or_default(),
            format!("{:.2}", i.ifrs),
            format!("{:.2}", i.us_gaap),
            i.currency.clone(),
            i.by_hand.clone().unwrap_or_default(),
        ];
        out.push_str(&row.iter().map(|f| field(f)).collect::<Vec<_>>().join(","));
        out.push('\n');
    }
    out
}

/// What the lock fixes: enough for anyone to check, from the evidence file
/// and the rules, that DualBook gives the same journals again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub period: PeriodT,
    pub locked_at: chrono::DateTime<chrono::Utc>,
    /// The moment and block the books are drawn up to.
    pub as_of: i64,
    pub as_of_block: u64,
    /// The engine's build: the commit it was built from ("+" when built with
    /// uncommitted changes).
    pub engine: String,
    /// SHA-256 of the rules files the books were drawn up with.
    pub rules: String,
    /// The evidence file's chain head before the lock: its last record's
    /// number and fingerprint, and how many records it holds.
    pub evidence_seq: i64,
    pub evidence_head: String,
    /// The functional (books) currency, and why.
    pub currency: String,
    #[serde(default)]
    pub functional_reason: String,
    #[serde(default)]
    pub presentation_currency: String,
    #[serde(default)]
    pub time_zone: String,
    pub files: ByBasis<FileControl>,
    pub close_pack: dualbook_types::ClosePack,
    /// SHA-256 of the close pack file.
    #[serde(default)]
    pub close_pack_sha256: String,
    /// Who locked, and who reviewed the close pack first (or that the owner
    /// reviewed it alone).
    #[serde(default)]
    pub locked_by: String,
    #[serde(default)]
    pub reviewed_by: Option<String>,
    #[serde(default)]
    pub reviewed_alone: bool,
    /// When the reviewer recorded their review of the pack locked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl Manifest {
    /// The review in words, for the screens and the report pack.
    pub fn reviewed(&self) -> String {
        match (&self.reviewed_by, self.reviewed_alone) {
            (Some(r), _) => match self.review_at {
                Some(at) => format!(
                    "Close pack reviewed by {r} before the lock: their review of this pack recorded under their name on {}",
                    at.format("%-d %b %Y, %H:%M UTC")
                ),
                None => format!("Close pack reviewed by {r} before the lock"),
            },
            (None, true) => {
                "A one-person company: the owner reviewed the close pack before locking".into()
            }
            (None, false) => "No review recorded".into(),
        }
    }
}

/// The lock as the evidence file keeps it: the manifest, the frozen
/// journals on both bases, the close pack, and the other files' prints.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockRecord {
    pub manifest: Manifest,
    pub manifest_fingerprint: String,
    pub journals: ByBasis<Vec<FrozenJournal>>,
    pub pack: Vec<PackItem>,
    /// The close pack, the gas sub-ledgers and the report pack as written
    /// at the lock (the report pack shows the manifest's fingerprint, so its
    /// own print is here rather than in the manifest).
    #[serde(default)]
    pub files: Vec<FileRef>,
}

/// Everything the lock writes, built before anything is written.
pub struct Lock {
    pub record: LockRecord,
    /// File name and contents, for the lock's folder.
    pub files: Vec<(String, String)>,
}

pub struct LockInput<'a> {
    pub rules: &'a Rules,
    pub computed: &'a Computed,
    pub questions: &'a [String],
    pub period: &'a PeriodT,
    pub sync: &'a SyncState,
    pub company: &'a dualbook_types::Company,
    pub sign: &'a LockSign,
    /// The name on the Setup screen: the lock is recorded under it.
    pub user_name: Option<&'a str>,
    /// The reviewers' marks on the close pack.
    pub reviews: &'a [ReviewRecord],
    pub booked: &'a [Booking],
    pub evidence_seq: i64,
    pub evidence_head: &'a str,
    pub now: chrono::DateTime<chrono::Utc>,
}

/// The longest name kept on a lock.
const NAME_MAX: usize = 80;

/// The names on a lock, checked: who locks, and who reviewed the close pack
/// (someone else) or that the owner reviewed it alone.
pub fn signed(sign: &LockSign) -> Result<LockSign, String> {
    let clean = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let locked_by = clean(&sign.locked_by);
    if locked_by.is_empty() {
        return Err("Type your name: the lock is recorded under it.".into());
    }
    let reviewed_by = sign
        .reviewed_by
        .as_deref()
        .map(clean)
        .filter(|r| !r.is_empty());
    if locked_by.chars().count() > NAME_MAX
        || reviewed_by
            .as_ref()
            .is_some_and(|r| r.chars().count() > NAME_MAX)
    {
        return Err(format!("A name is at most {NAME_MAX} characters."));
    }
    match (&reviewed_by, sign.reviewed_alone) {
        (None, false) => Err("Name who reviewed the close pack before the lock, or confirm that you, the owner, reviewed it alone.".into()),
        (Some(r), _) if r.eq_ignore_ascii_case(&locked_by) => Err(
            "The reviewer is the person locking: name someone else, or confirm that you reviewed the close pack alone.".into(),
        ),
        _ => Ok(LockSign {
            locked_by,
            reviewed_alone: reviewed_by.is_none() && sign.reviewed_alone,
            reviewed_by,
        }),
    }
}

/// The build of the engine, from its build script.
pub fn engine_build() -> String {
    format!(
        "dualbook-engine {} ({})",
        env!("CARGO_PKG_VERSION"),
        env!("DUALBOOK_ENGINE_BUILD")
    )
}

/// Builds the lock, or says why the period can't be locked. The report
/// pack is written afterwards and its print added by the caller.
pub fn build_lock(i: LockInput) -> Result<Lock, String> {
    let sign = signed(i.sign)?;
    // The lock is recorded under the name on Setup.
    match i.user_name {
        None => {
            return Err(
                "Type your name on the Setup screen first: the lock is recorded under it.".into(),
            );
        }
        Some(n) if !n.eq_ignore_ascii_case(&sign.locked_by) => {
            return Err(format!(
                "The lock is recorded under the name on the Setup screen, {n}: lock as {n}, or change the name there if someone else is locking."
            ));
        }
        Some(_) => {}
    }
    let failing: Vec<String> = checks(
        i.rules,
        i.computed,
        i.questions,
        i.period,
        i.sync,
        i.company,
    )
    .into_iter()
    .filter_map(|c| match c.status {
        CheckStatus::Pass => None,
        CheckStatus::Fail { detail, .. } => Some(format!("{}: {detail}", c.label)),
    })
    .collect();
    if !failing.is_empty() {
        return Err(format!(
            "The period can't be locked until every check passes. {}",
            failing
                .iter()
                .map(|f| f.trim_end_matches('.').to_string())
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    let b = i
        .computed
        .booked
        .as_ref()
        .ok_or("The books aren't drawn up yet.")?;
    let m = b.books.as_ref().ok_or("The books have no journals yet.")?;
    let year: i32 = i.period.end.format("%Y").to_string().parse().unwrap_or(0);
    let currency = i.company.functional_currency.as_str();
    let journals = ByBasis {
        ifrs: freeze_booked(i.rules, b, &m.ifrs, year, prefix(Basis::Ifrs)),
        us_gaap: freeze_booked(i.rules, b, &m.us_gaap, year, prefix(Basis::UsGaap)),
    };
    let names = ByBasis {
        ifrs: format!("journals-ifrs-{year}.csv"),
        us_gaap: format!("journals-us-gaap-{year}.csv"),
    };
    let header = |basis| ErpHeader {
        basis,
        entity: &i.company.name,
        currency,
        rules_version: &i.rules.fingerprint,
    };
    let text = ByBasis {
        ifrs: erp_file(&header(Basis::Ifrs), &journals.ifrs),
        us_gaap: erp_file(&header(Basis::UsGaap), &journals.us_gaap),
    };
    let files = ByBasis {
        ifrs: file_control(&names.ifrs, &journals.ifrs, &text.ifrs),
        us_gaap: file_control(&names.us_gaap, &journals.us_gaap, &text.us_gaap),
    };
    let gas = ByBasis {
        ifrs: (
            format!("gas-ifrs-{year}.csv"),
            gas_file(Basis::Ifrs, currency, &journals.ifrs, &m.ifrs.gas),
        ),
        us_gaap: (
            format!("gas-us-gaap-{year}.csv"),
            gas_file(Basis::UsGaap, currency, &journals.us_gaap, &m.us_gaap.gas),
        ),
    };
    let mut pack = pack(i.booked);
    pack.extend(shortfalls(i.rules, i.computed, currency));
    let pack_text = pack_file(&pack);
    let pack_sha = dualbook_evidence::sha256_hex(pack_text.as_bytes());
    // A reviewer named on the lock must have left their own mark on this
    // pack first; a review of an earlier pack doesn't count.
    let review_at = match &sign.reviewed_by {
        None => None,
        Some(r) => {
            let theirs: Vec<&ReviewRecord> = i
                .reviews
                .iter()
                .filter(|x| x.by.eq_ignore_ascii_case(r))
                .collect();
            match theirs
                .iter()
                .rev()
                .find(|x| x.close_pack_sha256 == pack_sha)
            {
                Some(x) => Some(x.at),
                None if theirs.is_empty() => {
                    return Err(format!(
                        "{r} hasn't recorded a review of the close pack: the reviewer records it on the Close screen, under their own name, before the lock."
                    ));
                }
                None => {
                    return Err(format!(
                        "{r} reviewed an earlier close pack, and it has changed since: they need to review this one and record it again on the Close screen."
                    ));
                }
            }
        }
    };
    let close_pack = dualbook_types::ClosePack {
        ai_decisions: pack
            .iter()
            .filter(|p| p.decided_by.starts_with("AI,"))
            .count() as u32,
        your_answers: pack
            .iter()
            .filter(|p| !p.decided_by.starts_with("AI,") && p.decided_by != SHORTFALL_BY)
            .count() as u32,
        changes: pack
            .iter()
            .filter(|p| p.reason.is_some() && p.decided_by != SHORTFALL_BY)
            .count() as u32,
        dust_transfers: m
            .ifrs
            .dust_times
            .iter()
            .filter(|t| **t > b.opening && **t <= b.as_of)
            .count() as u32,
        hand_journals: pack.iter().filter(|p| p.by_hand.is_some()).count() as u32,
    };
    let pack_name = format!("close-pack-{year}.csv");
    let manifest = Manifest {
        period: i.period.clone(),
        locked_at: i.now,
        as_of: b.as_of,
        as_of_block: b.as_of_block,
        engine: engine_build(),
        rules: i.rules.fingerprint.clone(),
        evidence_seq: i.evidence_seq,
        evidence_head: i.evidence_head.to_string(),
        currency: currency.to_string(),
        functional_reason: i.company.functional_reason.clone(),
        presentation_currency: i.company.presentation_currency.clone(),
        time_zone: i.company.cutoff_time_zone.clone(),
        files: files.clone(),
        close_pack,
        close_pack_sha256: pack_sha,
        locked_by: sign.locked_by.clone(),
        reviewed_by: sign.reviewed_by.clone(),
        reviewed_alone: sign.reviewed_alone,
        review_at,
    };
    let manifest_json = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
    let manifest_fingerprint = dualbook_evidence::sha256_hex(manifest_json.as_bytes());
    let refs = vec![
        file_ref(&pack_name, &pack_text),
        file_ref(&gas.ifrs.0, &gas.ifrs.1),
        file_ref(&gas.us_gaap.0, &gas.us_gaap.1),
    ];
    Ok(Lock {
        files: vec![
            (names.ifrs, text.ifrs),
            (names.us_gaap, text.us_gaap),
            (format!("manifest-{year}.json"), manifest_json),
            (pack_name, pack_text),
            gas.ifrs,
            gas.us_gaap,
        ],
        record: LockRecord {
            manifest,
            manifest_fingerprint,
            journals,
            pack,
            files: refs,
        },
    })
}

/// The control record as a file: the manifest's print and every file's,
/// for an ERP import or an auditor to check before trusting them.
pub fn control_file(r: &LockRecord) -> Result<String, String> {
    serde_json::to_string_pretty(&serde_json::json!({
        "manifest_fingerprint": r.manifest_fingerprint,
        "ifrs": r.manifest.files.ifrs,
        "us_gaap": r.manifest.files.us_gaap,
        "other_files": r.files,
    }))
    .map_err(|e| e.to_string())
}

/// Who a listed shortfall is decided by, in the close pack.
pub const SHORTFALL_BY: &str = "the rules";

/// The close pack's rows for listed receipt tokens emptied on-chain while
/// the books show less than nothing: the shortfall in units and in money.
pub fn shortfalls(rules: &Rules, c: &Computed, currency: &str) -> Vec<PackItem> {
    let Some(b) = &c.booked else {
        return Vec::new();
    };
    c.rows
        .iter()
        .filter(|r| r.note.as_deref() == Some(EMPTIED_NOTE))
        .filter_map(|r| {
            let contract = r.contract.as_deref()?;
            let listed = rules.emptied(contract)?;
            let short = super::prices::to_decimal(
                &r.closing.raw.parse::<num_bigint::BigInt>().ok()?,
                r.closing.decimals,
            )
            .ok()?
            .abs();
            let value = b
                .shortfall_prices
                .get(contract)
                .map(|p| round2(short * p))
                .unwrap_or_default();
            Some(PackItem {
                tx: String::new(),
                date: super::days::date_of(b.as_of),
                what: format!(
                    "{} {}: the books are short of the chain's nil by these units, valued at {}",
                    short.normalize(),
                    r.token,
                    listed.valued_as
                ),
                booked_as: "Listed, not booked: it doesn't block the close".into(),
                decided_by: SHORTFALL_BY.into(),
                reason: Some(listed.reason.clone()),
                ifrs: value,
                us_gaap: value,
                currency: currency.to_string(),
                by_hand: None,
            })
        })
        .collect()
}

/// The control record the close screen shows, from a lock.
pub fn control_record(r: &LockRecord) -> dualbook_types::ControlRecord {
    let f = &r.manifest.files;
    let money = |x: Decimal| dualbook_types::Money {
        amount: x,
        currency: r.manifest.currency.clone(),
    };
    let numbers = |c: &FileControl| format!("{} to {}", c.first, c.last);
    dualbook_types::ControlRecord {
        journals: ByBasis {
            ifrs: f.ifrs.journals,
            us_gaap: f.us_gaap.journals,
        },
        lines: ByBasis {
            ifrs: f.ifrs.lines,
            us_gaap: f.us_gaap.lines,
        },
        debits: ByBasis {
            ifrs: money(f.ifrs.debit),
            us_gaap: money(f.us_gaap.debit),
        },
        numbers: ByBasis {
            ifrs: numbers(&f.ifrs),
            us_gaap: numbers(&f.us_gaap),
        },
        journals_fingerprint: ByBasis {
            ifrs: f.ifrs.sha256.clone(),
            us_gaap: f.us_gaap.sha256.clone(),
        },
    }
}

/// Whether the books drawn up now give the locked journals.
pub fn still_matches(rules: &Rules, c: &Computed, r: &LockRecord) -> Option<bool> {
    let b = c.booked.as_ref()?;
    let m = b.books.as_ref()?;
    let year: i32 = r
        .manifest
        .period
        .end
        .format("%Y")
        .to_string()
        .parse()
        .ok()?;
    Some(
        freeze_booked(rules, b, &m.ifrs, year, prefix(Basis::Ifrs)) == r.journals.ifrs
            && freeze_booked(rules, b, &m.us_gaap, year, prefix(Basis::UsGaap))
                == r.journals.us_gaap,
    )
}

/// The locked journals summed by account code: the trial balance's
/// movement as the lock froze it, for the report pack when the books drawn
/// up now differ.
pub fn locked_movements(journals: &[FrozenJournal]) -> BTreeMap<(String, String), Decimal> {
    let mut out: BTreeMap<(String, String), Decimal> = BTreeMap::new();
    for l in journals.iter().flat_map(|j| &j.lines) {
        *out.entry((l.code.clone(), l.name.clone())).or_default() += l.debit - l.credit;
    }
    out.retain(|_, v| !v.is_zero());
    out
}

// ---------------------------------------------------------------------------
// Adjustments after the lock
// ---------------------------------------------------------------------------

/// An adjustment as the evidence file keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdjustmentRecord {
    pub input: dualbook_types::AdjustmentInput,
    pub by: String,
    pub at: chrono::DateTime<chrono::Utc>,
    /// Its number on each basis it applies to.
    pub numbers: Vec<String>,
}

pub fn adjustment_key(period: &PeriodT) -> String {
    format!("adjustment {}", period.end.format("%Y"))
}

/// Every adjustment of the period, oldest first.
/// A record this version can't read is an error that stops the books, as an
/// unreadable lock does: dropping it would leave its journals out and give
/// its number again.
pub fn adjustment_records(
    ev: &Evidence,
    period: &PeriodT,
) -> Result<Vec<AdjustmentRecord>, String> {
    let key = adjustment_key(period);
    let records = ev
        .find(Kind::Decision, super::settings::USER, &key)
        .map_err(|e| format!("The evidence file's adjustments couldn't be read: {e}"))?;
    records
        .into_iter()
        .filter(|r| r.request == key)
        .map(|r| {
            serde_json::from_slice(&r.body).map_err(|e| {
                format!(
                    "Evidence record {} is an adjustment this version can't read ({e}): the books stop here, so that no adjustment is left out or its number given again. Open the books with the version that posted it.",
                    r.seq
                )
            })
        })
        .collect()
}

/// The accounts an adjustment can post to on a basis: every account the
/// books use, and every fixed one in the chart, by code.
pub fn account_codes(rules: &Rules, m: &Measured) -> BTreeMap<String, (String, Account)> {
    let fixed = [
        Account::Suspense,
        Account::OwnerContributions,
        Account::Distributions,
        Account::StakingIncome,
        Account::LendingIncome,
        Account::GainOnDisposal,
        Account::GainOnDerecognition,
        Account::GainOnDistribution,
        Account::ScamProceeds,
        Account::UnitsLost,
        Account::ImpairmentLoss,
        Account::ImpairmentReversal,
        Account::FairValueRemeasurement,
        Account::ReceivableRemeasurement,
        Account::BorrowingRemeasurement,
        Account::FinanceCost,
        Account::NetworkFees,
        Account::NetworkFeesFailed,
        Account::ProtocolIncome,
    ];
    let mut out = BTreeMap::new();
    for a in fixed.into_iter().chain(
        m.journals
            .iter()
            .flat_map(|j| j.lines.iter().map(|l| l.account.clone())),
    ) {
        let (code, name) = super::accounts::code(rules, &a);
        out.entry(code).or_insert((name, a));
    }
    out
}

/// The journals an adjustment posts: one per basis it applies to, numbered
/// on from `next` on that basis.
pub fn adjustment_journals(
    rules: &Rules,
    record: &AdjustmentRecord,
    books: &ByBasis<Measured>,
) -> Result<Vec<(Basis, Journal)>, String> {
    let bases: Vec<Basis> = match record.input.basis {
        Some(b) => vec![b],
        None => vec![Basis::Ifrs, Basis::UsGaap],
    };
    let mut out = Vec::new();
    for (i, basis) in bases.into_iter().enumerate() {
        let codes = account_codes(rules, books.get(basis));
        let mut lines = Vec::new();
        for l in &record.input.lines {
            let (_, account) = codes.get(&l.code).ok_or_else(|| {
                format!(
                    "{} isn't an account in the {} books",
                    l.code,
                    basis_label(basis)
                )
            })?;
            lines.push(super::measure::Line {
                account: account.clone(),
                amount: l.debit - l.credit,
            });
        }
        let number = record.numbers.get(i).cloned().unwrap_or_default();
        out.push((
            basis,
            Journal {
                id: format!(
                    "{}-adj-{}",
                    prefix(basis).to_ascii_lowercase(),
                    number.rsplit('/').next().unwrap_or("")
                ),
                time: day_end(record.input.date),
                date: record.input.date,
                tx: None,
                rule: ADJUSTMENT_RULE,
                what: format!("Adjustment {number}: {}", record.input.reason),
                driver: Driver::Adjustment,
                lines,
            },
        ));
    }
    Ok(out)
}

/// Journal lines as typed, checked: each a positive debit or credit in
/// cents on a code; wholly empty lines dropped.
pub fn clean_lines(
    input: &[dualbook_types::AdjustmentLine],
) -> Result<Vec<dualbook_types::AdjustmentLine>, String> {
    let mut lines = Vec::new();
    for l in input {
        let code = l.code.trim().to_string();
        if code.is_empty() && l.debit.is_zero() && l.credit.is_zero() {
            continue;
        }
        if code.is_empty() {
            return Err("Each line with an amount needs an account.".into());
        }
        if l.debit.is_sign_negative() || l.credit.is_sign_negative() {
            return Err("Debits and credits are positive amounts.".into());
        }
        if !l.debit.is_zero() && !l.credit.is_zero() {
            return Err(format!("A line is a debit or a credit, not both ({code})."));
        }
        if l.debit.is_zero() && l.credit.is_zero() {
            return Err(format!("The line on {code} has no amount."));
        }
        if l.debit.round_dp(2) != l.debit || l.credit.round_dp(2) != l.credit {
            return Err("Amounts are in cents: two decimals at most.".into());
        }
        lines.push(dualbook_types::AdjustmentLine {
            code,
            debit: l.debit,
            credit: l.credit,
        });
    }
    Ok(lines)
}

/// Checks an adjustment before it is kept: in the period, with a reason,
/// lines in cents on known accounts, debits equal to credits.
pub fn check_adjustment(
    rules: &Rules,
    input: &dualbook_types::AdjustmentInput,
    period: &PeriodT,
    books: &ByBasis<Measured>,
) -> Result<dualbook_types::AdjustmentInput, String> {
    let reason = input
        .reason
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if reason.is_empty() {
        return Err(
            "Write the reason: it is kept with the adjustment and printed in the ERP file.".into(),
        );
    }
    if input.date < period.start || input.date > period.end {
        return Err(format!(
            "An adjustment is dated in the period, {} to {}.",
            period.start, period.end
        ));
    }
    let lines = clean_lines(&input.lines)?;
    if lines.len() < 2 {
        return Err("An adjustment needs at least two lines.".into());
    }
    let debit: Decimal = lines.iter().map(|l| l.debit).sum();
    let credit: Decimal = lines.iter().map(|l| l.credit).sum();
    if debit != credit {
        return Err(format!(
            "Debits ({debit:.2}) and credits ({credit:.2}) differ."
        ));
    }
    let bases: Vec<Basis> = match input.basis {
        Some(b) => vec![b],
        None => vec![Basis::Ifrs, Basis::UsGaap],
    };
    for basis in bases {
        let codes = account_codes(rules, books.get(basis));
        if let Some(l) = lines.iter().find(|l| !codes.contains_key(&l.code)) {
            return Err(format!(
                "{} isn't an account in the {} books.",
                l.code,
                basis_label(basis)
            ));
        }
    }
    Ok(dualbook_types::AdjustmentInput {
        basis: input.basis,
        date: input.date,
        reason,
        lines,
    })
}

/// The next numbers for an adjustment: on from the locked journals and the
/// adjustments before it, on each basis it applies to.
pub fn next_numbers(
    record: &LockRecord,
    before: &[AdjustmentRecord],
    basis: Option<Basis>,
) -> Vec<String> {
    let year = record.manifest.period.end.format("%Y").to_string();
    let bases: Vec<Basis> = match basis {
        Some(b) => vec![b],
        None => vec![Basis::Ifrs, Basis::UsGaap],
    };
    bases
        .into_iter()
        .map(|b| {
            let locked = record.journals.get(b).len();
            let p = prefix(b);
            let adjusted = before
                .iter()
                .flat_map(|a| &a.numbers)
                .filter(|n| n.starts_with(&format!("{p}-")))
                .count();
            format!("{p}-{year}/{:06}", locked + adjusted + 1)
        })
        .collect()
}

/// The adjustment files for one basis: the ERP rows, and their control.
pub fn adjustment_file(
    rules: &Rules,
    company: &dualbook_types::Company,
    basis: Basis,
    m: &Measured,
    year: i32,
) -> (Vec<FrozenJournal>, String) {
    let adj = adjustments(m);
    let mut frozen = freeze(rules, &adj, year, prefix(basis));
    // Keep each adjustment's own number.
    for (f, j) in frozen.iter_mut().zip(adj) {
        if let Some(n) = j
            .what
            .strip_prefix("Adjustment ")
            .and_then(|w| w.split(':').next())
        {
            f.number = n.to_string();
        }
    }
    let text = erp_file(
        &ErpHeader {
            basis,
            entity: &company.name,
            currency: &company.functional_currency,
            rules_version: &rules.fingerprint,
        },
        &frozen,
    );
    (frozen, text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::real::measure::{Driver, Line};
    use crate::real::rules::RULES;
    use chrono::NaiveDate;
    use dualbook_evidence::Evidence;

    /// The demo company with why its books are kept in euros.
    fn with_reason() -> Company {
        Company {
            functional_reason: "It earns, spends and is funded in euros".into(),
            ..crate::real::settings::demo_company()
        }
    }

    /// The ERP file says who decided each
    /// booking the AI pass made.
    #[test]
    fn the_erp_rule_says_who_decided() {
        use crate::real::ai::Verdict;
        use crate::real::decide::{AiCase, UserAnswer};
        use crate::real::harvest::Case;
        let end = day_end(period().end);
        let h = Account::Holding("native".into());
        let on = |id: &str, tx: &str, rule: &'static str| Journal {
            tx: Some(tx.into()),
            rule,
            ..journal(
                id,
                end - 86_400,
                &[(h.clone(), 2), (Account::OwnerContributions, -2)],
            )
        };
        let mut c = books(
            vec![
                on("a", "0xa", "row 1"),
                on("b", "0xb", "AI: deposit"),
                on("g", "0xa", "call 4"),
            ],
            vec![],
            end,
        );
        let case = |tx: &str| Case {
            wallet: "0xw".into(),
            tx: tx.into(),
            block: 1,
            time: end - 86_400,
            date: String::new(),
            contract: None,
            function: String::new(),
            legs: vec![],
            logs_from: vec![],
            review_only: false,
            why: String::new(),
        };
        let verdict = Verdict {
            id: "0xa".into(),
            answer: Some("swap".into()),
            kind: Some("exchange".into()),
            agreement: 5,
            runs: 5,
            votes: Default::default(),
            moved: String::new(),
            reasons: vec![],
            errors: vec![],
            model: "m".into(),
            prompt: String::new(),
            facts: String::new(),
        };
        let b = c.booked.as_mut().unwrap();
        b.ai = vec![
            AiCase {
                case: case("0xa"),
                facts: String::new(),
                verdict: Some(verdict),
                user: None,
                booked: Some("swap".into()),
                why: String::new(),
            },
            AiCase {
                case: case("0xb"),
                facts: String::new(),
                verdict: None,
                user: Some(UserAnswer {
                    answer: "deposit".into(),
                    reason: None,
                    by: Some("Vlad".into()),
                }),
                booked: Some("deposit".into()),
                why: String::new(),
            },
        ];
        let b = c.booked.as_ref().unwrap();
        let frozen = freeze_booked(&RULES, b, &b.books.as_ref().unwrap().ifrs, 2026, "IFRS");
        let rule = |id: &str| frozen.iter().find(|j| j.id == id).unwrap().rule.clone();
        assert_eq!(rule("a"), "AI alone, 5 of 5: swap (row 1)");
        assert_eq!(rule("b"), "answered by Vlad: deposit");
        assert_eq!(rule("g"), "call 4");
    }

    /// A transaction answered with no Lite rule
    /// (a liquidity pool) is open until the owner's journal by hand books it
    /// on both bases; then it isn't, and the ERP file says who entered it.
    #[test]
    fn a_journal_by_hand_clears_an_answer_with_no_lite_rule() {
        use crate::real::decide::{AiCase, UserAnswer};
        use crate::real::events::{Event, Kind};
        use crate::real::harvest::Case;
        let end = day_end(period().end);
        let t = end - 86_400;
        let h = Account::Holding("native".into());
        let by_hand = Journal {
            tx: Some("0xl".into()),
            rule: HAND_RULE,
            ..journal(
                "ifrs-l",
                t,
                &[(h.clone(), -2), (Account::GainOnDisposal, 2)],
            )
        };
        let us = Journal {
            id: "usgaap-l".into(),
            ..by_hand.clone()
        };
        let mut c = books(vec![by_hand], vec![us], end);
        let b = c.booked.as_mut().unwrap();
        b.events = vec![Event {
            tx: Some("0xl".into()),
            block: 1,
            time: t,
            order: (0, 0),
            called: true,
            kind: Kind::Unbooked {
                why: "no rule".into(),
            },
            legs: vec![],
            unpriced: vec![],
            fee: Default::default(),
            fee_by_owner: Default::default(),
        }];
        b.ai = vec![AiCase {
            case: Case {
                wallet: "0xw".into(),
                tx: "0xl".into(),
                block: 1,
                time: t,
                date: String::new(),
                contract: None,
                function: String::new(),
                legs: vec![],
                logs_from: vec![],
                review_only: false,
                why: String::new(),
            },
            facts: String::new(),
            verdict: None,
            user: Some(UserAnswer {
                answer: "liquidity".into(),
                reason: None,
                by: Some("Vlad".into()),
            }),
            booked: None,
            why: String::new(),
        }];
        let open = |c: &Computed| {
            let cs = checks(
                &RULES,
                c,
                &[],
                &period(),
                &SyncState::default(),
                &with_reason(),
            );
            status(&cs, CheckId::NoOpenItems).clone()
        };
        match open(&c) {
            CheckStatus::Fail { detail, .. } => assert_eq!(
                detail,
                "1 open item. 1 is answered as Liquidity provision (LP), which the Lite version has no rule for: enter a journal by hand for it on AI decisions, with a reason; it is listed in the close pack"
            ),
            s => panic!("{s:?}"),
        }
        // Booked by hand on IFRS only: still open.
        let m = c.booked.as_mut().unwrap().books.as_mut().unwrap();
        m.ifrs.by_hand.insert("0xl".into(), "Vlad".into());
        assert!(matches!(open(&c), CheckStatus::Fail { .. }));
        let m = c.booked.as_mut().unwrap().books.as_mut().unwrap();
        m.us_gaap.by_hand.insert("0xl".into(), "Vlad".into());
        assert_eq!(open(&c), CheckStatus::Pass);

        let b = c.booked.as_ref().unwrap();
        let frozen = freeze_booked(&RULES, b, &b.books.as_ref().unwrap().ifrs, 2026, "IFRS");
        assert_eq!(
            frozen[0].rule,
            "journal by hand by Vlad (answered by Vlad: liquidity)"
        );
    }

    /// The close pack lists a journal by hand: who, when, why and its lines
    /// on each basis.
    #[test]
    fn the_close_pack_lists_a_journal_by_hand() {
        use dualbook_types::{AdjustmentLine, ByBasis, Choice, HandJournal, Money, TxRef};
        let money = |x: &str| Money {
            amount: x.parse().unwrap(),
            currency: "EUR".into(),
        };
        let line = |d: &str, c: &str| AdjustmentLine {
            code: "4400".into(),
            debit: d.parse().unwrap(),
            credit: c.parse().unwrap(),
        };
        let booking = Booking {
            id: "0xl".into(),
            tx: TxRef {
                chain: "ethereum".into(),
                hash: "0xl".into(),
                block: 1,
                date: NaiveDate::from_ymd_opt(2026, 1, 6).unwrap(),
            },
            what_happened: "16250 USDC out".into(),
            booked_as: Choice {
                id: "liquidity".into(),
                label: "Liquidity provision (LP)".into(),
                meaning: String::new(),
                booked: false,
            },
            why: String::new(),
            decided_by: DecidedBy::User {
                reason: None,
                name: Some("Vlad".into()),
            },
            amount: ByBasis {
                ifrs: money("13845.68"),
                us_gaap: money("13847.79"),
            },
            open: false,
            in_suspense: Some(ByBasis {
                ifrs: money("13845.68"),
                us_gaap: money("13847.79"),
            }),
            by_hand: Some(HandJournal {
                reason: "Into the Curve pool.".into(),
                by: "Vlad".into(),
                at: "2026-12-02T12:00:00Z".parse().unwrap(),
                lines: ByBasis {
                    ifrs: vec![line("13845.68", "0")],
                    us_gaap: vec![line("13847.79", "0")],
                },
                in_force: true,
            }),
        };
        let items = pack(&[booking]);
        assert_eq!(
            items[0].booked_as,
            "Booked by hand: Liquidity provision (LP)"
        );
        assert_eq!(
            items[0].by_hand.as_deref(),
            Some(
                "Vlad, 2 Dec 2026: Into the Curve pool. IFRS: Dr 4400 13845.68. US GAAP: Dr 4400 13847.79."
            )
        );
        let file = pack_file(&items);
        assert!(file.starts_with("date,transaction,what_happened,booked_as,decided_by,reason,ifrs_amount,us_gaap_amount,currency,journal_by_hand\n"));
        assert!(file.ends_with(",EUR,\"Vlad, 2 Dec 2026: Into the Curve pool. IFRS: Dr 4400 13845.68. US GAAP: Dr 4400 13847.79.\"\n"));
    }

    #[test]
    fn no_year_is_locked_without_the_books_currency_and_why() {
        let c = Computed::default();
        let status = |co: &Company| {
            checks(&RULES, &c, &[], &period(), &SyncState::default(), co)
                .into_iter()
                .find(|k| k.id == CheckId::CurrencyRecorded)
                .unwrap()
                .status
        };
        assert_eq!(status(&with_reason()), CheckStatus::Pass);
        let CheckStatus::Fail { detail, go_to } = status(&crate::real::settings::demo_company())
        else {
            panic!("an unexplained books currency must fail the check");
        };
        assert!(detail.contains("why the books are kept in EUR"), "{detail}");
        assert_eq!(go_to, Some(Screen::Setup));
    }

    fn journal(id: &str, time: i64, lines: &[(Account, i64)]) -> Journal {
        Journal {
            id: id.into(),
            time,
            date: chrono::DateTime::from_timestamp(time, 0)
                .unwrap()
                .date_naive(),
            tx: None,
            rule: "row 1",
            what: "test".into(),
            driver: Driver::None,
            lines: lines
                .iter()
                .map(|(a, n)| Line {
                    account: a.clone(),
                    amount: Decimal::from(*n),
                })
                .collect(),
        }
    }

    fn period() -> Period {
        Period {
            start: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            end: NaiveDate::from_ymd_opt(2026, 12, 31).unwrap(),
        }
    }

    fn books(ifrs: Vec<Journal>, us: Vec<Journal>, as_of: i64) -> Computed {
        let m = |journals| Measured {
            journals,
            ..Default::default()
        };
        Computed {
            booked: Some(Booked {
                as_of,
                opening: day_end(NaiveDate::from_ymd_opt(2025, 12, 31).unwrap()),
                books: Some(dualbook_types::ByBasis {
                    ifrs: m(ifrs),
                    us_gaap: m(us),
                }),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn status(cs: &[Check], id: CheckId) -> &CheckStatus {
        &cs.iter().find(|c| c.id == id).unwrap().status
    }

    #[test]
    fn a_clean_closed_period_passes_every_check() {
        let end = day_end(period().end);
        let h = Account::Holding("native".into());
        let before = journal(
            "ifrs-a",
            end - 400 * 86_400,
            &[(h.clone(), 5), (Account::OwnerContributions, -5)],
        );
        let inside = journal(
            "ifrs-b",
            end - 86_400,
            &[(h.clone(), 2), (Account::OwnerContributions, -2)],
        );
        let us = journal(
            "usgaap-b",
            end - 86_400,
            &[(h, 2), (Account::OwnerContributions, -2)],
        );
        let c = books(vec![before, inside], vec![us], end);
        let cs = checks(
            &RULES,
            &c,
            &[],
            &period(),
            &SyncState::default(),
            &with_reason(),
        );
        assert_eq!(cs.len(), 10);
        for ch in &cs {
            assert_eq!(ch.status, CheckStatus::Pass, "{}", ch.label);
        }
        // Only the period's journal is posted.
        let b = c.booked.as_ref().unwrap();
        let ids: Vec<&str> = postable(&b.books.as_ref().unwrap().ifrs, b)
            .iter()
            .map(|j| j.id.as_str())
            .collect();
        assert_eq!(ids, ["ifrs-b"]);
    }

    fn row(
        contract: &str,
        closing: &str,
        on_chain: &str,
        note: Option<&str>,
    ) -> dualbook_types::RollForwardRow {
        let u = |raw: &str| dualbook_types::Units {
            raw: raw.into(),
            decimals: 6,
        };
        dualbook_types::RollForwardRow {
            token: "cUSDCv3".into(),
            contract: Some(contract.into()),
            opening: u("0"),
            inflows: u("0"),
            outflows: u("0"),
            computed: u("0"),
            closing: u(closing),
            on_chain: u(on_chain),
            tie: if closing == on_chain {
                Tie::Ties
            } else {
                Tie::Differs { by: u("1") }
            },
            rate_check: None,
            note: note.map(String::from),
        }
    }

    #[test]
    fn an_emptied_receipt_token_passes_and_a_held_unpriced_one_fails() {
        let end = day_end(period().end);
        let mut c = books(vec![], vec![], end);
        let comet = "0xc3d688b66703497daa19211eedff47f25384cdc3";
        c.rows = vec![row(comet, "-32691030", "0", Some(EMPTIED_NOTE))];
        let cs = checks(
            &RULES,
            &c,
            &[],
            &period(),
            &SyncState::default(),
            &with_reason(),
        );
        assert_eq!(status(&cs, CheckId::TokensTie), &CheckStatus::Pass);
        assert_eq!(status(&cs, CheckId::PricesComplete), &CheckStatus::Pass);
        c.rows = vec![row(comet, "5000000", "5000000", None)];
        let cs = checks(
            &RULES,
            &c,
            &[],
            &period(),
            &SyncState::default(),
            &with_reason(),
        );
        assert!(matches!(
            status(&cs, CheckId::PricesComplete),
            CheckStatus::Fail { .. }
        ));
    }

    #[test]
    fn an_open_period_an_unbalanced_journal_and_a_repeated_id_fail() {
        let end = day_end(period().end);
        let h = Account::Holding("native".into());
        let bad = journal(
            "ifrs-x",
            end - 10 * 86_400,
            &[(h.clone(), 2), (Account::OwnerContributions, -1)],
        );
        let dup = journal(
            "ifrs-x",
            end - 10 * 86_400,
            &[(h, 1), (Account::OwnerContributions, -1)],
        );
        let c = books(vec![bad], vec![dup], end - 5 * 86_400);
        let cs = checks(
            &RULES,
            &c,
            &["0xa".into(), "0xb".into()],
            &period(),
            &SyncState::default(),
            &with_reason(),
        );
        assert!(matches!(
            status(&cs, CheckId::PeriodEnded),
            CheckStatus::Fail { .. }
        ));
        assert!(matches!(
            status(&cs, CheckId::JournalsBalance),
            CheckStatus::Fail { .. }
        ));
        assert!(matches!(
            status(&cs, CheckId::IdsUnique),
            CheckStatus::Fail { .. }
        ));
        assert!(matches!(
            status(&cs, CheckId::NoOpenItems),
            CheckStatus::Fail {
                go_to: Some(Screen::AiDecisions),
                ..
            }
        ));
        // The closing trial balance doesn't balance either.
        assert!(matches!(
            status(&cs, CheckId::TotalsMatchTrialBalance),
            CheckStatus::Fail { .. }
        ));
    }

    #[test]
    fn the_lock_numbers_journals_without_gaps_and_writes_a_balanced_file() {
        let end = day_end(period().end);
        let h = Account::Holding("native".into());
        let a = journal(
            "ifrs-a",
            end - 3 * 86_400,
            &[(h.clone(), 7), (Account::OwnerContributions, -7)],
        );
        let b = journal(
            "ifrs-b",
            end - 86_400,
            &[(Account::NetworkFees, 1), (h.clone(), -1)],
        );
        let u = journal(
            "usgaap-a",
            end - 3 * 86_400,
            &[(h, 7), (Account::OwnerContributions, -7)],
        );
        let c = books(vec![a, b], vec![u], end);
        let company = with_reason();
        let sign = LockSign {
            locked_by: "Vlad".into(),
            reviewed_by: None,
            reviewed_alone: true,
        };
        let (p, sync) = (period(), SyncState::default());
        let input = |c, sign| LockInput {
            rules: &RULES,
            computed: c,
            questions: &[],
            period: &p,
            sync: &sync,
            company: &company,
            sign,
            user_name: Some("vlad"),
            reviews: &[],
            booked: &[],
            evidence_seq: 42,
            evidence_head: "abc",
            now: chrono::DateTime::from_timestamp(end + 86_400, 0).unwrap(),
        };
        // No review recorded: refused.
        let unsigned = LockSign {
            locked_by: "Vlad".into(),
            ..Default::default()
        };
        assert!(
            build_lock(input(&c, &unsigned))
                .err()
                .unwrap()
                .contains("reviewed the close pack")
        );
        // Only under the name on Setup.
        let other = LockSign {
            locked_by: "Ann".into(),
            ..sign.clone()
        };
        assert!(
            build_lock(input(&c, &other))
                .err()
                .unwrap()
                .contains("name on the Setup screen, vlad")
        );
        assert!(
            build_lock(LockInput {
                user_name: None,
                ..input(&c, &sign)
            })
            .is_err()
        );
        let lock = build_lock(input(&c, &sign)).unwrap();
        assert_eq!(lock.record.manifest.locked_by, "Vlad");
        assert!(lock.record.manifest.reviewed_alone);
        assert!(lock.record.manifest.engine.contains("commit"));
        let r = &lock.record;
        let numbers: Vec<&str> = r.journals.ifrs.iter().map(|j| j.number.as_str()).collect();
        assert_eq!(numbers, ["IFRS-2026/000001", "IFRS-2026/000002"]);
        assert_eq!(r.journals.ifrs[1].lines[0].code, "6300");
        assert_eq!(r.journals.ifrs[1].lines[1].code, "1100-ETH");
        let f = &r.manifest.files.ifrs;
        assert_eq!(
            (f.journals, f.lines, f.debit, f.credit),
            (2, 4, Decimal::from(8), Decimal::from(8))
        );
        let (name, text) = &lock.files[0];
        assert_eq!(name, "journals-ifrs-2026.csv");
        assert!(text.starts_with(ERP_COLUMNS));
        assert_eq!(text.lines().count(), 5);
        assert_eq!(f.sha256, dualbook_evidence::sha256_hex(text.as_bytes()));
        // The same books give the same journals.
        assert_eq!(still_matches(&RULES, &c, r), Some(true));
        // Each row says its line in the journal, its month and the company.
        let row = text.lines().nth(2).unwrap();
        assert!(row.starts_with("IFRS,IFRS-2026/000001,2,ifrs-a,"));
        assert!(row.contains(",2026-12,Demo company (illustrative),"));
        // An open period can't be locked.
        let open = books(vec![], vec![], end - 86_400);
        let refused = build_lock(input(&open, &sign));
        assert!(refused.err().unwrap().contains("The period is over"));
    }

    #[test]
    fn a_wallet_not_read_a_running_sync_or_suspense_fails() {
        let end = day_end(period().end);
        let h = Account::Holding("native".into());
        let j = journal(
            "ifrs-a",
            end - 86_400,
            &[(h.clone(), 2), (Account::Suspense, -2)],
        );
        let mut c = books(vec![j], vec![], end);
        c.not_synced = vec!["0x1234567890abcdef1234567890abcdef12345678".into()];
        let sync = SyncState {
            running: true,
            failed: None,
        };
        let cs = checks(&RULES, &c, &[], &period(), &sync, &with_reason());
        let CheckStatus::Fail { detail, .. } = status(&cs, CheckId::WalletsComplete) else {
            panic!("passes");
        };
        assert!(detail.contains("1 wallet is not read") && detail.contains("a sync is running"));
        assert!(matches!(
            status(&cs, CheckId::SuspenseNil),
            CheckStatus::Fail { .. }
        ));
        c.not_synced.clear();
        let failed = SyncState {
            running: false,
            failed: Some("Etherscan: down.".into()),
        };
        let cs = checks(&RULES, &c, &[], &period(), &failed, &with_reason());
        assert!(matches!(
            status(&cs, CheckId::WalletsComplete),
            CheckStatus::Fail { .. }
        ));
    }

    #[test]
    fn the_reviewer_is_someone_else_or_the_owner_alone() {
        let s = |by: &str, reviewer: Option<&str>, alone| LockSign {
            locked_by: by.into(),
            reviewed_by: reviewer.map(String::from),
            reviewed_alone: alone,
        };
        assert!(signed(&s("  ", Some("Ann"), false)).is_err());
        assert!(signed(&s("Vlad", None, false)).is_err());
        assert!(signed(&s("Vlad", Some("vlad"), false)).is_err());
        let ok = signed(&s(" Vlad  T ", Some("Ann"), true)).unwrap();
        assert_eq!(
            (
                ok.locked_by.as_str(),
                ok.reviewed_by.as_deref(),
                ok.reviewed_alone
            ),
            ("Vlad T", Some("Ann"), false)
        );
        assert!(signed(&s("Vlad", None, true)).unwrap().reviewed_alone);
    }

    #[test]
    fn an_unreadable_lock_counts_as_locked() {
        let ev = Evidence::in_memory().unwrap();
        assert!(frozen_by(&ev).is_none());
        ev.add(
            Kind::Decision,
            crate::real::settings::USER,
            "lock 2026",
            b"{\"a later format\": 1}",
        )
        .unwrap();
        let l = locks(&ev).unwrap();
        assert!(matches!(l.get("lock 2026"), Some(Found::Unreadable { .. })));
        assert!(frozen_by(&ev).unwrap().contains("2026 is locked"));
    }

    /// An adjustment record this version can't read stops the books, as an
    /// unreadable lock does: never dropped, so its number isn't given again.
    #[test]
    fn an_unreadable_adjustment_stops_the_books() {
        let ev = Evidence::in_memory().unwrap();
        assert!(adjustment_records(&ev, &period()).unwrap().is_empty());
        ev.add(
            Kind::Decision,
            crate::real::settings::USER,
            &adjustment_key(&period()),
            b"{\"a later format\": 1}",
        )
        .unwrap();
        let why = adjustment_records(&ev, &period()).unwrap_err();
        assert!(why.contains("can't read") && why.contains("stop"), "{why}");
    }

    #[test]
    fn an_adjustment_is_checked_and_numbered_on_from_the_lock() {
        use dualbook_types::{AdjustmentInput, AdjustmentLine};
        let end = day_end(period().end);
        let h = Account::Holding("native".into());
        let a = journal(
            "ifrs-a",
            end - 3 * 86_400,
            &[(h.clone(), 7), (Account::OwnerContributions, -7)],
        );
        let u = journal(
            "usgaap-a",
            end - 3 * 86_400,
            &[(h, 7), (Account::OwnerContributions, -7)],
        );
        let c = books(vec![a], vec![u], end);
        let m = c.booked.as_ref().unwrap().books.as_ref().unwrap();
        let line = |code: &str, d: i64, cr: i64| AdjustmentLine {
            code: code.into(),
            debit: Decimal::new(d, 2),
            credit: Decimal::new(cr, 2),
        };
        let input = |lines, reason: &str| AdjustmentInput {
            basis: None,
            date: period().end,
            reason: reason.into(),
            lines,
        };
        let good = input(
            vec![line("6300", 1250, 0), line("1100-ETH", 0, 1250)],
            " audit  adjustment 1 ",
        );
        let ok = check_adjustment(&RULES, &good, &period(), m).unwrap();
        assert_eq!(ok.reason, "audit adjustment 1");
        assert!(
            check_adjustment(
                &RULES,
                &input(vec![line("6300", 1250, 0), line("1100-ETH", 0, 1200)], "x"),
                &period(),
                m
            )
            .is_err()
        );
        assert!(
            check_adjustment(
                &RULES,
                &input(vec![line("6300", 1250, 0), line("1100-ETH", 0, 1250)], "  "),
                &period(),
                m
            )
            .is_err()
        );
        assert!(
            check_adjustment(
                &RULES,
                &input(vec![line("9999", 1250, 0), line("1100-ETH", 0, 1250)], "x"),
                &period(),
                m
            )
            .is_err()
        );
        assert!(
            check_adjustment(
                &RULES,
                &input(
                    vec![line("6300", 1250, 1250), line("1100-ETH", 0, 1250)],
                    "x"
                ),
                &period(),
                m
            )
            .is_err()
        );
        let mut early = good.clone();
        early.date = period().start - chrono::Days::new(1);
        assert!(check_adjustment(&RULES, &early, &period(), m).is_err());
        // Numbered on from the locked journals, per basis. A named reviewer
        // must have left their own mark on this close pack first.
        let company = with_reason();
        let sign = LockSign {
            locked_by: "Vlad".into(),
            reviewed_by: Some("Ann".into()),
            reviewed_alone: false,
        };
        let mark = |sha: &str| ReviewRecord {
            by: "ann".into(),
            close_pack_sha256: sha.into(),
            at: chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
        };
        let pack_sha =
            dualbook_evidence::sha256_hex(close_pack_text(&RULES, &c, &[], "EUR").as_bytes());
        let lock_with = |reviews: &[ReviewRecord]| {
            build_lock(LockInput {
                rules: &RULES,
                computed: &c,
                questions: &[],
                period: &period(),
                sync: &SyncState::default(),
                company: &company,
                sign: &sign,
                user_name: Some("Vlad"),
                reviews,
                booked: &[],
                evidence_seq: 1,
                evidence_head: "abc",
                now: chrono::Utc::now(),
            })
        };
        assert!(
            lock_with(&[])
                .err()
                .unwrap()
                .contains("Ann hasn't recorded a review")
        );
        assert!(
            lock_with(&[mark("an earlier pack")])
                .err()
                .unwrap()
                .contains("earlier close pack")
        );
        let lock = lock_with(&[mark("an earlier pack"), mark(&pack_sha)]).unwrap();
        assert_eq!(lock.record.manifest.review_at, Some(mark("").at));
        assert!(
            lock.record
                .manifest
                .reviewed()
                .contains("their review of this pack recorded")
        );
        let first = next_numbers(&lock.record, &[], None);
        assert_eq!(first, ["IFRS-2026/000002", "USGAAP-2026/000002"]);
        let rec = AdjustmentRecord {
            input: ok,
            by: "Vlad".into(),
            at: chrono::Utc::now(),
            numbers: first,
        };
        assert_eq!(
            next_numbers(
                &lock.record,
                std::slice::from_ref(&rec),
                Some(Basis::UsGaap)
            ),
            ["USGAAP-2026/000003"]
        );
        // It posts on both bases, outside the locked journals.
        let js = adjustment_journals(&RULES, &rec, m).unwrap();
        assert_eq!(js.len(), 2);
        assert!(js.iter().all(|(_, j)| is_adjustment(j)
            && j.lines.iter().map(|l| l.amount).sum::<Decimal>().is_zero()));
    }

    #[test]
    fn a_description_with_a_comma_is_quoted() {
        assert_eq!(field("Swap: 1 ETH, 2 USDC"), "\"Swap: 1 ETH, 2 USDC\"");
        assert_eq!(field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(field("plain"), "plain");
    }
}
