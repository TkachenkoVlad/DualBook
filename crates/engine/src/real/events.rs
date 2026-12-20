//! From movements to accounting events: each transaction is read as one event
//! by the rules, in the rules' order (policy matrix row 20 and rows 1-8).
//!
//! 1. Movements between the entity's own wallets cancel (row 15).
//! 2. Tokens with no price (not on the rules' list) and NFTs are left to the
//!    units-only scam list when unsolicited; the roll-forward flags any the
//!    entity called for.
//! 3. A transaction the entity didn't call: what came in is an owner's
//!    contribution (or dust, decided at measurement by its value); anything
//!    that left is a possible drain and waits for a question.
//! 4. A transaction the entity called: the Aave mappings, then the known
//!    conversions (WETH, Lido staking, wstETH), then the generic swap rule, then
//!    distributions to ordinary outside addresses. Anything else is held in
//!    suspense for the AI or a question (milestone 3), and blocks the close.
//!
//! Nothing here is valued: measurement does that, the same way on both bases.

use std::collections::{BTreeMap, HashMap, HashSet};

use dualbook_chain::abi::topics;
use dualbook_chain::node::{self, Receipt};
use dualbook_chain::{FetchError, Fetcher};
use num_bigint::BigInt;
use num_traits::{Signed, Zero};

use super::ledger::{Asset, Cause, Entity, Movement};
use super::rules::{Behaviour, NATIVE, Price, Rules};

const ZERO_ADDRESS: &str = "0x0000000000000000000000000000000000000000";

/// One pool's change in an event, in the token's base units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leg {
    /// The pool (policy call 7): a token's own address, or the pool the rules
    /// name for it. WETH is its own pool.
    pub pool: String,
    pub units: BigInt,
    /// The outside address it came from or went to, when there is one.
    pub counterparty: Option<String>,
}

/// One Aave action, with the units of principal it moved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AaveStep {
    Supply {
        underlying: String,
        atoken: String,
        units: BigInt,
        underlying_units: BigInt,
    },
    Withdraw {
        underlying: String,
        atoken: String,
        units: BigInt,
        underlying_units: BigInt,
    },
    Borrow {
        underlying: String,
        debt: String,
        units: BigInt,
        underlying_units: BigInt,
    },
    Repay {
        underlying: String,
        debt: String,
        units: BigInt,
        underlying_units: BigInt,
    },
    RepayWithATokens {
        atoken: String,
        debt: String,
        units: BigInt,
        debt_units: BigInt,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Gas only: approvals, own transfers (row 10).
    FeeOnly,
    /// A failed transaction: gas only (row 11).
    Failed,
    /// Priced tokens from outside in a transaction the entity didn't call:
    /// owner contributions, or dust below the threshold (row 20).
    Contribution,
    /// Priced tokens sent by the entity to ordinary outside addresses (row 20).
    Distribution,
    /// One token for another, each with its own market or a wrapper the swap
    /// rule accepts (WETH), at least one with its own market (row 1).
    Swap,
    /// WETH wrapping, Lido staking or wstETH wrapping: a token for its own
    /// wrapper or receipt, or back (rows 4-5).
    Conversion,
    /// Aave supply, withdrawal, borrowing and repayment (rows 6 and 8).
    Aave(Vec<AaveStep>),
    /// An unpriced token from the scam list given up for a priced one
    /// (policy call 5): the proceeds are other income.
    ScamSold,
    /// A daily computed change: a stETH rebase, Aave interest (rows 5, 7, 8).
    Computed,
    /// Tokens placed with a protocol DualBook doesn't map, as answered (by
    /// the AI or the user): carried at the carrying amount (scope, Lite AI).
    ProtocolDeposit { position: String },
    /// Tokens back from such a protocol: the deposit's carrying amount, and
    /// any units beyond what was deposited as income at fair value.
    ProtocolWithdrawal { position: String },
    /// Income from such a protocol where the entity has an open deposit.
    ProtocolYield,
    /// An answered swap with one token on no price list (`token`, kept by
    /// its address with what it calls itself): measured at the fair value of
    /// the priced side (IAS 38.45-47; ASC 610-20 with ASC 606-10-32-22). The
    /// token with no price is held at that cost until it is given up; a
    /// token with no price that came in for nothing, sold, is income at the
    /// proceeds.
    UnpricedSwap {
        token: String,
        symbol: String,
        decimals: u8,
    },
    /// No rule covers it: held in suspense, it waits for the AI or a question
    /// and blocks the close.
    Unbooked { why: String },
    /// Receipt evidence rules out the generic mappings, including AI bookings.
    ManualReview { why: String },
}

