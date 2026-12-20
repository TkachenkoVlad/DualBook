//! Reconstruct unresolved transactions for review and model evaluation.
//! A mandatory review carries its reason and skips model classification.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::DateTime;
use dualbook_chain::node::{self, Receipt};
use dualbook_chain::{FetchError, Fetcher};
use dualbook_types::{Wallet, WalletKind};
use num_bigint::BigInt;
use num_traits::Zero;
use serde::{Deserialize, Serialize};

use super::compute::read_lists;
use super::events::{self, Event, Kind};
use super::ledger::{self, Asset, Cause, Entity, Movement, WalletData};
use super::prices::to_decimal;
use super::rules::Rules;

/// One token's net change in a case.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CaseLeg {
    /// The token's contract address, or "native" for ETH.
    pub token: String,
    /// The rules' symbol for a listed token; otherwise what the token calls
    /// itself (display only, never trusted).
    pub symbol: String,
    /// Signed amount in whole tokens: negative went out.
    pub amount: String,
    /// Whether the rules price it (OKX or look-through).
    pub priced: bool,
    /// Its decimals: the rules' for a listed token, otherwise what the
    /// token says.
    #[serde(default)]
    pub decimals: u8,
    /// Whether it is an NFT.
    #[serde(default)]
    pub nft: bool,
    /// The unique external counterparty, if identifiable.
    pub counterparty: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Case {
    pub wallet: String,
    pub tx: String,
    pub block: u64,
    pub time: i64,
    pub date: String,
    /// The contract the wallet called (the transaction's `to`).
    pub contract: Option<String>,
    /// The function, as Etherscan decodes it from the call data, or its
    /// 4-byte selector.
    pub function: String,
    pub legs: Vec<CaseLeg>,
    /// Every contract that emitted an event in the transaction.
    pub logs_from: Vec<String>,
    /// Why no rule booked it.
    pub why: String,
    /// The receipt contradicts a generic booking. Keep this on export/replay.
    #[serde(default)]
    pub review_only: bool,
}

/// The uncovered cases of one ordinary wallet, from its first block to
/// `to_block`. Refuses a wallet with more than `max_txs` transactions, so a
/// busy address (an exchange, a bot) doesn't flood the holdout.
pub fn harvest(
    f: &mut Fetcher,
    rules: &Rules,
    address: &str,
    to_block: u64,
    max_txs: usize,
) -> Result<Vec<Case>, FetchError> {
    let wallet = Wallet {
        address: address.to_ascii_lowercase(),
        kind: WalletKind::Ordinary,
        label: String::new(),
    };
    let data = read_lists(f, &wallet, &[(0, to_block)])?;
    let hashes = data.tx_hashes();
    if hashes.len() > max_txs {
        return Err(FetchError {
            message: format!(
                "{address} has {} transactions, more than {max_txs}: skipped",
                hashes.len()
            ),
        });
    }
    let mut receipts: HashMap<String, Receipt> = HashMap::new();
    for h in &hashes {
        receipts.insert(h.clone(), node::receipt(f, h)?);
    }
    let data = [data];
    let moves = ledger::movements(&data, &receipts, rules);
    let entity = Entity::new(&data);
    let events = events::classify(f, rules, &entity, &moves, &receipts)?;
    Ok(cases(rules, &data, &moves, &receipts, &events))
}

