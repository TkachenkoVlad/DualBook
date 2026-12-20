//! The reports from the journals: per basis a balance sheet, profit or loss,
//! comprehensive income and changes in equity, in the functional currency or
//! translated into the presentation currency (IAS 21.39 / ASC 830-30); the
//! equity bridge by driver; the judgment register with each alternative's
//! computed effect; and what the books hold in suspense.
//!
//! Translation: assets and liabilities at the closing rate; income, expenses
//! and owner flows at each journal's own day's rate; opening equity at the
//! rate of the day before the period; the rest is the translation difference
//! in other comprehensive income.

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDate;
use dualbook_types::*;
use num_bigint::BigInt;
use num_traits::Signed;
use rust_decimal::Decimal;

use super::books::{Booked, unbooked};
use super::measure::{self, Account, Driver, Measured, date_of, round2};
use super::prices::to_decimal;
use super::rules::{Behaviour, NATIVE, Rules, UsClass};

fn fmt_date(d: NaiveDate) -> String {
    d.format("%-d %b %Y").to_string()
}

/// Rates for one view: all 1 in the functional currency.
struct View<'a> {
    b: &'a Booked,
    presenting: Presenting,
}

impl View<'_> {
    fn rate(&self, d: NaiveDate) -> Decimal {
        match self.presenting {
            Presenting::Functional => Decimal::ONE,
            Presenting::Presentation => self.b.rates.on(d).unwrap_or(Decimal::ONE),
        }
    }
    fn closing(&self) -> Decimal {
        self.rate(date_of(self.b.as_of))
    }
    fn opening(&self) -> Decimal {
        self.rate(date_of(self.b.opening))
    }
}

/// Account balances (debit positive) from every journal up to `upto`.
fn balances(m: &Measured, upto: i64) -> BTreeMap<Account, Decimal> {
    let mut out = BTreeMap::new();
    for j in m.journals.iter().filter(|j| j.time <= upto) {
        for l in &j.lines {
            *out.entry(l.account.clone()).or_default() += l.amount;
        }
    }
    out
}

/// Movements in the period by account, each translated at its day's rate.
fn period_flows(m: &Measured, v: &View, only: Option<Driver>) -> BTreeMap<Account, Decimal> {
    let mut out = BTreeMap::new();
    for j in m
        .journals
        .iter()
        .filter(|j| j.time > v.b.opening && j.time <= v.b.as_of)
        .filter(|j| only.is_none_or(|d| j.driver == d))
    {
        let r = v.rate(j.date);
        for l in &j.lines {
            *out.entry(l.account.clone()).or_default() += l.amount * r;
        }
    }
    out
}

/// Equity by component, walked from the first journal: owner contributions
/// less distributions charged to them (contributed capital), and results
/// less distributions charged to them (retained earnings). The default
/// is that a distribution is charged to retained
/// earnings up to what they hold, positive, when it is paid, and the rest
/// to contributed capital, as a return of contributions; so wholly to
/// contributed capital while retained earnings are negative. The choice is
/// made in the functional currency; `rate` gives each flow's day's rate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Components {
    /// Before and at `opening`, at each flow's rate.
    pub contributed_open: Decimal,
    pub retained_open: Decimal,
    /// Distributions after `opening` charged to retained earnings, at each
    /// one's rate.
    pub distributed_from_retained: Decimal,
    /// Before and at `opening`, in the functional currency: what the trial
    /// balance closes into each account.
    pub before_from_capital: Decimal,
    pub before_from_retained: Decimal,
}

pub(crate) fn components(
    m: &Measured,
    opening: i64,
    upto: i64,
    rate: &dyn Fn(NaiveDate) -> Decimal,
) -> Components {
    let mut order: Vec<&measure::Journal> = m.journals.iter().filter(|j| j.time <= upto).collect();
    order.sort_by_key(|j| j.time);
    let (mut retained_f, mut out) = (Decimal::ZERO, Components::default());
    for j in order {
        let r = rate(j.date);
        let before = j.time <= opening;
        let sum = |f: &dyn Fn(&Account) -> bool| -> Decimal {
            j.lines
                .iter()
                .filter(|l| f(&l.account))
                .map(|l| l.amount)
                .sum()
        };
        let result = -sum(&|a| a.is_profit_or_loss());
        let contributed = -sum(&|a| *a == Account::OwnerContributions);
        let paid = sum(&|a| *a == Account::Distributions);
        retained_f += result;
        let from_retained = paid.min(retained_f.max(Decimal::ZERO)).max(Decimal::ZERO);
        let from_capital = paid - from_retained;
        retained_f -= from_retained;
        if before {
            out.retained_open += (result - from_retained) * r;
            out.contributed_open += (contributed - from_capital) * r;
            out.before_from_capital += from_capital;
            out.before_from_retained += from_retained;
        } else {
            out.distributed_from_retained += from_retained * r;
        }
    }
    out
}

