//! What happens to each transaction the rules couldn't book: the AI's saved
//! verdict, or the user's answer, and whether the books can take it.
//!
//! An answer is booked only when the rules have an event type for it (a
//! swap, a send to another party) and the code check passes. The AI's answer
//! is booked without asking only when enough runs agreed (the rules' bar)
//! and the answer is one the rules let it book alone. Everything else stays
//! held in suspense, with the reason, and the close waits for it.

use std::collections::{HashMap, HashSet};

use dualbook_chain::Fetcher;
use dualbook_chain::node::Receipt;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use super::ai::{self, Moved, Verdict};
use super::events::{Event, Kind};
use super::harvest::{self, Case, CaseLeg};
use super::ledger::{Cause, Entity, Movement, WalletData};
use super::rules::Rules;

/// Where the user's answers are kept in the evidence file, as decisions.
pub const USER_SOURCE: &str = "user";

const ZERO: &str = "0x0000000000000000000000000000000000000000";

pub fn answer_key(tx: &str) -> String {
    format!("answer {tx}")
}

/// The user's answer to a question, as kept.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserAnswer {
    pub answer: String,
    pub reason: Option<String>,
    /// Who answered, by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// One transaction the rules couldn't book, and what became of it.
#[derive(Clone, Debug, PartialEq)]
pub struct AiCase {
    pub case: Case,
    /// The case in full, for people; empty until the contracts' names are
    /// read.
    pub facts: String,
    pub verdict: Option<Verdict>,
    pub user: Option<UserAnswer>,
    /// The answer it was booked as, when it was.
    pub booked: Option<String>,
    /// Why it isn't booked, when it isn't.
    pub why: String,
}

/// Whether the AI decided a booked case (the user didn't answer it).
impl AiCase {
    pub fn by_ai(&self) -> bool {
        self.booked.is_some() && self.user.is_none()
    }
}

/// What the answers already accepted in this pass (in transaction order)
/// leave for the next ones.
#[derive(Clone, Debug, Default)]
pub struct Settling {
    /// Open principal, by protocol position and token.
    pub open: HashMap<String, HashMap<String, Decimal>>,
    /// Tokens with no price the entity got in an answered swap for a priced
    /// token: held at that cost until given up.
    pub bought: HashSet<String>,
    /// Tokens with no price that came in only in transactions where the
    /// entity gave nothing (a claim or reward): nil cost, so selling one is
    /// income at the proceeds.
    pub for_nothing: HashSet<String>,
}

