//! The notes to the statements, per basis, in the currency the statements
//! are shown in: the functional currency, or the presentation currency with
//! every amount translated as the statements are (balances at the closing
//! rate, flows at each day's rate, the exchange difference in each
//! reconciliation; IAS 21.39-40, ASC 830-30-45-3). The ones the Lite
//! version covers:
//!
//! IFRS: policies (IAS 1.117); the IAS 38.118 reconciliation with gross
//! amounts and accumulated impairment; impairment by pool with its cause and
//! technique (IAS 36.126, 36.130); the indefinite useful life (IAS 38.122(a));
//! Aave borrowing with its reconciliation (IAS 7.44A) and the deposits
//! pledged (IAS 38.122(d)); non-cash flows (IAS 7.43); judgments and the main
//! estimate (IAS 1.122, 1.125); IFRS 18 not yet applied (IAS 8.30).
//! US GAAP: policies (ASC 235-10-50-1); the ASC 350-60 rollforward with
//! realized gains (ASC 350-60-50-4); the other crypto assets and receivables;
//! the holdings (ASC 350-60-50-1, 50-2(a)); the stETH and wstETH impairment
//! (ASC 350-30-50-3); fair-value levels with techniques (ASC 820-10-50-2);
//! Aave borrowing as host and embedded derivative (ASC 815-15); non-cash
//! flows (ASC 230-10-50-3); judgments and the main estimate (ASC 275-10-50).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDate;
use dualbook_types::{Basis, ByBasis, Company, LineKind, Note, NoteCell, NoteRow, NoteTable};
use num_traits::Zero;
use rust_decimal::Decimal;

use super::books::Booked;
use super::close::{is_adjustment, postable};
use super::measure::{
    Account, DEPOSIT_PREFIX, HAND_RULE, Holding, Journal, Line, Measured, UNPRICED_PREFIX,
    UNPRICED_SWAP_RULE, date_of, pool_decimals, pool_symbol, round2, token_of,
};
use super::reports::{group, pl_line};
use super::rules::{Behaviour, JudgmentRule, Price, Rules, UsClass};

/// What happened to the holdings in one journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Movement {
    FromOwner,
    Exchanged,
    Converted,
    Borrowed,
    StakingRewards,
    AaveInterest,
    ProtocolWithdrawals,
    Repaid,
    ToOwner,
    NetworkFees,
    Remeasured,
    ImpairmentLosses,
    ImpairmentReversals,
    UnitsLost,
    Suspense,
    Other,
    /// An adjustment journal posted after the lock (IAS 10.8-9;
    /// ASC 855-10-25-1).
    Adjustment,
    /// A transaction the owner booked with a journal by hand before the
    /// lock (an answer with no Lite rule, such as a liquidity pool).
    ByHand,
}

impl Movement {
    /// The row labels for what came in and what went out.
    fn labels(self) -> (&'static str, &'static str) {
        match self {
            Movement::FromOwner => (
                "Additions: received from the owner",
                "Returned to the owner",
            ),
            Movement::Exchanged => (
                "Additions: acquired in exchange for other crypto",
                "Disposals: given in exchange for other crypto",
            ),
            Movement::Converted => (
                "Converted in (wrapped, staked, deposited or withdrawn)",
                "Converted out (wrapped, staked, deposited or withdrawn)",
            ),
            Movement::Borrowed => ("Additions: borrowed from Aave", "Disposals: on borrowing"),
            Movement::StakingRewards => ("Additions: staking rewards", "Staking rewards, reversed"),
            Movement::AaveInterest => (
                "Additions: interest on Aave deposits",
                "Interest on Aave deposits, reversed",
            ),
            Movement::ProtocolWithdrawals => (
                "Back from other protocols, with any income",
                "Given to other protocols",
            ),
            Movement::Repaid => (
                "Additions: on repaying Aave",
                "Disposals: paid back to Aave",
            ),
            Movement::ToOwner => (
                "Additions: on distributions",
                "Disposals: distributed to the owner",
            ),
            Movement::NetworkFees => (
                "Additions: on network fees",
                "Disposals: spent on network fees",
            ),
            Movement::Remeasured => (
                "Gains: remeasured to fair value",
                "Losses: remeasured to fair value",
            ),
            Movement::ImpairmentLosses => ("Impairment losses, reversed", "Impairment losses"),
            Movement::ImpairmentReversals => {
                ("Impairment reversals", "Impairment reversals, undone")
            }
            Movement::UnitsLost => (
                "Units found",
                "Disposals: units lost (rounding and slashing)",
            ),
            Movement::Suspense => ("Unresolved", "Unresolved"),
            Movement::Other => ("Other additions", "Other disposals"),
            Movement::Adjustment => ("Adjustment after the lock", "Adjustment after the lock"),
            Movement::ByHand => (
                "Additions: in transactions booked by hand",
                "Disposals: in transactions booked by hand",
            ),
        }
    }
    /// Shown as one net row rather than in and out.
    fn net(self) -> bool {
        matches!(
            self,
            Movement::ImpairmentLosses
                | Movement::ImpairmentReversals
                | Movement::Suspense
                | Movement::Adjustment
        )
    }
}

/// The movement a journal records, from the accounts it touches.
pub fn movement(j: &Journal) -> Movement {
    let has = |f: &dyn Fn(&Account) -> bool| j.lines.iter().any(|l| f(&l.account));
    let holdings = j
        .lines
        .iter()
        .filter(|l| matches!(l.account, Account::Holding(_)))
        .count();
    if is_adjustment(j) {
        Movement::Adjustment
    } else if j.rule == HAND_RULE {
        Movement::ByHand
    } else if j.rule == UNPRICED_SWAP_RULE {
        // An answered swap with a token on no price list, or the sale of
        // one that came in for nothing: crypto for other crypto.
        Movement::Exchanged
    } else if has(&|a| *a == Account::ImpairmentLoss) {
        Movement::ImpairmentLosses
    } else if has(&|a| *a == Account::ImpairmentReversal) {
        Movement::ImpairmentReversals
    } else if has(&|a| *a == Account::OwnerContributions) {
        Movement::FromOwner
    } else if has(&|a| *a == Account::Distributions) {
        Movement::ToOwner
    } else if has(&|a| matches!(a, Account::NetworkFees | Account::NetworkFeesFailed)) {
        Movement::NetworkFees
    } else if has(&|a| *a == Account::StakingIncome) {
        Movement::StakingRewards
    } else if has(&|a| *a == Account::LendingIncome) {
        Movement::AaveInterest
    } else if has(&|a| *a == Account::ProtocolIncome) {
        Movement::ProtocolWithdrawals
    } else if has(&|a| *a == Account::Suspense) {
        Movement::Suspense
    } else if has(&|a| *a == Account::UnitsLost) {
        Movement::UnitsLost
    } else if has(&|a| *a == Account::FinanceCost)
        || (holdings == 0 && has(&|a| matches!(a, Account::Borrowing(_))))
    {
        // Interest, or a remeasurement of the borrowing: no crypto moves.
        Movement::Other
    } else if let Some(b) = j
        .lines
        .iter()
        .find(|l| matches!(l.account, Account::Borrowing(_)))
    {
        if b.amount.is_sign_negative() {
            Movement::Borrowed
        } else {
            Movement::Repaid
        }
    } else if holdings == 1
        && has(&|a| {
            matches!(
                a,
                Account::FairValueRemeasurement | Account::ReceivableRemeasurement
            )
        })
    {
        Movement::Remeasured
    } else if j.rule == "row 1"
        || j.rule == "call 4"
        || (has(&|a| matches!(a, Account::GainOnDisposal | Account::GainOnDerecognition))
            && j.rule != "call 2")
    {
        Movement::Exchanged
    } else if holdings >= 2 {
        Movement::Converted
    } else {
        Movement::Other
    }
}

/// The journals the notes read: the period's as the lock posts them, and
/// the adjustments after it, so that each reconciliation ties to the
/// statements.
fn noted<'a>(m: &'a Measured, b: &Booked) -> Vec<&'a Journal> {
    let mut out = postable(m, b);
    out.extend(super::close::adjustments(m));
    out
}

/// The books with the adjustments after the lock in the closing positions:
/// each adjustment line on a holding changes its carrying amount, and its
/// gross amount too unless the adjustment is to impairment; a line on a
/// borrowing changes what is owed. A US GAAP holding at fair value keeps
/// its fair value equal to its carrying amount.
fn with_adjustments<'a>(rules: &Rules, m: &'a Measured, basis: Basis) -> Cow<'a, Measured> {
    let adjustments = super::close::adjustments(m);
    if adjustments.is_empty() {
        return Cow::Borrowed(m);
    }
    let mut out = m.clone();
    for j in adjustments {
        let impairment = j.lines.iter().any(|l| {
            matches!(
                l.account,
                Account::ImpairmentLoss | Account::ImpairmentReversal
            )
        });
        for l in &j.lines {
            let (pool, carrying, cost, derivative) = match &l.account {
                Account::Holding(p) => (
                    p,
                    l.amount,
                    if impairment { Decimal::ZERO } else { l.amount },
                    Decimal::ZERO,
                ),
                Account::Borrowing(p) => (p, -l.amount, -l.amount, Decimal::ZERO),
                Account::EmbeddedDerivative(p) => (p, Decimal::ZERO, Decimal::ZERO, -l.amount),
                _ => continue,
            };
            let at = match out.holdings.iter().position(|h| &h.pool == pool) {
                Some(i) => i,
                None => {
                    out.holdings.push(Holding {
                        pool: pool.clone(),
                        units: num_bigint::BigInt::zero(),
                        carrying: Decimal::ZERO,
                        cost: Decimal::ZERO,
                        derivative: Decimal::ZERO,
                        fair_value: None,
                        level: None,
                    });
                    out.holdings.len() - 1
                }
            };
            let fair = basis == Basis::UsGaap && us_fair_value(rules, pool);
            let h = &mut out.holdings[at];
            h.carrying += carrying;
            h.cost += cost;
            h.derivative += derivative;
            if fair {
                h.fair_value = h.fair_value.map(|f| f + carrying);
            }
        }
    }
    Cow::Owned(out)
}

