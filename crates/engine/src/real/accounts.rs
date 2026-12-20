//! Account codes from the chart of accounts (rules/accounts.toml), and the
//! trial balance in those codes.

use std::collections::BTreeMap;

use dualbook_types::{TrialBalance, TrialBalanceRow};
use rust_decimal::Decimal;

use super::measure::{Account, DEPOSIT_PREFIX, Measured, UNPRICED_PREFIX, pool_symbol, token_of};
use super::rules::{Behaviour, NATIVE, Rules};

/// The chart's key for an account.
fn key(rules: &Rules, a: &Account) -> &'static str {
    match a {
        Account::Holding(p) if p.starts_with(DEPOSIT_PREFIX) => "deposit",
        Account::Holding(p) if p.starts_with(UNPRICED_PREFIX) => "unpriced",
        Account::Holding(p) => match rules.token(p).map(|t| t.behaviour) {
            Some(Behaviour::AaveSupply) => "aave_deposit",
            _ => "holding",
        },
        Account::Borrowing(_) => "borrowing",
        Account::EmbeddedDerivative(_) => "embedded_derivative",
        Account::Suspense => "suspense",
        Account::OwnerContributions => "owner_contributions",
        Account::Distributions => "distributions",
        Account::StakingIncome => "staking_income",
        Account::LendingIncome => "lending_income",
        Account::GainOnDisposal => "gain_on_disposal",
        Account::GainOnDerecognition => "gain_on_derecognition",
        Account::GainOnDistribution => "gain_on_distribution",
        Account::ScamProceeds => "scam_proceeds",
        Account::UnitsLost => "units_lost",
        Account::ImpairmentLoss => "impairment_loss",
        Account::ImpairmentReversal => "impairment_reversal",
        Account::FairValueRemeasurement => "fair_value_remeasurement",
        Account::ReceivableRemeasurement => "receivable_remeasurement",
        Account::BorrowingRemeasurement => "borrowing_remeasurement",
        Account::FinanceCost => "finance_cost",
        Account::NetworkFees => "network_fees",
        Account::NetworkFeesFailed => "network_fees_failed",
        Account::ProtocolIncome => "protocol_income",
    }
}

/// The symbol a per-token account is kept under: the token's own, or for a
/// borrowing or a deposit, the token borrowed or deposited.
fn symbol(rules: &Rules, pool: &str, borrowed: bool) -> String {
    if pool.starts_with(UNPRICED_PREFIX) {
        return pool_symbol(rules, pool);
    }
    let pool = token_of(pool);
    let t = rules.token(pool);
    let t = match (borrowed, t.and_then(|t| t.underlying.as_deref())) {
        (true, Some(u)) => rules.token(u).or(t),
        _ => t,
    };
    match t {
        Some(t) => t.symbol.clone(),
        None if pool == NATIVE => "ETH".into(),
        None => pool.to_string(),
    }
}

fn retained_earnings(rules: &Rules) -> (String, String) {
    rules
        .accounts
        .iter()
        .find(|r| r.key == "retained_earnings")
        .map(|r| (r.code.clone(), r.name.clone()))
        .unwrap_or_else(|| ("3300".into(), "Retained earnings".into()))
}

/// An account's code and name, such as ("1100-ETH", "Crypto assets: ETH").
pub fn code(rules: &Rules, a: &Account) -> (String, String) {
    let k = key(rules, a);
    let (code, name) = rules
        .accounts
        .iter()
        .find(|r| r.key == k)
        .map(|r| (r.code.clone(), r.name.clone()))
        .unwrap_or_else(|| ("9999".into(), k.to_string()));
    let sub = match a {
        Account::Holding(p) => Some(symbol(rules, p, false)),
        Account::Borrowing(p) | Account::EmbeddedDerivative(p) => Some(symbol(rules, p, true)),
        _ => None,
    };
    match sub {
        Some(s) => (format!("{code}-{s}"), format!("{name}: {s}")),
        None => (code, name),
    }
}