/// The code check for an answer, and the event type it books as. `Err`
/// says why it can't be booked. A deposit adds to the open deposits; a
/// withdrawal needs an earlier deposit of the same token and takes from it.
/// A swap with one token on no price list books only on a person's answer
/// (`by_user`): the AI books a swap alone only when both tokens are priced.
pub fn settle(
    rules: &Rules,
    case: &Case,
    moved: &Moved,
    answer: &str,
    by_user: bool,
    state: &mut Settling,
) -> Result<Kind, String> {
    if case.review_only {
        return Err(case.why.clone());
    }

    let Some(rule) = rules.answers.iter().find(|a| a.id == answer) else {
        return Err(format!("\"{answer}\" isn't an answer the rules know"));
    };
    if rule.books != "rule" {
        return Err(format!(
            "{}: there's no rule for it in the Lite version, so the close waits",
            rule.label
        ));
    }
    // A receipt token minted to the wallet or burned from it has no price,
    // and needs none: the deposit is carried at the tokens' carrying amount.
    let receipt_leg = |g: &&CaseLeg| g.counterparty.as_deref() == Some(ZERO);
    let legs: Vec<&CaseLeg> = case.legs.iter().filter(|g| !receipt_leg(g)).collect();
    let unpriced = legs.iter().any(|g| !g.priced);
    let outs: Vec<&&CaseLeg> = legs.iter().filter(|g| g.amount.starts_with('-')).collect();
    let ins: Vec<&&CaseLeg> = legs.iter().filter(|g| !g.amount.starts_with('-')).collect();
    // A router or Safe may front multiple protocols. Match the called
    // contract AND the address that took or returned principal. An ambiguous
    // multi-party transfer needs review instead of netting unrelated claims.
    let position = || -> Result<String, String> {
        let peer = legs
            .first()
            .and_then(|g| g.counterparty.as_deref())
            .filter(|p| !p.is_empty() && legs.iter().all(|g| g.counterparty.as_deref() == Some(*p)))
            .ok_or("Code check: the position needs one identifiable principal counterparty")?;
        let contract = case
            .contract
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or("Code check: the position needs an identifiable called contract")?;
        Ok(format!("{contract}/{peer}"))
    };
    let debt = moved.debt_up || moved.debt_down;
    let receipt = moved.minted || moved.burned;
    let no_price = || Err("Code check: a token in it has no price, so it can't be booked".into());
    let units =
        |g: &CaseLeg| -> Decimal { g.amount.trim_start_matches('-').parse().unwrap_or_default() };
    match answer {
        "swap" => {
            if !(outs.len() == 1 && ins.len() == 1 && !debt && !receipt) {
                return Err(
                    "Code check: a swap needs one token out and one in, nothing minted or burned"
                        .into(),
                );
            }
            let (o, i) = (outs[0], ins[0]);
            let (unpriced, priced) = match (o.priced, i.priced) {
                (true, true) => return Ok(Kind::Swap),
                (false, false) => return no_price(),
                (true, false) => (i, o),
                (false, true) => (o, i),
            };
            let kind = Kind::UnpricedSwap {
                token: unpriced.token.clone(),
                symbol: unpriced.symbol.clone(),
                decimals: unpriced.decimals,
            };
            if !by_user {
                Err(format!(
                    "Code check: {} has no price, so the AI doesn't book it alone; answered, the swap books at the fair value of the {} side",
                    unpriced.symbol, priced.symbol
                ))
            } else if unpriced.nft {
                Err(format!(
                    "Code check: {} is an NFT, which has no rule in the Lite version, so the close waits",
                    unpriced.symbol
                ))
            } else if o.priced {
                state.bought.insert(unpriced.token.clone());
                Ok(kind)
            } else if state.bought.contains(&unpriced.token)
                || state.for_nothing.contains(&unpriced.token)
            {
                Ok(kind)
            } else {
                Err(format!(
                    "Code check: {} has no price, and it came in neither in an answered swap for a priced token nor for nothing, so what it cost isn't known",
                    unpriced.symbol
                ))
            }
        }
        "transfer_out" => {
            if unpriced {
                no_price()
            } else if ins.is_empty() && !outs.is_empty() && !debt && !receipt {
                Ok(Kind::Distribution)
            } else {
                Err(
                    "Code check: a send needs priced tokens going out and nothing coming back"
                        .into(),
                )
            }
        }
        "deposit" => {
            if unpriced {
                no_price()
            } else if ins.is_empty() && !outs.is_empty() && !debt && !moved.burned {
                let position = position()?;
                let open = state.open.entry(position.clone()).or_default();
                for g in &outs {
                    *open.entry(g.token.clone()).or_default() += units(g);
                }
                Ok(Kind::ProtocolDeposit { position })
            } else {
                Err("Code check: a deposit needs priced tokens going out and nothing priced coming back".into())
            }
        }
        "withdrawal" => {
            let position = position()?;
            let open = state
                .open
                .get_mut(&position)
                .ok_or("Code check: no earlier deposit with this contract and counterparty")?;
            if unpriced {
                no_price()
            } else if !(outs.is_empty() && !ins.is_empty() && !debt && !moved.minted) {
                Err("Code check: a withdrawal needs priced tokens coming back and nothing going out".into())
            } else if let Some(g) = ins
                .iter()
                .find(|g| open.get(&g.token).is_none_or(|u| u.is_zero()))
            {
                Err(format!(
                    "Code check: no earlier deposit of {} with a protocol DualBook doesn't map, so there's nothing to withdraw",
                    g.symbol
                ))
            } else if let Some(g) = ins.iter().find(|g| {
                units(g) > open[&g.token] * (Decimal::ONE + rules.booking.max_withdrawal_gain)
            }) {
                Err(format!(
                    "Code check: more {} came back than was deposited plus {}%, which a withdrawal can't explain (borrowing?)",
                    g.symbol,
                    (rules.booking.max_withdrawal_gain * Decimal::ONE_HUNDRED).normalize()
                ))
            } else {
                for g in &ins {
                    let left = open.entry(g.token.clone()).or_default();
                    *left = (*left - units(g)).max(Decimal::ZERO);
                }
                Ok(Kind::ProtocolWithdrawal { position })
            }
        }
        "yield" => {
            if unpriced {
                no_price()
            } else if !(outs.is_empty() && !ins.is_empty() && !debt && !receipt) {
                Err("Code check: yield needs priced tokens coming in and nothing going out".into())
            } else if state
                .open
                .get(&position()?)
                .is_none_or(|p| p.values().all(|u| u.is_zero()))
            {
                Err(
                    "Code check: yield needs an open deposit with this contract and counterparty"
                        .into(),
                )
            } else {
                Ok(Kind::ProtocolYield)
            }
        }
        _ => Err(format!(
            "{}: booking this with a protocol DualBook doesn't map needs the fork test, which isn't built, so the close waits",
            rule.label
        )),
    }
}

