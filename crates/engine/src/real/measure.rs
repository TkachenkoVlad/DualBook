//! Measurement on one basis: the events in order, through weighted-average
//! pools (policy call 7), into balanced journals.
//!
//! IFRS: IAS 38 cost model for every holding, impairment tested at each year
//! end against fair value less costs of disposal and reversed up to cost
//! (IAS 36.117); conversions carry the carrying amount (IAS 38.45(a)); Aave
//! borrowing at the fair value of the units owed (IAS 37.36 by analogy).
//!
//! US GAAP: ASC 350-60 holdings at fair value through net income, remeasured
//! at each year end; stETH and wstETH under ASC 350-30 at cost, written down
//! when a daily close falls below cost per unit and never written back;
//! staking and Aave deposits derecognise the coins given up (ASC 610-20);
//! Aave deposits are crypto receivables at the fair value of the units owed;
//! Aave borrowing is a debt host plus an embedded derivative, together the
//! fair value of the units owed.
//!
//! Both: swaps at the fair value of the more liquid leg (row 1), gas
//! capitalised into what a swap acquires and expensed otherwise, aggregated
//! daily (call 4), owner contributions and distributions at fair value
//! (row 20), income from rebases and interest at daily fair value (rows 5,
//! 7, 8). The alternatives in the judgment register run through the same code
//! with a flag, so their profit effect is computed, never estimated.
//!
//! Every amount is in the functional currency (EUR), rounded to the cent per
//! journal line; each journal balances exactly.

use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, Days, NaiveDate};
use dualbook_types::Basis;
use num_bigint::BigInt;
use num_traits::{Signed, Zero};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};

use super::compute::day_end;
use super::events::{AaveStep, Event, Kind, Leg};
use super::prices::{Quote, to_decimal};
use super::rules::{Behaviour, NATIVE, Rules, UsClass};

/// The alternatives the judgment register computes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    pub distribution_at_carrying: bool,
    pub ifrs_conversion_at_fair_value: bool,
    pub us_encumbered: bool,
    pub us_impairment_at_period_end: bool,
    pub expense_all_gas: bool,
}

impl Flags {
    pub fn named(effect: &str) -> Option<Self> {
        let mut f = Flags::default();
        match effect {
            "distribution_at_carrying" => f.distribution_at_carrying = true,
            "ifrs_conversion_at_fair_value" => f.ifrs_conversion_at_fair_value = true,
            "us_encumbered" => f.us_encumbered = true,
            "us_impairment_at_period_end" => f.us_impairment_at_period_end = true,
            "expense_all_gas" => f.expense_all_gas = true,
            _ => return None,
        }
        Some(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Account {
    /// An asset pool: an IAS 38 intangible, an ASC 350-60 or 350-30 holding,
    /// or a crypto receivable (Aave deposits under US GAAP).
    Holding(String),
    /// Aave borrowing: the obligation (IFRS) or the debt host (US GAAP).
    Borrowing(String),
    /// US GAAP: the embedded crypto-price derivative in Aave borrowing.
    EmbeddedDerivative(String),
    /// Transactions no rule covers yet.
    Suspense,
    OwnerContributions,
    Distributions,
    // Profit or loss.
    StakingIncome,
    LendingIncome,
    GainOnDisposal,
    /// US GAAP: the gain or loss on giving up an ASC 350-30 holding (stETH,
    /// wstETH), apart from the ASC 350-60 gains (ASC 350-60-45-2).
    GainOnDerecognition,
    GainOnDistribution,
    ScamProceeds,
    UnitsLost,
    ImpairmentLoss,
    ImpairmentReversal,
    FairValueRemeasurement,
    ReceivableRemeasurement,
    BorrowingRemeasurement,
    FinanceCost,
    NetworkFees,
    NetworkFeesFailed,
    /// Income from protocols DualBook doesn't map (answered yield, or units
    /// back beyond a deposit).
    ProtocolIncome,
}

/// The rule an answered swap with one token on no price list carries.
pub const UNPRICED_SWAP_RULE: &str = "AI: swap";

/// Keep each position's carrying amount separate, even when the chart
/// aggregates several deposits under a single token account.
pub const DEPOSIT_PREFIX: &str = "deposit:";

pub fn deposit_pool(position: &str, token_pool: &str) -> String {
    format!("{DEPOSIT_PREFIX}{position}:{token_pool}")
}

/// The token pool behind a deposit pool, or the pool itself.
pub fn token_of(pool: &str) -> &str {
    pool.strip_prefix(DEPOSIT_PREFIX)
        .map(|p| p.rsplit_once(':').map_or(p, |(_, token)| token))
        .unwrap_or(pool)
}

/// The pool for a token on no price list got in an answered swap: held at
/// the fair value of what was given for it until it is given up, never
/// remeasured; one still held at the period end blocks the close. The key
/// keeps the token's address, its decimals and what it calls itself, so
/// the accounts and notes can name it.
pub const UNPRICED_PREFIX: &str = "unpriced:";

pub fn unpriced_pool(token: &str, decimals: u8, symbol: &str) -> String {
    let symbol: String = symbol
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
        .take(16)
        .collect();
    format!("{UNPRICED_PREFIX}{token}:{decimals}:{symbol}")
}

/// A pool of a token with no price: (address, decimals, symbol).
pub fn unpriced_parts(pool: &str) -> Option<(&str, u8, &str)> {
    let rest = pool.strip_prefix(UNPRICED_PREFIX)?;
    let mut parts = rest.splitn(3, ':');
    let token = parts.next()?;
    let decimals = parts.next()?.parse().ok()?;
    let symbol = parts.next().unwrap_or("");
    Some((token, decimals, symbol))
}

/// What a pool's token is called: the rules' symbol, ETH, or for a token
/// with no price what it calls itself (or a short address).
pub fn pool_symbol(rules: &Rules, pool: &str) -> String {
    if let Some((token, _, symbol)) = unpriced_parts(pool) {
        return if symbol.is_empty() {
            format!(
                "{}…{}",
                &token[..6.min(token.len())],
                &token[token.len().saturating_sub(4)..]
            )
        } else {
            symbol.to_string()
        };
    }
    let pool = token_of(pool);
    match rules.token(pool) {
        Some(t) => t.symbol.clone(),
        None if pool == NATIVE => "ETH".into(),
        None => pool.to_string(),
    }
}

/// A pool token's decimals.
pub fn pool_decimals(rules: &Rules, pool: &str) -> u8 {
    if let Some((_, decimals, _)) = unpriced_parts(pool) {
        return decimals;
    }
    rules
        .token(token_of(pool))
        .map(|t| t.decimals)
        .unwrap_or(18)
}

impl Account {
    pub fn is_profit_or_loss(&self) -> bool {
        !matches!(
            self,
            Account::Holding(_)
                | Account::Borrowing(_)
                | Account::EmbeddedDerivative(_)
                | Account::Suspense
                | Account::OwnerContributions
                | Account::Distributions
        )
    }
}

/// What drives a difference between the bases, for the equity bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Driver {
    /// ETH, USDC, USDT: IAS 38 cost against ASC 350-60 fair value.
    MeasurementModel,
    /// stETH and wstETH: IAS 36 impairment and reversal against ASC 350-30
    /// impairment, never reversed.
    Impairment,
    /// Staking and Aave deposits: carried over (IFRS) or derecognised (US).
    Conversion,
    /// Aave deposits: IAS 38 against the fair value of the units owed.
    Receivables,
    /// An adjustment journal posted after the lock.
    Adjustment,
    /// The owner's journal by hand before the lock, for a transaction
    /// answered with no rule in the Lite version.
    ByHand,
    /// The same amount on both bases.
    None,
}

/// The rule an owner's journal by hand carries.
pub const HAND_RULE: &str = "by hand";

/// The owner's journal by hand for one transaction on one basis: the lines
/// that take what its tokens leave in suspense.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandLines {
    pub by: String,
    pub reason: String,
    pub lines: Vec<Line>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub account: Account,
    /// Positive for a debit, negative for a credit.
    pub amount: Decimal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    pub id: String,
    pub time: i64,
    pub date: NaiveDate,
    pub tx: Option<String>,
    /// The policy matrix row or call it applies, such as "row 1".
    pub rule: &'static str,
    pub what: String,
    pub driver: Driver,
    pub lines: Vec<Line>,
}

/// The fair values the measurement reads, fetched beforehand: by token and
/// unix time.
pub type PriceBook = HashMap<(String, i64), Option<Quote>>;

#[derive(Clone, Debug, Default)]
struct Pool {
    units: BigInt,
    /// Units at nil from dust (row 20), taken after the pool's own units.
    dust: BigInt,
    carrying: Decimal,
    /// IFRS: the carrying amount had no impairment been recognised (the
    /// IAS 36.117 cap). US GAAP: the cost basis (ASC 350-60-50-1).
    cost: Decimal,
    /// US GAAP Aave borrowing: the embedded derivative; `carrying` is the host.
    derivative: Decimal,
}

/// A pool's closing position, for the balance sheet and the notes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holding {
    pub pool: String,
    pub units: BigInt,
    pub carrying: Decimal,
    pub cost: Decimal,
    pub derivative: Decimal,
    /// The units' fair value at the as-of moment, and its level, for a pool
    /// with a price (not a deposit with a protocol DualBook doesn't map).
    pub fair_value: Option<Decimal>,
    pub level: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    /// IAS 38 (IFRS) or ASC 350-30 (US GAAP).
    Cost,
    /// Deposited with a protocol DualBook doesn't map: carried at the
    /// carrying amount, with no price of its own, so not remeasured; one
    /// still open at the period end blocks the close.
    Deposit,
    /// A token on no price list got in an answered swap: at the fair value
    /// given for it, never remeasured; one still held at the period end
    /// blocks the close.
    Unpriced,
    FairValue,
    Receivable,
    Borrowing,
}

#[derive(Default)]
struct GasDay {
    fees: (Decimal, Decimal),
    failed: (Decimal, Decimal),
    txs: Vec<GasTx>,
}

/// One transaction's gas in a day's network-fee journal: the sub-ledger
/// that traces an ERP line back to the chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GasTx {
    pub tx: String,
    pub failed: bool,
    /// ETH spent.
    pub eth: Decimal,
    /// Its fair value (the expense) and the carrying amount it took out.
    pub fair_value: Decimal,
    pub carrying: Decimal,
}

/// One basis's books: journals, closing pools and anything that couldn't be
/// measured.
#[derive(Clone, Debug, Default)]
pub struct Measured {
    pub journals: Vec<Journal>,
    pub holdings: Vec<Holding>,
    /// Prices that were needed and missing: (token, unix time).
    pub missing_prices: Vec<(String, i64)>,
    /// Dust received at nil: (pool, units, transfers).
    pub dust: BTreeMap<String, (BigInt, u32)>,
    /// Each pool at each year end before the as-of moment, by the year end's
    /// unix time: the opening positions for the notes.
    pub year_ends: BTreeMap<i64, Vec<Holding>>,
    /// When each dust transfer arrived, to count a period's.
    pub dust_times: Vec<i64>,
    /// Each daily network-fee journal's transactions, by journal ID.
    pub gas: BTreeMap<String, Vec<GasTx>>,
    /// What each transaction no rule books leaves in suspense on this basis
    /// (debit positive), by hash: what a journal by hand must take.
    pub unbooked: BTreeMap<String, Decimal>,
    /// The transactions an owner's journal by hand booked on this basis, by
    /// hash, with who entered it.
    pub by_hand: BTreeMap<String, String>,
}