fn net_income(flows: &BTreeMap<Account, Decimal>) -> Decimal {
    -flows
        .iter()
        .filter(|(a, _)| a.is_profit_or_loss())
        .map(|(_, x)| *x)
        .sum::<Decimal>()
}

fn net_assets(bal: &BTreeMap<Account, Decimal>) -> Decimal {
    bal.iter()
        .filter(|(a, _)| {
            !a.is_profit_or_loss()
                && !matches!(a, Account::OwnerContributions | Account::Distributions)
        })
        .map(|(_, x)| *x)
        .sum()
}

/// The balance-sheet line a pool is shown on.
pub(crate) fn group(rules: &Rules, pool: &str, basis: Basis) -> (&'static str, &'static str) {
    let t = rules.token(pool);
    if pool == NATIVE {
        return ("eth", "ETH");
    }
    if pool.starts_with(measure::DEPOSIT_PREFIX) {
        return ("protocol_deposits", "Deposits with other protocols");
    }
    if pool.starts_with(measure::UNPRICED_PREFIX) {
        return ("unpriced", "Crypto assets with no price, at cost");
    }
    match t.map(|t| (t.behaviour, t.us_gaap)) {
        Some((Behaviour::Weth, _)) => ("weth", "WETH"),
        Some((Behaviour::AaveDebt, _)) => ("aave_borrowing", "Aave borrowing"),
        Some((Behaviour::AaveSupply, _)) => match basis {
            Basis::Ifrs => ("aave_deposits", "Aave deposits (aTokens)"),
            Basis::UsGaap => ("aave_deposits", "Crypto receivables: Aave deposits"),
        },
        Some((_, UsClass::Cost)) => ("staked_eth", "stETH and wstETH"),
        _ if t.is_some_and(|t| t.stablecoin) => ("stablecoins", "USDC and USDT"),
        _ => ("other_crypto", "Other crypto assets"),
    }
}

fn line(key: &str, label: &str, amount: Decimal, kind: LineKind) -> Line {
    Line {
        key: key.into(),
        label: label.into(),
        amount: clean(amount),
        kind,
    }
}

/// No negative zero on a statement.
fn clean(x: Decimal) -> Decimal {
    if x.is_zero() { Decimal::ZERO } else { x }
}

/// Profit-or-loss lines in their order, with each basis's label.
pub(crate) fn pl_line(a: &Account, basis: Basis) -> Option<(u8, &'static str, &'static str)> {
    let ifrs = basis == Basis::Ifrs;
    Some(match a {
        Account::StakingIncome => (0, "staking_income", "Staking rewards (stETH rebases)"),
        Account::LendingIncome => (
            1,
            "lending_income",
            if ifrs {
                "Lending yield (aTokens)"
            } else {
                "Interest income on Aave deposits"
            },
        ),
        Account::GainOnDisposal => (
            2,
            "gain_disposal",
            if ifrs {
                "Gain on disposal"
            } else {
                "Gains and losses on crypto assets at fair value (ASC 350-60)"
            },
        ),
        Account::GainOnDerecognition => (
            2,
            "gain_derecognition",
            "Gain or loss on derecognising stETH and wstETH (ASC 350-30)",
        ),
        Account::GainOnDistribution => {
            (3, "gain_distribution", "Gain on distributions to the owner")
        }
        Account::ScamProceeds => (4, "scam_proceeds", "Other income: scam-list tokens sold"),
        Account::FairValueRemeasurement => {
            (5, "fair_value", "Fair-value remeasurement (ASC 350-60)")
        }
        Account::ReceivableRemeasurement => {
            (6, "receivables", "Remeasurement of crypto receivables")
        }
        Account::ImpairmentLoss => (
            7,
            "impairment",
            if ifrs {
                "Impairment losses (IAS 36)"
            } else {
                "Impairment of stETH and wstETH (ASC 350-30)"
            },
        ),
        Account::ImpairmentReversal => (
            8,
            "impairment_reversal",
            "Impairment reversals (IAS 36.117)",
        ),
        Account::ProtocolIncome => (2, "protocol_income", "Income from other protocols"),
        Account::UnitsLost => (9, "units_lost", "Units lost (rounding and slashing)"),
        Account::NetworkFees => (10, "network_fees", "Network fees"),
        Account::NetworkFeesFailed => (
            11,
            "network_fees_failed",
            "Network fees on failed transactions",
        ),
        Account::BorrowingRemeasurement => (
            12,
            "borrowing_remeasurement",
            if ifrs {
                "Remeasurement of crypto borrowing"
            } else {
                "Embedded derivative in crypto borrowing"
            },
        ),
        Account::FinanceCost => (
            13,
            "finance_cost",
            if ifrs {
                "Finance cost on Aave borrowing"
            } else {
                "Interest expense on Aave borrowing"
            },
        ),
        _ => return None,
    })
}