/// Unresolved calls and mandatory position reviews. A third party may
/// change the entity's position without the entity initiating the call.
pub fn cases(
    rules: &Rules,
    data: &[WalletData],
    moves: &[Movement],
    receipts: &HashMap<String, Receipt>,
    events: &[Event],
) -> Vec<Case> {
    let info = ledger::token_info(data);
    let entity = Entity::new(data);
    let own: HashSet<String> = entity
        .ordinary
        .iter()
        .chain(&entity.safes)
        .cloned()
        .collect();
    // The call each transaction made, from the wallets' own lists.
    let calls: HashMap<String, (String, String)> = data
        .iter()
        .flat_map(|w| &w.normal)
        .map(|r| {
            let function = match r.text("functionName") {
                "" => r.text("methodId").to_string(),
                name => name.to_string(),
            };
            (r.hash(), (r.lower("to"), function))
        })
        .collect();
    let mut by_tx: BTreeMap<&str, Vec<&Movement>> = BTreeMap::new();
    for m in moves {
        if let Some(h) = &m.tx {
            by_tx.entry(h.as_str()).or_default().push(m);
        }
    }

    let mut out = Vec::new();
    for e in events {
        let Some(tx) = &e.tx else {
            continue;
        };
        let (why, review_only) = match &e.kind {
            Kind::Unbooked { why } if e.called => (why, false),
            Kind::ManualReview { why } => (why, true),
            _ => continue,
        };
        let Some(r) = receipts.get(tx) else {
            continue;
        };
        let ms = by_tx.get(tx.as_str()).cloned().unwrap_or_default();
        let mut net: BTreeMap<String, BigInt> = BTreeMap::new();
        let mut peers = BTreeMap::<String, BTreeSet<Option<String>>>::new();
        for m in ms.iter().filter(|m| m.cause != Cause::Fee) {
            if m.counterparty.as_ref().is_some_and(|c| own.contains(c)) {
                continue;
            }
            let token = asset_key(&m.asset);
            peers
                .entry(token.clone())
                .or_default()
                .insert(m.counterparty.clone());
            *net.entry(token).or_default() += &m.delta;
        }
        net.retain(|_, v| !v.is_zero());
        // A net amount cannot identify the principal if multiple parties
        // moved the same asset. Never assign it to the largest transfer.
        let ambiguous = peers.values().any(|p| p.len() > 1);
        let legs = net
            .iter()
            .map(|(token, units)| {
                let counterparties = &peers[token];
                let counterparty = if counterparties.len() == 1 {
                    counterparties.first().cloned().flatten()
                } else {
                    None
                };
                let rule = rules.token(token);
                let nft = rule.is_none() && info.contains_key(&Asset::Nft(token.clone()));
                let (symbol, decimals) = match rule {
                    Some(t) => (t.symbol.clone(), t.decimals),
                    None => info
                        .get(&Asset::Token(token.clone()))
                        .or_else(|| info.get(&Asset::Nft(token.clone())))
                        .map(|i| (i.symbol.clone(), i.decimals))
                        .unwrap_or_else(|| ("?".into(), 0)),
                };
                let amount = to_decimal(units, decimals)
                    .map(|d| d.normalize().to_string())
                    .unwrap_or_else(|_| units.to_string());
                CaseLeg {
                    token: token.clone(),
                    symbol,
                    amount,
                    priced: rule.is_some(),
                    decimals,
                    nft,
                    counterparty,
                }
            })
            .collect();
        let logs_from: BTreeSet<String> = r.logs.iter().map(|l| l.address.clone()).collect();
        let (contract, function) = match calls.get(tx) {
            Some((to, func)) => (Some(to.clone()), func.clone()),
            None => (r.to.clone(), String::new()),
        };
        out.push(Case {
            wallet: r.from.clone(),
            tx: tx.clone(),
            block: e.block,
            time: e.time,
            date: DateTime::from_timestamp(e.time, 0)
                .map(|d| d.date_naive().to_string())
                .unwrap_or_default(),
            contract,
            function,
            legs,
            logs_from: logs_from.into_iter().collect(),
            why: if ambiguous && !review_only {
                "Multiple counterparties moved the same asset. Review the individual transfers before booking.".into()
            } else {
                why.clone()
            },
            review_only: review_only || ambiguous,
        });
    }
    out
}

fn asset_key(a: &Asset) -> String {
    match a {
        Asset::Eth => super::rules::NATIVE.to_string(),
        Asset::Token(t) | Asset::Nft(t) => t.clone(),
    }
}