#[derive(Clone, Debug)]
pub struct Event {
    pub tx: Option<String>,
    pub block: u64,
    pub time: i64,
    pub order: (u64, u64),
    pub called: bool,
    pub kind: Kind,
    /// Pool changes, outflows negative.
    pub legs: Vec<Leg>,
    /// Unpriced tokens that moved (scam list), for the record.
    pub unpriced: Vec<(String, BigInt)>,
    /// The fee paid by one of the entity's own addresses, in wei.
    pub fee: BigInt,
    /// The fee paid by a signer outside the entity for one of its Safes.
    pub fee_by_owner: BigInt,
}

/// The pool a token belongs to, if it has a rule.
pub fn pool_of(rules: &Rules, asset: &Asset) -> Option<String> {
    match asset {
        Asset::Eth => Some(NATIVE.to_string()),
        Asset::Token(a) => rules.token(a).map(|t| t.pool_key().to_string()),
        Asset::Nft(_) => None,
    }
}

fn minted_in(r: &Receipt, token: &str) -> bool {
    r.logs.iter().any(|l| {
        l.address == token
            && l.topic0() == *topics::TRANSFER
            && l.topics.len() == 3
            && l.topic_address(1).as_deref() == Some(ZERO_ADDRESS)
    })
}

/// Units of a reserve repaid with aTokens in this transaction, from the Aave
/// Pool's `Repay` events (`useATokens`), for the entity's own positions.
fn repaid_with_atokens(
    r: &Receipt,
    rules: &Rules,
    wallets: &HashSet<String>,
) -> HashMap<String, BigInt> {
    let mut out: HashMap<String, BigInt> = HashMap::new();
    for l in &r.logs {
        if l.address != rules.protocols.aave_v3_pool || l.topic0() != *topics::AAVE_REPAY {
            continue;
        }
        let (Some(reserve), Some(user)) = (l.topic_address(1), l.topic_address(2)) else {
            continue;
        };
        let uses_atokens = l.word(1).is_some_and(|w| !w.is_zero());
        if uses_atokens && wallets.contains(&user) {
            *out.entry(reserve).or_default() += BigInt::from(l.word(0).unwrap_or_default());
        }
    }
    out
}

fn is_ordinary(f: &mut Fetcher, address: &str, block: u64) -> Result<bool, FetchError> {
    let code = node::code(f, address, block)?;
    Ok(code == "0x" || code.starts_with("0xef0100"))
}

/// A router may repay debt and return collateral in one call. Check the
/// position owner, not the router or the name of a token. Either action is
/// enough to rule out treating the entire transaction as an exchange.
fn morpho_position(r: &Receipt, rules: &Rules, wallets: &HashSet<String>) -> bool {
    r.logs.iter().any(|log| {
        if log.address != rules.protocols.morpho_blue || log.topics.len() != 4 {
            return false;
        }
        let topic = log.topic0();
        let owner = if topic == *topics::MORPHO_REPAY || topic == *topics::MORPHO_SUPPLY_COLLATERAL
        {
            3 // market, caller, onBehalf
        } else if topic == *topics::MORPHO_WITHDRAW_COLLATERAL || topic == *topics::MORPHO_BORROW {
            2 // market, onBehalf, receiver
        } else {
            return false;
        };
        log.topic_address(owner)
            .is_some_and(|w| wallets.contains(&w))
    })
}