pub struct Built {
    pub statements: Vec<Statement>,
    pub opening_equity: Decimal,
    pub net_income: Decimal,
    pub translation: Decimal,
    pub closing_equity: Decimal,
}

pub fn statements(
    rules: &Rules,
    b: &Booked,
    basis: Basis,
    presenting: Presenting,
    period: &Period,
) -> Option<Built> {
    let m = b.books.as_ref()?.get(basis);
    let v = View { b, presenting };
    let as_of = date_of(b.as_of);
    let over = as_of >= period.end;
    let at = fmt_date(as_of);

    // Balance sheet at the closing rate.
    let bal = balances(m, b.as_of);
    let mut assets: BTreeMap<&'static str, (&'static str, Decimal)> = BTreeMap::new();
    let mut liabilities: BTreeMap<&'static str, (&'static str, Decimal)> = BTreeMap::new();
    for (account, amount) in &bal {
        match account {
            Account::Holding(p) => {
                let (k, l) = group(rules, p, basis);
                assets.entry(k).or_insert((l, Decimal::ZERO)).1 += amount;
            }
            Account::Borrowing(p) | Account::EmbeddedDerivative(p) => {
                let (k, l) = group(rules, p, basis);
                liabilities.entry(k).or_insert((l, Decimal::ZERO)).1 -= amount;
            }
            Account::Suspense if amount.is_sign_positive() => {
                assets
                    .entry("suspense")
                    .or_insert(("Not booked yet (suspense)", Decimal::ZERO))
                    .1 += amount;
            }
            Account::Suspense => {
                liabilities
                    .entry("suspense")
                    .or_insert(("Not booked yet (suspense)", Decimal::ZERO))
                    .1 -= amount;
            }
            _ => {}
        }
    }
    let order = [
        "eth",
        "weth",
        "staked_eth",
        "stablecoins",
        "other_crypto",
        "unpriced",
        "aave_deposits",
        "protocol_deposits",
        "aave_borrowing",
        "suspense",
    ];
    let sorted = |m: &BTreeMap<&'static str, (&'static str, Decimal)>| {
        let mut v: Vec<(&'static str, &'static str, Decimal)> =
            m.iter().map(|(k, (l, a))| (*k, *l, *a)).collect();
        v.sort_by_key(|(k, _, _)| order.iter().position(|o| o == k).unwrap_or(99));
        v
    };
    let mut bs = Vec::new();
    let mut total_assets = Decimal::ZERO;
    for (k, l, a) in sorted(&assets) {
        let x = round2(a * v.closing());
        total_assets += x;
        // A class with nothing held at the date gets no line.
        if !x.is_zero() {
            bs.push(line(k, l, x, LineKind::Item));
        }
    }
    bs.push(line(
        "total_assets",
        "Total assets",
        total_assets,
        LineKind::Subtotal,
    ));
    let mut total_liabilities = Decimal::ZERO;
    for (k, l, a) in sorted(&liabilities) {
        let x = round2(a * v.closing());
        total_liabilities += x;
        // A class with nothing held at the date gets no line.
        if !x.is_zero() {
            bs.push(line(k, l, x, LineKind::Item));
        }
    }
    bs.push(line(
        "total_liabilities",
        "Total liabilities",
        total_liabilities,
        LineKind::Subtotal,
    ));
    let equity = total_assets - total_liabilities;
    // Equity by component (IAS 1.79(b), 1.106(d); ASC 505-10-50-2), worked
    // out below with the changes in equity.
    let bs_equity_at = bs.len();
    bs.push(line("equity", "Equity", equity, LineKind::Total));

    // Profit or loss at each day's rate.
    let flows = period_flows(m, &v, None);
    let mut pl: Vec<(u8, Line)> = flows
        .iter()
        .filter_map(|(a, x)| {
            pl_line(a, basis).map(|(o, k, l)| (o, line(k, l, round2(-*x), LineKind::Item)))
        })
        .filter(|(_, l)| !l.amount.is_zero())
        .collect();
    pl.sort_by_key(|(o, _)| *o);
    let mut pl: Vec<Line> = pl.into_iter().map(|(_, l)| l).collect();
    let ni: Decimal = pl.iter().map(|l| l.amount).sum();
    let ni_label = match basis {
        Basis::Ifrs => "Profit or loss",
        Basis::UsGaap => "Net income",
    };
    pl.push(line("net_income", ni_label, ni, LineKind::Total));

    // Equity.
    let opening = round2(net_assets(&balances(m, b.opening)) * v.opening());
    let contributions = round2(
        -flows
            .get(&Account::OwnerContributions)
            .copied()
            .unwrap_or_default(),
    );
    let distributions = round2(
        flows
            .get(&Account::Distributions)
            .copied()
            .unwrap_or_default(),
    );
    let translation = equity - (opening + contributions - distributions + ni);
    // The components: contributed capital and retained earnings at each
    // flow's rate, and the translation reserve (IAS 21.52(b),
    // ASC 830-30-45-20), opening equity at the opening rate less the two.
    let parts = components(m, b.opening, b.as_of, &|d| v.rate(d));
    let capital_open = round2(parts.contributed_open);
    let retained_open = round2(parts.retained_open);
    let reserve_open = if presenting == Presenting::Presentation {
        opening - capital_open - retained_open
    } else {
        Decimal::ZERO
    };
    // In the functional currency the two components make up the opening
    // equity exactly; any cent left by rounding stays in retained earnings.
    let retained_open = if presenting == Presenting::Presentation {
        retained_open
    } else {
        opening - capital_open
    };
    let from_retained = round2(parts.distributed_from_retained).min(distributions);
    let from_capital = distributions - from_retained;
    let capital = capital_open + contributions - from_capital;
    let retained = retained_open + ni - from_retained;
    let reserve = reserve_open + translation;
    let mut equity_lines = vec![
        line(
            "contributed_capital",
            "Contributed capital",
            capital,
            LineKind::Item,
        ),
        line(
            "retained_earnings",
            "Retained earnings",
            retained,
            LineKind::Item,
        ),
    ];
    if presenting == Presenting::Presentation {
        equity_lines.push(line(
            "translation_reserve",
            "Translation reserve",
            reserve,
            LineKind::Item,
        ));
    }
    bs.splice(bs_equity_at..bs_equity_at, equity_lines);

    let mut ci = vec![line("net_income", ni_label, ni, LineKind::Item)];
    if presenting == Presenting::Presentation {
        let label = match basis {
            Basis::Ifrs => "Translation difference (IAS 21.39)",
            Basis::UsGaap => "Translation adjustment (ASC 830-30)",
        };
        ci.push(line("translation", label, translation, LineKind::Item));
    }
    ci.push(line(
        "total_comprehensive_income",
        "Total comprehensive income",
        ni + translation,
        LineKind::Total,
    ));
    // A reconciliation of each component (IAS 1.106(d); ASC 505-10-50-2),
    // then the total.
    let start = fmt_date(period.start);
    let mut eq = vec![
        line(
            "opening",
            &format!("Equity at {start}"),
            opening,
            LineKind::Subtotal,
        ),
        line(
            "capital_opening",
            &format!("Contributed capital at {start}"),
            capital_open,
            LineKind::Item,
        ),
        line(
            "contributions",
            "Owner contributions",
            contributions,
            LineKind::Item,
        ),
        line(
            "distributions_capital",
            "Distributions to the owner: a return of contributions",
            -from_capital,
            LineKind::Item,
        ),
        line(
            "capital_closing",
            &format!("Contributed capital at {at}"),
            capital,
            LineKind::Subtotal,
        ),
        line(
            "retained_opening",
            &format!("Retained earnings at {start}"),
            retained_open,
            LineKind::Item,
        ),
        line("net_income", ni_label, ni, LineKind::Item),
        line(
            "distributions_retained",
            "Distributions to the owner: out of retained earnings",
            -from_retained,
            LineKind::Item,
        ),
        line(
            "retained_closing",
            &format!("Retained earnings at {at}"),
            retained,
            LineKind::Subtotal,
        ),
    ];
    if presenting == Presenting::Presentation {
        eq.push(line(
            "reserve_opening",
            &format!("Translation reserve at {start}"),
            reserve_open,
            LineKind::Item,
        ));
        eq.push(line(
            "translation",
            "Other comprehensive income: translation",
            translation,
            LineKind::Item,
        ));
        eq.push(line(
            "reserve_closing",
            &format!("Translation reserve at {at}"),
            reserve,
            LineKind::Subtotal,
        ));
    }
    eq.push(line(
        "closing",
        &format!("Equity at {at}"),
        equity,
        LineKind::Total,
    ));

    let span = if over {
        format!("{}", period.start.format("%Y"))
    } else {
        format!("{start} to {at}")
    };
    Some(Built {
        statements: vec![
            Statement {
                key: "balance_sheet".into(),
                title: format!("Balance sheet at {at}"),
                lines: bs,
            },
            Statement {
                key: "profit_or_loss".into(),
                title: format!("Profit or loss, {span}"),
                lines: pl,
            },
            Statement {
                key: "comprehensive_income".into(),
                title: format!("Comprehensive income, {span}"),
                lines: ci,
            },
            Statement {
                key: "changes_in_equity".into(),
                title: format!("Changes in equity, {span}"),
                lines: eq,
            },
        ],
        opening_equity: opening,
        net_income: ni,
        translation,
        closing_equity: equity,
    })
}