pub struct Run<'a> {
    basis: Basis,
    flags: Flags,
    rules: &'a Rules,
    prices: &'a PriceBook,
    /// The owner's journals by hand on this basis, by transaction hash.
    hand: BTreeMap<String, HandLines>,
    /// An alternative from the judgment register: a journal by hand is
    /// posted even when the alternative leaves a different amount in
    /// suspense, the rest staying there, so the alternative's profit effect
    /// isn't the journal's.
    hand_loose: bool,
    pools: BTreeMap<String, Pool>,
    out: Measured,
    gas: BTreeMap<NaiveDate, GasDay>,
    /// Journals so far per origin, to number those that share one.
    origins: BTreeMap<String, u32>,
}

pub fn round2(x: Decimal) -> Decimal {
    x.round_dp(2)
}

/// The day a Unix time falls on, in the company's cut-off time zone.
pub fn date_of(unix: i64) -> NaiveDate {
    super::days::date_of(unix)
}

fn year_end(year: i32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, 12, 31).expect("valid date")
}

impl<'a> Run<'a> {
    pub fn new(basis: Basis, flags: Flags, rules: &'a Rules, prices: &'a PriceBook) -> Self {
        Self {
            basis,
            flags,
            rules,
            prices,
            hand: BTreeMap::new(),
            hand_loose: false,
            pools: BTreeMap::new(),
            out: Measured::default(),
            gas: BTreeMap::new(),
            origins: BTreeMap::new(),
        }
    }

    /// The owner's journals by hand on this basis, by transaction hash.
    pub fn with_hand(mut self, hand: BTreeMap<String, HandLines>, loose: bool) -> Self {
        self.hand = hand;
        self.hand_loose = loose;
        self
    }

    fn class(&self, pool: &str) -> Class {
        if pool.starts_with(DEPOSIT_PREFIX) {
            return Class::Deposit;
        }
        if pool.starts_with(UNPRICED_PREFIX) {
            return Class::Unpriced;
        }
        let Some(rule) = self.rules.token(pool) else {
            return Class::Cost;
        };
        match self.basis {
            Basis::Ifrs if rule.is_liability() => Class::Borrowing,
            Basis::Ifrs => Class::Cost,
            Basis::UsGaap => match rule.us_gaap {
                UsClass::FairValue => Class::FairValue,
                UsClass::Cost if self.flags.us_encumbered => Class::FairValue,
                UsClass::Cost => Class::Cost,
                UsClass::Receivable if self.flags.us_encumbered => Class::FairValue,
                UsClass::Receivable => Class::Receivable,
                UsClass::Borrowing => Class::Borrowing,
            },
        }
    }

    /// The account for what giving up `pool` brought in less its carrying
    /// amount: a receivable's settlement is its remeasurement; under US GAAP
    /// an ASC 350-30 holding's gain is apart from the ASC 350-60 ones.
    fn gain_account(&self, pool: &str) -> Account {
        match self.class(pool) {
            Class::Receivable => Account::ReceivableRemeasurement,
            Class::Cost if self.basis == Basis::UsGaap => Account::GainOnDerecognition,
            _ => Account::GainOnDisposal,
        }
    }

    /// The account for the gain or loss on a swap giving up `pool`: under
    /// US GAAP an ASC 350-30 holding's apart from the ASC 350-60 ones.
    fn disposal_account(&self, pool: &str) -> Account {
        match self.class(pool) {
            Class::Cost if self.basis == Basis::UsGaap => Account::GainOnDerecognition,
            _ => Account::GainOnDisposal,
        }
    }

    /// The bridge driver of a pool's differences, from its US GAAP class.
    fn driver_of(&self, pool: &str) -> Driver {
        match self.rules.token(pool).map(|t| t.us_gaap) {
            Some(UsClass::FairValue) => Driver::MeasurementModel,
            Some(UsClass::Cost) => Driver::Impairment,
            Some(UsClass::Receivable) => Driver::Receivables,
            _ => Driver::None,
        }
    }

    fn symbol(&self, pool: &str) -> String {
        let s = pool_symbol(self.rules, pool);
        if pool.starts_with(DEPOSIT_PREFIX) {
            format!("{s} deposited")
        } else {
            s
        }
    }

    fn decimals(&self, pool: &str) -> u8 {
        pool_decimals(self.rules, pool)
    }

    fn describe(&self, pool: &str, units: &BigInt) -> String {
        let n = to_decimal(&units.abs(), self.decimals(pool))
            .map(|d| d.normalize().to_string())
            .unwrap_or_else(|_| units.to_string());
        format!("{n} {}", self.symbol(pool))
    }

    /// Fair value of `units` of a pool's token at `t`, rounded to the cent.
    fn fv(&mut self, pool: &str, units: &BigInt, t: i64) -> Decimal {
        match self.prices.get(&(pool.to_string(), t)).cloned().flatten() {
            Some(q) => match to_decimal(units, self.decimals(pool)) {
                Ok(u) => round2(u * q.price),
                Err(_) => Decimal::ZERO,
            },
            None => {
                if !units.is_zero() {
                    self.out.missing_prices.push((pool.to_string(), t));
                }
                Decimal::ZERO
            }
        }
    }

    fn has_price(&self, pool: &str, t: i64) -> bool {
        self.prices
            .get(&(pool.to_string(), t))
            .is_some_and(Option::is_some)
    }

    fn pool(&mut self, key: &str) -> &mut Pool {
        self.pools.entry(key.to_string()).or_default()
    }

    /// Takes `units` out at the weighted average: (carrying, cost) removed.
    /// Units beyond the pool's own come from its dust, at nil.
    fn remove(&mut self, key: &str, units: &BigInt) -> (Decimal, Decimal, BigInt) {
        let p = self.pool(key);
        let own = if p.units.is_positive() {
            units.clone().min(p.units.clone())
        } else {
            BigInt::zero()
        };
        let from_dust = (units - &own).min(p.dust.clone().max(BigInt::zero()));
        let (c, k) = if own.is_zero() {
            (Decimal::ZERO, Decimal::ZERO)
        } else if own == p.units {
            (p.carrying, p.cost)
        } else {
            let ratio = ratio(&own, &p.units);
            (round2(p.carrying * ratio), round2(p.cost * ratio))
        };
        p.units -= units - &from_dust;
        p.dust -= &from_dust;
        p.carrying -= c;
        p.cost -= k;
        (c, k, from_dust)
    }

    fn add(&mut self, key: &str, units: &BigInt, carrying: Decimal, cost: Decimal) {
        let p = self.pool(key);
        p.units += units;
        p.carrying += carrying;
        p.cost += cost;
    }

    fn journal(
        &mut self,
        time: i64,
        tx: Option<&str>,
        rule: &'static str,
        what: String,
        driver: Driver,
        lines: Vec<(Account, Decimal)>,
    ) {
        // The ID comes from the journal's origin: basis, moment, transaction,
        // rule and the accounts it is drawn up for. Not its amounts, wording
        // or place in the run, so it stays the same when an amount changes or
        // journals before it come and go. Journals that share an origin (one
        // pool's daily change in two wallets) are numbered in turn.
        let mut accounts: Vec<String> = lines.iter().map(|(a, _)| format!("{a:?}")).collect();
        accounts.sort();
        accounts.dedup();
        let lines: Vec<Line> = lines
            .into_iter()
            .filter(|(_, a)| !a.is_zero())
            .map(|(account, amount)| Line { account, amount })
            .collect();
        if lines.is_empty() {
            return;
        }
        debug_assert!(
            lines.iter().map(|l| l.amount).sum::<Decimal>().is_zero(),
            "unbalanced journal: {what} {lines:?}"
        );
        let basis = match self.basis {
            Basis::Ifrs => "ifrs",
            Basis::UsGaap => "usgaap",
        };
        let origin = format!(
            "{basis}|{time}|{}|{rule}|{}",
            tx.unwrap_or(""),
            accounts.join(",")
        );
        let n = self.origins.entry(origin.clone()).or_default();
        *n += 1;
        let mut h = Sha256::new();
        h.update(format!("{origin}|{n}"));
        let id = format!("{basis}-{}", &hex(&h.finalize())[..16]);
        self.out.journals.push(Journal {
            id,
            time,
            date: date_of(time),
            tx: tx.map(str::to_string),
            rule,
            what,
            driver,
            lines,
        });
    }

    /// Books every event, closing each day and year end on the way, up to
    /// `as_of` (unix time), which is closed like a period end.
    pub fn run(mut self, events: &[Event], as_of: i64) -> Measured {
        let mut day = events.first().map(|e| date_of(e.time));
        for e in events.iter().filter(|e| e.time <= as_of) {
            let d = date_of(e.time);
            if let Some(mut cur) = day {
                while cur < d {
                    self.close_day(cur, false);
                    cur = cur + Days::new(1);
                }
            }
            day = Some(d);
            self.event(e);
        }
        if let Some(mut cur) = day {
            let last = date_of(as_of);
            while cur < last {
                self.close_day(cur, false);
                cur = cur + Days::new(1);
            }
            self.close_day(last, true);
            self.period_end(as_of);
        }
        let pools: Vec<(String, Pool)> = self
            .pools
            .iter()
            .map(|(k, p)| (k.clone(), p.clone()))
            .collect();
        let mut holdings = Vec::with_capacity(pools.len());
        for (k, p) in pools {
            let units = &p.units + &p.dust;
            let priced = !k.starts_with(DEPOSIT_PREFIX)
                && !k.starts_with(UNPRICED_PREFIX)
                && self
                    .prices
                    .get(&(k.clone(), as_of))
                    .cloned()
                    .flatten()
                    .is_some();
            let (fair_value, level) = if priced && !units.is_zero() {
                let q = self.prices.get(&(k.clone(), as_of)).cloned().flatten();
                (Some(self.fv(&k, &units, as_of)), q.map(|q| q.level))
            } else {
                (None, None)
            };
            holdings.push(Holding {
                pool: k,
                units,
                carrying: p.carrying,
                cost: p.cost,
                derivative: p.derivative,
                fair_value,
                level,
            });
        }
        self.out.holdings = holdings;
        self.out
    }