#[allow(clippy::too_many_arguments)]
/// The AI pass over the events the rules left unbooked: each case's facts,
/// its saved verdict (or a new one, online with the helper), the user's
/// answer, and the events the books can now take, rewritten in place.
pub fn ai_pass(
    f: &mut Fetcher,
    rules: &Rules,
    data: &[WalletData],
    moves: &[Movement],
    receipts: &HashMap<String, Receipt>,
    events: &mut [Event],
    mut helper: Option<&mut ai::Helper>,
    progress: &mut dyn FnMut(&str, u64, u64),
) -> Vec<AiCase> {
    let cases = harvest::cases(rules, data, moves, receipts, events);
    let total = cases.len() as u64;
    // Names first (read once, kept as evidence); a case whose names can't be
    // read now waits for the next sync.
    let mut described = Vec::with_capacity(cases.len());
    {
        let mut names = ai::Names::new(f);
        for (i, c) in cases.iter().enumerate() {
            progress("Reading the contracts' names", i as u64, total);
            described.push(if c.review_only {
                None
            } else {
                ai::describe(&mut names, rules, c).ok()
            });
        }
    }
    let mut state = Settling {
        for_nothing: for_nothing(data, moves),
        ..Settling::default()
    };
    let mut out = Vec::with_capacity(cases.len());
    for (i, (case, d)) in cases.into_iter().zip(described).enumerate() {
        progress("Asking the on-device AI", i as u64, total);
        let moved = Moved::of(rules, &case);
        let verdict = match &d {
            Some(d) => ai::verdict(
                f,
                rules,
                helper.as_deref_mut(),
                &case.tx,
                &d.for_model,
                &moved,
            )
            .ok()
            .flatten()
            .map(|mut v| {
                v.facts = d.facts.clone();
                v
            }),
            None => None,
        };
        let user: Option<UserAnswer> = f
            .evidence
            .latest(
                dualbook_evidence::Kind::Decision,
                USER_SOURCE,
                &answer_key(&case.tx),
            )
            .ok()
            .flatten()
            .and_then(|r| serde_json::from_slice::<UserAnswer>(&r.body).ok())
            // Retain older answers in evidence but reopen the question if
            // new receipt rules disallow that classification.
            .filter(|u| !case.review_only || u.answer == "other");
        let answer = match (&user, &verdict) {
            (Some(u), _) => Some(u.answer.clone()),
            (None, Some(v)) => v
                .answer
                .clone()
                .filter(|a| v.agreement >= rules.bar_for(a, &v.model)),
            _ => None,
        };
        let (booked, why) = match &answer {
            Some(a) => match settle(rules, &case, &moved, a, user.is_some(), &mut state) {
                Ok(kind) => {
                    if let Some(e) = events
                        .iter_mut()
                        .find(|e| e.tx.as_deref() == Some(case.tx.as_str()))
                    {
                        e.kind = kind;
                    }
                    (Some(a.clone()), String::new())
                }
                Err(why) => (None, why),
            },
            None if case.review_only => (None, case.why.clone()),
            None => (None, question_why(rules, d.is_some(), verdict.as_ref())),
        };
        out.push(AiCase {
            case,
            facts: d.map(|d| d.facts).unwrap_or_default(),
            verdict,
            user,
            booked,
            why,
        });
    }
    out
}