/// Splits a transaction's Aave token changes into steps. `None` when the
/// underlying units don't add up, so something else happened too.
fn aave_steps(
    rules: &Rules,
    net: &BTreeMap<String, BigInt>,
    with_atokens: &HashMap<String, BigInt>,
) -> Option<Vec<AaveStep>> {
    // The reserves touched, by their underlying token's address.
    let mut reserves: Vec<String> = Vec::new();
    for pool in net.keys() {
        let t = rules.token(pool)?;
        if matches!(t.behaviour, Behaviour::AaveSupply | Behaviour::AaveDebt) {
            let u = t.underlying.clone()?;
            if !reserves.contains(&u) {
                reserves.push(u);
            }
        }
    }
    if reserves.is_empty() {
        return None;
    }
    let mut steps = Vec::new();
    let mut explained: BTreeMap<String, BigInt> = BTreeMap::new();
    for reserve in &reserves {
        let (a, d) = rules.aave_tokens_of(reserve);
        let reserve_rule = rules.token(reserve)?;
        // The WETH gateway wraps and unwraps for the user, so ETH moves in
        // place of WETH: the step then takes or gives ETH.
        let underlying = if reserve_rule.behaviour == Behaviour::Weth
            && !net.contains_key(reserve_rule.pool_key())
            && net.contains_key(NATIVE)
        {
            NATIVE.to_string()
        } else {
            reserve_rule.pool_key().to_string()
        };
        let da = a
            .and_then(|t| net.get(&t.address))
            .cloned()
            .unwrap_or_default();
        let dd = d
            .and_then(|t| net.get(&t.address))
            .cloned()
            .unwrap_or_default();
        let a_addr = a.map(|t| t.address.clone()).unwrap_or_default();
        let d_addr = d.map(|t| t.address.clone()).unwrap_or_default();
        explained.insert(a_addr.clone(), da.clone());
        explained.insert(d_addr.clone(), dd.clone());
        let u = explained.entry(underlying.clone()).or_default();
        // Repaid with aTokens: both fall by the same principal.
        let mut wa = with_atokens.get(reserve).cloned().unwrap_or_default();
        wa = wa
            .min(-da.clone().min(BigInt::zero()))
            .min(-dd.clone().min(BigInt::zero()));
        let (mut da, mut dd) = (da, dd);
        if wa.is_positive() {
            // The burn and debt balances can round independently. Keep their
            // actual units on the repayment instead of inventing a withdrawal.
            if !net.contains_key(&underlying)
                && (-&da - &wa) <= BigInt::from(2)
                && (-&dd - &wa) <= BigInt::from(2)
            {
                steps.push(AaveStep::RepayWithATokens {
                    atoken: a_addr,
                    debt: d_addr,
                    units: -da,
                    debt_units: -dd,
                });
                continue;
            }
            steps.push(AaveStep::RepayWithATokens {
                atoken: a_addr.clone(),
                debt: d_addr.clone(),
                units: wa.clone(),
                debt_units: wa.clone(),
            });
            da += &wa;
            dd += &wa;
        }
        // Inflows first, so a pool never runs below zero inside a transaction.
        if dd.is_positive() {
            *u += &dd;
            steps.push(AaveStep::Borrow {
                underlying: underlying.clone(),
                debt: d_addr.clone(),
                units: dd.clone(),
                underlying_units: dd.clone(),
            });
        }
        if da.is_negative() {
            *u += -da.clone();
            steps.push(AaveStep::Withdraw {
                underlying: underlying.clone(),
                atoken: a_addr.clone(),
                units: -da.clone(),
                underlying_units: -da.clone(),
            });
        }
        if da.is_positive() {
            *u -= &da;
            steps.push(AaveStep::Supply {
                underlying: underlying.clone(),
                atoken: a_addr.clone(),
                units: da.clone(),
                underlying_units: da.clone(),
            });
        }
        if dd.is_negative() {
            *u -= -dd.clone();
            steps.push(AaveStep::Repay {
                underlying: underlying.clone(),
                debt: d_addr.clone(),
                units: -dd.clone(),
                underlying_units: -dd.clone(),
            });
        }
    }
    // Every pool in the transaction must be explained, the underlying ones to
    // within Aave's rounding (a couple of base units per step).
    let tolerance = BigInt::from(2 * steps.len().max(1) as u64);
    // Never discard a movement in an unrelated asset, even a single unit.
    if net.keys().any(|pool| !explained.contains_key(pool)) {
        return None;
    }
    // Put any rounding difference on the last step touching that underlying.
    for (pool, expected) in &explained {
        let actual = net.get(pool).cloned().unwrap_or_default();
        let gap = &actual - expected;
        if gap.is_zero() {
            continue;
        }
        // A missing underlying is an observed zero. A true same-reserve
        // borrow and supply can cancel, but a missing leg is not rounding.
        if gap.abs() > tolerance {
            return None;
        }
        let step = steps.iter_mut().rev().find(|s| match s {
            AaveStep::Supply { underlying, .. }
            | AaveStep::Withdraw { underlying, .. }
            | AaveStep::Borrow { underlying, .. }
            | AaveStep::Repay { underlying, .. } => underlying == pool,
            AaveStep::RepayWithATokens { .. } => false,
        })?;
        let (units, correction) = match step {
            AaveStep::Supply {
                underlying_units, ..
            }
            | AaveStep::Repay {
                underlying_units, ..
            } => (underlying_units, -gap),
            AaveStep::Withdraw {
                underlying_units, ..
            }
            | AaveStep::Borrow {
                underlying_units, ..
            } => (underlying_units, gap),
            AaveStep::RepayWithATokens { .. } => return None,
        };
        *units += correction;
        if !units.is_positive() {
            return None;
        }
    }
    Some(steps)
}