    /// The end of a day: the day's gas, the daily ASC 350-30 test, and the
    /// year end on 31 December. `last` is the as-of day, whose period end is
    /// run by the caller at the as-of moment.
    fn close_day(&mut self, d: NaiveDate, last: bool) {
        let t = day_end(d);
        if let Some(g) = self.gas.remove(&d) {
            let eth = NATIVE.to_string();
            for (fees, failed) in [(g.fees, false), (g.failed, true)] {
                let (fv, c) = fees;
                if fv.is_zero() && c.is_zero() {
                    continue;
                }
                let fee_account = if failed {
                    Account::NetworkFeesFailed
                } else {
                    Account::NetworkFees
                };
                let rule = if failed { "row 11" } else { "row 10" };
                let before = self.out.journals.len();
                self.journal(
                    t,
                    None,
                    rule,
                    format!(
                        "Network fees for {d}{}",
                        if failed { ", failed transactions" } else { "" }
                    ),
                    Driver::MeasurementModel,
                    vec![
                        (fee_account, fv),
                        (Account::Holding(eth.clone()), -c),
                        (Account::GainOnDisposal, c - fv),
                    ],
                );
                if self.out.journals.len() > before {
                    let id = self.out.journals[before].id.clone();
                    let txs: Vec<GasTx> = g
                        .txs
                        .iter()
                        .filter(|x| x.failed == failed)
                        .cloned()
                        .collect();
                    self.out.gas.insert(id, txs);
                }
            }
        }
        if self.basis == Basis::UsGaap && !self.flags.us_impairment_at_period_end && !last {
            self.us_350_30_test(t, "call 9: a daily close below cost per unit");
        }
        if !last && d.month() == 12 && d.day() == 31 {
            self.period_end(t);
            let snapshot = self
                .pools
                .iter()
                .map(|(k, p)| Holding {
                    pool: k.clone(),
                    units: &p.units + &p.dust,
                    carrying: p.carrying,
                    cost: p.cost,
                    derivative: p.derivative,
                    fair_value: None,
                    level: None,
                })
                .collect();
            self.out.year_ends.insert(t, snapshot);
        }
    }

    fn us_350_30_test(&mut self, t: i64, why: &'static str) {
        let pools: Vec<String> = self
            .pools
            .iter()
            .filter(|(_, p)| p.units.is_positive())
            .map(|(k, _)| k.clone())
            .collect();
        for key in pools {
            if self.class(&key) != Class::Cost || !self.has_price(&key, t) {
                continue;
            }
            let units = self.pools[&key].units.clone();
            let fv = self.fv(&key, &units, t);
            let carrying = self.pools[&key].carrying;
            if fv < carrying {
                let loss = carrying - fv;
                self.pool(&key).carrying = fv;
                let what = format!("{} written down to {} ({why})", self.symbol(&key), fv);
                self.journal(
                    t,
                    None,
                    "call 9",
                    what,
                    Driver::Impairment,
                    vec![
                        (Account::ImpairmentLoss, loss),
                        (Account::Holding(key.clone()), -loss),
                    ],
                );
            }
        }
    }

    /// A reporting date: IFRS impairment tests and borrowing remeasurement;
    /// US GAAP fair-value remeasurement of ASC 350-60 holdings, receivables
    /// and the embedded derivative.
    fn period_end(&mut self, t: i64) {
        // ASC 350-30 at a reporting date: the day's close (call 9), or under
        // the alternative the period-end price only. Running it again after
        // the day's own test changes nothing.
        if self.basis == Basis::UsGaap {
            let why = if self.flags.us_impairment_at_period_end {
                "the period-end price"
            } else {
                "call 9: a daily close below cost per unit"
            };
            self.us_350_30_test(t, why);
        }
        let keys: Vec<String> = self.pools.keys().cloned().collect();
        for key in keys {
            // Costs of disposal follow the price path: one exchange fee per
            // trade to reach euros (stETH: STETH-USDT, then USDT-EUR).
            let cost_share = self.rules.disposal_share(&key);
            let p = self.pools[&key].clone();
            if p.units.is_zero() && p.carrying.is_zero() && p.derivative.is_zero() {
                continue;
            }
            let class = self.class(&key);
            if matches!(class, Class::Deposit | Class::Unpriced) {
                continue;
            }
            let fv = self.fv(&key, &p.units.clone().max(BigInt::zero()), t);
            let symbol = self.symbol(&key);
            let driver = self.driver_of(&key);
            match (self.basis, class) {
                (Basis::Ifrs, Class::Cost) => {
                    let recoverable = round2(fv * cost_share);
                    if p.carrying > recoverable {
                        let loss = p.carrying - recoverable;
                        self.pool(&key).carrying = recoverable;
                        self.journal(
                            t,
                            None,
                            "call 1",
                            format!(
                                "{symbol} impaired to its recoverable amount {recoverable} (IAS 36)"
                            ),
                            driver,
                            vec![
                                (Account::ImpairmentLoss, loss),
                                (Account::Holding(key.clone()), -loss),
                            ],
                        );
                    } else if p.carrying < p.cost && recoverable > p.carrying {
                        let back = recoverable.min(p.cost) - p.carrying;
                        self.pool(&key).carrying += back;
                        self.journal(
                            t,
                            None,
                            "call 1",
                            format!("{symbol} impairment reversed up to cost (IAS 36.117)"),
                            driver,
                            vec![
                                (Account::Holding(key.clone()), back),
                                (Account::ImpairmentReversal, -back),
                            ],
                        );
                    }
                }
                (Basis::UsGaap, Class::FairValue | Class::Receivable) => {
                    let delta = fv - p.carrying;
                    if !delta.is_zero() {
                        self.pool(&key).carrying = fv;
                        let account = if class == Class::Receivable {
                            Account::ReceivableRemeasurement
                        } else {
                            Account::FairValueRemeasurement
                        };
                        self.journal(
                            t,
                            None,
                            if class == Class::Receivable {
                                "row 6"
                            } else {
                                "call 1"
                            },
                            format!("{symbol} remeasured to fair value {fv}"),
                            driver,
                            vec![(Account::Holding(key.clone()), delta), (account, -delta)],
                        );
                    }
                }
                (_, Class::Borrowing) => {
                    let owed = self.fv(&key, &p.units.clone().max(BigInt::zero()), t);
                    let (target, current, account) = match self.basis {
                        Basis::Ifrs => (owed, p.carrying, Account::Borrowing(key.clone())),
                        Basis::UsGaap => (
                            owed - p.carrying,
                            p.derivative,
                            Account::EmbeddedDerivative(key.clone()),
                        ),
                    };
                    let delta = target - current;
                    if !delta.is_zero() {
                        match self.basis {
                            Basis::Ifrs => self.pool(&key).carrying = target,
                            Basis::UsGaap => self.pool(&key).derivative = target,
                        }
                        self.journal(
                            t,
                            None,
                            "row 8",
                            format!("{symbol} owed remeasured to fair value {owed}"),
                            Driver::None,
                            vec![(Account::BorrowingRemeasurement, delta), (account, -delta)],
                        );
                    }
                }
                _ => {}
            }
        }
    }

    fn expense_fee(&mut self, e: &Event, failed: bool) {
        if !e.fee.is_positive() {
            return;
        }
        let fv = self.fv(NATIVE, &e.fee, e.time);
        let (c, _, _) = self.remove(NATIVE, &e.fee);
        let eth = to_decimal(&e.fee, 18).unwrap_or_default();
        let g = self.gas.entry(date_of(e.time)).or_default();
        g.txs.push(GasTx {
            tx: e.tx.clone().unwrap_or_default(),
            failed,
            eth,
            fair_value: fv,
            carrying: c,
        });
        let slot = if failed { &mut g.failed } else { &mut g.fees };
        slot.0 += fv;
        slot.1 += c;
    }

    fn event(&mut self, e: &Event) {
        let tx = e.tx.as_deref();
        if e.fee_by_owner.is_positive() {
            let fv = self.fv(NATIVE, &e.fee_by_owner, e.time);
            self.journal(
                e.time,
                tx,
                "row 20",
                "Gas paid for the company's Safe by an outside signer".into(),
                Driver::None,
                vec![
                    (Account::NetworkFees, fv),
                    (Account::OwnerContributions, -fv),
                ],
            );
        }
        match &e.kind {
            Kind::Failed => self.expense_fee(e, true),
            Kind::FeeOnly => self.expense_fee(e, false),
            Kind::Contribution => {
                for leg in &e.legs {
                    self.contribution(e, leg);
                }
                self.expense_fee(e, false);
            }
            Kind::Distribution => {
                for leg in &e.legs {
                    self.distribution(e, leg);
                }
                self.expense_fee(e, false);
            }
            Kind::Swap => self.swap(e),
            Kind::UnpricedSwap {
                token,
                symbol,
                decimals,
            } => self.unpriced_swap(e, token, symbol, *decimals),
            Kind::ProtocolDeposit { position } => {
                for leg in e.legs.iter().filter(|l| l.units.is_negative()) {
                    self.protocol_deposit(e, leg, position);
                }
                self.expense_fee(e, false);
            }
            Kind::ProtocolWithdrawal { position } => {
                for leg in e.legs.iter().filter(|l| l.units.is_positive()) {
                    self.protocol_withdrawal(e, leg, position);
                }
                self.expense_fee(e, false);
            }
            Kind::ProtocolYield => {
                for leg in e.legs.iter().filter(|l| l.units.is_positive()) {
                    self.protocol_income(
                        e,
                        leg,
                        &leg.units,
                        "Income from a protocol DualBook doesn't map",
                    );
                }
                self.expense_fee(e, false);
            }
            Kind::Conversion => {
                let (out, inn) = out_in(&e.legs);
                self.convert(
                    e,
                    &out.pool,
                    &-out.units.clone(),
                    &inn.pool,
                    &inn.units,
                    Driver::Conversion,
                );
                self.expense_fee(e, false);
            }
            Kind::Aave(steps) => {
                for s in steps {
                    self.aave(e, s);
                }
                self.expense_fee(e, false);
            }
            Kind::ScamSold => {
                for leg in e.legs.iter().filter(|l| l.units.is_positive()) {
                    let fv = self.fv(&leg.pool, &leg.units, e.time);
                    self.add(&leg.pool, &leg.units, fv, fv);
                    let what = format!(
                        "{} received for a token on the scam list",
                        self.describe(&leg.pool, &leg.units)
                    );
                    self.journal(
                        e.time,
                        tx,
                        "call 5",
                        what,
                        Driver::None,
                        vec![
                            (Account::Holding(leg.pool.clone()), fv),
                            (Account::ScamProceeds, -fv),
                        ],
                    );
                }
                self.expense_fee(e, false);
            }
            Kind::Computed => {
                for leg in &e.legs {
                    self.computed(e, leg);
                }
            }
            Kind::Unbooked { why } | Kind::ManualReview { why } => {
                let start = self.out.journals.len();
                for leg in &e.legs {
                    self.suspense(e, leg, why);
                }
                if let Some(tx) = tx {
                    self.by_hand(e, tx, start);
                }
                self.expense_fee(e, false);
            }
        }
    }

