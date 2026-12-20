//! The owner's journals by hand before the lock, for a transaction answered with no rule in the Lite version,
//! such as a liquidity-pool move.
//!
//! The tokens such a transaction moved are booked from the chain, as for any
//! open item: what came in at fair value, what went out at its carrying
//! amount, the difference in suspense (1900). The owner's journal says where
//! that difference goes, on each basis, with a reason, under the name on
//! Setup. When its lines come to exactly what the transaction leaves in
//! suspense, the measurement books the transaction as one journal by hand:
//! the tokens' lines and the owner's, nothing in suspense, and it is no
//! longer open. When the books, drawn up again, leave a different amount
//! (a later price or carrying amount), it stays in suspense, open, until the
//! journal is entered again.
//!
//! A journal by hand posts only to profit or loss and equity: a token's
//! account is the chain's (its units and carrying amount feed the notes and
//! the period-end tests), and suspense is what the journal clears.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use dualbook_evidence::{Evidence, Kind};
use dualbook_types::{AdjustmentLine, Basis, ByBasis, HandJournal, HandJournalInput};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use super::books::Booked;
use super::measure::{Account, HandLines, Line};
use super::rules::Rules;

/// The evidence key's start: "journal by hand <transaction hash>".
pub const PREFIX: &str = "journal by hand ";

pub fn key(tx: &str) -> String {
    format!("{PREFIX}{tx}")
}

/// A journal by hand as the evidence file keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandRecord {
    pub input: HandJournalInput,
    pub by: String,
    pub at: DateTime<Utc>,
}

impl HandRecord {
    /// A record with no lines takes the journal out.
    fn is_empty(&self) -> bool {
        self.input.lines.ifrs.is_empty() && self.input.lines.us_gaap.is_empty()
    }

    /// As the screens and the close pack show it.
    pub fn view(&self, in_force: bool) -> HandJournal {
        HandJournal {
            reason: self.input.reason.clone(),
            by: self.by.clone(),
            at: self.at,
            lines: self.input.lines.clone(),
            in_force,
        }
    }
}

/// The journals by hand in the evidence file, the latest for each
/// transaction. One this version can't read takes out the one before it:
/// its transaction stays open, so nothing is booked that isn't understood.
pub fn records(ev: &Evidence) -> BTreeMap<String, HandRecord> {
    let mut out = BTreeMap::new();
    for r in ev
        .find(Kind::Decision, super::settings::USER, PREFIX)
        .unwrap_or_default()
    {
        let Some(tx) = r.request.strip_prefix(PREFIX) else {
            continue;
        };
        match serde_json::from_slice::<HandRecord>(&r.body) {
            Ok(h) if !h.is_empty() => {
                out.insert(tx.to_string(), h);
            }
            _ => {
                out.remove(tx);
            }
        }
    }
    out
}

/// The accounts a journal by hand can post to, by code: profit or loss and
/// equity, with no table by token in the notes behind them.
pub fn accounts(rules: &Rules) -> BTreeMap<String, (String, Account)> {
    [
        Account::OwnerContributions,
        Account::Distributions,
        Account::ProtocolIncome,
        Account::GainOnDisposal,
    ]
    .into_iter()
    .map(|a| {
        let (code, name) = super::accounts::code(rules, &a);
        (code, (name, a))
    })
    .collect()
}

/// Lines in the chart's codes as the engine's (debit positive). A code no
/// longer allowed is left out, so the lines no longer come to the amount
/// and the transaction stays open.
fn engine_lines(rules: &Rules, lines: &[AdjustmentLine]) -> Vec<Line> {
    let allowed = accounts(rules);
    lines
        .iter()
        .filter_map(|l| {
            let (_, account) = allowed.get(&l.code)?;
            Some(Line {
                account: account.clone(),
                amount: l.debit - l.credit,
            })
        })
        .collect()
}

/// The journals by hand for the measurement, per basis, by transaction.
pub fn for_books(
    rules: &Rules,
    records: &BTreeMap<String, HandRecord>,
) -> ByBasis<BTreeMap<String, HandLines>> {
    let on = |basis: Basis| {
        records
            .iter()
            .map(|(tx, r)| {
                (
                    tx.clone(),
                    HandLines {
                        by: r.by.clone(),
                        reason: r.input.reason.clone(),
                        lines: engine_lines(rules, r.input.lines.get(basis)),
                    },
                )
            })
            .collect()
    };
    ByBasis {
        ifrs: on(Basis::Ifrs),
        us_gaap: on(Basis::UsGaap),
    }
}

/// Whether an owner's journal by hand books the transaction on both bases.
pub fn cleared(b: &Booked, tx: &str) -> bool {
    b.books
        .as_ref()
        .is_some_and(|m| m.ifrs.by_hand.contains_key(tx) && m.us_gaap.by_hand.contains_key(tx))
}

fn basis_label(basis: Basis) -> &'static str {
    match basis {
        Basis::Ifrs => "IFRS",
        Basis::UsGaap => "US GAAP",
    }
}

/// An amount as the side it is on: "a debit of EUR 206.28".
pub fn side(x: Decimal, currency: &str) -> String {
    if x.is_sign_negative() {
        format!("a credit of {currency} {:.2}", -x)
    } else {
        format!("a debit of {currency} {:.2}", x)
    }
}