/// IFRS equity plus the items is US GAAP equity: the opening difference, the
/// period's profit differences by driver, and the translation difference.
/// The most the bridge leaves to rounding; more is unexplained.
pub const BRIDGE_ROUNDING: Decimal = Decimal::from_parts(10, 0, 0, false, 2);

/// The bridge's line for a difference above rounding.
pub const UNEXPLAINED: &str = "Unexplained difference: the drivers don't add up to it";

pub fn bridge(
    rules: &Rules,
    b: &Booked,
    presenting: Presenting,
    period: &Period,
) -> Option<Bridge> {
    let ifrs = statements(rules, b, Basis::Ifrs, presenting, period)?;
    let us = statements(rules, b, Basis::UsGaap, presenting, period)?;
    let books = b.books.as_ref()?;
    let v = View { b, presenting };
    let mut items = vec![BridgeItem {
        label: format!("Difference at {}", fmt_date(period.start)),
        amount: clean(us.opening_equity - ifrs.opening_equity),
        driver: None,
    }];
    let drivers = [
        (
            Driver::MeasurementModel,
            "ETH, USDC, USDT and other crypto: IAS 38 cost under IFRS, ASC 350-60 fair value under US GAAP",
            "Standard",
        ),
        (
            Driver::Impairment,
            "stETH and wstETH: US GAAP writes down on a daily close below cost and never writes back; IFRS tests at the reporting date and can reverse",
            "Impairment trigger judgment",
        ),
        (
            Driver::Conversion,
            "Staking and Aave deposits: carrying amount carried over under IFRS, derecognised at fair value under US GAAP",
            "Policy election",
        ),
        (
            Driver::Receivables,
            "Aave deposits: IAS 38 carrying amount under IFRS, fair value of the units owed under US GAAP",
            "Receivable classification judgment",
        ),
        (Driver::None, "Other differences", "Standard"),
        (
            Driver::ByHand,
            "Journals by hand before the lock, with different amounts on each basis",
            "Owner's journal by hand",
        ),
        (
            Driver::Adjustment,
            "Adjustments after the lock, posted on one basis or with different amounts",
            "Adjustment (IAS 10.8-9; ASC 855-10-25-1)",
        ),
    ];
    for (d, label, driver) in drivers {
        let x = round2(
            net_income(&period_flows(&books.us_gaap, &v, Some(d)))
                - net_income(&period_flows(&books.ifrs, &v, Some(d))),
        );
        if !x.is_zero() {
            items.push(BridgeItem {
                label: label.into(),
                amount: x,
                driver: Some(driver.into()),
            });
        }
    }
    if presenting == Presenting::Presentation {
        items.push(BridgeItem {
            label: "Translation: the bases' different carrying amounts translated (OCI)".into(),
            amount: us.translation - ifrs.translation,
            driver: Some("Standard".into()),
        });
    }
    // Rounding to the cent per translated line can leave a few cents; more
    // than that is a difference the bridge can't explain, which fails the
    // close's totals check.
    let gap =
        us.closing_equity - ifrs.closing_equity - items.iter().map(|i| i.amount).sum::<Decimal>();
    if !gap.is_zero() {
        items.push(BridgeItem {
            label: if gap.abs() <= BRIDGE_ROUNDING {
                "Rounding".into()
            } else {
                UNEXPLAINED.into()
            },
            amount: clean(gap),
            driver: None,
        });
    }
    Some(Bridge {
        ifrs_equity: ifrs.closing_equity,
        items,
        us_gaap_equity: us.closing_equity,
    })
}