    fn contribution(&mut self, e: &Event, leg: &Leg) {
        if !leg.units.is_positive() {
            return;
        }
        let fv = self.fv(&leg.pool, &leg.units, e.time);
        if fv < self.rules.measurement.dust_threshold {
            let p = self.pool(&leg.pool);
            p.dust += &leg.units;
            let d = self.out.dust.entry(leg.pool.clone()).or_default();
            d.0 += &leg.units;
            d.1 += 1;
            self.out.dust_times.push(e.time);
            return;
        }
        self.add(&leg.pool, &leg.units, fv, fv);
        let what = format!(
            "{} from outside: owner's contribution",
            self.describe(&leg.pool, &leg.units)
        );
        self.journal(
            e.time,
            e.tx.as_deref(),
            "row 20",
            what,
            Driver::None,
            vec![
                (Account::Holding(leg.pool.clone()), fv),
                (Account::OwnerContributions, -fv),
            ],
        );
    }

    fn distribution(&mut self, e: &Event, leg: &Leg) {
        if !leg.units.is_negative() {
            return;
        }
        let units = -leg.units.clone();
        let fv = self.fv(&leg.pool, &units, e.time);
        let (c, _, _) = self.remove(&leg.pool, &units);
        let at = if self.flags.distribution_at_carrying {
            c
        } else {
            fv
        };
        let what = format!(
            "{} sent outside: distribution to the owner",
            self.describe(&leg.pool, &units)
        );
        let driver = self.driver_of(&leg.pool);
        self.journal(
            e.time,
            e.tx.as_deref(),
            "row 20",
            what,
            driver,
            vec![
                (Account::Distributions, at),
                (Account::Holding(leg.pool.clone()), -c),
                (Account::GainOnDistribution, c - at),
            ],
        );
    }

    /// Tokens placed with a protocol DualBook doesn't map: their carrying
    /// amount moves to the deposit pool, on both bases (scope, Lite AI).
    fn protocol_deposit(&mut self, e: &Event, leg: &Leg, position: &str) {
        let units = -leg.units.clone();
        let (c, k, _) = self.remove(&leg.pool, &units);
        let dp = deposit_pool(position, &leg.pool);
        self.add(&dp, &units, c, k);
        let what = format!(
            "{} deposited with a protocol DualBook doesn't map",
            self.describe(&leg.pool, &units)
        );
        self.journal(
            e.time,
            e.tx.as_deref(),
            "AI: deposit",
            what,
            Driver::None,
            vec![
                (Account::Holding(dp), c),
                (Account::Holding(leg.pool.clone()), -c),
            ],
        );
    }

    /// Tokens back from such a protocol: up to what is deposited comes back
    /// at the deposit's carrying amount; anything beyond is income at fair
    /// value.
    fn protocol_withdrawal(&mut self, e: &Event, leg: &Leg, position: &str) {
        let dp = deposit_pool(position, &leg.pool);
        let held = self
            .pools
            .get(&dp)
            .map(|p| p.units.clone())
            .unwrap_or_default();
        let back = leg.units.clone().min(held.max(BigInt::zero()));
        if back.is_positive() {
            let (c, k, _) = self.remove(&dp, &back);
            self.add(&leg.pool, &back, c, k);
            let what = format!(
                "{} back from a protocol DualBook doesn't map",
                self.describe(&leg.pool, &back)
            );
            self.journal(
                e.time,
                e.tx.as_deref(),
                "AI: withdrawal",
                what,
                Driver::None,
                vec![
                    (Account::Holding(leg.pool.clone()), c),
                    (Account::Holding(dp), -c),
                ],
            );
        }
        let extra = &leg.units - &back;
        if extra.is_positive() {
            self.protocol_income(
                e,
                leg,
                &extra,
                "Earned with a protocol DualBook doesn't map",
            );
        }
    }

    fn protocol_income(&mut self, e: &Event, leg: &Leg, units: &BigInt, why: &str) {
        let fv = self.fv(&leg.pool, units, e.time);
        self.add(&leg.pool, units, fv, fv);
        let what = format!("{why}: {}", self.describe(&leg.pool, units));
        self.journal(
            e.time,
            e.tx.as_deref(),
            "AI: yield",
            what,
            Driver::None,
            vec![
                (Account::Holding(leg.pool.clone()), fv),
                (Account::ProtocolIncome, -fv),
            ],
        );
    }

    fn swap(&mut self, e: &Event) {
        let (out, inn) = out_in(&e.legs);
        let units_out = -out.units.clone();
        let fv_out = self.fv(&out.pool, &units_out, e.time);
        let fv_in = self.fv(&inn.pool, &inn.units, e.time);
        let rank = |p: &str| {
            self.rules
                .token(p)
                .and_then(|t| t.liquidity)
                .unwrap_or(u8::MAX)
        };
        let measure = if rank(&out.pool) <= rank(&inn.pool) {
            fv_out
        } else {
            fv_in
        };
        let (c, _, _) = self.remove(&out.pool, &units_out);
        self.add(&inn.pool, &inn.units, measure, measure);
        let what = format!(
            "Swap: {} for {}",
            self.describe(&out.pool, &units_out),
            self.describe(&inn.pool, &inn.units)
        );
        let driver = self.driver_of(&out.pool);
        self.journal(
            e.time,
            e.tx.as_deref(),
            "row 1",
            what,
            driver,
            vec![
                (Account::Holding(inn.pool.clone()), measure),
                (Account::Holding(out.pool.clone()), -c),
                (self.disposal_account(&out.pool), c - measure),
            ],
        );
        self.capitalise_gas(e, &inn.pool);
    }

    /// Gas capitalised into what a swap acquires (call 4), or expensed
    /// under the alternative.
    fn capitalise_gas(&mut self, e: &Event, into: &str) {
        if self.flags.expense_all_gas || !e.fee.is_positive() {
            self.expense_fee(e, false);
            return;
        }
        let fv = self.fv(NATIVE, &e.fee, e.time);
        let (cg, _, _) = self.remove(NATIVE, &e.fee);
        let p = self.pool(into);
        p.carrying += fv;
        p.cost += fv;
        let what = format!("Gas capitalised into {}", self.symbol(into));
        self.journal(
            e.time,
            e.tx.as_deref(),
            "call 4",
            what,
            Driver::MeasurementModel,
            vec![
                (Account::Holding(into.to_string()), fv),
                (Account::Holding(NATIVE.into()), -cg),
                (Account::GainOnDisposal, cg - fv),
            ],
        );
    }

    /// An answered swap with one token on no price list, at the fair value
    /// of the priced side (IAS 38.45-47; ASC 610-20 with ASC 606-10-32-22).
    /// Bought: the token with no price is held at the fair value given for
    /// it. Given up: the priced token comes in at its fair value, the held
    /// cost goes out and the difference is the gain; a token that came in
    /// for nothing has no cost, so what it brought is income from other
    /// protocols.
    fn unpriced_swap(&mut self, e: &Event, token: &str, symbol: &str, decimals: u8) {
        let Some(leg) = e.legs.first().cloned() else {
            self.expense_fee(e, false);
            return;
        };
        let key = unpriced_pool(token, decimals, symbol);
        let other: BigInt = e
            .unpriced
            .iter()
            .filter(|(a, _)| a == token)
            .map(|(_, u)| u.clone())
            .sum();
        let tx = e.tx.as_deref();
        if leg.units.is_negative() {
            let units_out = -leg.units.clone();
            let fv = self.fv(&leg.pool, &units_out, e.time);
            let (c, _, _) = self.remove(&leg.pool, &units_out);
            let got = other.max(BigInt::zero());
            self.add(&key, &got, fv, fv);
            let what = format!(
                "Swap: {} for {}, a token with no price, at the fair value given",
                self.describe(&leg.pool, &units_out),
                self.describe(&key, &got)
            );
            let driver = self.driver_of(&leg.pool);
            self.journal(
                e.time,
                tx,
                UNPRICED_SWAP_RULE,
                what,
                driver,
                vec![
                    (Account::Holding(key.clone()), fv),
                    (Account::Holding(leg.pool.clone()), -c),
                    (self.disposal_account(&leg.pool), c - fv),
                ],
            );
            self.capitalise_gas(e, &key);
            return;
        }
        let fv = self.fv(&leg.pool, &leg.units, e.time);
        self.add(&leg.pool, &leg.units, fv, fv);
        let given = (-other).max(BigInt::zero());
        // The held cost: all of it when every unit held goes (the units
        // beyond came in with no price, such as interest inside a vault),
        // otherwise the units' share.
        let held = self.pools.get(&key).cloned().unwrap_or_default();
        let c = if !held.units.is_positive() && held.carrying.is_zero() {
            None
        } else if given >= held.units {
            let p = self.pool(&key);
            let c = p.carrying;
            *p = Pool::default();
            Some(c)
        } else {
            Some(self.remove(&key, &given).0)
        };
        let lines = match c {
            Some(c) => vec![
                (Account::Holding(leg.pool.clone()), fv),
                (Account::Holding(key.clone()), -c),
                (Account::GainOnDisposal, c - fv),
            ],
            None => vec![
                (Account::Holding(leg.pool.clone()), fv),
                (Account::ProtocolIncome, -fv),
            ],
        };
        let what = match c {
            Some(_) => format!(
                "Swap: {}, a token with no price, for {}, at the fair value received",
                self.describe(&key, &given),
                self.describe(&leg.pool, &leg.units)
            ),
            None => format!(
                "Sale: {}, a token with no price received for nothing (a claim or reward), for {}: income from other protocols at the proceeds",
                self.describe(&key, &given),
                self.describe(&leg.pool, &leg.units)
            ),
        };
        self.journal(e.time, tx, UNPRICED_SWAP_RULE, what, Driver::None, lines);
        self.capitalise_gas(e, &leg.pool);
    }

    /// A token into its wrapper or receipt, or back (rows 4-6). IFRS carries
    /// the carrying amount; US GAAP derecognises unless both sides are
    /// ASC 350-30 (stETH and wstETH) or the encumbered model is used.
    fn convert(
        &mut self,
        e: &Event,
        from: &str,
        units_out: &BigInt,
        to: &str,
        units_in: &BigInt,
        driver: Driver,
    ) {
        let (c, k, _) = self.remove(from, units_out);
        let what = format!(
            "{} into {}",
            self.describe(from, units_out),
            self.describe(to, units_in)
        );
        let carry = match self.basis {
            Basis::Ifrs => !self.flags.ifrs_conversion_at_fair_value,
            // Wrapping that keeps control (call 2: ETH and WETH, stETH and
            // wstETH) is no transfer, so the amount carries over.
            Basis::UsGaap => self.flags.us_encumbered || self.rules.keeps_control(from, to),
        };
        if carry {
            self.add(to, units_in, c, k);
            self.journal(
                e.time,
                e.tx.as_deref(),
                "call 2",
                what,
                driver,
                vec![
                    (Account::Holding(to.to_string()), c),
                    (Account::Holding(from.to_string()), -c),
                ],
            );
            return;
        }
        // At fair value: IFRS's alternative measures at the asset given up
        // (IAS 38.47); US GAAP at the consideration received (606-10-32-21).
        let fv = match self.basis {
            Basis::Ifrs => self.fv(from, units_out, e.time),
            Basis::UsGaap => self.fv(to, units_in, e.time),
        };
        self.add(to, units_in, fv, fv);
        // Settling a receivable (a withdrawal from Aave under US GAAP): the
        // receivable is remeasured to the fair value of what comes back,
        // then settled at that amount (matrix row 6), so the remeasurement
        // shows with the others.
        if self.class(from) == Class::Receivable {
            self.journal(
                e.time,
                e.tx.as_deref(),
                "row 6",
                format!(
                    "Remeasured to fair value on withdrawal: {}",
                    self.describe(from, units_out)
                ),
                driver,
                vec![
                    (Account::Holding(from.to_string()), fv - c),
                    (Account::ReceivableRemeasurement, c - fv),
                ],
            );
            self.journal(
                e.time,
                e.tx.as_deref(),
                "call 2",
                what,
                driver,
                vec![
                    (Account::Holding(to.to_string()), fv),
                    (Account::Holding(from.to_string()), -fv),
                ],
            );
            return;
        }
        let gain_account = self.gain_account(from);
        self.journal(
            e.time,
            e.tx.as_deref(),
            "call 2",
            what,
            driver,
            vec![
                (Account::Holding(to.to_string()), fv),
                (Account::Holding(from.to_string()), -c),
                (gain_account, c - fv),
            ],
        );
    }