/// The rows of a table by pool for the adjustments after the lock that
/// touch `accounts`: (pool, decrease, increase) of each holding.
fn adjusted_pools(
    m: &Measured,
    accounts: &dyn Fn(&Account) -> bool,
) -> BTreeMap<String, (Decimal, Decimal)> {
    let mut out: BTreeMap<String, (Decimal, Decimal)> = BTreeMap::new();
    for j in super::close::adjustments(m) {
        if !j.lines.iter().any(|l| accounts(&l.account)) {
            continue;
        }
        for l in &j.lines {
            if let Account::Holding(p) = &l.account {
                let e = out.entry(p.clone()).or_default();
                if l.amount.is_sign_negative() {
                    e.0 -= l.amount;
                } else {
                    e.1 += l.amount;
                }
            }
        }
    }
    out
}

/// A figure in cents. In the presentation currency the translated lines
/// aren't rounded one by one, so a note adds the same lines as the
/// statements and rounds once, as they do.
fn money(x: Decimal) -> NoteCell {
    NoteCell::Money(round2(x))
}

/// Parts of a total, each in cents, and the total rounded once from the
/// exact sum, as the statements round it. A cent the parts' rounding leaves
/// over goes on the largest part, so the parts still add up to the total.
fn cast(exact: &[Decimal]) -> (Vec<Decimal>, Decimal) {
    let total = round2(exact.iter().sum());
    let mut parts: Vec<Decimal> = exact.iter().map(|x| round2(*x)).collect();
    let left = total - parts.iter().sum::<Decimal>();
    if !left.is_zero()
        && let Some(k) = (0..parts.len()).max_by_key(|k| exact[*k].abs())
    {
        parts[k] += left;
    }
    (parts, total)
}

/// A money cell's amount; zero for any other cell.
fn amount(c: &NoteCell) -> Decimal {
    match c {
        NoteCell::Money(x) => *x,
        _ => Decimal::ZERO,
    }
}

fn text(s: impl Into<String>) -> NoteCell {
    NoteCell::Text(s.into())
}

fn row(label: impl Into<String>, cells: Vec<NoteCell>, kind: LineKind) -> NoteRow {
    NoteRow {
        label: label.into(),
        cells,
        kind,
    }
}

fn symbol(rules: &Rules, pool: &str) -> String {
    pool_symbol(rules, pool)
}

fn is_debt(rules: &Rules, pool: &str) -> bool {
    rules
        .token(pool)
        .is_some_and(|t| t.behaviour == Behaviour::AaveDebt)
}

/// The US GAAP class of a pool: ASC 350-60 at fair value, or not.
fn us_fair_value(rules: &Rules, pool: &str) -> bool {
    !pool.starts_with(DEPOSIT_PREFIX)
        && !pool.starts_with(UNPRICED_PREFIX)
        && !is_debt(rules, pool)
        && rules
            .token(pool)
            .is_none_or(|t| t.us_gaap == UsClass::FairValue)
}

/// How a pool's price is found, in a phrase: the valuation technique and
/// inputs for a fair-value level.
pub fn technique(rules: &Rules, pool: &str) -> String {
    let books = super::currency::books();
    let Some(t) = rules.token(token_of(pool)) else {
        return "no price rule".into();
    };
    match t.price {
        Price::Okx => {
            let Some((legs, _)) = t.legs(&books) else {
                return format!("no {books} market on the price list");
            };
            let text = super::rules::legs_text(&legs);
            match (&t.market_of, legs.len()) {
                (Some(m), _) => format!("{text}, {m}'s market: one {} for one {m}", t.symbol),
                (None, 1) => format!("{text}, last trade"),
                (None, _) => text,
            }
        }
        Price::LookThrough => {
            let under = t.underlying.clone().unwrap_or_default();
            let u = rules
                .token(&under)
                .map(|u| u.symbol.clone())
                .unwrap_or_else(|| "ETH".into());
            let rate = match &t.rate {
                Some(call) => format!(" × {} from the contract", call.trim_end_matches("()")),
                None => String::new(),
            };
            format!("units × {u} price{rate}; {u}: {}", technique(rules, &under))
        }
    }
}

/// Every holdings line of the period's journals by movement and class, in
/// and out apart: (movement, class) → (in, out).
fn movements(
    rules: &Rules,
    m: &Measured,
    b: &Booked,
    basis: Basis,
    keep: &dyn Fn(&str) -> bool,
) -> BTreeMap<(Movement, &'static str), (Decimal, Decimal)> {
    let mut out: BTreeMap<(Movement, &'static str), (Decimal, Decimal)> = BTreeMap::new();
    for j in noted(m, b) {
        let mv = movement(j);
        for l in &j.lines {
            if let Account::Holding(p) = &l.account {
                if !keep(p) {
                    continue;
                }
                let (k, _) = group(rules, p, basis);
                let e = out.entry((mv, k)).or_default();
                if l.amount.is_sign_negative() {
                    e.1 += l.amount;
                } else {
                    e.0 += l.amount;
                }
            }
        }
    }
    out
}

const CLASS_ORDER: [&str; 8] = [
    "eth",
    "weth",
    "staked_eth",
    "stablecoins",
    "other_crypto",
    "unpriced",
    "aave_deposits",
    "protocol_deposits",
];

/// Sums over holdings by class: (carrying, gross).
fn positions(
    rules: &Rules,
    hs: &[Holding],
    basis: Basis,
    keep: &dyn Fn(&str) -> bool,
) -> BTreeMap<&'static str, (Decimal, Decimal)> {
    let mut out: BTreeMap<&'static str, (Decimal, Decimal)> = BTreeMap::new();
    for h in hs
        .iter()
        .filter(|h| keep(&h.pool) && !is_debt(rules, &h.pool))
    {
        let (k, _) = group(rules, &h.pool, basis);
        let e = out.entry(k).or_default();
        e.0 += h.carrying;
        e.1 += h.cost;
    }
    out
}

/// The holdings at the start of the period: the year end the books opened on.
fn opening(m: &Measured, b: &Booked) -> Vec<Holding> {
    m.year_ends.get(&b.opening).cloned().unwrap_or_default()
}

/// A reconciliation table: one column per class and a total. `gross` adds
/// the gross carrying amount and accumulated impairment at both ends
/// (IAS 38.118(c)); `suspense` labels the unresolved row.
fn reconciliation(
    rules: &Rules,
    m: &Measured,
    b: &Booked,
    basis: Basis,
    keep: &dyn Fn(&str) -> bool,
    gross: bool,
    suspense: &str,
) -> NoteTable {
    let start = opening(m, b);
    let open = positions(rules, &start, basis, keep);
    let close = positions(rules, &m.holdings, basis, keep);
    let moves = movements(rules, m, b, basis, keep);
    let mut labels: BTreeMap<&'static str, &'static str> = BTreeMap::new();
    for h in start.iter().chain(m.holdings.iter()) {
        if keep(&h.pool) && !is_debt(rules, &h.pool) && !(h.carrying.is_zero() && h.cost.is_zero())
        {
            let (k, l) = group(rules, &h.pool, basis);
            labels.insert(k, l);
        }
    }
    for j in noted(m, b) {
        for l in &j.lines {
            if let Account::Holding(p) = &l.account
                && keep(p)
            {
                let (k, lab) = group(rules, p, basis);
                labels.insert(k, lab);
            }
        }
    }
    let mut classes: Vec<&'static str> = labels.keys().copied().collect();
    classes.sort_by_key(|k| CLASS_ORDER.iter().position(|o| o == k).unwrap_or(99));
    let cells = |f: &dyn Fn(&'static str) -> Decimal| -> Vec<NoteCell> {
        let exact: Vec<Decimal> = classes.iter().map(|k| f(k)).collect();
        let (parts, total) = cast(&exact);
        parts.into_iter().chain([total]).map(money).collect()
    };
    let zero = |c: &[NoteCell]| c.iter().all(|x| *x == NoteCell::Money(Decimal::ZERO));
    let mut rows = Vec::new();
    if gross {
        rows.push(row(
            "Gross carrying amount at the start",
            cells(&|k| open.get(k).map(|x| x.1).unwrap_or_default()),
            LineKind::Item,
        ));
        rows.push(row(
            "Accumulated impairment at the start",
            cells(&|k| open.get(k).map(|x| x.0 - x.1).unwrap_or_default()),
            LineKind::Item,
        ));
    }
    rows.push(row(
        "Carrying amount at the start",
        cells(&|k| open.get(k).map(|x| x.0).unwrap_or_default()),
        LineKind::Subtotal,
    ));
    let kinds: BTreeSet<Movement> = moves.keys().map(|(m, _)| *m).collect();
    for mv in kinds {
        let get = |k: &'static str, pick: fn(&(Decimal, Decimal)) -> Decimal| {
            moves.get(&(mv, k)).map(pick).unwrap_or_default()
        };
        if mv.net() {
            let c = cells(&|k| get(k, |x| x.0 + x.1));
            if !zero(&c) {
                let label = if mv == Movement::Suspense {
                    suspense
                } else {
                    mv.labels().1
                };
                rows.push(row(label, c, LineKind::Item));
            }
            continue;
        }
        let (lin, lout) = mv.labels();
        let cin = cells(&|k| get(k, |x| x.0));
        if !zero(&cin) {
            rows.push(row(lin, cin, LineKind::Item));
        }
        let cout = cells(&|k| get(k, |x| x.1));
        if !zero(&cout) {
            rows.push(row(lout, cout, LineKind::Item));
        }
    }
    rows.push(row(
        "Carrying amount at the end",
        cells(&|k| close.get(k).map(|x| x.0).unwrap_or_default()),
        LineKind::Total,
    ));
    if gross {
        rows.push(row(
            "Gross carrying amount at the end",
            cells(&|k| close.get(k).map(|x| x.1).unwrap_or_default()),
            LineKind::Item,
        ));
        rows.push(row(
            "Accumulated impairment at the end",
            cells(&|k| close.get(k).map(|x| x.0 - x.1).unwrap_or_default()),
            LineKind::Item,
        ));
    }
    // In the presentation currency the movements are at each day's rate and
    // the balances at their dates' rates: the rest is the exchange
    // difference on translation (IAS 38.118(e)(vii)), from the figures as
    // shown, so each column adds up. None in the functional currency, where
    // every holdings line is one movement.
    let end_at = rows.len() - if gross { 3 } else { 1 };
    let start_at = if gross { 2 } else { 0 };
    let fx: Vec<NoteCell> = (0..=classes.len())
        .map(|c| {
            money(
                amount(&rows[end_at].cells[c])
                    - rows[start_at..end_at]
                        .iter()
                        .map(|r| amount(&r.cells[c]))
                        .sum::<Decimal>(),
            )
        })
        .collect();
    if !zero(&fx) {
        rows.insert(
            end_at,
            row("Exchange differences on translation", fx, LineKind::Item),
        );
    }
    let mut columns: Vec<String> = classes.iter().map(|k| labels[k].to_string()).collect();
    columns.push("Total".into());
    NoteTable {
        caption: None,
        columns,
        rows,
    }
}