pub fn judgments(rules: &Rules, b: &Booked, presenting: Presenting) -> Vec<Judgment> {
    let v = View { b, presenting };
    let ni = |m: &Measured| net_income(&period_flows(m, &v, None));
    let books = b.books.as_ref();
    let cur = super::currency::books();
    rules
        .judgments
        .iter()
        .filter(|j| j.applies_to_currency(&cur))
        .map(|j| {
            let effect = match (books, b.alternatives.get(&j.effect)) {
                (Some(base), Some(alt)) => JudgmentEffect::Computed {
                    ifrs: round2(ni(&alt.ifrs) - ni(&base.ifrs)),
                    us_gaap: round2(ni(&alt.us_gaap) - ni(&base.us_gaap)),
                },
                _ => JudgmentEffect::NotComputed {
                    reason: j.say(j.effect_note.as_deref().unwrap_or_default(), &cur),
                },
            };
            let mut text = j.say(&j.policy, &cur);
            if j.id.ends_with("_pairs") && b.prices.used > 0 {
                text.push_str(&format!(
                    " Of the {} prices the books read, {} had no trade in the {} minutes before.",
                    b.prices.used, b.prices.stale, rules.measurement.stale_after_minutes
                ));
            }
            Judgment {
                title: j.title.clone(),
                text,
                alternative: j.say(&j.alternative, &cur),
                reference: j.reference.clone(),
                effect,
            }
        })
        .collect()
}

