//! The event ledger in units: every change in every wallet's balances, read
//! from Etherscan's lists and the transactions' receipts. Nothing here is
//! valued; milestone 2 books these movements on both bases.
//!
//! - ETH: the value of each successful transaction and internal transfer, the
//!   fee of every transaction the wallet sent (failed ones too), validator
//!   withdrawals.
//! - Tokens: every `Transfer` in the receipts' logs that names the wallet, so
//!   each one has its exact position (Etherscan's token list has no log index).
//! - WETH: its `Deposit` and `Withdrawal` events, which it emits instead of a
//!   `Transfer` when wrapping and unwrapping.
//! - Aave aTokens and debt tokens: each `Transfer` from or to the zero address
//!   (a mint or burn) also carries the interest accrued since the holder's
//!   last action (`balanceIncrease` in the `Mint` or `Burn` event). That part
//!   is taken out here, so the movement is the principal only; the daily
//!   computed change books the interest, checked against Aave's index.
//! - NFTs (ERC-721 and ERC-1155): counted per contract, for the scam-token
//!   list; NFTs have no rule in the Lite version.
//!
//! Who acted: a transaction is the entity's own call when its sender is one
//! of the entity's ordinary addresses, or one of its Safes emitted
//! `ExecutionSuccess` or `ExecutionFromModuleSuccess` in it. Callbacks never
//! count, so a token pushed to a Safe isn't called for.

use std::collections::{BTreeSet, HashMap, HashSet};

use dualbook_chain::abi::topics;
use dualbook_chain::etherscan::Row;
use dualbook_chain::node::{Log, Receipt};
use dualbook_types::WalletKind;
use num_bigint::BigInt;
use num_traits::Zero;