/// A holding's amounts at a rate.
fn at_rate(h: &Holding, r: Decimal) -> Holding {
    Holding {
        carrying: round2(h.carrying * r),
        cost: round2(h.cost * r),
        derivative: round2(h.derivative * r),
        fair_value: h.fair_value.map(|f| round2(f * r)),
        ..h.clone()
    }
}

/// The books in the presentation currency, for its notes: every journal
/// line at its day's rate, the closing positions (with any adjustments
/// after the lock) at the closing rate and each year end's at that day's
/// rate, as the statements translate them.
pub fn translated(rules: &Rules, b: &Booked) -> Booked {
    let rate = |d: NaiveDate| b.rates.on(d).unwrap_or(Decimal::ONE);
    let closing = rate(date_of(b.as_of));
    let m = |m: &Measured, basis: Basis| Measured {
        journals: m
            .journals
            .iter()
            .map(|j| {
                let r = rate(j.date);
                Journal {
                    lines: j
                        .lines
                        .iter()
                        // Not rounded line by line: the statements add the
                        // translated lines first and round the total, so a
                        // note adding the same lines gives the same figure.
                        .map(|l| Line {
                            account: l.account.clone(),
                            amount: l.amount * r,
                        })
                        .collect(),
                    ..j.clone()
                }
            })
            .collect(),
        holdings: with_adjustments(rules, m, basis)
            .holdings
            .iter()
            .map(|h| at_rate(h, closing))
            .collect(),
        year_ends: m
            .year_ends
            .iter()
            .map(|(t, hs)| {
                (
                    *t,
                    hs.iter().map(|h| at_rate(h, rate(date_of(*t)))).collect(),
                )
            })
            .collect(),
        missing_prices: m.missing_prices.clone(),
        dust: m.dust.clone(),
        dust_times: m.dust_times.clone(),
        gas: BTreeMap::new(),
        unbooked: m.unbooked.clone(),
        by_hand: m.by_hand.clone(),
    };
    Booked {
        as_of: b.as_of,
        as_of_block: b.as_of_block,
        opening: b.opening,
        events: Vec::new(),
        books: b.books.as_ref().map(|x| ByBasis {
            ifrs: m(&x.ifrs, Basis::Ifrs),
            us_gaap: m(&x.us_gaap, Basis::UsGaap),
        }),
        alternatives: BTreeMap::new(),
        rates: b.rates.clone(),
        prices: b.prices.clone(),
        checks: b.checks.clone(),
        ai: b.ai.clone(),
        shortfall_prices: b.shortfall_prices.clone(),
    }
}

/// The tokens held or moved in the period, and their behaviours.
fn touched(rules: &Rules, m: &Measured, b: &Booked) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut add = |p: &str| {
        let t = token_of(p).to_string();
        if let Some(r) = rules.token(&t) {
            let behaviour = match r.behaviour {
                Behaviour::AaveDebt => "aave-debt",
                Behaviour::AaveSupply => "aave-supply",
                Behaviour::Steth => "steth",
                _ => "",
            };
            if !behaviour.is_empty() {
                out.insert(behaviour.to_string());
            }
        }
        out.insert(t);
    };
    for h in m.holdings.iter().filter(|h| !h.units.is_zero()) {
        add(&h.pool);
    }
    for j in noted(m, b) {
        for l in &j.lines {
            if let Account::Holding(p) | Account::Borrowing(p) = &l.account {
                add(p);
            }
        }
    }
    out
}

/// The P&L caption an account's amounts sit in, on a basis.
fn caption(a: &Account, basis: Basis) -> String {
    pl_line(a, basis)
        .map(|(_, _, l)| l.to_string())
        .unwrap_or_default()
}

type NoteFn<'a> = dyn Fn(&str, &str, &str, Vec<String>, Vec<NoteTable>) -> Note + 'a;