fn describe(rules: &Rules, pool: &str, units: &BigInt) -> String {
    let (symbol, decimals) = (
        measure::pool_symbol(rules, pool),
        measure::pool_decimals(rules, pool),
    );
    let n = to_decimal(&units.abs(), decimals)
        .map(|d| d.normalize().to_string())
        .unwrap_or_else(|_| units.to_string());
    format!("{n} {symbol}")
}

pub fn open_items(rules: &Rules, b: &Booked) -> Vec<OpenItem> {
    let mut out: Vec<OpenItem> = unbooked(b)
        .map(|(e, why)| {
            let outs: Vec<String> = e
                .legs
                .iter()
                .filter(|l| l.units.is_negative())
                .map(|l| describe(rules, &l.pool, &l.units))
                .collect();
            let ins: Vec<String> = e
                .legs
                .iter()
                .filter(|l| l.units.is_positive())
                .map(|l| describe(rules, &l.pool, &l.units))
                .collect();
            let mut what = Vec::new();
            if !outs.is_empty() {
                what.push(format!("out {}", outs.join(", ")));
            }
            if !ins.is_empty() {
                what.push(format!("in {}", ins.join(", ")));
            }
            OpenItem {
                date: date_of(e.time),
                tx: e.tx.as_ref().map(|h| TxRef {
                    chain: "ethereum".into(),
                    hash: h.clone(),
                    block: e.block,
                    date: date_of(e.time),
                }),
                what: what.join("; "),
                why: why.to_string(),
            }
        })
        .collect();
    // Earlier activity affects opening balances. Report the first exception
    // per asset and refuse to lock a period derived from unsupported history.
    let mut seen = BTreeSet::new();
    for e in b.events.iter().filter(|e| e.time <= b.as_of) {
        let pools = e
            .legs
            .iter()
            .map(|l| l.pool.as_str())
            .chain((e.fee.is_positive() || e.fee_by_owner.is_positive()).then_some(NATIVE));
        for pool in pools {
            let Some(token) = rules.token(pool) else {
                continue;
            };
            let from = token.effective_from.max(rules.measurement.effective_from);
            if date_of(e.time) < from && seen.insert(pool) {
                out.push(OpenItem {
                    date: date_of(e.time),
                    tx: None,
                    what: format!("{} activity predates the accounting policy", token.symbol),
                    why: format!("The applicable rules begin on {from}. Review the opening history before closing."),
                });
            }
        }
    }
    if let Some(books) = &b.books {
        for (basis, m) in [("IFRS", &books.ifrs), ("US GAAP", &books.us_gaap)] {
            for h in &m.holdings {
                if h.units == BigInt::from(0) && (!h.carrying.is_zero() || !h.derivative.is_zero())
                {
                    out.push(OpenItem {
                        date: date_of(b.as_of),
                        tx: None,
                        what: format!("{basis} has value remaining for {} with zero units", measure::pool_symbol(rules, &h.pool)),
                        why: "Reconcile the carrying amount and derivative to the position before closing.".into(),
                    });
                }
            }
        }
        let mut missing: Vec<(String, i64)> = books
            .ifrs
            .missing_prices
            .iter()
            .chain(&books.us_gaap.missing_prices)
            .cloned()
            .collect();
        missing.sort();
        missing.dedup();
        for (pool, t) in missing {
            let symbol = rules.token(&pool).map(|t| t.symbol.clone()).unwrap_or(pool);
            out.push(OpenItem {
                date: date_of(t),
                tx: None,
                what: format!("No price for {symbol}"),
                why: "Its market has no price for it then (before the pair was listed?), so it is valued at nil".into(),
            });
        }
    }
    // Deposits with protocols DualBook doesn't map, still open: nothing ties
    // them at the period end (scope, Lite AI).
    if let Some(books) = &b.books {
        for h in &books.ifrs.holdings {
            let (pool, units) = (&h.pool, &h.units);
            if pool.starts_with(measure::DEPOSIT_PREFIX) && units.is_positive() {
                out.push(OpenItem {
                    date: date_of(b.as_of),
                    tx: None,
                    what: format!(
                        "{} still deposited with a protocol DualBook doesn't map",
                        describe(rules, measure::token_of(pool), units)
                    ),
                    why: "Nothing ties a deposit with an unmapped protocol at the period end, so the close waits until it is withdrawn".into(),
                });
            }
            // A token with no price, got in an answered swap, still held:
            // it can't be measured at the period end.
            if pool.starts_with(measure::UNPRICED_PREFIX)
                && (units.is_positive() || !h.carrying.is_zero())
            {
                out.push(OpenItem {
                    date: date_of(b.as_of),
                    tx: None,
                    what: format!(
                        "{} held at cost, a token with no price",
                        describe(rules, pool, units)
                    ),
                    why: "A token with no price can't be measured at the period end, so the close waits until it is given up".into(),
                });
            }
        }
    }
    let tolerance = pct(rules.measurement.cross_check_tolerance);
    let cur = super::currency::books();
    for c in b.checks.iter().filter(|c| !c.passed) {
        let symbol = rules
            .token(&c.token)
            .map(|t| t.symbol.clone())
            .unwrap_or_else(|| c.token.clone());
        // The exchange the books' price came from.
        let venue = rules
            .token(&c.token)
            .and_then(|t| t.legs(&cur))
            .and_then(|(l, _)| l.first().map(|l| l.venue().to_string()))
            .unwrap_or_else(|| "The exchange".into());
        let (what, why) = match (c.chainlink, c.gap) {
            _ if c.error.is_some() => (
                format!("{symbol} at the period end: {venue} {cur} {:.2}", c.okx),
                c.error.clone().unwrap_or_default(),
            ),
            (Some(cl), Some(gap)) => (
                format!(
                    "{symbol} at the period end: {venue} {cur} {:.2}, Chainlink {cur} {:.2}",
                    c.okx, cl
                ),
                format!(
                    "{venue} and Chainlink are {}% apart, above the {tolerance}% tolerance: check the price before the close",
                    pct(gap)
                ),
            ),
            _ => (
                format!("{symbol} at the period end: {venue} {cur} {:.2}", c.okx),
                "Chainlink's feed gave no answer at that block, so the price is unchecked".into(),
            ),
        };
        out.push(OpenItem {
            date: date_of(c.t),
            tx: None,
            what,
            why,
        });
    }
    out
}