/// The tokens the entity got only in transactions where it gave nothing
/// (outside its own wallets; gas aside): a claim, a reward, an airdrop.
fn for_nothing(data: &[WalletData], moves: &[Movement]) -> HashSet<String> {
    let entity = Entity::new(data);
    let own = |c: &Option<String>| {
        c.as_ref()
            .is_some_and(|c| entity.ordinary.contains(c) || entity.safes.contains(c))
    };
    let outside: Vec<&Movement> = moves
        .iter()
        .filter(|m| m.cause != Cause::Fee && m.tx.is_some() && !own(&m.counterparty))
        .collect();
    let gave: HashSet<&str> = outside
        .iter()
        .filter(|m| m.delta < num_bigint::BigInt::from(0))
        .filter_map(|m| m.tx.as_deref())
        .collect();
    let mut nothing: HashMap<String, bool> = HashMap::new();
    for m in outside
        .iter()
        .filter(|m| m.delta > num_bigint::BigInt::from(0))
    {
        let key = match &m.asset {
            super::ledger::Asset::Token(a) => a.clone(),
            _ => continue,
        };
        let free = m.tx.as_deref().is_some_and(|t| !gave.contains(t));
        *nothing.entry(key).or_insert(true) &= free;
    }
    nothing
        .into_iter()
        .filter(|(_, free)| *free)
        .map(|(a, _)| a)
        .collect()
}