/// Checks a journal by hand before it is kept: a reason, and on each basis
/// lines in cents on the accounts allowed that come to what the transaction
/// leaves in suspense there (`held`, debit positive). Every line empty on
/// both bases takes the journal out.
pub fn check(
    rules: &Rules,
    input: &HandJournalInput,
    held: &ByBasis<Decimal>,
    currency: &str,
) -> Result<HandJournalInput, String> {
    let reason = input
        .reason
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if reason.is_empty() {
        return Err("Write the reason: it is kept with the journal, listed in the close pack and printed in the ERP file.".into());
    }
    let ifrs = super::close::clean_lines(&input.lines.ifrs)?;
    let us_gaap = super::close::clean_lines(&input.lines.us_gaap)?;
    let lines = ByBasis { ifrs, us_gaap };
    if lines.ifrs.is_empty() && lines.us_gaap.is_empty() {
        return Ok(HandJournalInput {
            tx: input.tx.clone(),
            reason,
            lines,
        });
    }
    let allowed = accounts(rules);
    for basis in [Basis::Ifrs, Basis::UsGaap] {
        let name = basis_label(basis);
        let ls = lines.get(basis);
        if ls.is_empty() {
            return Err(format!(
                "Enter the {name} lines too: the transaction is in suspense on both bases."
            ));
        }
        if let Some(l) = ls.iter().find(|l| !allowed.contains_key(&l.code)) {
            return Err(format!(
                "{} can't take a journal by hand: it posts to {}. The tokens' accounts are booked from the chain, and suspense is what the journal clears.",
                l.code,
                allowed
                    .iter()
                    .map(|(code, (n, _))| format!("{code} {n}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let takes: Decimal = ls.iter().map(|l| l.debit - l.credit).sum();
        let want = *held.get(basis);
        if takes != want {
            return Err(format!(
                "On {name}, the lines come to {}, but the transaction leaves {} in suspense: they must be the same.",
                side(takes, currency),
                side(want, currency)
            ));
        }
    }
    Ok(HandJournalInput {
        tx: input.tx.clone(),
        reason,
        lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::real::rules::RULES;

    fn line(code: &str, debit: &str, credit: &str) -> AdjustmentLine {
        AdjustmentLine {
            code: code.into(),
            debit: debit.parse().unwrap(),
            credit: credit.parse().unwrap(),
        }
    }

    fn input(
        reason: &str,
        ifrs: Vec<AdjustmentLine>,
        us_gaap: Vec<AdjustmentLine>,
    ) -> HandJournalInput {
        HandJournalInput {
            tx: "0xabc".into(),
            reason: reason.into(),
            lines: ByBasis { ifrs, us_gaap },
        }
    }

    /// A journal by hand needs a reason and both bases, posts only to profit
    /// or loss and equity, and must come to what the transaction leaves in
    /// suspense on each basis; no lines on either takes it out.
    #[test]
    fn a_journal_by_hand_is_checked_before_it_is_kept() {
        let held = ByBasis {
            ifrs: "206.28".parse().unwrap(),
            us_gaap: "-208.39".parse().unwrap(),
        };
        let ok = || {
            input(
                "  Curve pool:  fees and losses ",
                vec![
                    line("4400", "200", "0"),
                    line("", "0", "0"),
                    line("4400", "6.28", "0"),
                ],
                vec![line("4400", "0", "208.39")],
            )
        };
        let kept = check(&RULES, &ok(), &held, "EUR").unwrap();
        assert_eq!(kept.reason, "Curve pool: fees and losses");
        assert_eq!(kept.lines.ifrs.len(), 2);

        let mut no_reason = ok();
        no_reason.reason = " ".into();
        assert!(
            check(&RULES, &no_reason, &held, "EUR")
                .unwrap_err()
                .contains("reason")
        );

        let one_basis = input("x", vec![line("4400", "206.28", "0")], vec![]);
        assert!(
            check(&RULES, &one_basis, &held, "EUR")
                .unwrap_err()
                .contains("US GAAP lines too")
        );

        for code in ["1100-USDC", "1900"] {
            let token = input(
                "x",
                vec![line(code, "206.28", "0")],
                vec![line("4400", "0", "208.39")],
            );
            assert!(
                check(&RULES, &token, &held, "EUR")
                    .unwrap_err()
                    .contains("can't take a journal by hand")
            );
        }

        let short = input(
            "x",
            vec![line("4400", "206.27", "0")],
            vec![line("4400", "0", "208.39")],
        );
        assert_eq!(
            check(&RULES, &short, &held, "EUR").unwrap_err(),
            "On IFRS, the lines come to a debit of EUR 206.27, but the transaction leaves a debit of EUR 206.28 in suspense: they must be the same."
        );

        let out = input("Booked twice", vec![], vec![]);
        assert!(
            check(&RULES, &out, &held, "EUR")
                .unwrap()
                .lines
                .ifrs
                .is_empty()
        );
    }

    /// The accounts offered are profit or loss and equity, in the chart's
    /// codes.
    #[test]
    fn a_journal_by_hand_posts_to_profit_or_loss_and_equity() {
        let codes: Vec<String> = accounts(&RULES).into_keys().collect();
        assert_eq!(codes, vec!["3100", "3200", "4300", "4400"]);
    }
}