/// The trial balance at `upto`, in account-code order: each account's
/// balance as a debit or a credit, and the totals. Profit or loss and
/// distributions from before the period (up to `opening`) are closed into
/// retained earnings, so those accounts show the period's only.
pub fn trial_balance(
    rules: &Rules,
    m: &Measured,
    opening: i64,
    upto: i64,
    currency: &str,
    as_of: chrono::NaiveDate,
) -> TrialBalance {
    let mut by_code: BTreeMap<String, (String, Decimal)> = BTreeMap::new();
    let mut add =
        |c: String, n: String, x: Decimal| by_code.entry(c).or_insert((n, Decimal::ZERO)).1 += x;
    for (a, amount) in super::close::trial_balance(m, upto) {
        let (c, n) = code(rules, &a);
        add(c, n, amount);
    }
    let retained = retained_earnings(rules);
    // Results and distributions before the period are closed into equity:
    // results into retained earnings, distributions into the component
    // they are charged to (reports::components: retained earnings up to
    // what they held, positive, the rest a return of contributions).
    let split = super::reports::components(m, opening, opening, &|_| Decimal::ONE);
    let contributions = code(rules, &Account::OwnerContributions);
    for (a, before) in super::close::trial_balance(m, opening) {
        if a.is_profit_or_loss() {
            let (c, n) = code(rules, &a);
            add(c, n, -before);
            add(retained.0.clone(), retained.1.clone(), before);
        } else if a == Account::Distributions {
            let (c, n) = code(rules, &a);
            add(c, n, -before);
            add(
                retained.0.clone(),
                retained.1.clone(),
                split.before_from_retained,
            );
            add(
                contributions.0.clone(),
                contributions.1.clone(),
                split.before_from_capital,
            );
        }
    }
    let mut rows = Vec::new();
    let (mut debit, mut credit) = (Decimal::ZERO, Decimal::ZERO);
    for (c, (n, x)) in by_code {
        if x.is_zero() {
            continue;
        }
        let (d, cr) = if x.is_sign_positive() {
            (x, Decimal::ZERO)
        } else {
            (Decimal::ZERO, -x)
        };
        debit += d;
        credit += cr;
        rows.push(TrialBalanceRow {
            code: c,
            name: n,
            debit: d,
            credit: cr,
        });
    }
    TrialBalance {
        currency: currency.into(),
        as_of,
        rows,
        debit,
        credit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::real::rules::RULES;

    #[test]
    fn every_account_has_a_code_in_the_chart() {
        let r = &*RULES;
        let usdt_debt = "0x6df1c1e379bc5a00a7b4c6e67a203333772f45a8";
        let ausdc = "0x98c23e9d8f34fefb1b7bd6a91b7ff122f4e16f5c";
        let usdc = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
        let all = [
            Account::Holding(NATIVE.into()),
            Account::Holding(ausdc.into()),
            Account::Holding(format!("{DEPOSIT_PREFIX}{usdc}")),
            Account::Holding(super::super::measure::unpriced_pool(
                "0xf939e0a03fb07f59a73314e73794be0e57ac1b4e",
                18,
                "crvUSD",
            )),
            Account::Borrowing(usdt_debt.into()),
            Account::EmbeddedDerivative(usdt_debt.into()),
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
        let mut codes = std::collections::HashSet::new();
        for a in &all {
            let (c, _) = code(r, a);
            assert!(!c.starts_with("9999"), "{a:?} has no code");
            assert!(codes.insert(c.clone()), "{c} twice");
        }
        assert_eq!(
            code(r, &all[0]),
            ("1100-ETH".into(), "Crypto assets: ETH".into())
        );
        assert_eq!(code(r, &all[1]).0, "1150-aEthUSDC");
        assert_eq!(code(r, &all[2]).0, "1200-USDC");
        assert_eq!(
            code(r, &all[3]),
            (
                "1250-crvUSD".into(),
                "Crypto assets with no price, at cost: crvUSD".into()
            )
        );
        assert_eq!(
            code(r, &all[4]),
            ("2100-USDT".into(), "Crypto borrowings: USDT".into())
        );
        // Every chart key is used once.
        let mut keys = std::collections::HashSet::new();
        for a in &r.accounts {
            assert!(keys.insert(a.key.as_str()), "{} twice in the chart", a.key);
        }
    }
}