use super::rules::{Behaviour, Rules};

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Asset {
    Eth,
    Token(String),
    Nft(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// ETH sent or received as a transaction's value.
    Value,
    /// The network fee of a transaction the wallet sent.
    Fee,
    /// ETH moved by a contract.
    Internal,
    /// A token `Transfer`.
    Transfer,
    /// WETH minted by wrapping ETH, or burned by unwrapping.
    Wrap,
    Unwrap,
    /// Aave interest accrued before an action, taken out of the mint or burn
    /// so the movement is the principal only (always zero or negative).
    AccruedInterest,
    /// A validator withdrawal credited to the address.
    Withdrawal,
    /// A balance change with no transaction: a stETH rebase or Aave interest,
    /// computed per day.
    Computed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Movement {
    pub wallet: String,
    pub asset: Asset,
    pub delta: BigInt,
    pub block: u64,
    pub time: i64,
    pub tx: Option<String>,
    /// Position in the block: transaction index, then position in it.
    pub order: (u64, u64),
    pub cause: Cause,
    /// Whether the entity called the transaction.
    pub called: bool,
    /// The other side: who sent it in, or where it went. `None` for fees,
    /// accrued interest, validator withdrawals and computed changes.
    pub counterparty: Option<String>,
}

/// One wallet's lists from Etherscan.
#[derive(Clone, Debug, Default)]
pub struct WalletData {
    pub address: String,
    pub kind: Option<WalletKind>,
    pub normal: Vec<Row>,
    pub internal: Vec<Row>,
    pub erc20: Vec<Row>,
    pub erc721: Vec<Row>,
    pub erc1155: Vec<Row>,
    pub withdrawals: Vec<Row>,
}

impl WalletData {
    /// Every transaction that touched the wallet, for its receipt.
    pub fn tx_hashes(&self) -> BTreeSet<String> {
        [
            &self.normal,
            &self.internal,
            &self.erc20,
            &self.erc721,
            &self.erc1155,
        ]
        .into_iter()
        .flatten()
        .map(Row::hash)
        .filter(|h| !h.is_empty())
        .collect()
    }

    /// Each transaction's time, from the lists.
    fn times(&self, into: &mut HashMap<String, i64>) {
        for r in [
            &self.normal,
            &self.internal,
            &self.erc20,
            &self.erc721,
            &self.erc1155,
        ]
        .into_iter()
        .flatten()
        {
            into.entry(r.hash()).or_insert_with(|| r.time());
        }
    }
}

/// What the lists say a token calls itself and its decimals (display only:
/// tokens are matched by address, never by these names).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenInfo {
    pub symbol: String,
    pub decimals: u8,
}

pub fn token_info(wallets: &[WalletData]) -> HashMap<Asset, TokenInfo> {
    let mut out = HashMap::new();
    for w in wallets {
        for r in &w.erc20 {
            out.entry(Asset::Token(r.lower("contractAddress")))
                .or_insert_with(|| TokenInfo {
                    symbol: r.text("tokenSymbol").to_string(),
                    decimals: r.text("tokenDecimal").parse().unwrap_or(0),
                });
        }
        for r in w.erc721.iter().chain(&w.erc1155) {
            out.entry(Asset::Nft(r.lower("contractAddress")))
                .or_insert_with(|| TokenInfo {
                    symbol: r.text("tokenSymbol").to_string(),
                    decimals: 0,
                });
        }
    }
    out
}

pub struct Entity {
    pub ordinary: HashSet<String>,
    pub safes: HashSet<String>,
}

impl Entity {
    pub fn new(wallets: &[WalletData]) -> Self {
        let mut ordinary = HashSet::new();
        let mut safes = HashSet::new();
        for w in wallets {
            match w.kind {
                Some(WalletKind::Safe) => safes.insert(w.address.clone()),
                _ => ordinary.insert(w.address.clone()),
            };
        }
        Self { ordinary, safes }
    }

    pub fn called(&self, r: &Receipt) -> bool {
        self.ordinary.contains(&r.from)
            || r.logs.iter().any(|l| {
                self.safes.contains(&l.address)
                    && (l.topic0() == *topics::SAFE_EXECUTION_SUCCESS
                        || l.topic0() == *topics::SAFE_MODULE_SUCCESS)
            })
    }
}

fn num(text: &str) -> BigInt {
    text.parse().unwrap_or_default()
}

/// The values of an ERC-1155 `TransferBatch`: the second dynamic array.
fn batch_total(log: &Log) -> BigInt {
    let ws = dualbook_chain::abi::words(&log.data);
    let at = |i: usize| ws.get(i).and_then(|w| dualbook_chain::abi::uint(w));
    let Some(offset) = at(1) else {
        return BigInt::zero();
    };
    let Ok(start) = usize::try_from(offset / 32u32) else {
        return BigInt::zero();
    };
    let Some(n) = at(start).and_then(|n| usize::try_from(n).ok()) else {
        return BigInt::zero();
    };
    (0..n.min(10_000))
        .filter_map(|i| at(start + 1 + i))
        .map(BigInt::from)
        .sum()
}

/// Every movement in units for the wallets, from their lists and receipts.
pub fn movements(
    wallets: &[WalletData],
    receipts: &HashMap<String, Receipt>,
    rules: &Rules,
) -> Vec<Movement> {
    let entity = Entity::new(wallets);
    let mut times = HashMap::new();
    for w in wallets {
        w.times(&mut times);
    }
    // Wrap and unwrap events count only from a listed WETH-type contract,
    // matched by address: a copy named "WETH" emitting the same events is
    // not read.
    let is_weth = |addr: &str| {
        rules
            .token(addr)
            .is_some_and(|t| t.behaviour == Behaviour::Weth)
    };
    let aave = |addr: &str| {
        rules
            .token(addr)
            .is_some_and(|t| matches!(t.behaviour, Behaviour::AaveSupply | Behaviour::AaveDebt))
    };
    let mut out = Vec::new();

    for w in wallets {
        let me = w.address.as_str();
        let mut push = |asset: Asset,
                        delta: BigInt,
                        r: &Receipt,
                        pos: u64,
                        cause: Cause,
                        counterparty: Option<String>| {
            if delta.is_zero() {
                return;
            }
            out.push(Movement {
                wallet: me.to_string(),
                asset,
                delta,
                block: r.block,
                time: times.get(&r.hash).copied().unwrap_or(0),
                tx: Some(r.hash.clone()),
                order: (r.tx_index, pos),
                cause,
                called: entity.called(r),
                counterparty,
            });
        };

        // Transactions: value and fee.
        let mut seen = HashSet::new();
        for row in &w.normal {
            let hash = row.hash();
            if !seen.insert(hash.clone()) {
                continue;
            }
            let Some(r) = receipts.get(&hash) else {
                continue;
            };
            if r.from == me {
                push(
                    Asset::Eth,
                    -BigInt::from(r.fee.clone()),
                    r,
                    0,
                    Cause::Fee,
                    None,
                );
            }
            if r.succeeded {
                let v = num(row.text("value"));
                if row.lower("from") == me {
                    push(
                        Asset::Eth,
                        -v.clone(),
                        r,
                        1,
                        Cause::Value,
                        Some(row.lower("to")),
                    );
                }
                if row.lower("to") == me {
                    push(Asset::Eth, v, r, 1, Cause::Value, Some(row.lower("from")));
                }
            }
        }

        // Internal transfers.
        for (i, row) in w.internal.iter().enumerate() {
            if row.text("isError") != "0" {
                continue;
            }
            let Some(r) = receipts.get(&row.hash()) else {
                continue;
            };
            let v = num(row.text("value"));
            let pos = 1_000_000 + i as u64;
            if row.lower("from") == me {
                push(
                    Asset::Eth,
                    -v.clone(),
                    r,
                    pos,
                    Cause::Internal,
                    Some(row.lower("to")),
                );
            }
            if row.lower("to") == me {
                push(
                    Asset::Eth,
                    v,
                    r,
                    pos,
                    Cause::Internal,
                    Some(row.lower("from")),
                );
            }
        }

        // Logs.
        for hash in w.tx_hashes() {
            let Some(r) = receipts.get(&hash) else {
                continue;
            };
            for log in &r.logs {
                let t0 = log.topic0();
                let pos = 2_000_000 + log.log_index;
                let word = |i| log.word(i).map(BigInt::from).unwrap_or_default();
                let (from, to) = (log.topic_address(1), log.topic_address(2));
                if t0 == *topics::TRANSFER && log.topics.len() == 3 {
                    let v = word(0);
                    let asset = Asset::Token(log.address.clone());
                    if from.as_deref() == Some(me) {
                        push(
                            asset.clone(),
                            -v.clone(),
                            r,
                            pos,
                            Cause::Transfer,
                            to.clone(),
                        );
                    }
                    if to.as_deref() == Some(me) {
                        push(asset, v, r, pos, Cause::Transfer, from.clone());
                    }
                } else if t0 == *topics::TRANSFER && log.topics.len() == 4 {
                    let asset = Asset::Nft(log.address.clone());
                    if from.as_deref() == Some(me) {
                        push(
                            asset.clone(),
                            BigInt::from(-1),
                            r,
                            pos,
                            Cause::Transfer,
                            to.clone(),
                        );
                    }
                    if to.as_deref() == Some(me) {
                        push(
                            asset,
                            BigInt::from(1),
                            r,
                            pos,
                            Cause::Transfer,
                            from.clone(),
                        );
                    }
                } else if t0 == *topics::TRANSFER_SINGLE || t0 == *topics::TRANSFER_BATCH {
                    let v = if t0 == *topics::TRANSFER_SINGLE {
                        word(1)
                    } else {
                        batch_total(log)
                    };
                    let asset = Asset::Nft(log.address.clone());
                    let (from, to) = (log.topic_address(2), log.topic_address(3));
                    if from.as_deref() == Some(me) {
                        push(
                            asset.clone(),
                            -v.clone(),
                            r,
                            pos,
                            Cause::Transfer,
                            to.clone(),
                        );
                    }
                    if to.as_deref() == Some(me) {
                        push(asset, v, r, pos, Cause::Transfer, from);
                    }
                } else if is_weth(&log.address) && t0 == *topics::WETH_DEPOSIT {
                    if log.topic_address(1).as_deref() == Some(me) {
                        push(
                            Asset::Token(log.address.clone()),
                            word(0),
                            r,
                            pos,
                            Cause::Wrap,
                            Some(log.address.clone()),
                        );
                    }
                } else if is_weth(&log.address) && t0 == *topics::WETH_WITHDRAWAL {
                    if log.topic_address(1).as_deref() == Some(me) {
                        push(
                            Asset::Token(log.address.clone()),
                            -word(0),
                            r,
                            pos,
                            Cause::Unwrap,
                            Some(log.address.clone()),
                        );
                    }
                } else if aave(&log.address) && t0 == *topics::AAVE_MINT {
                    // Mint(caller, onBehalfOf, value, balanceIncrease, index)
                    if log.topic_address(2).as_deref() == Some(me) {
                        let asset = Asset::Token(log.address.clone());
                        push(asset, -word(1), r, pos, Cause::AccruedInterest, None);
                    }
                } else if aave(&log.address) && t0 == *topics::AAVE_BURN {
                    // Burn(from, target, value, balanceIncrease, index)
                    if log.topic_address(1).as_deref() == Some(me) {
                        let asset = Asset::Token(log.address.clone());
                        push(asset, -word(1), r, pos, Cause::AccruedInterest, None);
                    }
                }
            }
        }

        // Validator withdrawals: credited with no transaction, in gwei.
        for row in &w.withdrawals {
            let wei = num(row.text("amount")) * BigInt::from(1_000_000_000u64);
            if wei.is_zero() {
                continue;
            }
            out.push(Movement {
                wallet: me.to_string(),
                asset: Asset::Eth,
                delta: wei,
                block: row.block(),
                time: row.time(),
                tx: None,
                order: (
                    u64::MAX,
                    num(row.text("withdrawalIndex")).try_into().unwrap_or(0),
                ),
                cause: Cause::Withdrawal,
                called: false,
                counterparty: None,
            });
        }
    }
    out.sort_by_key(|m| (m.block, m.order));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::real::rules::RULES;
    use dualbook_chain::abi::hex;
    use num_bigint::BigUint;
    use serde_json::json;

    const ME: &str = "0x00000000000000000000000000000000000000aa";
    const OTHER: &str = "0x00000000000000000000000000000000000000bb";
    const WETH: &str = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2";
    const AWETH: &str = "0x4d5f47fa6a74757f35c14fd3a6ef8e3c9bc514e8";
    const SPAM: &str = "0x00000000000000000000000000000000000000cc";

    fn topic_addr(a: &str) -> String {
        format!("0x{:0>64}", a.trim_start_matches("0x"))
    }

    fn word(n: u128) -> String {
        format!("{n:064x}")
    }

    fn log(address: &str, topics_: Vec<String>, data: String, i: u64) -> Log {
        Log {
            address: address.into(),
            topics: topics_,
            data: format!("0x{data}"),
            log_index: i,
        }
    }

    fn receipt(hash: &str, from: &str, ok: bool, fee: u64, logs: Vec<Log>) -> Receipt {
        Receipt {
            hash: hash.into(),
            succeeded: ok,
            from: from.into(),
            to: None,
            block: 100,
            tx_index: 0,
            fee: BigUint::from(fee),
            logs,
        }
    }

    fn row(v: serde_json::Value) -> Row {
        Row(v)
    }

    fn total(ms: &[Movement], asset: &Asset) -> BigInt {
        ms.iter()
            .filter(|m| &m.asset == asset)
            .map(|m| m.delta.clone())
            .sum()
    }

    #[test]
    fn eth_value_fees_and_failed_transactions() {
        let w = WalletData {
            address: ME.into(),
            kind: Some(WalletKind::Ordinary),
            normal: vec![
                row(json!({"hash":"0x1","from":ME,"to":OTHER,"value":"1000","timeStamp":"1"})),
                // A failed transaction moves no value but still pays its fee.
                row(json!({"hash":"0x2","from":ME,"to":OTHER,"value":"500","timeStamp":"2"})),
                row(json!({"hash":"0x3","from":OTHER,"to":ME,"value":"7000","timeStamp":"3"})),
            ],
            internal: vec![row(
                json!({"hash":"0x3","from":OTHER,"to":ME,"value":"5","isError":"0","timeStamp":"3"}),
            )],
            ..Default::default()
        };
        let mut rs = HashMap::new();
        rs.insert("0x1".into(), receipt("0x1", ME, true, 21, vec![]));
        rs.insert("0x2".into(), receipt("0x2", ME, false, 30, vec![]));
        rs.insert("0x3".into(), receipt("0x3", OTHER, true, 99, vec![]));
        let ms = movements(&[w], &rs, &RULES);
        // -1000 - 21 - 30 + 7000 + 5; the other sender's fee isn't ours.
        assert_eq!(total(&ms, &Asset::Eth), BigInt::from(5954));
        assert!(ms.iter().filter(|m| m.cause == Cause::Fee).count() == 2);
    }

    #[test]
    fn weth_wraps_by_its_own_events() {
        const FAKE_WETH: &str = "0x1111111111111111111111111111111111111111";
        let w = WalletData {
            address: ME.into(),
            kind: Some(WalletKind::Ordinary),
            normal: vec![row(
                json!({"hash":"0x1","from":ME,"to":WETH,"value":"10","timeStamp":"1"}),
            )],
            ..Default::default()
        };
        let mut rs = HashMap::new();
        rs.insert(
            "0x1".into(),
            receipt(
                "0x1",
                ME,
                true,
                0,
                vec![
                    log(
                        WETH,
                        vec![topics::WETH_DEPOSIT.clone(), topic_addr(ME)],
                        word(10),
                        0,
                    ),
                    // A copy called "WETH" at another address, emitting the
                    // same event: not read.
                    log(
                        FAKE_WETH,
                        vec![topics::WETH_DEPOSIT.clone(), topic_addr(ME)],
                        word(10),
                        1,
                    ),
                ],
            ),
        );
        let ms = movements(&[w], &rs, &RULES);
        assert_eq!(total(&ms, &Asset::Eth), BigInt::from(-10));
        assert_eq!(total(&ms, &Asset::Token(WETH.into())), BigInt::from(10));
        assert_eq!(total(&ms, &Asset::Token(FAKE_WETH.into())), BigInt::zero());
        assert_eq!(ms.len(), 2);
    }

    #[test]
    fn aave_mints_count_principal_only() {
        // Supply 100 with 3 of interest accrued since the last action:
        // Transfer(0 -> me, 103) and Mint(me, me, 103, 3, index).
        let zero = "0x0000000000000000000000000000000000000000";
        let w = WalletData {
            address: ME.into(),
            kind: Some(WalletKind::Ordinary),
            erc20: vec![row(
                json!({"hash":"0x1","contractAddress":AWETH,"timeStamp":"1"}),
            )],
            ..Default::default()
        };
        let mut rs = HashMap::new();
        rs.insert(
            "0x1".into(),
            receipt(
                "0x1",
                ME,
                true,
                0,
                vec![
                    log(
                        AWETH,
                        vec![topics::TRANSFER.clone(), topic_addr(zero), topic_addr(ME)],
                        word(103),
                        1,
                    ),
                    log(
                        AWETH,
                        vec![topics::AAVE_MINT.clone(), topic_addr(ME), topic_addr(ME)],
                        format!("{}{}{}", word(103), word(3), word(1)),
                        2,
                    ),
                ],
            ),
        );
        let ms = movements(&[w], &rs, &RULES);
        assert_eq!(total(&ms, &Asset::Token(AWETH.into())), BigInt::from(100));
    }

    #[test]
    fn who_called_decides_unsolicited() {
        let safe = "0x00000000000000000000000000000000000000dd";
        let entity = Entity::new(&[
            WalletData {
                address: ME.into(),
                kind: Some(WalletKind::Ordinary),
                ..Default::default()
            },
            WalletData {
                address: safe.into(),
                kind: Some(WalletKind::Safe),
                ..Default::default()
            },
        ]);
        // Sent by us: called.
        assert!(entity.called(&receipt("0x1", ME, true, 0, vec![])));
        // Sent by someone else, pushing a token to the Safe: not called.
        let push = log(
            SPAM,
            vec![
                topics::TRANSFER.clone(),
                topic_addr(OTHER),
                topic_addr(safe),
            ],
            word(1),
            0,
        );
        assert!(!entity.called(&receipt("0x2", OTHER, true, 0, vec![push.clone()])));
        // Executed by the Safe (an outside signer sends it): called.
        let exec = log(
            safe,
            vec![topics::SAFE_EXECUTION_SUCCESS.clone()],
            format!("{}{}", word(0), word(0)),
            1,
        );
        assert!(entity.called(&receipt("0x3", OTHER, true, 0, vec![push, exec])));
        let _ = hex(&[0u8]);
    }
}