    fn aave(&mut self, e: &Event, s: &AaveStep) {
        let tx = e.tx.as_deref();
        match s {
            AaveStep::Supply {
                underlying,
                atoken,
                units,
                underlying_units,
            } => self.convert(
                e,
                underlying,
                underlying_units,
                atoken,
                units,
                Driver::Conversion,
            ),
            AaveStep::Withdraw {
                underlying,
                atoken,
                units,
                underlying_units,
            } => self.convert(
                e,
                atoken,
                units,
                underlying,
                underlying_units,
                Driver::Receivables,
            ),
            AaveStep::Borrow {
                underlying,
                debt,
                units,
                underlying_units,
            } => {
                let fv = self.fv(debt, units, e.time);
                self.add(underlying, underlying_units, fv, fv);
                self.add(debt, units, fv, fv);
                let what = format!(
                    "Borrowed {} from Aave",
                    self.describe(underlying, underlying_units)
                );
                self.journal(
                    e.time,
                    tx,
                    "row 8",
                    what,
                    Driver::None,
                    vec![
                        (Account::Holding(underlying.clone()), fv),
                        (Account::Borrowing(debt.clone()), -fv),
                    ],
                );
            }
            AaveStep::Repay {
                underlying,
                debt,
                units,
                underlying_units,
            } => self.repay(e, debt, units, underlying, underlying_units),
            AaveStep::RepayWithATokens {
                atoken,
                debt,
                units,
                debt_units,
            } => self.repay(e, debt, debt_units, atoken, units),
        }
    }

    /// Repaying Aave debt with `paid` units of `asset` (the underlying, or the
    /// aToken): the obligation settles at the fair value of the units owed,
    /// and the coins paid are disposed of at that value.
    fn repay(&mut self, e: &Event, debt: &str, owed_units: &BigInt, asset: &str, paid: &BigInt) {
        let owed = self.fv(debt, owed_units, e.time);
        let (host, derivative) = {
            let p = self.pool(debt);
            let all = owed_units >= &p.units || !p.units.is_positive();
            let r = if all {
                Decimal::ONE
            } else {
                ratio(owed_units, &p.units)
            };
            let host = if all {
                p.carrying
            } else {
                round2(p.carrying * r)
            };
            let derivative = if all {
                p.derivative
            } else {
                round2(p.derivative * r)
            };
            p.units -= owed_units;
            p.carrying -= host;
            p.cost -= host;
            p.derivative -= derivative;
            (host, derivative)
        };
        let (c, _, _) = self.remove(asset, paid);
        let gain_account = self.gain_account(asset);
        let what = format!(
            "Repaid {} to Aave with {}",
            self.describe(debt, owed_units),
            self.describe(asset, paid)
        );
        let driver = self.driver_of(asset);
        let mut lines = vec![(Account::Borrowing(debt.to_string()), host)];
        if self.basis == Basis::UsGaap {
            lines.push((Account::EmbeddedDerivative(debt.to_string()), derivative));
        }
        lines.extend([
            (Account::BorrowingRemeasurement, owed - host - derivative),
            (Account::Holding(asset.to_string()), -c),
            (gain_account, c - owed),
        ]);
        self.journal(e.time, e.tx.as_deref(), "row 8", what, driver, lines);
    }

    fn computed(&mut self, e: &Event, leg: &Leg) {
        let rule = self.rules.token(&leg.pool);
        let symbol = self.symbol(&leg.pool);
        if rule.is_some_and(|r| r.is_liability()) {
            // Interest on Aave borrowing at daily fair value (row 8).
            let fv = self.fv(&leg.pool, &leg.units.abs(), e.time);
            let signed = if leg.units.is_negative() { -fv } else { fv };
            let p = self.pool(&leg.pool);
            p.units += &leg.units;
            p.carrying += signed;
            p.cost += signed;
            self.journal(
                e.time,
                None,
                "row 8",
                format!("Interest on {symbol} for {}", date_of(e.time)),
                Driver::None,
                vec![
                    (Account::FinanceCost, signed),
                    (Account::Borrowing(leg.pool.clone()), -signed),
                ],
            );
            return;
        }
        if leg.units.is_positive() {
            let fv = self.fv(&leg.pool, &leg.units, e.time);
            self.add(&leg.pool, &leg.units, fv, fv);
            let (account, rule_ref, what) = match rule.map(|r| r.behaviour) {
                Some(Behaviour::Steth) => (Account::StakingIncome, "row 5", "rebase"),
                _ => (Account::LendingIncome, "row 7", "interest"),
            };
            self.journal(
                e.time,
                None,
                rule_ref,
                format!("{symbol} {what} for {}", date_of(e.time)),
                Driver::None,
                vec![(Account::Holding(leg.pool.clone()), fv), (account, -fv)],
            );
        } else {
            let units = -leg.units.clone();
            let (c, _, _) = self.remove(&leg.pool, &units);
            let driver = self.driver_of(&leg.pool);
            self.journal(
                e.time,
                None,
                "row 5",
                format!(
                    "{symbol} units lost on {} (rounding or slashing)",
                    date_of(e.time)
                ),
                driver,
                vec![
                    (Account::UnitsLost, c),
                    (Account::Holding(leg.pool.clone()), -c),
                ],
            );
        }
    }

    /// A transaction no rule books, just held in suspense from `start`:
    /// what it leaves there is noted, and if the owner's journal by hand
    /// takes exactly that, the suspense journals become one journal by hand,
    /// the tokens' lines as booked and the owner's lines in place of
    /// suspense. Otherwise it stays in suspense, open, until the journal is
    /// entered again for what it now leaves.
    fn by_hand(&mut self, e: &Event, tx: &str, start: usize) {
        let held: Decimal = self.out.journals[start..]
            .iter()
            .flat_map(|j| &j.lines)
            .filter(|l| l.account == Account::Suspense)
            .map(|l| l.amount)
            .sum();
        self.out.unbooked.insert(tx.to_string(), held);
        let Some(hand) = self.hand.get(tx).cloned() else {
            return;
        };
        let takes: Decimal = hand.lines.iter().map(|l| l.amount).sum();
        if takes != held && !self.hand_loose {
            return;
        }
        let posted: Vec<Journal> = self.out.journals.drain(start..).collect();
        let mut lines: Vec<(Account, Decimal)> = Vec::new();
        for l in posted
            .iter()
            .flat_map(|j| &j.lines)
            .filter(|l| l.account != Account::Suspense)
            .chain(&hand.lines)
        {
            match lines.iter_mut().find(|(a, _)| *a == l.account) {
                Some((_, x)) => *x += l.amount,
                None => lines.push((l.account.clone(), l.amount)),
            }
        }
        if takes != held {
            lines.push((Account::Suspense, held - takes));
        }
        self.journal(
            e.time,
            Some(tx),
            HAND_RULE,
            format!("Booked by hand by {}: {}", hand.by, hand.reason),
            Driver::ByHand,
            lines,
        );
        if takes == held {
            self.out.by_hand.insert(tx.to_string(), hand.by);
        }
    }

    fn suspense(&mut self, e: &Event, leg: &Leg, why: &str) {
        let liability = self
            .rules
            .token(&leg.pool)
            .is_some_and(|r| r.is_liability());
        let what = format!(
            "{} held in suspense: {why}",
            self.describe(&leg.pool, &leg.units)
        );
        if liability && leg.units.is_positive() {
            let fv = self.fv(&leg.pool, &leg.units, e.time);
            self.add(&leg.pool, &leg.units, fv, fv);
            self.journal(
                e.time,
                e.tx.as_deref(),
                "suspense",
                what,
                Driver::None,
                vec![
                    (Account::Suspense, fv),
                    (Account::Borrowing(leg.pool.clone()), -fv),
                ],
            );
        } else if liability {
            // Debt cleared: out at its carrying amount (host and derivative).
            let units = -leg.units.clone();
            let (host, derivative) = {
                let p = self.pool(&leg.pool);
                let all = units >= p.units || !p.units.is_positive();
                let r = if all {
                    Decimal::ONE
                } else {
                    ratio(&units, &p.units)
                };
                let host = if all {
                    p.carrying
                } else {
                    round2(p.carrying * r)
                };
                let derivative = if all {
                    p.derivative
                } else {
                    round2(p.derivative * r)
                };
                p.units -= &units;
                p.carrying -= host;
                p.cost -= host;
                p.derivative -= derivative;
                (host, derivative)
            };
            self.journal(
                e.time,
                e.tx.as_deref(),
                "suspense",
                what,
                Driver::None,
                vec![
                    (Account::Borrowing(leg.pool.clone()), host),
                    (Account::EmbeddedDerivative(leg.pool.clone()), derivative),
                    (Account::Suspense, -(host + derivative)),
                ],
            );
        } else if leg.units.is_positive() {
            let fv = self.fv(&leg.pool, &leg.units, e.time);
            self.add(&leg.pool, &leg.units, fv, fv);
            self.journal(
                e.time,
                e.tx.as_deref(),
                "suspense",
                what,
                Driver::None,
                vec![
                    (Account::Holding(leg.pool.clone()), fv),
                    (Account::Suspense, -fv),
                ],
            );
        } else {
            let (c, _, _) = self.remove(&leg.pool, &-leg.units.clone());
            self.journal(
                e.time,
                e.tx.as_deref(),
                "suspense",
                what,
                Driver::None,
                vec![
                    (Account::Suspense, c),
                    (Account::Holding(leg.pool.clone()), -c),
                ],
            );
        }
    }
}