/// Every note on one basis, in `currency`: the books currency, or the
/// presentation currency when `b` is [`translated`]. `dust_transfers`: the
/// period's dust count.
pub fn notes(
    rules: &Rules,
    b: &Booked,
    basis: Basis,
    company: &Company,
    currency: &str,
    dust_transfers: u32,
) -> Vec<Note> {
    let Some(books) = &b.books else {
        return Vec::new();
    };
    // The closing positions with the adjustments after the lock; in the
    // presentation currency [`translated`] has already added them, at the
    // closing rate as the statements do.
    let adjusted = if currency == company.functional_currency {
        with_adjustments(rules, books.get(basis), basis)
    } else {
        Cow::Borrowed(books.get(basis))
    };
    let m: &Measured = &adjusted;
    // The judgments follow the books currency's markets, whatever the
    // amounts are shown in.
    let books_currency = super::currency::books();
    let note =
        |key: &str, title: &str, reference: &str, text: Vec<String>, tables: Vec<NoteTable>| Note {
            key: key.into(),
            title: title.into(),
            reference: reference.into(),
            currency: currency.into(),
            text,
            tables,
        };
    let fee = rules.measurement.disposal_cost * Decimal::from(100);
    let suspense_label = {
        let n = b.ai.iter().filter(|c| c.booked.is_none()).count();
        format!(
            "Unresolved: {}, held in suspense until booked",
            if n == 1 {
                "1 open item".to_string()
            } else {
                format!("{n} open items")
            }
        )
    };
    let held: Vec<&Holding> = m
        .holdings
        .iter()
        .filter(|h| !h.units.is_zero() && !h.carrying.is_zero() && !is_debt(rules, &h.pool))
        .collect();
    let debts: Vec<&Holding> = m
        .holdings
        .iter()
        .filter(|h| !h.units.is_zero() && is_debt(rules, &h.pool))
        .collect();
    let total_assets: Decimal = held.iter().map(|h| h.carrying).sum();
    let aave_deposits: Decimal = held
        .iter()
        .filter(|h| {
            rules
                .token(&h.pool)
                .is_some_and(|t| t.behaviour == Behaviour::AaveSupply)
        })
        .map(|h| h.carrying)
        .sum();
    let level_text = |l: Option<u8>| match l {
        Some(n) => format!("Level {n}"),
        None => "no price".to_string(),
    };
    let touched = touched(rules, m, b);
    let applies = |j: &JudgmentRule| {
        let on_basis = match j.basis.as_str() {
            "ifrs" => basis == Basis::Ifrs,
            "us_gaap" => basis == Basis::UsGaap,
            _ => true,
        };
        on_basis
            && j.applies_to_currency(&books_currency)
            && (j.needs.is_empty() || j.needs.iter().any(|n| touched.contains(n)))
    };
    let mut out = Vec::new();

    // Policies, after the basis of preparation: the books currency and why,
    // the currency these notes are in, and the balance sheet's order.
    let rule = match basis {
        Basis::Ifrs => "IAS 21.9-12",
        Basis::UsGaap => "ASC 830-10-45-2",
    };
    let mut policy_text = vec![if company.functional_reason.is_empty() {
        format!(
            "The books are kept in {}, the functional currency ({rule}); why isn't recorded yet.",
            company.functional_currency
        )
    } else {
        format!(
            "The books are kept in {}, the functional currency ({rule}): {}.",
            company.functional_currency,
            company.functional_reason.trim_end_matches('.')
        )
    }];
    if let Some(from) = &company.corrected_from {
        policy_text.push(format!(
            "The books were first kept in {from}. That was an error, not a change in the facts, so every year is restated in {} as if it had always applied ({}).",
            company.functional_currency,
            match basis {
                Basis::Ifrs => "IAS 8.42",
                Basis::UsGaap => "ASC 250-10-45-23",
            }
        ));
    }
    policy_text.push(if currency == company.functional_currency {
        format!("The statements and these notes are in {currency}.")
    } else {
        format!(
            "The statements and these notes are presented in {currency}, the presentation currency: every amount is translated, assets and liabilities at the closing rate and income, expenses and other movements at each day's rate, at ECB reference rates; the exchange difference is in other comprehensive income and shown in each reconciliation ({}).",
            match basis {
                Basis::Ifrs => "IAS 21.38-40",
                Basis::UsGaap => "ASC 830-30-45-3",
            }
        )
    });
    policy_text.push(format!(
        "Equity is shown by component: contributed capital, retained earnings{}. A distribution to the owner is charged to retained earnings up to what they hold, if positive, when it is paid, and the rest to contributed capital as a return of contributions, so wholly to contributed capital while retained earnings are negative. That is DualBook's default: where the company's resolutions name another component, they govern, and the Lite version doesn't read them ({}).",
        if currency == company.functional_currency { "" } else { " and the translation reserve" },
        match basis {
            Basis::Ifrs => "IAS 1.79(b), 1.106(d)",
            Basis::UsGaap => "ASC 505-10-50-2",
        }
    ));
    policy_text.push(match basis {
        Basis::Ifrs => "The balance sheet presents assets and liabilities in order of liquidity rather than as current and non-current, which is more relevant for crypto that can be sold or withdrawn at any time (IAS 1.60, 1.63).".to_string(),
        Basis::UsGaap => "The balance sheet is unclassified: assets and liabilities in order of liquidity.".to_string(),
    });
    policy_text.push(match basis {
        Basis::Ifrs => "Crypto assets are intangible assets under IAS 38, on the cost model, tested for impairment; the obligation to deliver borrowed crypto is at the fair value of the units owed.".to_string(),
        Basis::UsGaap => "ETH, WETH, USDC, USDT and other crypto with a market are in ASC 350-60, at fair value through net income; stETH and wstETH are ASC 350-30 intangibles at cost less impairment, their gains and losses on derecognition shown apart from those of ASC 350-60 (ASC 350-60-45-2); Aave deposits are crypto receivables at the fair value of the units owed; Aave borrowing is a debt host plus an embedded crypto-price derivative.".to_string(),
    });
    policy_text.extend(
        rules
            .judgments
            .iter()
            .filter(|j| j.kind == "policy" && applies(j))
            .map(|j| format!("{}: {}", j.title, j.say(&j.policy, &books_currency))),
    );
    out.push(note(
        "policies",
        "Accounting policies",
        match basis {
            Basis::Ifrs => "IAS 1.117",
            Basis::UsGaap => "ASC 235-10-50-1",
        },
        policy_text,
        vec![],
    ));

    match basis {
        Basis::Ifrs => {
            let all = |_: &str| true;
            out.push(note(
                "ias38_reconciliation",
                "Crypto assets: carrying amounts",
                "IAS 38.118(c), (e)",
                vec!["Every class is an intangible asset under IAS 38 on the cost model. The gross carrying amount is the cost before impairment; additions and disposals are shown apart.".into()],
                vec![reconciliation(rules, m, b, basis, &all, true, &suspense_label)],
            ));
            ifrs_impairment(rules, m, b, &held, fee, &level_text, &note, &mut out);
            out.push(note(
                "useful_life",
                "Useful life",
                "IAS 38.122(a), 38.88",
                vec![
                    format!("All the crypto assets, {} {} at the end of the period, have an indefinite useful life: there is no foreseeable limit to the period over which they are expected to generate net cash inflows for the company, so they are not amortised. The assessment is reviewed each period (IAS 38.109).", currency, total_assets.round_dp(2)),
                    "This holds for the tokens that depend on a protocol too: aTokens can be withdrawn from Aave and stETH redeemed through Lido or sold at any time, and neither expires. The protocols' risks are reflected through the impairment test rather than through a useful life.".into(),
                ],
                vec![],
            ));
            borrowing_ifrs(rules, m, b, aave_deposits, &note, &mut out);
        }
        Basis::UsGaap => {
            let other = |p: &str| !us_fair_value(rules, p);
            us_rollforward(rules, m, b, currency, &suspense_label, &note, &mut out);
            out.push(note(
                "other_assets",
                "Other crypto assets and crypto receivables",
                "ASC 350-30-50-1; ASC 326, by analogy",
                vec!["stETH and wstETH (ASC 350-30, at cost less impairment, never written back up), the Aave deposits (crypto receivables at the fair value of the units owed), any deposits with other protocols (at the carrying amount of the tokens given) and any tokens with no price got in a swap (at the fair value given for them, until given up).".into()],
                vec![reconciliation(rules, m, b, basis, &other, false, &suspense_label)],
            ));
            let fv_rows: Vec<NoteRow> = held
                .iter()
                .filter(|h| us_fair_value(rules, &h.pool))
                .map(|h| {
                    let decimals = pool_decimals(rules, &h.pool);
                    let units = super::prices::to_decimal(&h.units, decimals)
                        .map(|u| u.round_dp(6).normalize().to_string())
                        .unwrap_or_default();
                    row(
                        symbol(rules, &h.pool),
                        vec![
                            text(units),
                            money(h.cost),
                            money(h.fair_value.unwrap_or(h.carrying)),
                        ],
                        LineKind::Item,
                    )
                })
                .collect();
            out.push(note(
                "holdings",
                "Crypto assets at fair value: holdings",
                "ASC 350-60-50-1, 50-2(a)",
                vec!["Every holding is shown, significant or not. The cost basis is the moving weighted average per token pool across all the company's wallets (ASC 350-60-50-2(a)); WETH is its own pool.".into()],
                vec![NoteTable {
                    caption: Some("At the end of the period".into()),
                    columns: vec!["Units".into(), "Cost basis".into(), "Fair value".into()],
                    rows: fv_rows,
                }],
            ));
            us_impairment(rules, m, b, currency, &note, &mut out);
            us_levels(rules, &held, &debts, &level_text, &note, &mut out);
            borrowing_us(rules, &debts, aave_deposits, &note, &mut out);
        }
    }

    out.push(non_cash(m, b, basis, &note));

    // Judgments and the main estimate.
    let mut jt: Vec<String> = vec!["The judgments that affect this period; the judgment register gives each one's alternative and, where it can be computed, the alternative's effect on profit.".into()];
    jt.extend(
        rules
            .judgments
            .iter()
            .filter(|j| j.kind == "judgment" && applies(j))
            .map(|j| format!("{}: {}", j.title, j.say(&j.policy, &books_currency))),
    );
    let share = if total_assets.is_zero() {
        Decimal::ZERO
    } else {
        (aave_deposits / total_assets * Decimal::from(100)).round_dp(0)
    };
    if !aave_deposits.is_zero() {
        jt.push(match basis {
            Basis::Ifrs => format!(
                "Estimate (IAS 1.125): the Aave deposits are a claim to get back the tokens deposited, not money. They are {currency} {} or {share}% of the crypto assets, valued at the deposited tokens' price on the assumption that Aave returns every token. That rests on Aave's credit and smart-contract risk: if borrowers' collateral fell short or a contract failed, the claim could be worth less than the tokens.",
                aave_deposits.round_dp(2)
            ),
            Basis::UsGaap => format!(
                "Estimate (ASC 275-10-50-8): the Aave deposits are a claim to get back the tokens deposited, not money. They are {currency} {} or {share}% of the crypto assets, carried at the deposited tokens' fair value with nothing deducted for the risk that Aave does not return them. Aave's borrowers post more tokens as collateral than they borrow, positions are liquidated before the collateral falls below the debt, and Aave holds reserves for bad debt, so no shortfall is expected; a failure of those safeguards or of a contract would reduce what can be withdrawn.",
                aave_deposits.round_dp(2)
            ),
        });
    }
    jt.push(if dust_transfers == 0 {
        "Dust from unknown senders in the period: none.".into()
    } else {
        format!("Dust from unknown senders in the period: {dust_transfers} transfers, at nil.")
    });
    out.push(note(
        "judgments",
        "Judgments and estimates",
        match basis {
            Basis::Ifrs => "IAS 1.122, 1.125",
            Basis::UsGaap => "ASC 275-10-50",
        },
        jt,
        vec![],
    ));

    if basis == Basis::Ifrs {
        out.push(ifrs18(m, b, &note));
    }

    // Adjustments posted after the lock: in the statements and the trial
    // balance; the tables above are the books as locked.
    let adjustments = super::close::adjustments(m);
    if !adjustments.is_empty() {
        let mut rows: Vec<NoteRow> = Vec::new();
        for j in &adjustments {
            rows.push(row(
                format!("{}, {}", j.what, j.date),
                vec![NoteCell::Empty, NoteCell::Empty],
                LineKind::Subtotal,
            ));
            for l in &j.lines {
                let (code, name) = super::accounts::code(rules, &l.account);
                let (debit, credit) = if l.amount.is_sign_negative() {
                    (NoteCell::Empty, money(-l.amount))
                } else {
                    (money(l.amount), NoteCell::Empty)
                };
                rows.push(row(
                    format!("{code} {name}"),
                    vec![debit, credit],
                    LineKind::Item,
                ));
            }
        }
        out.push(note(
            "adjustments",
            "Adjustments after the lock",
            match basis {
                Basis::Ifrs => "IAS 10.8-9",
                Basis::UsGaap => "ASC 855-10-25-1",
            },
            vec!["Adjustment journals posted after the period was locked, for what was found after it about the period, numbered on from its last journal, each with its reason and who posted it. They are in the statements, the trial balance and the bridge between the bases, and in each table above that they touch, as \"Adjustment after the lock\". Their lines:".into()],
            vec![NoteTable {
                caption: None,
                columns: vec!["Debit".into(), "Credit".into()],
                rows,
            }],
        ));
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn ifrs_impairment(
    rules: &Rules,
    m: &Measured,
    b: &Booked,
    held: &[&Holding],
    fee: Decimal,
    level_text: &dyn Fn(Option<u8>) -> String,
    note: &NoteFn,
    out: &mut Vec<Note>,
) {
    let mut by_pool: BTreeMap<String, (Decimal, Decimal)> = BTreeMap::new();
    for j in noted(m, b) {
        let mv = movement(j);
        if !matches!(
            mv,
            Movement::ImpairmentLosses | Movement::ImpairmentReversals
        ) {
            continue;
        }
        for l in &j.lines {
            if let Account::Holding(p) = &l.account {
                let e = by_pool.entry(p.clone()).or_default();
                if mv == Movement::ImpairmentLosses {
                    e.0 -= l.amount;
                } else {
                    e.1 += l.amount;
                }
            }
        }
    }
    // Adjustments after the lock to impairment, each pool on its own row.
    let adjusted = adjusted_pools(m, &|a| {
        matches!(a, Account::ImpairmentLoss | Account::ImpairmentReversal)
    });
    let all: Vec<(String, Decimal, Decimal)> = by_pool
        .iter()
        .map(|(p, (l, r))| (symbol(rules, p), *l, *r))
        .chain(adjusted.iter().map(|(p, (l, r))| {
            (
                format!("{}: adjustment after the lock", symbol(rules, p)),
                *l,
                *r,
            )
        }))
        .collect();
    let (losses, loss) = cast(&all.iter().map(|x| x.1).collect::<Vec<_>>());
    let (backs, back) = cast(&all.iter().map(|x| x.2).collect::<Vec<_>>());
    let mut rows: Vec<NoteRow> = all
        .iter()
        .zip(losses.iter().zip(&backs))
        .map(|((what, _, _), (l, r))| row(what.clone(), vec![money(*l), money(*r)], LineKind::Item))
        .collect();
    rows.push(row(
        "Total",
        vec![money(loss), money(back)],
        LineKind::Total,
    ));
    let biggest = by_pool
        .iter()
        .max_by_key(|(_, (l, _))| *l)
        .map(|(p, _)| symbol(rules, p));
    let costs = match super::currency::books().as_str() {
        "EUR" => format!(
            "the exchange's taker fee of {fee:.2}% for each trade needed to reach euros (one for a token with its own EUR pair, two for one priced through USDT)"
        ),
        _ => format!(
            "the exchange's taker fee for each trade needed to reach dollars: {:.2}% on Coinbase (a default the company kept: Coinbase shows its fees only to a signed-in account, so its schedule wasn't read), {:.2}% on Bitstamp for USDC (its published stablecoin fee), {fee:.2}% on OKX for stETH's own market, and nothing between dollars and dollar stablecoins on Coinbase",
            rules.measurement.coinbase_disposal_cost * Decimal::from(100),
            rules.measurement.bitstamp_stablecoin_cost * Decimal::from(100)
        ),
    };
    let mut text_lines = vec![format!(
        "Each token pool is tested at each year end and at the reporting date. The recoverable amount is fair value less costs of disposal: {costs}. A loss is reversed up to the cost the pool would have had with no impairment (IAS 36.117)."
    )];
    if let Some(p) = biggest.filter(|_| !loss.is_zero()) {
        text_lines.push(format!(
            "The losses arose because the tokens' market price at the reporting date was below their carrying amount per unit; the largest was on {p}. Losses are in \"{}\" and reversals in \"{}\" in profit or loss.",
            caption(&Account::ImpairmentLoss, Basis::Ifrs),
            caption(&Account::ImpairmentReversal, Basis::Ifrs)
        ));
    }
    let end_rows: Vec<NoteRow> = held
        .iter()
        .filter(|h| h.fair_value.is_some())
        .map(|h| {
            let recoverable = h
                .fair_value
                .map(|f| (f * rules.disposal_share(&h.pool)).round_dp(2));
            row(
                symbol(rules, &h.pool),
                vec![
                    money(h.carrying),
                    recoverable.map(money).unwrap_or(NoteCell::Empty),
                    text(level_text(h.level)),
                    text(technique(rules, &h.pool)),
                ],
                LineKind::Item,
            )
        })
        .collect();
    out.push(note(
        "impairment",
        "Impairment",
        "IAS 36.126, 36.130",
        text_lines,
        vec![
            NoteTable {
                caption: Some("In the period, by token pool".into()),
                columns: vec!["Losses".into(), "Reversals".into()],
                rows,
            },
            NoteTable {
                caption: Some("At the end of the period".into()),
                columns: vec![
                    "Carrying amount".into(),
                    "Recoverable amount".into(),
                    "Fair value level".into(),
                    "Technique and inputs".into(),
                ],
                rows: end_rows,
            },
        ],
    ));
}

/// The ASC 350-60 rollforward: opening, additions and dispositions by
/// activity, gains, losses, closing; and the period's realized gains.
fn us_rollforward(
    rules: &Rules,
    m: &Measured,
    b: &Booked,
    currency: &str,
    suspense: &str,
    note: &NoteFn,
    out: &mut Vec<Note>,
) {
    let fv = |p: &str| us_fair_value(rules, p);
    let table = reconciliation(rules, m, b, Basis::UsGaap, &fv, false, suspense);
    // Realized gains and losses, what a disposal brought in less its cost
    // basis: the gain booked on each disposal (proceeds less carrying), plus
    // the remeasurements, less the change in unrealized gains on what is
    // still held (carrying less cost basis).
    let mut disposal_gains = Decimal::ZERO;
    let mut remeasurement = Decimal::ZERO;
    for j in noted(m, b) {
        let gives_fv = j.lines.iter().any(|l| {
            matches!(&l.account, Account::Holding(p) if fv(p)) && l.amount.is_sign_negative()
        });
        for l in &j.lines {
            match &l.account {
                // A journal by hand's gain or loss is the owner's, however
                // the tokens moved.
                Account::GainOnDisposal | Account::GainOnDistribution
                    if gives_fv || j.rule == HAND_RULE =>
                {
                    disposal_gains -= l.amount;
                }
                Account::FairValueRemeasurement => remeasurement -= l.amount,
                _ => {}
            }
        }
    }
    let unrealized = |hs: &[Holding]| -> Decimal {
        hs.iter()
            .filter(|h| fv(&h.pool))
            .map(|h| h.carrying - h.cost)
            .sum()
    };
    let change = unrealized(&m.holdings) - unrealized(&opening(m, b));
    let realized = disposal_gains + remeasurement - change;
    out.push(note(
        "rollforward",
        "Crypto assets at fair value: rollforward",
        "ASC 350-60-50-4",
        vec![
            "ETH, WETH, USDC, USDT and other crypto with a market, at fair value through net income. Additions are at cost; disposals at the carrying amount given up; gains and losses are the remeasurements to fair value at the reporting dates.".into(),
            format!(
                "Remeasurement gains and losses are in \"{}\". What a disposal brought in less the carrying amount given up is in \"{}\" and, for distributions, \"{}\". Realized gains and losses in the period, what disposals brought in less their cost basis: {currency} {}.",
                caption(&Account::FairValueRemeasurement, Basis::UsGaap),
                caption(&Account::GainOnDisposal, Basis::UsGaap),
                caption(&Account::GainOnDistribution, Basis::UsGaap),
                realized.round_dp(2)
            ),
        ],
        vec![table],
    ));
}

fn us_impairment(
    rules: &Rules,
    m: &Measured,
    b: &Booked,
    currency: &str,
    note: &NoteFn,
    out: &mut Vec<Note>,
) {
    let mut by_pool: BTreeMap<String, Decimal> = BTreeMap::new();
    for j in noted(m, b)
        .into_iter()
        .filter(|j| movement(j) == Movement::ImpairmentLosses)
    {
        for l in &j.lines {
            if let Account::Holding(p) = &l.account {
                *by_pool.entry(p.clone()).or_default() -= l.amount;
            }
        }
    }
    // Adjustments after the lock to impairment: a decrease of the holding
    // is a loss, an increase takes one back.
    let adjusted: BTreeMap<String, Decimal> = adjusted_pools(m, &|a| *a == Account::ImpairmentLoss)
        .into_iter()
        .map(|(p, (down, up))| (p, down - up))
        .collect();
    if by_pool.is_empty() && adjusted.is_empty() {
        return;
    }
    let all: Vec<(String, &String, Decimal)> = by_pool
        .iter()
        .map(|(p, x)| (symbol(rules, p), p, *x))
        .chain(adjusted.iter().map(|(p, x)| {
            (
                format!("{}: adjustment after the lock", symbol(rules, p)),
                p,
                *x,
            )
        }))
        .collect();
    let (parts, total) = cast(&all.iter().map(|x| x.2).collect::<Vec<_>>());
    let mut rows: Vec<NoteRow> = all
        .iter()
        .zip(parts)
        .map(|((what, p, _), x)| {
            row(
                what.clone(),
                vec![money(x), text(technique(rules, p))],
                LineKind::Item,
            )
        })
        .collect();
    rows.push(row(
        "Total",
        vec![money(total), NoteCell::Empty],
        LineKind::Total,
    ));
    // What giving the tokens up brought back: ASC 350-30 never writes an
    // impairment back, so a recovery shows only as a gain on derecognition,
    // such as on depositing them with Aave at fair value (call 2).
    let recovered: Decimal = -noted(m, b)
        .into_iter()
        .flat_map(|j| &j.lines)
        .filter(|l| l.account == Account::GainOnDerecognition)
        .map(|l| l.amount)
        .sum::<Decimal>();
    let mut text_lines = vec![format!(
        "stETH and wstETH are tested each day: when a day's closing price falls below the carrying amount per unit, the pool is written down to that day's fair value, and never written back up. The losses in the period are in \"{}\".",
        caption(&Account::ImpairmentLoss, Basis::UsGaap)
    )];
    if recovered.is_sign_positive() && !recovered.is_zero() {
        text_lines.push(format!(
            "A write-down is never written back, so a recovery in value shows only when the tokens are given up at fair value, such as on depositing them with Aave: in the period that gain was {} {}, in \"{}\". IFRS, which tests only at the reporting date, books neither the daily write-downs nor that gain.",
            currency,
            recovered.round_dp(2),
            caption(&Account::GainOnDerecognition, Basis::UsGaap)
        ));
    }
    out.push(note(
        "impairment_350_30",
        "Impairment of stETH and wstETH",
        "ASC 350-30-50-3",
        text_lines,
        vec![NoteTable {
            caption: Some("In the period".into()),
            columns: vec!["Impairment losses".into(), "Fair value from".into()],
            rows,
        }],
    ));
}

fn us_levels(
    rules: &Rules,
    held: &[&Holding],
    debts: &[&Holding],
    level_text: &dyn Fn(Option<u8>) -> String,
    note: &NoteFn,
    out: &mut Vec<Note>,
) {
    let mut rows: Vec<NoteRow> = held
        .iter()
        .filter(|h| h.fair_value.is_some())
        // ASC 350-30 holdings (stETH, wstETH) are at cost, not fair value.
        .filter(|h| {
            rules
                .token(token_of(&h.pool))
                .is_none_or(|t| t.us_gaap != UsClass::Cost)
        })
        .map(|h| {
            row(
                symbol(rules, &h.pool),
                vec![
                    money(h.fair_value.unwrap_or_default()),
                    text(level_text(h.level)),
                    text(technique(rules, &h.pool)),
                ],
                LineKind::Item,
            )
        })
        .collect();
    for h in debts {
        if h.derivative.is_zero() {
            continue;
        }
        let under = rules
            .token(&h.pool)
            .and_then(|t| t.underlying.as_deref())
            .unwrap_or("");
        let s = rules
            .token(under)
            .map(|t| t.symbol.clone())
            .unwrap_or_default();
        let (what, amount) = if h.derivative.is_sign_negative() {
            ("asset", -h.derivative)
        } else {
            ("liability", h.derivative)
        };
        rows.push(row(
            format!("Embedded derivative in the {s} borrowing ({what})"),
            vec![
                money(amount),
                text("Level 2"),
                text(format!(
                    "units owed × {s} price ({}), less the host",
                    technique(rules, under)
                )),
            ],
            LineKind::Item,
        ));
    }
    out.push(note(
        "fair_value_levels",
        "Fair value levels",
        "ASC 820-10-50-2",
        vec!["Recurring fair-value measurements at the end of the period. Level 1: the last trade within the staleness limit on the company's market, in the token's own pair or through a second pair when both are active quotes. Level 2: a stale quote, a look-through price (WETH, wstETH, aTokens), another asset's market (WBTC, cbBTC), a market the company doesn't trade on in its currency (stETH in dollars) or a derivative valued from those. The Aave borrowing hosts are not remeasured, so only their embedded derivatives are here.".into()],
        vec![NoteTable {
            caption: Some("At the end of the period".into()),
            columns: vec![
                "Fair value".into(),
                "Level".into(),
                "Technique and inputs".into(),
            ],
            rows,
        }],
    ));
}

/// IFRS: the borrowing reconciled from opening to closing (IAS 7.44A), all
/// non-cash, and the deposits pledged (IAS 38.122(d)).
fn borrowing_ifrs(
    rules: &Rules,
    m: &Measured,
    b: &Booked,
    deposits: Decimal,
    note: &NoteFn,
    out: &mut Vec<Note>,
) {
    let mut by: BTreeMap<&'static str, Decimal> = BTreeMap::new();
    let mut any = false;
    for j in noted(m, b) {
        if j.lines
            .iter()
            .all(|l| !matches!(l.account, Account::Borrowing(_)))
        {
            continue;
        }
        any = true;
        // The obligation's change: a credit raises it.
        let x: Decimal = j
            .lines
            .iter()
            .filter(|l| matches!(l.account, Account::Borrowing(_)))
            .map(|l| -l.amount)
            .sum();
        if is_adjustment(j) {
            *by.entry("adjustment").or_default() += x;
            continue;
        }
        let remeasured: Decimal = j
            .lines
            .iter()
            .filter(|l| l.account == Account::BorrowingRemeasurement)
            .map(|l| l.amount)
            .sum();
        let has_holding = j
            .lines
            .iter()
            .any(|l| matches!(l.account, Account::Holding(_)));
        if j.lines.iter().any(|l| l.account == Account::FinanceCost) {
            *by.entry("interest").or_default() += x;
        } else if has_holding && x.is_sign_positive() {
            *by.entry("borrowed").or_default() += x;
        } else if has_holding {
            *by.entry("remeasurement").or_default() += remeasured;
            *by.entry("repaid").or_default() += x - remeasured;
        } else {
            *by.entry("remeasurement").or_default() += x;
        }
    }
    let liability = |hs: &[Holding]| -> Decimal {
        hs.iter()
            .filter(|h| is_debt(rules, &h.pool))
            .map(|h| h.carrying + h.derivative)
            .sum()
    };
    let open = liability(&opening(m, b));
    let close = liability(&m.holdings);
    if !any && close.is_zero() {
        return;
    }
    let g = |k: &str| by.get(k).copied().unwrap_or_default();
    // In the presentation currency: the change from translating the
    // opening and closing amounts at their own rates (IAS 7.44B(d)).
    let fx = close
        - open
        - [
            "borrowed",
            "repaid",
            "interest",
            "remeasurement",
            "adjustment",
        ]
        .iter()
        .map(|k| round2(g(k)))
        .sum::<Decimal>();
    let mut rows = vec![
        row(
            "At the start of the period",
            vec![money(open)],
            LineKind::Subtotal,
        ),
        row("Borrowed", vec![money(g("borrowed"))], LineKind::Item),
        row(
            "Paid back (the obligation derecognised)",
            vec![money(g("repaid"))],
            LineKind::Item,
        ),
        row(
            format!(
                "Interest, in \"{}\"",
                caption(&Account::FinanceCost, Basis::Ifrs)
            ),
            vec![money(g("interest"))],
            LineKind::Item,
        ),
        row(
            format!(
                "Remeasurement, in \"{}\"",
                caption(&Account::BorrowingRemeasurement, Basis::Ifrs)
            ),
            vec![money(g("remeasurement"))],
            LineKind::Item,
        ),
    ];
    if !g("adjustment").is_zero() {
        rows.push(row(
            "Adjustment after the lock",
            vec![money(g("adjustment"))],
            LineKind::Item,
        ));
    }
    if !fx.is_zero() {
        rows.push(row(
            "Exchange differences on translation",
            vec![money(fx)],
            LineKind::Item,
        ));
    }
    rows.extend([
        row(
            "At the end of the period",
            vec![money(close)],
            LineKind::Total,
        ),
        row(
            "Aave deposits held, which secure the borrowing (IAS 38.122(d))",
            vec![money(deposits)],
            LineKind::Item,
        ),
    ]);
    out.push(note(
        "aave_borrowing",
        "Aave borrowing",
        "IAS 7.44A, IAS 38.122(d), IAS 1.82(b)",
        vec![
            "The company borrows from Aave v3 against its Aave deposits. The obligation to deliver the units is measured at their fair value, by analogy to IAS 37; interest accrues daily. Every change in the period is non-cash: crypto borrowed and repaid. Aave can sell the deposits to repay the borrowing if the position's health factor falls below one.".into(),
            "The borrowing is at fair value while the crypto held is at cost, so a rise in the borrowed token's price is a remeasurement loss with no offsetting gain on the crypto held.".into(),
        ],
        vec![NoteTable {
            caption: None,
            columns: vec!["Amount".into()],
            rows,
        }],
    ));
}

/// US GAAP: each borrowing as its host and embedded derivative.
fn borrowing_us(
    rules: &Rules,
    debts: &[&Holding],
    deposits: Decimal,
    note: &NoteFn,
    out: &mut Vec<Note>,
) {
    if debts.is_empty() {
        return;
    }
    let mut rows = Vec::new();
    for h in debts {
        let s = rules
            .token(&h.pool)
            .and_then(|t| t.underlying.as_deref())
            .and_then(|u| rules.token(u))
            .map(|t| t.symbol.clone())
            .unwrap_or_default();
        rows.push(row(
            format!("Borrowed {s}"),
            vec![
                money(h.carrying),
                money(h.derivative),
                money(h.carrying + h.derivative),
            ],
            LineKind::Item,
        ));
    }
    rows.push(row(
        "Aave deposits held, which secure the borrowing",
        vec![NoteCell::Empty, NoteCell::Empty, money(deposits)],
        LineKind::Item,
    ));
    out.push(note(
        "aave_borrowing",
        "Aave borrowing",
        "ASC 815-15; ASC 815-10-50-4A",
        vec![format!(
            "The obligation is a debt host plus an embedded crypto-price derivative (a liability when positive here, an asset when negative), together the fair value of the units owed. Interest is in \"{}\"; the derivative's change in value is in \"{}\".",
            caption(&Account::FinanceCost, Basis::UsGaap),
            caption(&Account::BorrowingRemeasurement, Basis::UsGaap)
        )],
        vec![NoteTable {
            caption: Some("At the end of the period".into()),
            columns: vec!["Host".into(), "Embedded derivative".into(), "Total".into()],
            rows,
        }],
    ));
}

/// The period's non-cash investing and financing flows (IAS 7.43,
/// ASC 230-10-50-3), and the operating ones labelled as such.
fn non_cash(m: &Measured, b: &Booked, basis: Basis, note: &NoteFn) -> Note {
    let mut v: BTreeMap<&'static str, Decimal> = BTreeMap::new();
    for j in noted(m, b) {
        let sum = |f: &dyn Fn(&Account) -> bool| -> Decimal {
            j.lines
                .iter()
                .filter(|l| f(&l.account))
                .map(|l| l.amount)
                .sum()
        };
        let pos = |f: &dyn Fn(&Account) -> bool| -> Decimal {
            j.lines
                .iter()
                .filter(|l| f(&l.account) && l.amount.is_sign_positive())
                .map(|l| l.amount)
                .sum()
        };
        let holding = |a: &Account| matches!(a, Account::Holding(_));
        match movement(j) {
            Movement::FromOwner => {
                *v.entry("f1").or_default() -= sum(&|a| *a == Account::OwnerContributions)
            }
            Movement::ToOwner => {
                *v.entry("f2").or_default() += sum(&|a| *a == Account::Distributions)
            }
            Movement::Borrowed => {
                *v.entry("f3").or_default() -= sum(&|a| matches!(a, Account::Borrowing(_)))
            }
            Movement::Repaid => {
                let x = sum(&|a| matches!(a, Account::Borrowing(_)));
                let r = sum(&|a| *a == Account::BorrowingRemeasurement);
                *v.entry("f4").or_default() += x + r;
            }
            Movement::Exchanged => {
                *v.entry("i1").or_default() += pos(&holding);
                *v.entry("i2").or_default() += pos(&holding) - sum(&holding);
            }
            Movement::Converted | Movement::ProtocolWithdrawals => {
                *v.entry("i3").or_default() += pos(&holding);
            }
            Movement::StakingRewards | Movement::AaveInterest => {
                *v.entry("o1").or_default() += sum(&holding)
            }
            Movement::NetworkFees => *v.entry("o2").or_default() -= sum(&holding),
            Movement::ByHand => {
                *v.entry("i4").or_default() += pos(&holding) - sum(&holding);
                *v.entry("i5").or_default() += pos(&holding);
            }
            _ => {}
        }
    }
    let g = |k: &str| v.get(k).copied().unwrap_or_default();
    let rows: Vec<NoteRow> = [
        (
            "Financing: crypto received from the owner (at the amount credited to equity)",
            "f1",
        ),
        (
            "Financing: crypto distributed to the owner (at the amount charged to equity)",
            "f2",
        ),
        ("Financing: crypto borrowed from Aave", "f3"),
        (
            "Financing: crypto paid back to Aave (the obligation derecognised)",
            "f4",
        ),
        (
            "Investing: crypto acquired in exchange for other crypto",
            "i1",
        ),
        (
            "Investing: crypto given in exchange (carrying amount)",
            "i2",
        ),
        (
            "Investing: crypto moved into protocols or wrapped (Aave, staking, WETH)",
            "i3",
        ),
        (
            "Investing: crypto given in transactions booked by hand (carrying amount)",
            "i4",
        ),
        (
            "Investing: crypto received in transactions booked by hand",
            "i5",
        ),
        (
            "Operating, for information: staking rewards and Aave interest received in crypto",
            "o1",
        ),
        (
            "Operating, for information: network fees paid in crypto",
            "o2",
        ),
    ]
    .iter()
    .filter(|(_, k)| !g(k).is_zero())
    .map(|(l, k)| row(*l, vec![money(g(k))], LineKind::Item))
    .collect();
    note(
        "non_cash",
        "Non-cash flows",
        match basis {
            Basis::Ifrs => "IAS 7.43",
            Basis::UsGaap => "ASC 230-10-50-3",
        },
        vec!["The company holds no fiat money, so every investing and financing flow is non-cash. Open items still held in suspense are left out until they are booked.".into()],
        vec![NoteTable {
            caption: Some("In the period".into()),
            columns: vec!["Amount".into()],
            rows,
        }],
    )
}

/// IFRS 18, issued but not yet applied: its effect on this period.
fn ifrs18(m: &Measured, b: &Booked, note: &NoteFn) -> Note {
    // Each account's total rounded to the cent, as the statement shows its
    // lines, then put in its category: the categories add up to profit or
    // loss as the statement adds its lines.
    let mut by_account: BTreeMap<Account, Decimal> = BTreeMap::new();
    for j in noted(m, b) {
        for l in j.lines.iter().filter(|l| l.account.is_profit_or_loss()) {
            *by_account.entry(l.account.clone()).or_default() -= l.amount;
        }
    }
    let mut cat: BTreeMap<u8, Decimal> = BTreeMap::new();
    for (a, x) in &by_account {
        let c = match a {
            Account::NetworkFees | Account::NetworkFeesFailed | Account::BorrowingRemeasurement => {
                0
            }
            Account::FinanceCost => 2,
            _ => 1,
        };
        *cat.entry(c).or_default() += round2(*x);
    }
    let g = |k: u8| cat.get(&k).copied().unwrap_or_default();
    let profit = g(0) + g(1) + g(2);
    let operating = g(0);
    let rows = vec![
        row(
            "Operating: network fees, remeasurement of the borrowing",
            vec![money(operating)],
            LineKind::Item,
        ),
        row(
            "Operating profit or loss (a new subtotal)",
            vec![money(operating)],
            LineKind::Subtotal,
        ),
        row(
            "Investing: gains, impairment, staking rewards, lending yield",
            vec![money(g(1))],
            LineKind::Item,
        ),
        row(
            "Financing: interest on the Aave borrowing",
            vec![money(g(2))],
            LineKind::Item,
        ),
        row(
            "Profit or loss, unchanged",
            vec![money(profit)],
            LineKind::Total,
        ),
    ];
    note(
        "ifrs18",
        "IFRS 18, issued and not yet applied",
        "IAS 8.30-31",
        vec!["IFRS 18 Presentation and Disclosure in Financial Statements, issued in April 2024, replaces IAS 1 from 1 January 2027, retrospectively; the company has not applied it early. Applied to this period, profit or loss would be split into operating, investing and financing categories with a new operating subtotal; profit itself would not change.".into()],
        vec![NoteTable {
            caption: Some("This period under IFRS 18".into()),
            columns: vec!["Amount".into()],
            rows,
        }],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::real::compute::day_end;
    use crate::real::measure::{Driver, Line};
    use crate::real::rules::{NATIVE, RULES};
    use chrono::NaiveDate;
    use num_bigint::BigInt;

    /// A transaction booked by the owner's journal by hand moves the
    /// holdings as its own row, whatever accounts the owner chose.
    #[test]
    fn a_journal_by_hand_is_its_own_movement() {
        let h = Account::Holding(NATIVE.into());
        let by_hand = j(
            10,
            HAND_RULE,
            &[(h.clone(), -2), (Account::ProtocolIncome, 2)],
        );
        assert_eq!(movement(&by_hand), Movement::ByHand);
        assert_eq!(
            Movement::ByHand.labels().1,
            "Disposals: in transactions booked by hand"
        );
        assert_eq!(
            movement(&j(10, "row 7", &[(h, -2), (Account::ProtocolIncome, 2)])),
            Movement::ProtocolWithdrawals
        );
    }

    fn j(time: i64, rule: &'static str, lines: &[(Account, i64)]) -> Journal {
        Journal {
            id: format!("ifrs-{time}"),
            time,
            date: chrono::DateTime::from_timestamp(time, 0)
                .unwrap()
                .date_naive(),
            tx: None,
            rule,
            what: "t".into(),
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

    fn h(pool: &str, carrying: i64, cost: i64) -> Holding {
        Holding {
            pool: pool.into(),
            units: BigInt::from(1),
            carrying: Decimal::from(carrying),
            cost: Decimal::from(cost),
            derivative: Decimal::ZERO,
            fair_value: None,
            level: None,
        }
    }

    #[test]
    fn the_reconciliation_rolls_opening_to_closing_with_gross_amounts() {
        let opening = day_end(NaiveDate::from_ymd_opt(2025, 12, 31).unwrap());
        let end = day_end(NaiveDate::from_ymd_opt(2026, 12, 31).unwrap());
        let usdc_addr = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
        let eth = Account::Holding(NATIVE.into());
        let usdc = Account::Holding(usdc_addr.into());
        let mut year_ends = BTreeMap::new();
        year_ends.insert(opening, vec![h(NATIVE, 100, 100)]);
        let m = Measured {
            journals: vec![
                j(
                    opening - 10,
                    "row 20",
                    &[(eth.clone(), 100), (Account::OwnerContributions, -100)],
                ),
                j(
                    opening + 10,
                    "row 1",
                    &[
                        (usdc.clone(), 30),
                        (eth.clone(), -25),
                        (Account::GainOnDisposal, -5),
                    ],
                ),
                j(
                    opening + 20,
                    "row 10",
                    &[(Account::NetworkFees, 1), (eth.clone(), -1)],
                ),
                j(
                    opening + 30,
                    "call 1",
                    &[(Account::ImpairmentLoss, 2), (usdc, -2)],
                ),
            ],
            holdings: vec![h(NATIVE, 74, 74), h(usdc_addr, 28, 30)],
            year_ends,
            ..Default::default()
        };
        let b = Booked {
            opening,
            as_of: end,
            ..Default::default()
        };
        let t = reconciliation(&RULES, &m, &b, Basis::Ifrs, &|_| true, true, "Unresolved");
        assert_eq!(t.columns, ["ETH", "USDC and USDT", "Total"]);
        let labels: Vec<&str> = t.rows.iter().map(|r| r.label.as_str()).collect();
        let at = |l: &str| t.rows.iter().find(|r| r.label == l).unwrap().cells.clone();
        assert_eq!(
            at("Carrying amount at the start"),
            vec![
                money(Decimal::from(100)),
                money(Decimal::ZERO),
                money(Decimal::from(100))
            ]
        );
        assert_eq!(
            at("Carrying amount at the end"),
            vec![
                money(Decimal::from(74)),
                money(Decimal::from(28)),
                money(Decimal::from(102))
            ]
        );
        assert_eq!(
            at("Accumulated impairment at the end")[1],
            money(Decimal::from(-2))
        );
        // Additions and disposals apart.
        assert!(labels.contains(&"Additions: acquired in exchange for other crypto"));
        assert!(labels.contains(&"Disposals: given in exchange for other crypto"));
        // Start plus every movement is the end, column by column.
        let start = labels
            .iter()
            .position(|l| *l == "Carrying amount at the start")
            .unwrap();
        let end_i = labels
            .iter()
            .position(|l| *l == "Carrying amount at the end")
            .unwrap();
        for c in 0..3 {
            let sum: Decimal = t.rows[start..end_i]
                .iter()
                .map(|r| match &r.cells[c] {
                    NoteCell::Money(x) => *x,
                    _ => Decimal::ZERO,
                })
                .sum();
            assert_eq!(NoteCell::Money(sum), t.rows[end_i].cells[c]);
        }
    }

    #[test]
    fn translated_notes_show_the_exchange_difference() {
        let opening = day_end(NaiveDate::from_ymd_opt(2025, 12, 31).unwrap());
        let end = day_end(NaiveDate::from_ymd_opt(2026, 12, 31).unwrap());
        let usdc_addr = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
        let eth = Account::Holding(NATIVE.into());
        let usdc = Account::Holding(usdc_addr.into());
        let mut year_ends = BTreeMap::new();
        year_ends.insert(opening, vec![h(NATIVE, 100, 100)]);
        let m = Measured {
            journals: vec![
                j(
                    opening - 10,
                    "row 20",
                    &[(eth.clone(), 100), (Account::OwnerContributions, -100)],
                ),
                j(
                    opening + 10,
                    "row 1",
                    &[
                        (usdc.clone(), 30),
                        (eth.clone(), -25),
                        (Account::GainOnDisposal, -5),
                    ],
                ),
                j(
                    opening + 20,
                    "row 10",
                    &[(Account::NetworkFees, 1), (eth.clone(), -1)],
                ),
                j(
                    opening + 30,
                    "call 1",
                    &[(Account::ImpairmentLoss, 2), (usdc, -2)],
                ),
            ],
            holdings: vec![h(NATIVE, 74, 74), h(usdc_addr, 28, 30)],
            year_ends,
            ..Default::default()
        };
        let d = |s: &str| s.parse::<NaiveDate>().unwrap();
        let mut by_day = BTreeMap::new();
        by_day.insert(d("2025-12-01"), "1.10".parse().unwrap());
        by_day.insert(d("2026-01-01"), "1.20".parse().unwrap());
        let b = Booked {
            opening,
            as_of: end,
            books: Some(ByBasis {
                ifrs: m.clone(),
                us_gaap: m,
            }),
            rates: crate::real::prices::Rates::by_day("USD", "EUR", by_day),
            ..Default::default()
        };
        let tb = translated(&RULES, &b);
        let m = &tb.books.as_ref().unwrap().ifrs;
        let t = reconciliation(&RULES, m, &tb, Basis::Ifrs, &|_| true, true, "Unresolved");
        let at = |l: &str| t.rows.iter().find(|r| r.label == l).unwrap().cells.clone();
        // ETH: 110 at the opening rate, 30 and 1.20 out at 1.20, 88.80 at the
        // closing rate: 10 of exchange difference. USDC: none.
        assert_eq!(
            at("Carrying amount at the start")[0],
            money("110.00".parse().unwrap())
        );
        assert_eq!(
            at("Carrying amount at the end")[0],
            money("88.80".parse().unwrap())
        );
        assert_eq!(
            at("Exchange differences on translation"),
            vec![
                money("10.00".parse().unwrap()),
                money(Decimal::ZERO),
                money("10.00".parse().unwrap())
            ]
        );
        // The functional table has no such row.
        let f = reconciliation(
            &RULES,
            b.books.as_ref().unwrap().get(Basis::Ifrs),
            &b,
            Basis::Ifrs,
            &|_| true,
            true,
            "Unresolved",
        );
        assert!(
            f.rows
                .iter()
                .all(|r| r.label != "Exchange differences on translation")
        );
    }

    #[test]
    fn techniques_name_the_price_path() {
        let r = &*RULES;
        assert_eq!(technique(r, NATIVE), "OKX ETH-EUR, last trade");
        assert_eq!(
            technique(r, "0xae7ab96520de3a18e5e111b5eaab095312d7fe84"),
            "OKX STETH-USDT × USDT-EUR"
        );
        let a_wsteth = "0x0b925ed163218f6662a35e0f0371ac234f9e9371";
        assert_eq!(
            technique(r, a_wsteth),
            "units × wstETH price; wstETH: units × stETH price × stEthPerToken from the contract; stETH: OKX STETH-USDT × USDT-EUR"
        );
        assert_eq!(r.disposal_trades(a_wsteth), 2);
        assert_eq!(r.disposal_trades(NATIVE), 1);
    }

    /// An adjustment after the lock runs through the notes: its own row in
    /// the reconciliation it touches, the closing amount as the statements
    /// show it, its pool in the impairment table, and its lines listed.
    #[test]
    fn an_adjustment_after_the_lock_runs_through_the_notes() {
        let opening = day_end(NaiveDate::from_ymd_opt(2025, 12, 31).unwrap());
        let end = day_end(NaiveDate::from_ymd_opt(2026, 12, 31).unwrap());
        let usdc_addr = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
        let eth = Account::Holding(NATIVE.into());
        let usdc = Account::Holding(usdc_addr.into());
        let mut year_ends = BTreeMap::new();
        year_ends.insert(opening, vec![h(NATIVE, 100, 100)]);
        let mut adjustment = j(
            end,
            crate::real::close::ADJUSTMENT_RULE,
            &[(Account::ImpairmentLoss, 5), (usdc.clone(), -5)],
        );
        adjustment.what = "Adjustment IFRS-2026/000005: audit".into();
        adjustment.driver = Driver::Adjustment;
        let m = Measured {
            journals: vec![
                j(
                    opening - 10,
                    "row 20",
                    &[(eth.clone(), 100), (Account::OwnerContributions, -100)],
                ),
                j(
                    opening + 10,
                    "row 1",
                    &[
                        (usdc.clone(), 30),
                        (eth.clone(), -25),
                        (Account::GainOnDisposal, -5),
                    ],
                ),
                adjustment,
            ],
            holdings: vec![h(NATIVE, 75, 75), h(usdc_addr, 30, 30)],
            year_ends,
            ..Default::default()
        };
        let b = Booked {
            opening,
            as_of: end,
            books: Some(ByBasis {
                ifrs: m.clone(),
                us_gaap: m.clone(),
            }),
            ..Default::default()
        };
        let company = crate::real::settings::demo_company();
        let notes = notes(
            &RULES,
            &b,
            Basis::Ifrs,
            &company,
            &company.functional_currency,
            0,
        );
        let find = |k: &str| notes.iter().find(|n| n.key == k).unwrap();
        let t = &find("ias38_reconciliation").tables[0];
        let at = |l: &str| t.rows.iter().find(|r| r.label == l).unwrap().cells.clone();
        assert_eq!(at("Adjustment after the lock")[1], money(Decimal::from(-5)));
        // The closing amount is the statements': 30 less the 5 adjusted.
        assert_eq!(
            at("Carrying amount at the end")[1],
            money(Decimal::from(25))
        );
        assert_eq!(
            at("Gross carrying amount at the end")[1],
            money(Decimal::from(30))
        );
        let imp = &find("impairment").tables[0];
        assert!(
            imp.rows
                .iter()
                .any(|r| r.label == "USDC: adjustment after the lock"
                    && r.cells[0] == money(Decimal::from(5)))
        );
        let adj = &find("adjustments").tables[0];
        assert!(
            adj.rows[0]
                .label
                .starts_with("Adjustment IFRS-2026/000005: audit")
        );
        assert!(
            adj.rows
                .iter()
                .any(|r| r.label.starts_with("1100-USDC") && r.cells[1] == money(Decimal::from(5)))
        );
    }
}