/// Why the AI's answer, if any, wasn't booked on its own.
fn question_why(rules: &Rules, named: bool, v: Option<&Verdict>) -> String {
    let runs = rules.prompt.runs;
    let Some(v) = v else {
        return if named {
            "Not asked yet: the next sync asks the on-device AI".into()
        } else {
            "Not asked yet: the next sync reads the contracts' names and asks the on-device AI"
                .into()
        };
    };
    match v.answer.as_deref() {
        None | Some("unsure") => format!(
            "The AI couldn't tell ({} of {} runs agreed on what the names show)",
            v.agreement, v.runs
        ),
        Some(a) if rules.bar(a) > runs => format!(
            "{} of {} runs agreed on {a}; the AI never books {a} alone (the blind test didn't find it right often enough)",
            v.agreement, v.runs
        ),
        Some(a) if rules.tested_model(a) != Some(v.model.as_str()) => format!(
            "{} of {} runs agreed on {a}, but the bar was measured on another model ({}); this answer came from {}, so it is asked",
            v.agreement,
            v.runs,
            rules.tested_model(a).unwrap_or("none named"),
            if v.model.is_empty() {
                "a model not named"
            } else {
                v.model.as_str()
            }
        ),
        Some(a) => format!(
            "{} of {} runs agreed on {a}, below the bar of {}",
            v.agreement,
            v.runs,
            rules.bar(a)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::real::harvest::CaseLeg;
    use crate::real::rules::RULES;

    fn leg(token: &str, amount: &str, priced: bool) -> CaseLeg {
        CaseLeg {
            token: token.into(),
            symbol: "X".into(),
            amount: amount.into(),
            priced,
            decimals: 18,
            nft: false,
            counterparty: Some("0x1111111111111111111111111111111111111111".into()),
        }
    }

    fn case(legs: Vec<CaseLeg>) -> Case {
        Case {
            wallet: "0xw".into(),
            tx: "0xt".into(),
            block: 1,
            time: 1,
            date: "2026-01-01".into(),
            contract: Some("protocol".into()),
            function: String::new(),
            legs,
            logs_from: Vec::new(),
            review_only: false,
            why: String::new(),
        }
    }

    #[test]
    fn only_answers_the_rules_book_pass_the_code_check() {
        let r = &*RULES;
        let swap = case(vec![leg("a", "-1", true), leg("b", "2", true)]);
        let m = Moved::of(r, &swap);
        assert!(matches!(
            settle(r, &swap, &m, "swap", true, &mut Settling::default()),
            Ok(Kind::Swap)
        ));
        // The AI alone never books a swap into a token with no price.
        let meme = case(vec![leg("a", "-1", true), leg("b", "2", false)]);
        assert!(
            settle(
                r,
                &meme,
                &Moved::of(r, &meme),
                "swap",
                false,
                &mut Settling::default()
            )
            .is_err()
        );
        // A bridge is recognised, but the close waits.
        let out = case(vec![leg("a", "-1", true)]);
        let why = settle(
            r,
            &out,
            &Moved::of(r, &out),
            "bridge",
            true,
            &mut Settling::default(),
        )
        .unwrap_err();
        assert!(why.contains("no rule"), "{why}");
        // A send to another party books as a distribution.
        assert!(matches!(
            settle(
                r,
                &out,
                &Moved::of(r, &out),
                "transfer_out",
                true,
                &mut Settling::default()
            ),
            Ok(Kind::Distribution)
        ));
        // A deposit, then its withdrawal; a withdrawal with no deposit first
        // is refused, and so is yield with nothing deposited.
        let mut open = Settling::default();
        let back = case(vec![leg("a", "1.05", true)]);
        let mb = Moved::of(r, &back);
        assert!(settle(r, &back, &mb, "withdrawal", true, &mut open).is_err());
        assert!(settle(r, &back, &mb, "yield", true, &mut open).is_err());
        assert!(matches!(
            settle(r, &out, &Moved::of(r, &out), "deposit", true, &mut open),
            Ok(Kind::ProtocolDeposit { .. })
        ));
        assert!(matches!(
            settle(r, &back, &mb, "yield", true, &mut open),
            Ok(Kind::ProtocolYield)
        ));
        // Far more back than deposited: refused (a borrow?).
        let big = case(vec![leg("a", "5", true)]);
        assert!(settle(r, &big, &Moved::of(r, &big), "withdrawal", true, &mut open).is_err());
        assert!(matches!(
            settle(r, &back, &mb, "withdrawal", true, &mut open),
            Ok(Kind::ProtocolWithdrawal { .. })
        ));
        assert!(open.open.values().all(|p| p["a"].is_zero()));
        // Borrowing with an unmapped protocol needs the fork test.
        assert!(settle(r, &back, &mb, "borrow", true, &mut open).is_err());
    }

    #[test]
    fn two_protocols_cannot_clear_each_others_principal() {
        let mut state = Settling::default();
        let mut answer = |contract: &str, peer: &str, amount: &str, answer: &str| {
            let mut g = leg("usdc", amount, true);
            g.counterparty = Some(peer.into());
            let mut c = case(vec![g]);
            c.contract = Some(contract.into());
            settle(&RULES, &c, &Moved::of(&RULES, &c), answer, true, &mut state)
        };
        assert!(answer("", "A", "-100", "deposit").is_err());
        assert!(answer("router", "", "-100", "deposit").is_err());
        assert!(answer("router", "A", "-100", "deposit").is_ok());
        assert!(answer("router", "B", "100", "withdrawal").is_err());
        assert!(answer("router", "B", "1", "yield").is_err());
        assert!(answer("other", "A", "100", "withdrawal").is_err());
        assert!(answer("router", "B", "-20", "deposit").is_ok());
        assert!(answer("router", "B", "100", "withdrawal").is_err());
        assert!(answer("router", "A", "100", "withdrawal").is_ok());
        assert!(answer("router", "B", "20", "withdrawal").is_ok());
    }

    #[test]
    fn a_swap_with_one_token_unpriced_books_only_on_a_persons_answer() {
        let r = &*RULES;
        let mut st = Settling::default();
        // Priced out, unpriced in: the AI alone can't book it; a person can.
        let buy = case(vec![
            leg("usdc", "-6500", true),
            leg("crvusd", "6500.5", false),
        ]);
        let m = Moved::of(r, &buy);
        let why = settle(r, &buy, &m, "swap", false, &mut st).unwrap_err();
        assert!(why.contains("doesn't book it alone"), "{why}");
        assert!(matches!(
            settle(r, &buy, &m, "swap", true, &mut st),
            Ok(Kind::UnpricedSwap { ref token, .. }) if token == "crvusd"
        ));
        // Given up later for a priced token: booked, at its cost.
        let sell = case(vec![
            leg("crvusd", "-6544.2", false),
            leg("usdc", "6529.5", true),
        ]);
        assert!(matches!(
            settle(r, &sell, &Moved::of(r, &sell), "swap", true, &mut st),
            Ok(Kind::UnpricedSwap { .. })
        ));
        // A token with no price that came in for nothing: booked too.
        st.for_nothing.insert("crv".into());
        let reward = case(vec![
            leg("crv", "-270.98", false),
            leg("usdc", "63.39", true),
        ]);
        assert!(settle(r, &reward, &Moved::of(r, &reward), "swap", true, &mut st).is_ok());
        // One that came in for something else with no price: its cost
        // isn't known, so it waits.
        let other = case(vec![leg("cvcrvusd", "-5", false), leg("usdc", "5", true)]);
        let why = settle(r, &other, &Moved::of(r, &other), "swap", true, &mut st).unwrap_err();
        assert!(why.contains("isn't known"), "{why}");
        // Neither side priced, or an NFT: never.
        let none = case(vec![leg("a", "-1", false), leg("b", "1", false)]);
        assert!(settle(r, &none, &Moved::of(r, &none), "swap", true, &mut st).is_err());
        let mut nft = leg("punk", "1", false);
        nft.nft = true;
        let art = case(vec![leg("usdc", "-100", true), nft]);
        assert!(settle(r, &art, &Moved::of(r, &art), "swap", true, &mut st).is_err());
    }
}