/// A share as a percentage, to six places at most: 0.02 -> "2".
fn pct(x: Decimal) -> String {
    (x * Decimal::ONE_HUNDRED)
        .round_dp(6)
        .normalize()
        .to_string()
}

/// The cross-check in one sentence, for the Open items tab.
pub fn price_check(rules: &Rules, b: &Booked) -> Option<String> {
    if b.checks.is_empty() {
        return None;
    }
    let dates: BTreeSet<i64> = b.checks.iter().map(|c| c.t).collect();
    let failed = b.checks.iter().filter(|c| !c.passed).count();
    let largest = b
        .checks
        .iter()
        .filter_map(|c| c.gap)
        .max()
        .unwrap_or_default();
    let tolerance = pct(rules.measurement.cross_check_tolerance);
    let n = b.checks.len();
    Some(if failed == 0 {
        format!(
            "Chainlink cross-check: {n} period-end prices at {} reporting dates, all within {tolerance}% (largest gap {}%).",
            dates.len(),
            pct(largest)
        )
    } else {
        format!(
            "Chainlink cross-check: {failed} of {n} period-end prices at {} reporting dates are more than {tolerance}% apart or unchecked (listed below).",
            dates.len()
        )
    })
}

pub fn rates_note(b: &Booked, presenting: Presenting, functional: &str) -> Option<String> {
    if presenting == Presenting::Functional || b.rates.currency == functional {
        return None;
    }
    let r = &b.rates;
    let c = date_of(b.as_of);
    let o = date_of(b.opening);
    let show = |d: NaiveDate| match (r.on(d), r.fixing_for(d)) {
        (Some(x), Some(f)) => format!("{} ({})", x.round_dp(6).normalize(), fmt_date(f)),
        _ => "none".into(),
    };
    // The ECB publishes rates per euro: other pairs are crossed through it.
    let source = if functional == "EUR" {
        "ECB reference rates"
    } else if r.currency == "EUR" {
        "the inverse of the ECB's euro reference rate"
    } else {
        "ECB reference rates crossed through the euro"
    };
    Some(format!(
        "Presented in {}, the presentation currency; the books are kept in {functional}, the functional currency (IAS 21.38, 21.53). Every amount, notes included, is translated at {source}, {} per {functional}: closing {}, opening equity {}; income, expenses and owner flows at each day's rate",
        r.currency,
        r.currency,
        show(c),
        show(o)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::real::measure::{Journal, Line};

    #[test]
    fn pre_policy_activity_and_value_without_units_block_close() {
        use crate::real::{
            events::{Event, Kind, Leg},
            rules::RULES,
        };
        let mut b = Booked::default();
        b.events.push(Event {
            tx: None,
            block: 1,
            time: 0,
            order: (0, 0),
            called: false,
            kind: Kind::Contribution,
            legs: vec![Leg {
                pool: NATIVE.into(),
                units: 1.into(),
                counterparty: None,
            }],
            unpriced: vec![],
            fee: 0.into(),
            fee_by_owner: 0.into(),
        });
        assert_eq!(open_items(&RULES, &b).len(), 1);
        b.events.clear();
        let mut us_gaap = Measured::default();
        us_gaap.holdings.push(measure::Holding {
            pool: NATIVE.into(),
            units: 0.into(),
            carrying: Decimal::ONE,
            cost: Decimal::ONE,
            derivative: Decimal::ZERO,
            fair_value: None,
            level: None,
        });
        b.books = Some(ByBasis {
            ifrs: Measured::default(),
            us_gaap,
        });
        assert!(open_items(&RULES, &b)[0].what.contains("zero units"));
    }

    fn j(time: i64, lines: &[(Account, i64)]) -> Journal {
        Journal {
            id: format!("ifrs-{time}"),
            time,
            date: chrono::DateTime::from_timestamp(time, 0)
                .unwrap()
                .date_naive(),
            tx: None,
            rule: "t",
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

    /// A distribution comes out of retained
    /// earnings only up to what they hold, positive, when it is paid; the
    /// rest is a return of contributions.
    #[test]
    fn distributions_return_contributions_while_retained_earnings_are_negative() {
        let h = Account::Holding("native".into());
        let m = Measured {
            journals: vec![
                j(10, &[(h.clone(), 100), (Account::OwnerContributions, -100)]),
                j(20, &[(Account::NetworkFees, 30), (h.clone(), -30)]),
                // Retained earnings at -30: all a return of contributions.
                j(30, &[(Account::Distributions, 50), (h.clone(), -50)]),
                // A gain of 80: retained earnings at 50.
                j(40, &[(h.clone(), 80), (Account::GainOnDisposal, -80)]),
                // 70 out: 50 from retained earnings, 20 from contributions.
                j(50, &[(Account::Distributions, 70), (h, -70)]),
            ],
            ..Default::default()
        };
        let one = |_| Decimal::ONE;
        let before = components(&m, 35, 35, &one);
        assert_eq!(
            (before.contributed_open, before.retained_open),
            (Decimal::from(50), Decimal::from(-30))
        );
        assert_eq!(
            (before.before_from_capital, before.before_from_retained),
            (Decimal::from(50), Decimal::ZERO)
        );
        let after = components(&m, 35, 60, &one);
        assert_eq!(after.distributed_from_retained, Decimal::from(50));
    }
}