fn out_in(legs: &[Leg]) -> (Leg, Leg) {
    let out = legs
        .iter()
        .find(|l| l.units.is_negative())
        .cloned()
        .unwrap_or_else(|| Leg {
            pool: NATIVE.into(),
            units: BigInt::zero(),
            counterparty: None,
        });
    let inn = legs
        .iter()
        .find(|l| l.units.is_positive())
        .cloned()
        .unwrap_or_else(|| Leg {
            pool: NATIVE.into(),
            units: BigInt::zero(),
            counterparty: None,
        });
    (out, inn)
}

/// `part / whole` as an exact-enough decimal (28 significant digits).
fn ratio(part: &BigInt, whole: &BigInt) -> Decimal {
    // Scale both down together until they fit, keeping the ratio.
    let (mut a, mut b) = (part.clone(), whole.clone());
    let limit = BigInt::from(10u128.pow(27));
    while a.abs() > limit || b.abs() > limit {
        a /= 10;
        b /= 10;
    }
    let a = Decimal::from_i128_with_scale(i128::try_from(&a).unwrap_or(0), 0);
    let b = Decimal::from_i128_with_scale(i128::try_from(&b).unwrap_or(1), 0);
    if b.is_zero() { Decimal::ONE } else { a / b }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The year ends from the first event's year to the one before `as_of`, and
/// `as_of` itself: the reporting dates of the books.
pub fn reporting_dates(first: i64, as_of: i64) -> Vec<i64> {
    let mut out = Vec::new();
    let (y0, y1) = (date_of(first).year(), date_of(as_of).year());
    for y in y0..=y1 {
        let t = day_end(year_end(y));
        if t >= first && t < as_of {
            out.push(t);
        }
    }
    out.push(as_of);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::real::rules::RULES;

    const USDC: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
    const STETH: &str = "0xae7ab96520de3a18e5e111b5eaab095312d7fe84";

    fn q(p: &str) -> Option<Quote> {
        Some(Quote {
            price: p.parse().unwrap(),
            level: 1,
            stale_minutes: Some(0),
            source: "test".into(),
        })
    }

    fn eth(n: i64) -> BigInt {
        BigInt::from(n) * BigInt::from(10u64.pow(18))
    }

    fn ev(time: i64, kind: Kind, legs: Vec<(&str, BigInt)>, fee: BigInt) -> Event {
        Event {
            tx: Some(format!("0x{time}")),
            block: time as u64,
            time,
            order: (0, 0),
            called: true,
            kind,
            legs: legs
                .into_iter()
                .map(|(p, u)| Leg {
                    pool: p.into(),
                    units: u,
                    counterparty: None,
                })
                .collect(),
            unpriced: Vec::new(),
            fee,
            fee_by_owner: BigInt::zero(),
        }
    }

    fn pl(m: &Measured, from: i64) -> Decimal {
        -m.journals
            .iter()
            .filter(|j| j.time >= from)
            .flat_map(|j| &j.lines)
            .filter(|l| l.account.is_profit_or_loss())
            .map(|l| l.amount)
            .sum::<Decimal>()
    }

    fn balance(m: &Measured, account: &Account) -> Decimal {
        m.journals
            .iter()
            .flat_map(|j| &j.lines)
            .filter(|l| &l.account == account)
            .map(|l| l.amount)
            .sum()
    }

    /// A journal's ID comes from its origin, so it stays the same when its
    /// amount changes or a journal before it is added, and no two journals
    /// share one (two daily rebases of one pool at the same moment).
    #[test]
    fn journal_ids_survive_new_earlier_journals_and_changed_amounts() {
        let t0 = 1_767_300_000; // 1 Jan 2026
        let (t1, t2) = (t0 + 86_400, t0 + 2 * 86_400);
        let tc = day_end(date_of(t2));
        let mut prices = PriceBook::new();
        for t in [t0, t1, t2, tc] {
            prices.insert((NATIVE.into(), t), q("2000"));
        }
        prices.insert((STETH.into(), tc), q("2000"));
        let contribution = |t: i64, units: BigInt| {
            let mut e = ev(t, Kind::Contribution, vec![(NATIVE, units)], BigInt::zero());
            e.called = false;
            e
        };
        let rebase = |units: i64| {
            let mut e = ev(
                tc,
                Kind::Computed,
                vec![(STETH, eth(units))],
                BigInt::zero(),
            );
            e.tx = None;
            e
        };
        let before = vec![
            contribution(t1, eth(1)),
            contribution(t2, eth(1)),
            rebase(1),
            rebase(2),
        ];
        // One more journal before the others, and a different amount at t2.
        let after = vec![
            contribution(t0, eth(5)),
            contribution(t1, eth(1)),
            contribution(t2, eth(3)),
            rebase(1),
            rebase(2),
        ];
        for basis in [Basis::Ifrs, Basis::UsGaap] {
            let a = Run::new(basis, Flags::default(), &RULES, &prices).run(&before, tc);
            let b = Run::new(basis, Flags::default(), &RULES, &prices).run(&after, tc);
            for m in [&a, &b] {
                let mut ids: Vec<&str> = m.journals.iter().map(|j| j.id.as_str()).collect();
                let n = ids.len();
                ids.sort();
                ids.dedup();
                assert_eq!(ids.len(), n, "an ID repeats on {basis:?}");
            }
            let id_of = |m: &Measured, tx: Option<String>, rule: &str| -> Vec<String> {
                m.journals
                    .iter()
                    .filter(|j| j.tx == tx && j.rule == rule)
                    .map(|j| j.id.clone())
                    .collect()
            };
            for t in [t1, t2] {
                let tx = Some(format!("0x{t}"));
                let ids = id_of(&a, tx.clone(), "row 20");
                assert_eq!(ids.len(), 1);
                assert_eq!(ids, id_of(&b, tx, "row 20"), "{basis:?} at {t}");
            }
            let rebases = id_of(&a, None, "row 5");
            assert_eq!(rebases.len(), 2);
            assert_ne!(rebases[0], rebases[1]);
            assert_eq!(rebases, id_of(&b, None, "row 5"));
        }
    }

    /// An answered transaction with no Lite rule (USDC into a pool, then
    /// back): the owner's journal by hand that takes exactly what each
    /// leaves in suspense books it as one journal, the tokens' lines and the
    /// owner's, nothing in suspense. One that
    /// no longer takes it leaves the transaction in suspense; an
    /// alternative from the register posts it anyway, the rest in suspense.
    #[test]
    fn a_journal_by_hand_takes_the_suspense_only_when_it_ties() {
        let t0 = 1_767_300_000; // 1 Jan 2026
        let (t1, t2) = (t0 + 3_600, t0 + 7_200);
        let tc = day_end(date_of(t2));
        let mut prices = PriceBook::new();
        for (t, p) in [(t0, "0.86"), (t1, "0.86"), (t2, "0.85"), (tc, "0.85")] {
            prices.insert((USDC.into(), t), q(p));
        }
        let usdc = |n: i64| BigInt::from(n) * BigInt::from(1_000_000u64);
        let mut gift = ev(
            t0,
            Kind::Contribution,
            vec![(USDC, usdc(10_000))],
            BigInt::zero(),
        );
        gift.called = false;
        let why = || Kind::Unbooked {
            why: "liquidity".into(),
        };
        let events = vec![
            gift,
            ev(t1, why(), vec![(USDC, -usdc(5_000))], BigInt::zero()),
            ev(t2, why(), vec![(USDC, usdc(4_990))], BigInt::zero()),
        ];
        let hand = |x: &str| HandLines {
            by: "Vlad".into(),
            reason: "Curve pool".into(),
            lines: vec![Line {
                account: Account::GainOnDisposal,
                amount: x.parse().unwrap(),
            }],
        };
        let (tx1, tx2) = (format!("0x{t1}"), format!("0x{t2}"));
        let book = |second: &str, loose: bool| {
            let h = BTreeMap::from([(tx1.clone(), hand("4300")), (tx2.clone(), hand(second))]);
            Run::new(Basis::Ifrs, Flags::default(), &RULES, &prices)
                .with_hand(h, loose)
                .run(&events, tc)
        };

        // Both tie: no suspense, each one journal by hand, the round trip's
        // loss of 58.50 in 4400.
        let m = book("-4241.50", false);
        assert_eq!(m.unbooked[&tx1], "4300".parse::<Decimal>().unwrap());
        assert_eq!(m.unbooked[&tx2], "-4241.50".parse::<Decimal>().unwrap());
        assert_eq!(balance(&m, &Account::Suspense), Decimal::ZERO);
        assert_eq!(m.by_hand.len(), 2);
        let by_hand: Vec<&Journal> = m.journals.iter().filter(|j| j.rule == HAND_RULE).collect();
        assert_eq!(by_hand.len(), 2);
        assert!(
            by_hand
                .iter()
                .all(|j| j.driver == Driver::ByHand
                    && j.what == "Booked by hand by Vlad: Curve pool")
        );
        assert!(m.journals.iter().all(|j| j.rule != "suspense"));
        assert_eq!(
            balance(&m, &Account::GainOnDisposal),
            "58.50".parse::<Decimal>().unwrap()
        );
        // The tokens stay as the chain moved them.
        let held = m
            .holdings
            .iter()
            .find(|h| h.pool == USDC)
            .map(|h| h.units.clone())
            .unwrap();
        assert_eq!(held, usdc(9_990));

        // The second no longer ties: it stays in suspense, open.
        let m = book("-4241.00", false);
        assert_eq!(
            balance(&m, &Account::Suspense),
            "-4241.50".parse::<Decimal>().unwrap()
        );
        assert_eq!(m.by_hand.keys().collect::<Vec<_>>(), vec![&tx1]);
        assert!(
            m.journals
                .iter()
                .any(|j| j.rule == "suspense" && j.tx.as_deref() == Some(tx2.as_str()))
        );

        // An alternative posts it anyway, the 0.50 left in suspense.
        let m = book("-4241.00", true);
        assert_eq!(
            balance(&m, &Account::Suspense),
            "-0.50".parse::<Decimal>().unwrap()
        );
        assert_eq!(m.by_hand.len(), 1);
    }

    /// The policy matrix's own fact set: 1 ETH costs 2,000, is worth 2,800 at
    /// the year end and 3,000 when swapped for USDC (rows 1-2).
    #[test]
    fn the_matrix_example_swap_on_both_bases() {
        let t0 = day_end(NaiveDate::from_ymd_opt(2025, 6, 1).unwrap());
        let ye = day_end(NaiveDate::from_ymd_opt(2025, 12, 31).unwrap());
        let t1 = day_end(NaiveDate::from_ymd_opt(2026, 3, 1).unwrap()) - 3600;
        let as_of = day_end(NaiveDate::from_ymd_opt(2026, 3, 2).unwrap());
        let mut prices = PriceBook::new();
        prices.insert((NATIVE.into(), t0), q("2000"));
        prices.insert((NATIVE.into(), ye), q("2800"));
        prices.insert((NATIVE.into(), t1), q("3000"));
        prices.insert((USDC.into(), t1), q("1"));
        prices.insert((USDC.into(), as_of), q("1"));
        let events = vec![
            {
                let mut e = ev(
                    t0,
                    Kind::Contribution,
                    vec![(NATIVE, eth(1))],
                    BigInt::zero(),
                );
                e.called = false;
                e
            },
            ev(
                t1,
                Kind::Swap,
                vec![(NATIVE, -eth(1)), (USDC, BigInt::from(3_000_000_000u64))],
                BigInt::zero(),
            ),
        ];
        let ifrs = Run::new(Basis::Ifrs, Flags::default(), &RULES, &prices).run(&events, as_of);
        let us = Run::new(Basis::UsGaap, Flags::default(), &RULES, &prices).run(&events, as_of);
        let start = day_end(NaiveDate::from_ymd_opt(2025, 12, 31).unwrap()) + 1;
        // IFRS: gain 1,000 in 2026, less the USDC impairment of 3 below;
        // US GAAP: 800 was in 2025, 200 in 2026.
        assert_eq!(pl(&ifrs, start), Decimal::from(997));
        assert_eq!(pl(&us, start), Decimal::from(200));
        assert_eq!(pl(&us, 0), Decimal::from(1000));
        // USDC at 3,000 on both; IFRS tests it for impairment net of the
        // 0.1% cost of disposal: 2,997 recoverable, so impaired by 3.
        assert_eq!(
            balance(&us, &Account::Holding(USDC.into())),
            Decimal::from(3000)
        );
        assert_eq!(
            balance(&ifrs, &Account::Holding(USDC.into())),
            Decimal::from(2997)
        );
        for m in [&ifrs, &us] {
            for j in &m.journals {
                assert!(j.lines.iter().map(|l| l.amount).sum::<Decimal>().is_zero());
            }
        }
    }

    #[test]
    fn staking_carries_over_under_ifrs_and_derecognises_under_us_gaap() {
        let t0 = 1_767_300_000; // 1 Jan 2026
        let t1 = t0 + 86_400;
        let as_of = day_end(date_of(t1));
        let mut prices = PriceBook::new();
        prices.insert((NATIVE.into(), t0), q("2000"));
        prices.insert((NATIVE.into(), t1), q("3000"));
        prices.insert((STETH.into(), t1), q("2990"));
        prices.insert((STETH.into(), as_of), q("2990"));
        let mut contribution = ev(
            t0,
            Kind::Contribution,
            vec![(NATIVE, eth(1))],
            BigInt::zero(),
        );
        contribution.called = false;
        let events = vec![
            contribution,
            ev(
                t1,
                Kind::Conversion,
                vec![(NATIVE, -eth(1)), (STETH, eth(1) - 1)],
                BigInt::zero(),
            ),
        ];
        let ifrs = Run::new(Basis::Ifrs, Flags::default(), &RULES, &prices).run(&events, as_of);
        let us = Run::new(Basis::UsGaap, Flags::default(), &RULES, &prices).run(&events, as_of);
        let steth = Account::Holding(STETH.into());
        // IFRS: 2,000 carried in, no gain (recoverable 2,984 is above it).
        assert_eq!(balance(&ifrs, &steth), Decimal::from(2000));
        assert_eq!(pl(&ifrs, 0), Decimal::ZERO);
        // US GAAP: stETH at the fair value received, ETH derecognised with a gain.
        assert_eq!(balance(&us, &steth), Decimal::from(2990));
        assert_eq!(pl(&us, 0), Decimal::from(990));
        // The IFRS alternative books the gain at the ETH given up.
        let alt = Run::new(
            Basis::Ifrs,
            Flags::named("ifrs_conversion_at_fair_value").unwrap(),
            &RULES,
            &prices,
        )
        .run(&events, as_of);
        // At 3,000, then impaired to 2,990 less two 0.1% fees (stETH sells
        // through STETH-USDT, then USDT-EUR): 2,984.02.
        assert_eq!(balance(&alt, &steth), "2984.02".parse::<Decimal>().unwrap());
        assert_eq!(pl(&alt, 0), "984.02".parse::<Decimal>().unwrap());
    }

    /// WETH is its own token: wrapping carries the cost
    /// over on both bases, and selling WETH for USDC is a swap measured at
    /// USDC's price against WETH's own cost.
    #[test]
    fn weth_is_its_own_pool_wrapped_at_cost_and_swapped_at_the_usdc_price() {
        const WETH: &str = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2";
        let t0 = 1_767_300_000; // 1 Jan 2026
        let t1 = t0 + 86_400;
        let t2 = t1 + 86_400;
        let as_of = day_end(date_of(t2));
        let mut prices = PriceBook::new();
        prices.insert((NATIVE.into(), t0), q("2000"));
        prices.insert((NATIVE.into(), t1), q("3000"));
        prices.insert((WETH.into(), t1), q("3000"));
        prices.insert((WETH.into(), t2), q("3100"));
        prices.insert((USDC.into(), t2), q("1"));
        prices.insert((USDC.into(), as_of), q("1"));
        let mut contribution = ev(
            t0,
            Kind::Contribution,
            vec![(NATIVE, eth(1))],
            BigInt::zero(),
        );
        contribution.called = false;
        let events = vec![
            contribution,
            ev(
                t1,
                Kind::Conversion,
                vec![(NATIVE, -eth(1)), (WETH, eth(1))],
                BigInt::zero(),
            ),
            ev(
                t2,
                Kind::Swap,
                vec![(WETH, -eth(1)), (USDC, BigInt::from(3_100_000_000u64))],
                BigInt::zero(),
            ),
        ];
        let ifrs = Run::new(Basis::Ifrs, Flags::default(), &RULES, &prices).run(&events, as_of);
        let us = Run::new(Basis::UsGaap, Flags::default(), &RULES, &prices).run(&events, as_of);
        for m in [&ifrs, &us] {
            // The wrap moves 2,000 from ETH to WETH with nothing in P&L.
            let wrap = m.journals.iter().find(|j| j.rule == "call 2").unwrap();
            assert_eq!(wrap.lines.len(), 2);
            assert!(
                wrap.lines
                    .iter()
                    .all(|l| matches!(l.account, Account::Holding(_)))
            );
            assert!(
                wrap.lines
                    .iter()
                    .any(|l| l.account == Account::Holding(WETH.into())
                        && l.amount == Decimal::from(2000))
            );
            assert!(balance(m, &Account::Holding(WETH.into())).is_zero());
            assert!(balance(m, &Account::Holding(NATIVE.into())).is_zero());
        }
        // The swap: 3,100 of USDC for WETH that cost 2,000. IFRS then impairs
        // USDC by 0.1% (3.10); US GAAP holds it at 3,100.
        assert_eq!(pl(&ifrs, 0), "1096.90".parse::<Decimal>().unwrap());
        assert_eq!(pl(&us, 0), Decimal::from(1100));
    }

    #[test]
    fn withdrawal_uses_only_the_matched_positions_carrying_amount() {
        let t = 1_767_300_000;
        let prices = PriceBook::from([
            ((NATIVE.into(), t), q("2000")),
            ((NATIVE.into(), t + 2), q("3000")),
            ((NATIVE.into(), t + 4), q("4000")),
        ]);
        let events = [
            ev(
                t,
                Kind::Contribution,
                vec![(NATIVE, eth(1))],
                BigInt::zero(),
            ),
            ev(
                t + 1,
                Kind::ProtocolDeposit {
                    position: "A".into(),
                },
                vec![(NATIVE, -eth(1))],
                BigInt::zero(),
            ),
            ev(
                t + 2,
                Kind::Contribution,
                vec![(NATIVE, eth(1))],
                BigInt::zero(),
            ),
            ev(
                t + 3,
                Kind::ProtocolDeposit {
                    position: "B".into(),
                },
                vec![(NATIVE, -eth(1))],
                BigInt::zero(),
            ),
            ev(
                t + 4,
                Kind::ProtocolWithdrawal {
                    position: "A".into(),
                },
                vec![(NATIVE, eth(1))],
                BigInt::zero(),
            ),
        ];
        for basis in [Basis::Ifrs, Basis::UsGaap] {
            let m = Run::new(basis, Flags::default(), &RULES, &prices).run(&events, t + 4);
            assert_eq!(
                balance(&m, &Account::Holding(deposit_pool("B", NATIVE))),
                Decimal::from(3000)
            );
            assert!(balance(&m, &Account::Holding(deposit_pool("A", NATIVE))).is_zero());
        }
    }

    /// A deposit with a protocol DualBook doesn't map, as answered: carried
    /// at the carrying amount; what comes back up to the deposit returns at
    /// that amount, the rest is income at fair value; a deposit still open
    /// isn't remeasured and asks for no price.
    #[test]
    fn deposits_with_unmapped_protocols_carry_the_carrying_amount() {
        let t0 = 1_767_300_000; // 1 Jan 2026
        let t1 = t0 + 86_400;
        let t2 = t1 + 86_400;
        let as_of = day_end(date_of(t2));
        let mut prices = PriceBook::new();
        prices.insert((NATIVE.into(), t0), q("2000"));
        prices.insert((NATIVE.into(), t2), q("3100"));
        prices.insert((NATIVE.into(), as_of), q("3100"));
        let mut contribution = ev(
            t0,
            Kind::Contribution,
            vec![(NATIVE, eth(1))],
            BigInt::zero(),
        );
        contribution.called = false;
        let tenth = eth(1) / 10;
        let events = vec![
            contribution,
            ev(
                t1,
                Kind::ProtocolDeposit {
                    position: "A".into(),
                },
                vec![(NATIVE, -eth(1))],
                BigInt::zero(),
            ),
            ev(
                t2,
                Kind::ProtocolWithdrawal {
                    position: "A".into(),
                },
                vec![(NATIVE, eth(1) + tenth)],
                BigInt::zero(),
            ),
        ];
        let ifrs = Run::new(Basis::Ifrs, Flags::default(), &RULES, &prices).run(&events, as_of);
        let us = Run::new(Basis::UsGaap, Flags::default(), &RULES, &prices).run(&events, as_of);
        let income = |m: &Measured| -> Decimal {
            m.journals
                .iter()
                .flat_map(|j| &j.lines)
                .filter(|l| l.account == Account::ProtocolIncome)
                .map(|l| -l.amount)
                .sum()
        };
        // 0.1 ETH beyond the deposit, at 3,100: 310 on both bases.
        assert_eq!(income(&ifrs), Decimal::from(310));
        assert_eq!(income(&us), Decimal::from(310));
        // IFRS: 1 ETH back at its 2,000, plus 310: 2,310, below fair value.
        assert_eq!(
            balance(&ifrs, &Account::Holding(NATIVE.into())),
            Decimal::from(2310)
        );
        // US GAAP then remeasures ETH to fair value: 3,410.
        assert_eq!(
            balance(&us, &Account::Holding(NATIVE.into())),
            Decimal::from(3410)
        );
        assert!(balance(&ifrs, &Account::Holding(deposit_pool("A", NATIVE))).is_zero());
        for m in [&ifrs, &us] {
            assert!(m.missing_prices.is_empty(), "{:?}", m.missing_prices);
            for j in &m.journals {
                assert!(j.lines.iter().map(|l| l.amount).sum::<Decimal>().is_zero());
            }
        }

        // Still open at the period end: carried at 2,000, no price asked.
        let open = &events[..2];
        let ifrs = Run::new(Basis::Ifrs, Flags::default(), &RULES, &prices).run(open, as_of);
        let us = Run::new(Basis::UsGaap, Flags::default(), &RULES, &prices).run(open, as_of);
        for m in [&ifrs, &us] {
            assert_eq!(
                balance(m, &Account::Holding(deposit_pool("A", NATIVE))),
                Decimal::from(2000)
            );
            assert!(m.missing_prices.is_empty());
            assert!(
                m.holdings
                    .iter()
                    .any(|h| h.pool == deposit_pool("A", NATIVE) && h.units == eth(1))
            );
        }
    }

    /// Under US GAAP, an ASC 350-30 token's
    /// gain on derecognition is apart from the ASC 350-60 gains,
    /// and a withdrawal from Aave remeasures the receivable before settling
    /// it.
    #[test]
    fn us_gaap_keeps_350_30_gains_apart_and_remeasures_a_withdrawal() {
        const AUSDC: &str = "0x98c23e9d8f34fefb1b7bd6a91b7ff122f4e16f5c";
        let t0 = 1_767_300_000; // 1 Jan 2026
        let (t1, t2) = (t0 + 86_400, t0 + 2 * 86_400);
        let as_of = day_end(date_of(t2));
        let usdc = |n: i64| BigInt::from(n) * BigInt::from(1_000_000);
        let mut prices = PriceBook::new();
        prices.insert((STETH.into(), t0), q("2000"));
        prices.insert((STETH.into(), t1), q("2100"));
        prices.insert((USDC.into(), t1), q("0.90"));
        prices.insert((USDC.into(), t2), q("0.95"));
        prices.insert((AUSDC.into(), t2), q("0.95"));
        prices.insert((USDC.into(), as_of), q("0.95"));
        let mut contribution = ev(
            t0,
            Kind::Contribution,
            vec![(STETH, eth(1))],
            BigInt::zero(),
        );
        contribution.called = false;
        let events = vec![
            contribution,
            // stETH sold for USDC.
            ev(
                t1,
                Kind::Swap,
                vec![(STETH, -eth(1)), (USDC, usdc(2000))],
                BigInt::zero(),
            ),
            // USDC into Aave, then straight back out a day later.
            ev(
                t1 + 60,
                Kind::Aave(vec![AaveStep::Supply {
                    underlying: USDC.into(),
                    atoken: AUSDC.into(),
                    units: usdc(1000),
                    underlying_units: usdc(1000),
                }]),
                vec![],
                BigInt::zero(),
            ),
            ev(
                t2,
                Kind::Aave(vec![AaveStep::Withdraw {
                    underlying: USDC.into(),
                    atoken: AUSDC.into(),
                    units: usdc(1000),
                    underlying_units: usdc(1000),
                }]),
                vec![],
                BigInt::zero(),
            ),
        ];
        prices.insert((AUSDC.into(), t1 + 60), q("0.90"));
        prices.insert((USDC.into(), t1 + 60), q("0.90"));
        let ifrs = Run::new(Basis::Ifrs, Flags::default(), &RULES, &prices).run(&events, as_of);
        let us = Run::new(Basis::UsGaap, Flags::default(), &RULES, &prices).run(&events, as_of);
        // The stETH sale: 1,800 of USDC for a 2,000 stETH, a 200 loss, on
        // its own line under US GAAP and in the disposal line under IFRS.
        assert_eq!(
            balance(&us, &Account::GainOnDerecognition),
            Decimal::from(200)
        );
        assert!(balance(&ifrs, &Account::GainOnDerecognition).is_zero());
        assert_eq!(balance(&ifrs, &Account::GainOnDisposal), Decimal::from(200));
        // The withdrawal: the receivable (900) remeasured to the 950 that
        // came back, then settled at 950.
        let w: Vec<&Journal> = us.journals.iter().filter(|j| j.time == t2).collect();
        assert_eq!(w.len(), 2, "{w:?}");
        assert_eq!(w[0].rule, "row 6");
        assert_eq!(
            w[0].lines
                .iter()
                .find(|l| l.account == Account::ReceivableRemeasurement)
                .unwrap()
                .amount,
            Decimal::from(-50)
        );
        assert_eq!(
            super::super::notes::movement(w[0]),
            super::super::notes::Movement::Remeasured
        );
        assert!(
            w[1].lines
                .iter()
                .all(|l| matches!(l.account, Account::Holding(_)))
        );
        for m in [&ifrs, &us] {
            for j in &m.journals {
                assert!(j.lines.iter().map(|l| l.amount).sum::<Decimal>().is_zero());
            }
        }
    }

    #[test]
    fn borrowing_is_the_fair_value_of_the_units_owed_on_both_bases() {
        let t0 = 1_767_300_000;
        let t1 = t0 + 86_400;
        let as_of = day_end(date_of(t1));
        let debt = "0x72e95b8931767c79ba4eee721354d6e99a61d004";
        let mut prices = PriceBook::new();
        for (t, p) in [(t0, "0.95"), (t1, "0.90"), (as_of, "0.90")] {
            prices.insert((debt.into(), t), q(p));
            prices.insert((USDC.into(), t), q(p));
        }
        let usdc = |n: u64| BigInt::from(n * 1_000_000);
        let events = vec![
            ev(
                t0,
                Kind::Aave(vec![AaveStep::Borrow {
                    underlying: USDC.into(),
                    debt: debt.into(),
                    units: usdc(1000),
                    underlying_units: usdc(1000),
                }]),
                vec![],
                BigInt::zero(),
            ),
            ev(t1, Kind::Computed, vec![(debt, usdc(10))], BigInt::zero()),
        ];
        let ifrs = Run::new(Basis::Ifrs, Flags::default(), &RULES, &prices).run(&events, as_of);
        let us = Run::new(Basis::UsGaap, Flags::default(), &RULES, &prices).run(&events, as_of);
        // 1,010 USDC owed at 0.90 = 909 on both bases.
        let owed_ifrs = -balance(&ifrs, &Account::Borrowing(debt.into()));
        let owed_us = -balance(&us, &Account::Borrowing(debt.into()))
            - balance(&us, &Account::EmbeddedDerivative(debt.into()));
        assert_eq!(owed_ifrs, "909".parse::<Decimal>().unwrap());
        assert_eq!(owed_us, owed_ifrs);
        // Interest at daily fair value: 10 × 0.90.
        assert_eq!(balance(&us, &Account::FinanceCost), Decimal::from(9));
        assert_eq!(
            balance(&us, &Account::FinanceCost),
            balance(&ifrs, &Account::FinanceCost)
        );
    }

    #[test]
    fn reporting_dates_are_year_ends_and_the_as_of_moment() {
        let first = day_end(NaiveDate::from_ymd_opt(2023, 12, 2).unwrap());
        let as_of = day_end(NaiveDate::from_ymd_opt(2026, 11, 29).unwrap());
        let d = reporting_dates(first, as_of);
        assert_eq!(d.len(), 4);
        assert_eq!(
            date_of(d[0]),
            NaiveDate::from_ymd_opt(2023, 12, 31).unwrap()
        );
        assert_eq!(*d.last().unwrap(), as_of);
    }

    /// An answered swap with one token on no price list: bought at the fair
    /// value given, held at that cost (never remeasured), given up at the
    /// fair value received; a token that came in for nothing, sold, is
    /// income at the proceeds. The same on both bases but for the priced
    /// side's own carrying amount.
    #[test]
    fn a_swap_with_a_token_with_no_price_is_measured_at_the_priced_side() {
        let crvusd = "0xf939e0a03fb07f59a73314e73794be0e57ac1b4e";
        let crv = "0xd533a949740bb3306d119cc777fa900ba034cd52";
        let usdc = |n: i64| BigInt::from(n) * BigInt::from(1_000_000);
        let t0 = 1_767_690_000; // 6 Jan 2026
        let t1 = t0 + 36 * 86_400; // 11 Feb
        let end = day_end(date_of(t1 + 86_400));
        let mut prices = PriceBook::new();
        prices.insert((USDC.into(), t0), q("0.90"));
        prices.insert((USDC.into(), t0 - 1), q("0.95"));
        prices.insert((USDC.into(), t1), q("0.80"));
        prices.insert((USDC.into(), t1 + 10), q("0.80"));
        prices.insert((USDC.into(), end), q("0.80"));
        let kind = |token: &str, symbol: &str| Kind::UnpricedSwap {
            token: token.into(),
            symbol: symbol.into(),
            decimals: 18,
        };
        let mut seed = ev(
            t0 - 1,
            Kind::Contribution,
            vec![(USDC, usdc(1000))],
            BigInt::zero(),
        );
        seed.called = false;
        let mut buy = ev(
            t0,
            kind(crvusd, "crvUSD"),
            vec![(USDC, usdc(-1000))],
            BigInt::zero(),
        );
        buy.unpriced = vec![(crvusd.into(), eth(1000))];
        let mut sell = ev(
            t1,
            kind(crvusd, "crvUSD"),
            vec![(USDC, usdc(1010))],
            BigInt::zero(),
        );
        // More given up than bought: the extra came in with no price.
        sell.unpriced = vec![(crvusd.into(), -eth(1005))];
        let mut reward = ev(
            t1 + 10,
            kind(crv, "CRV"),
            vec![(USDC, usdc(50))],
            BigInt::zero(),
        );
        reward.unpriced = vec![(crv.into(), -eth(200))];
        let events = vec![seed, buy, sell, reward];
        let key = unpriced_pool(crvusd, 18, "crvUSD");
        for basis in [Basis::Ifrs, Basis::UsGaap] {
            let m = Run::new(basis, Flags::default(), &RULES, &prices).run(&events, end);
            assert!(m.missing_prices.is_empty(), "{:?}", m.missing_prices);
            let bought = m.journals.iter().find(|j| j.time == t0).unwrap();
            assert_eq!(bought.rule, UNPRICED_SWAP_RULE);
            // At the fair value of the 1,000 USDC given: 900.
            assert!(bought.lines.contains(&Line {
                account: Account::Holding(key.clone()),
                amount: Decimal::new(900, 0)
            }));
            // Given up for 808 (1,010 USDC at 0.80), against a cost of 900.
            let sold = m.journals.iter().find(|j| j.time == t1).unwrap();
            assert!(sold.lines.contains(&Line {
                account: Account::GainOnDisposal,
                amount: Decimal::new(92, 0)
            }));
            assert!(balance(&m, &Account::Holding(key.clone())).is_zero());
            assert!(
                m.holdings
                    .iter()
                    .find(|h| h.pool == key)
                    .is_none_or(|h| h.units.is_zero() && h.carrying.is_zero())
            );
            // The reward: 50 USDC at 0.80, all income.
            assert_eq!(balance(&m, &Account::ProtocolIncome), Decimal::new(-40, 0));
            assert_eq!(pool_symbol(&RULES, &key), "crvUSD");
        }
    }
}