/// Whether `from` → `to` is a known conversion: a token into its own wrapper
/// or receipt (or back), or ETH into stETH by Lido's mint.
fn conversion_pair(rules: &Rules, from: &str, to: &str) -> bool {
    let wraps = |inner: &str, outer: &str| {
        rules.token(outer).is_some_and(|t| {
            t.price == Price::LookThrough
                && t.behaviour != Behaviour::AaveDebt
                && t.underlying
                    .as_deref()
                    .and_then(|u| rules.token(u))
                    .is_some_and(|u| u.pool_key() == inner)
        })
    };
    let lido = rules
        .token(to)
        .is_some_and(|t| t.behaviour == Behaviour::Steth)
        && from == NATIVE;
    wraps(from, to) || wraps(to, from) || lido
}

/// Reads every transaction as one event. Calls the archive node only to tell
/// an ordinary address from a contract, for sends the entity made.
pub fn classify(
    f: &mut Fetcher,
    rules: &Rules,
    entity: &Entity,
    moves: &[Movement],
    receipts: &HashMap<String, Receipt>,
) -> Result<Vec<Event>, FetchError> {
    let wallets: HashSet<String> = entity
        .ordinary
        .iter()
        .chain(&entity.safes)
        .cloned()
        .collect();
    // Unpriced tokens the entity first got in a transaction it called (a
    // vault's receipt for a deposit): not unsolicited, so never on the scam
    // list's side of the rules. Giving one back for a priced token is a
    // withdrawal for the AI or a question, not a scam-list sale (row 20 says
    // "an unsolicited token").
    let mut first_in: HashMap<String, (u64, (u64, u64), bool)> = HashMap::new();
    for m in moves {
        let (Asset::Token(a) | Asset::Nft(a)) = &m.asset else {
            continue;
        };
        if rules.token(a).is_some() || !m.delta.is_positive() {
            continue;
        }
        let at = (m.block, m.order, m.called);
        first_in
            .entry(a.clone())
            .and_modify(|f| {
                if (at.0, at.1) < (f.0, f.1) {
                    *f = at;
                }
            })
            .or_insert(at);
    }
    let solicited: HashSet<String> = first_in
        .into_iter()
        .filter(|(_, f)| f.2)
        .map(|(a, _)| a)
        .collect();
    let mut by_tx: BTreeMap<String, Vec<&Movement>> = BTreeMap::new();
    let mut out = Vec::new();
    for m in moves {
        match (&m.tx, m.cause) {
            (_, Cause::Computed) => {
                let Some(pool) = pool_of(rules, &m.asset) else {
                    continue;
                };
                out.push(Event {
                    tx: None,
                    block: m.block,
                    time: m.time,
                    order: m.order,
                    called: false,
                    kind: Kind::Computed,
                    legs: vec![Leg {
                        pool,
                        units: m.delta.clone(),
                        counterparty: None,
                    }],
                    unpriced: Vec::new(),
                    fee: BigInt::zero(),
                    fee_by_owner: BigInt::zero(),
                });
            }
            (None, _) => out.push(Event {
                tx: None,
                block: m.block,
                time: m.time,
                order: m.order,
                called: false,
                kind: Kind::Unbooked {
                    why: "A validator withdrawal: native staking has no rule in the Lite version"
                        .into(),
                },
                legs: vec![Leg {
                    pool: NATIVE.into(),
                    units: m.delta.clone(),
                    counterparty: None,
                }],
                unpriced: Vec::new(),
                fee: BigInt::zero(),
                fee_by_owner: BigInt::zero(),
            }),
            (Some(h), _) => by_tx.entry(h.clone()).or_default().push(m),
        }
    }

    for (hash, ms) in by_tx {
        let Some(r) = receipts.get(&hash) else {
            continue;
        };
        let first = ms[0];
        let called = first.called;
        let mut fee = BigInt::zero();
        let mut net: BTreeMap<String, BigInt> = BTreeMap::new();
        let mut outside: Vec<&Movement> = Vec::new();
        let mut unpriced: BTreeMap<String, BigInt> = BTreeMap::new();
        for m in &ms {
            if m.cause == Cause::Fee {
                fee -= &m.delta;
                continue;
            }
            // Between the entity's own wallets: no entry (row 15).
            if m.counterparty.as_ref().is_some_and(|c| wallets.contains(c)) {
                continue;
            }
            match pool_of(rules, &m.asset) {
                Some(pool) => {
                    *net.entry(pool).or_default() += &m.delta;
                    outside.push(m);
                }
                None => {
                    let key = match &m.asset {
                        Asset::Token(a) | Asset::Nft(a) => a.clone(),
                        Asset::Eth => continue,
                    };
                    *unpriced.entry(key).or_default() += &m.delta;
                }
            }
        }
        net.retain(|_, v| !v.is_zero());
        let fee_by_owner = if called && !wallets.contains(&r.from) {
            BigInt::from(r.fee.clone())
        } else {
            BigInt::zero()
        };
        let legs_of = |net: &BTreeMap<String, BigInt>| {
            net.iter()
                .map(|(pool, units)| Leg {
                    pool: pool.clone(),
                    units: units.clone(),
                    counterparty: None,
                })
                .collect::<Vec<_>>()
        };
        // Net per pool, naming the outside address of the pool's biggest
        // movement in the same direction (interest adjustments, which have
        // none, cancel within the pool).
        let named_legs = |net: &BTreeMap<String, BigInt>| {
            net.iter()
                .map(|(pool, units)| {
                    let counterparty = outside
                        .iter()
                        .filter(|m| {
                            pool_of(rules, &m.asset).as_deref() == Some(pool.as_str())
                                && m.delta.is_positive() == units.is_positive()
                                && m.counterparty.is_some()
                        })
                        .max_by_key(|m| m.delta.abs())
                        .and_then(|m| m.counterparty.clone());
                    Leg {
                        pool: pool.clone(),
                        units: units.clone(),
                        counterparty,
                    }
                })
                .collect::<Vec<_>>()
        };
        let (outs, ins): (Vec<_>, Vec<_>) = net.iter().partition(|(_, v)| v.is_negative());
        let scam_out = unpriced
            .iter()
            .any(|(a, v)| v.is_negative() && !solicited.contains(a));

        let (kind, legs) = if !r.succeeded {
            (Kind::Failed, Vec::new())
        } else if morpho_position(r, rules, &wallets) {
            (Kind::ManualReview {
                why: "Morpho loan or collateral activity requires a position review. The wallet transfers alone cannot establish a swap.".into(),
            }, legs_of(&net))
        } else if net.is_empty() {
            (Kind::FeeOnly, Vec::new())
        } else if !called {
            let liquidated = r.logs.iter().any(|l| {
                l.address == rules.protocols.aave_v3_pool
                    && l.topic0() == *topics::AAVE_LIQUIDATION
                    && l.topic_address(3).is_some_and(|u| wallets.contains(&u))
            });
            if outs.is_empty() {
                (Kind::Contribution, named_legs(&net))
            } else if liquidated {
                (
                    Kind::Unbooked {
                        why: "An Aave liquidation of the entity's position: no rule in the Lite version, so it blocks the close".into(),
                    },
                    legs_of(&net),
                )
            } else {
                (
                    Kind::Unbooked {
                        why:
                            "Tokens left in a transaction the entity didn't call: a possible drain"
                                .into(),
                    },
                    legs_of(&net),
                )
            }
        } else if let Some(steps) =
            aave_steps(rules, &net, &repaid_with_atokens(r, rules, &wallets))
        {
            (Kind::Aave(steps), legs_of(&net))
        } else if net.keys().any(|p| {
            rules
                .token(p)
                .is_some_and(|t| matches!(t.behaviour, Behaviour::AaveSupply | Behaviour::AaveDebt))
        }) {
            // Do not fall through to a generic conversion, swap or distribution.
            (Kind::ManualReview {
                why: "The Aave position changes do not reconcile to the underlying movements. Review the full transaction.".into(),
            }, legs_of(&net))
        } else if outs.len() == 1 && ins.len() == 1 {
            let (from, to) = (outs[0].0.as_str(), ins[0].0.as_str());
            let own_market = |p: &str| rules.token(p).is_some_and(|t| t.price == Price::Okx);
            // A plain wrapper (WETH) counts in the swap rule, priced through
            // the other leg, which must have its own market.
            let swappable = |p: &str| own_market(p) || rules.token(p).is_some_and(|t| t.swap_rule);
            let minted = minted_in(r, to);
            // A wrap that keeps control (ETH and WETH, stETH and wstETH) is a
            // conversion however it is routed: WETH emits no mint Transfer.
            if conversion_pair(rules, from, to)
                && (minted
                    || rules.keeps_control(from, to)
                    || rules
                        .token(from)
                        .is_some_and(|t| t.price == Price::LookThrough))
            {
                (Kind::Conversion, legs_of(&net))
            } else if swappable(from)
                && swappable(to)
                && (own_market(from) || own_market(to))
                && !minted
            {
                (Kind::Swap, legs_of(&net))
            } else {
                (
                    Kind::Unbooked {
                        why: if minted {
                            "The token received was minted: a deposit into a contract the rules don't map".into()
                        } else {
                            "One token for another, but one is a wrapper or receipt token the swap rule doesn't accept".into()
                        },
                    },
                    legs_of(&net),
                )
            }
        } else if ins.is_empty() {
            // Sends: every token that left went to an ordinary address
            // outside the entity (a burn to the zero address never counts).
            let mut all_ordinary = true;
            for m in outside
                .iter()
                .filter(|m| m.delta.is_negative() && m.counterparty.is_some())
            {
                let c = m.counterparty.as_deref().unwrap_or(ZERO_ADDRESS);
                if c == ZERO_ADDRESS || !is_ordinary(f, c, r.block)? {
                    all_ordinary = false;
                    break;
                }
            }
            if all_ordinary {
                (Kind::Distribution, named_legs(&net))
            } else {
                (
                    Kind::Unbooked {
                        why:
                            "Tokens sent to a contract with nothing back: no rule says what it was"
                                .into(),
                    },
                    legs_of(&net),
                )
            }
        } else if outs.is_empty() && scam_out {
            (Kind::ScamSold, legs_of(&net))
        } else if outs.is_empty() {
            (
                Kind::Unbooked {
                    why: "Tokens received in a transaction the entity called, with nothing given: a claim or reward the rules don't map".into(),
                },
                legs_of(&net),
            )
        } else {
            (
                Kind::Unbooked {
                    why: "Several tokens moved: no mapping or rule pairs them".into(),
                },
                legs_of(&net),
            )
        };
        out.push(Event {
            tx: Some(hash.clone()),
            block: r.block,
            time: first.time,
            order: (r.tx_index, 0),
            called,
            kind,
            legs,
            unpriced: unpriced.into_iter().collect(),
            fee,
            fee_by_owner,
        });
    }
    out.sort_by_key(|e| (e.block, e.order));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::real::rules::RULES;

    const USDC: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
    const AUSDC: &str = "0x98c23e9d8f34fefb1b7bd6a91b7ff122f4e16f5c";
    const DUSDC: &str = "0x72e95b8931767c79ba4eee721354d6e99a61d004";
    const AWETH: &str = "0x4d5f47fa6a74757f35c14fd3a6ef8e3c9bc514e8";
    const WETH: &str = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2";
    const STETH: &str = "0xae7ab96520de3a18e5e111b5eaab095312d7fe84";
    const WSTETH: &str = "0x7f39c581f595b53c5cb19bd0b3f8da6c935e2ca0";

    fn net(items: &[(&str, i64)]) -> BTreeMap<String, BigInt> {
        items
            .iter()
            .map(|(p, v)| (p.to_string(), BigInt::from(*v)))
            .collect()
    }

    #[test]
    fn aave_supply_borrow_and_repay_with_atokens() {
        let r = &*RULES;
        // Supply ETH through the gateway: ETH out, aEthWETH in.
        let s = aave_steps(r, &net(&[(NATIVE, -800), (AWETH, 800)]), &HashMap::new()).unwrap();
        assert!(
            matches!(&s[..], [AaveStep::Supply { units, underlying, .. }] if *units == BigInt::from(800) && underlying == NATIVE)
        );
        // Supply WETH itself: WETH out of its own pool.
        let s = aave_steps(r, &net(&[(WETH, -800), (AWETH, 800)]), &HashMap::new()).unwrap();
        assert!(matches!(&s[..], [AaveStep::Supply { underlying, .. }] if underlying == WETH));
        // Borrow USDC.
        let s = aave_steps(r, &net(&[(DUSDC, 500), (USDC, 500)]), &HashMap::new()).unwrap();
        assert!(matches!(&s[..], [AaveStep::Borrow { .. }]));
        // Borrow and supply the same reserve in one go: USDC nets to nothing.
        let s = aave_steps(r, &net(&[(DUSDC, 500), (AUSDC, 500)]), &HashMap::new()).unwrap();
        assert_eq!(s.len(), 2);
        // Repay with aTokens: both fall, no USDC moves.
        let mut wa = HashMap::new();
        wa.insert(USDC.to_string(), BigInt::from(300));
        let s = aave_steps(r, &net(&[(DUSDC, -300), (AUSDC, -300)]), &wa).unwrap();
        assert!(matches!(&s[..], [AaveStep::RepayWithATokens { .. }]));
        // Something else moved too: not explained.
        assert!(
            aave_steps(
                r,
                &net(&[(AUSDC, 100), (USDC, -100), (STETH, 5)]),
                &HashMap::new()
            )
            .is_none()
        );
        // Off by a wei of rounding: fine, carried on the step.
        let s = aave_steps(r, &net(&[(USDC, -101), (AUSDC, 100)]), &HashMap::new()).unwrap();
        assert!(
            matches!(&s[..], [AaveStep::Supply { underlying_units, .. }] if *underlying_units == BigInt::from(101))
        );
    }

    #[test]
    fn aave_requires_the_underlying_even_when_it_is_absent_from_net() {
        for token in [AUSDC, DUSDC] {
            for amount in [-100_000_000, 100_000_000, -1, 1] {
                assert!(aave_steps(&RULES, &net(&[(token, amount)]), &HashMap::new()).is_none());
            }
        }
        // A different reserve cannot fill the gap.
        assert!(
            aave_steps(
                &RULES,
                &net(&[(AUSDC, -100), (AWETH, 500)]),
                &HashMap::new()
            )
            .is_none()
        );
        // A rounding correction must never flip the sign of the underlying.
        assert!(aave_steps(&RULES, &net(&[(AUSDC, 1), (USDC, 1)]), &HashMap::new()).is_none());
    }

    #[test]
    fn aave_repayment_rounding_keeps_both_actual_burn_amounts() {
        let paid = HashMap::from([(USDC.to_owned(), BigInt::from(100))]);
        let steps = aave_steps(&RULES, &net(&[(DUSDC, -100), (AUSDC, -101)]), &paid).unwrap();
        assert!(
            matches!(&steps[..], [AaveStep::RepayWithATokens { units, debt_units, .. }]
            if *units == BigInt::from(101) && *debt_units == BigInt::from(100))
        );
        assert!(aave_steps(&RULES, &net(&[(DUSDC, -100), (AUSDC, -150)]), &paid).is_none());
    }

    #[test]
    fn known_conversions() {
        let r = &*RULES;
        assert!(conversion_pair(r, NATIVE, STETH));
        assert!(conversion_pair(r, STETH, WSTETH));
        assert!(conversion_pair(r, WSTETH, STETH));
        assert!(!conversion_pair(r, STETH, NATIVE));
        assert!(!conversion_pair(r, USDC, NATIVE));
        // WETH is its own token: wrapping is a conversion.
        assert!(conversion_pair(r, NATIVE, WETH));
        assert!(conversion_pair(r, WETH, NATIVE));
        assert!(!conversion_pair(r, WETH, USDC));
    }
}
