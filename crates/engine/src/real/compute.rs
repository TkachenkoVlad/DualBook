//! From the evidence to the roll-forward: read each wallet's lists and
//! receipts, build the movements, add the daily computed changes for stETH
//! and Aave tokens (each checked against the protocol's own rate), read the
//! on-chain balances at the closing block, and add it all up per token.
//!
//! The same code runs for a sync (the fetcher goes to the network for what
//! the evidence file lacks) and when the books are opened (the fetcher reads
//! only the evidence file), so the books are always rebuilt the same way.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::{Days, NaiveDate};
use dualbook_chain::abi::{self, Arg, topics};
use dualbook_chain::etherscan::{self, List};
use dualbook_chain::node::{self, Receipt};
use dualbook_chain::{FetchError, Fetcher};
use dualbook_types::{RateCheck, RollForwardRow, ScamItem, Tie, Units, Wallet};
use num_bigint::{BigInt, BigUint, Sign};
use num_traits::{Signed, Zero};

use super::books::{self, Booked};
use super::ledger::{self, Asset, Cause, Movement, TokenInfo, WalletData};
use super::rules::{Behaviour, RULES, Rules};
use super::settings::{SyncRecord, coverage_of, period};

pub type Progress<'a> = &'a mut dyn FnMut(&str, u64, u64);

#[derive(Clone, Debug, Default)]
pub struct Computed {
    pub rows: Vec<RollForwardRow>,
    pub scam: Vec<ScamItem>,
    pub transactions: u64,
    pub movements: usize,
    /// Wallets left out because their history isn't read up to the last
    /// sync's block (added since, or not read by it).
    pub not_synced: Vec<String>,
    /// The books on both bases.
    pub booked: Option<Booked>,
    /// Why the books couldn't be drawn up, if they couldn't (the
    /// roll-forward in units still stands).
    pub book_error: Option<String>,
}

fn units(n: &BigInt, decimals: u8) -> Units {
    Units {
        raw: n.to_string(),
        decimals,
    }
}

fn big(u: BigUint) -> BigInt {
    BigInt::from_biguint(Sign::Plus, u)
}

/// The last second of a day (UTC, the Lite version's cut-off time zone).
/// The roll-forward note on an NFT the entity called for.
pub const NFT_NOTE: &str =
    "An NFT the entity called for: no rule in the Lite version, so it blocks the close";

/// The note on a listed token with no price (rules/ethereum.toml, `emptied`)
/// that the company emptied on-chain while the books still show less than
/// nothing: a receipt token that grew with interest the Lite rules don't
/// track (Compound v3's cUSDCv3). The interest came back with the
/// withdrawal, so the difference is listed and doesn't block the close.
/// Any other token below nothing blocks: negative units
/// mean a missed inflow.
pub const EMPTIED_NOTE: &str = "Not on the price list. Nothing is left on-chain; the books are short by what it earned inside the token, which came back with the withdrawal: listed, doesn't block the close";

/// The last second of the day in the company's cut-off time zone.
pub fn day_end(day: NaiveDate) -> i64 {
    super::days::day_end(day)
}

fn day_of(unix: i64) -> NaiveDate {
    super::days::date_of(unix)
}

/// The moment the books are drawn up to, from the last sync: the period's
/// last second once the sync read the period's last block (the next block is
/// after it), otherwise the end of the last full day it read, or, for a sync
/// that didn't read the next block, the block's own time.
pub fn as_of(last: &SyncRecord) -> i64 {
    let p = period();
    let reaches = |end: i64| last.to_time >= end || last.next_time.is_some_and(|n| n > end);
    let period_end = day_end(p.end);
    if reaches(period_end) {
        return period_end;
    }
    let day = day_end(day_of(last.to_time));
    if reaches(day) {
        day
    } else {
        last.to_time.min(period_end)
    }
}

/// Every list for a wallet over all the block ranges synced for it.
pub(crate) fn read_lists(
    f: &mut Fetcher,
    wallet: &Wallet,
    ranges: &[(u64, u64)],
) -> Result<WalletData, FetchError> {
    let mut w = WalletData {
        address: wallet.address.clone(),
        kind: Some(wallet.kind),
        ..Default::default()
    };
    for &(from, to) in ranges {
        for list in List::ALL {
            let rows = etherscan::fetch(f, list, &wallet.address, from, to)?;
            let into = match list {
                List::Normal => &mut w.normal,
                List::Internal => &mut w.internal,
                List::Erc20 => &mut w.erc20,
                List::Erc721 => &mut w.erc721,
                List::Erc1155 => &mut w.erc1155,
                List::BeaconWithdrawals => &mut w.withdrawals,
            };
            into.extend(rows);
        }
    }
    Ok(w)
}

/// Fetches one sync's new history: each wallet's lists from the block after
/// its last synced one up to `to_block`. Returns what was covered.
pub fn fetch_history(
    f: &mut Fetcher,
    wallets: &[Wallet],
    syncs: &[SyncRecord],
    to_block: u64,
    progress: Progress,
) -> Result<Vec<super::settings::Coverage>, FetchError> {
    let mut out = Vec::new();
    for (i, w) in wallets.iter().enumerate() {
        progress(
            "Reading each wallet's history",
            i as u64,
            wallets.len() as u64,
        );
        let from = coverage_of(syncs, &w.address)
            .iter()
            .map(|&(_, to)| to + 1)
            .max()
            .unwrap_or(0);
        if from > to_block {
            continue;
        }
        read_lists(f, w, &[(from, to_block)])?;
        out.push(super::settings::Coverage {
            address: w.address.clone(),
            from,
            to: to_block,
        });
    }
    Ok(out)
}

/// The last block of each day, found once per day and remembered.
#[derive(Default)]
pub struct DayBlocks {
    cache: HashMap<NaiveDate, u64>,
}

impl DayBlocks {
    pub fn end_block(&mut self, f: &mut Fetcher, day: NaiveDate) -> Result<u64, FetchError> {
        if let Some(b) = self.cache.get(&day) {
            return Ok(*b);
        }
        let b = etherscan::block_at(f, day_end(day))?;
        self.cache.insert(day, b);
        Ok(b)
    }
}

fn balance(f: &mut Fetcher, token: &str, holder: &str, block: u64) -> Result<BigInt, FetchError> {
    node::token_balance(f, token, holder, block)?
        .map(big)
        .ok_or_else(|| FetchError {
            message: format!("balanceOf on {token} for {holder} at block {block} didn't answer"),
        })
}

fn uint_at(f: &mut Fetcher, to: &str, data: &str, block: u64) -> Result<BigInt, FetchError> {
    node::uint_call(f, to, data, block)?
        .map(big)
        .ok_or_else(|| FetchError {
            message: format!("call to {to} at block {block} didn't answer"),
        })
}

#[derive(Default, Clone)]
struct CheckTally {
    days: u32,
    failed: u32,
    largest_gap: BigInt,
}

impl CheckTally {
    fn add(&mut self, gap: Option<BigInt>) {
        self.days += 1;
        if let Some(g) = gap {
            self.failed += 1;
            if g > self.largest_gap {
                self.largest_gap = g;
            }
        }
    }
}

/// How far `x` is outside `[lo, hi]`, if it is.
fn outside(x: &BigInt, lo: &BigInt, hi: &BigInt) -> Option<BigInt> {
    if x < lo {
        Some(lo - x)
    } else if x > hi {
        Some(x - hi)
    } else {
        None
    }
}

const ONE_E18: u64 = 1_000_000_000_000_000_000;

/// stETH: the wallet's shares must change by exactly the shares transferred
/// (a missed transfer shows here), and the computed change must equal the
/// shares held across the day's rebase times the change in stETH per share.
#[allow(clippy::too_many_arguments)]
fn steth_check(
    f: &mut Fetcher,
    token: &str,
    wallet: &str,
    prev: u64,
    end: u64,
    computed: &BigInt,
    day_txs: &[&Receipt],
) -> Result<Option<BigInt>, FetchError> {
    let shares_of = abi::call("sharesOf(address)", &[Arg::Address(wallet.into())]);
    let rate = abi::call(
        "getPooledEthByShares(uint256)",
        &[Arg::Uint(BigUint::from(ONE_E18))],
    );
    let s_prev = uint_at(f, token, &shares_of, prev)?;
    let s_end = uint_at(f, token, &shares_of, end)?;
    let r_prev = uint_at(f, token, &rate, prev)?;
    let r_end = uint_at(f, token, &rate, end)?;
    let mut running = s_prev.clone();
    let (mut lo_s, mut hi_s) = (s_prev.clone(), s_prev.clone());
    let mut transfers = 0u32;
    for r in day_txs {
        for l in &r.logs {
            if l.address != token || l.topic0() != *topics::TRANSFER_SHARES {
                continue;
            }
            let v = l.word(0).map(big).unwrap_or_default();
            if l.topic_address(1).as_deref() == Some(wallet) {
                running -= &v;
                transfers += 1;
            }
            if l.topic_address(2).as_deref() == Some(wallet) {
                running += &v;
                transfers += 1;
            }
            lo_s = lo_s.min(running.clone());
            hi_s = hi_s.max(running.clone());
        }
    }
    let e18 = BigInt::from(ONE_E18);
    if running != s_end {
        let gap = (&s_end - &running).abs() * &r_end / &e18;
        return Ok(Some(gap.max(BigInt::from(1))));
    }
    let dr = &r_end - &r_prev;
    let (a, b) = (&lo_s * &dr / &e18, &hi_s * &dr / &e18);
    // Rounding: stETH loses 1-2 wei per transfer, and the per-share rate is
    // itself rounded down, which is worth up to one wei per 1e18 shares.
    let tol = BigInt::from(2 + 2 * transfers) + (&hi_s / &e18) * 2 + 2;
    let (lo, hi) = (a.clone().min(b.clone()) - &tol, a.max(b) + &tol);
    Ok(outside(computed, &lo, &hi))
}

/// Aave: the day's interest must equal what the reserve's index says: the
/// opening balance grown by the index over the day, plus each principal
/// movement grown from its own block to the day's end.
#[allow(clippy::too_many_arguments)]
fn aave_check(
    f: &mut Fetcher,
    rules: &Rules,
    reserve: &str,
    debt: bool,
    prev: u64,
    prev_bal: &BigInt,
    end: u64,
    computed: &BigInt,
    principal_by_block: &BTreeMap<u64, BigInt>,
) -> Result<Option<BigInt>, FetchError> {
    let sig = if debt {
        "getReserveNormalizedVariableDebt(address)"
    } else {
        "getReserveNormalizedIncome(address)"
    };
    let pool = rules.protocols.aave_v3_pool.clone();
    let data = abi::call(sig, &[Arg::Address(reserve.into())]);
    let n_prev = uint_at(f, &pool, &data, prev)?;
    let n_end = uint_at(f, &pool, &data, end)?;
    if n_prev.is_zero() {
        return Ok(None);
    }
    let mut expected = prev_bal * (&n_end - &n_prev) / &n_prev;
    for (&block, p) in principal_by_block {
        let n_k = uint_at(f, &pool, &data, block)?;
        if n_k.is_zero() {
            continue;
        }
        expected += p * (&n_end - &n_k) / &n_k;
    }
    // Aave rounds each balance and each conversion to scaled units by at most
    // one unit.
    let tol = BigInt::from(3 + 3 * principal_by_block.len() as u64);
    Ok(outside(computed, &(&expected - &tol), &(&expected + &tol)))
}

/// Each (wallet, token) holding whose balance changes with no transaction
/// (stETH, Aave supply and debt tokens), in a fixed order: token address,
/// then wallet. Every holding's daily change lands on the same block (the
/// day's last), so this order, kept as the changes' tie-break, is what puts
/// same-moment computed events, and the journal IDs that follow them, in the
/// same order on every run.
fn computed_positions(rules: &Rules, moves: &[Movement]) -> Vec<(String, String)> {
    moves
        .iter()
        .filter_map(|m| match &m.asset {
            Asset::Token(a) if rules.token(a).is_some_and(|t| t.behaviour.computed()) => {
                Some((a.clone(), m.wallet.clone()))
            }
            _ => None,
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|(token, wallet)| (wallet, token))
        .collect()
}

/// Everything for the roll-forward, from the evidence (and, during a sync,
/// the network for anything missing).
pub fn compute(
    f: &mut Fetcher,
    wallets: &[Wallet],
    syncs: &[SyncRecord],
    presentation_currency: &str,
    helper: Option<&mut super::ai::Helper>,
    progress: Progress,
) -> Result<(Computed, SyncRecordView), FetchError> {
    let rules = &*RULES;
    let Some(last) = syncs.last() else {
        return Ok((Computed::default(), SyncRecordView::default()));
    };
    let (to_block, to_time, before) = (last.to_block, last.to_time, last.before_period_block);

    // Only wallets read up to the last sync's block.
    let mut not_synced = Vec::new();
    let mut data = Vec::new();
    for (i, w) in wallets.iter().enumerate() {
        progress(
            "Reading each wallet's history",
            i as u64,
            wallets.len() as u64,
        );
        let ranges = coverage_of(syncs, &w.address);
        // Each sync reads on from the last block read, so a wallet's
        // history is whole up to its highest block read.
        if !ranges.iter().any(|&(_, to)| to >= to_block) {
            not_synced.push(w.address.clone());
            continue;
        }
        data.push(read_lists(f, w, &ranges)?);
    }

    // Receipts.
    let hashes: Vec<String> = data
        .iter()
        .flat_map(WalletData::tx_hashes)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut receipts = HashMap::new();
    for (i, h) in hashes.iter().enumerate() {
        if i % 25 == 0 {
            progress(
                "Reading transaction receipts",
                i as u64,
                hashes.len() as u64,
            );
        }
        receipts.insert(h.clone(), node::receipt(f, h)?);
    }

    let mut moves = ledger::movements(&data, &receipts, rules);
    // A history read past the last sync's block (an earlier sync read
    // further, before the cut moved back to a day's end): nothing after it
    // is booked.
    moves.retain(|m| m.block <= to_block);
    let info = ledger::token_info(&data);

    // Daily computed changes for rebasing and interest-bearing tokens.
    let mut days = DayBlocks::default();
    let mut checks: HashMap<Asset, CheckTally> = HashMap::new();
    let mut computed_moves = Vec::new();
    let positions = computed_positions(rules, &moves);
    // Progress counts the days to check across every position, so one bar
    // runs from the first position's first day to the last one's last.
    let spans: Vec<u64> = positions
        .iter()
        .map(|(wallet, token)| {
            moves
                .iter()
                .find(|m| &m.wallet == wallet && m.asset == Asset::Token(token.clone()))
                .map(|m| (day_of(to_time) - day_of(m.time)).num_days().max(1) as u64)
                .unwrap_or(0)
        })
        .collect();
    let all_days: u64 = spans.iter().sum::<u64>().max(1);
    let mut days_before: u64 = 0;
    const DAILY: &str = "Daily rebases and interest, days checked";
    for (pi, (wallet, token)) in positions.iter().enumerate() {
        let rule = rules.token(token).expect("filtered above");
        progress(DAILY, days_before, all_days);
        let span = spans[pi];
        let mine: Vec<&Movement> = moves
            .iter()
            .filter(|m| &m.wallet == wallet && m.asset == Asset::Token(token.clone()))
            .collect();
        let Some(first) = mine.first() else { continue };
        days_before += span;
        let base = days_before - span;
        let tally = checks.entry(Asset::Token(token.clone())).or_default();
        let mut day = day_of(first.time);
        let mut prev_block = days.end_block(f, day - Days::new(1))?;
        let mut prev_bal = balance(f, token, wallet, prev_block)?;
        let mut i = 0;
        loop {
            progress(
                DAILY,
                (base + (day - day_of(first.time)).num_days().max(0) as u64).min(base + span),
                all_days,
            );
            let last = day_end(day) >= to_time;
            let (end_block, end_time) = if last {
                (to_block, to_time)
            } else {
                (days.end_block(f, day)?, day_end(day))
            };
            let start = i;
            while i < mine.len() && mine[i].block <= end_block {
                i += 1;
            }
            let today = &mine[start..i];
            if prev_bal.is_zero() && today.is_empty() {
                if last || i >= mine.len() {
                    break;
                }
                day = day_of(mine[i].time);
                prev_block = days.end_block(f, day - Days::new(1))?;
                prev_bal = balance(f, token, wallet, prev_block)?;
                continue;
            }
            let end_bal = balance(f, token, wallet, end_block)?;
            let transfers: BigInt = today.iter().map(|m| m.delta.clone()).sum();
            let change = &end_bal - &prev_bal - &transfers;
            if !change.is_zero() {
                computed_moves.push(Movement {
                    wallet: wallet.clone(),
                    asset: Asset::Token(token.clone()),
                    delta: change.clone(),
                    block: end_block,
                    time: end_time,
                    tx: None,
                    // After the day's transactions; among holdings, in
                    // `computed_positions` order.
                    order: (u64::MAX - 1, pi as u64),
                    cause: Cause::Computed,
                    called: false,
                    counterparty: None,
                });
            }
            let gap = match rule.behaviour {
                Behaviour::Steth => {
                    let txs: Vec<&Receipt> = today
                        .iter()
                        .filter_map(|m| m.tx.as_ref().and_then(|h| receipts.get(h)))
                        .collect::<Vec<_>>();
                    let mut seen = HashSet::new();
                    let txs: Vec<&Receipt> = txs
                        .into_iter()
                        .filter(|r| seen.insert(r.hash.clone()))
                        .collect();
                    steth_check(f, token, wallet, prev_block, end_block, &change, &txs)?
                }
                Behaviour::AaveSupply | Behaviour::AaveDebt => {
                    let mut by_block: BTreeMap<u64, BigInt> = BTreeMap::new();
                    for m in today {
                        *by_block.entry(m.block).or_default() += &m.delta;
                    }
                    let reserve = rule.underlying.clone().unwrap_or_default();
                    aave_check(
                        f,
                        rules,
                        &reserve,
                        rule.behaviour == Behaviour::AaveDebt,
                        prev_block,
                        &prev_bal,
                        end_block,
                        &change,
                        &by_block,
                    )?
                }
                _ => None,
            };
            tally.add(gap);
            prev_block = end_block;
            prev_bal = end_bal;
            if last {
                break;
            }
            day = day + Days::new(1);
        }
    }
    moves.extend(computed_moves);

    // Closing balances on chain, per wallet and asset.
    let held: Vec<(String, Asset)> = moves
        .iter()
        .map(|m| (m.wallet.clone(), m.asset.clone()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let mut on_chain: HashMap<Asset, Option<BigInt>> = HashMap::new();
    for (i, (wallet, asset)) in held.iter().enumerate() {
        progress(
            "Reading balances at the closing block",
            i as u64,
            held.len() as u64,
        );
        let b = match asset {
            Asset::Eth => Some(big(node::eth_balance(f, wallet, to_block)?)),
            Asset::Token(a) | Asset::Nft(a) => {
                node::token_balance(f, a, wallet, to_block)?.map(big)
            }
        };
        let slot = on_chain
            .entry(asset.clone())
            .or_insert(Some(BigInt::zero()));
        *slot = match (slot.take(), b) {
            (Some(s), Some(b)) => Some(s + b),
            _ => None,
        };
    }

    let (rows, scam) = roll_forward(rules, &moves, &info, &on_chain, &checks, before, to_block);
    let as_of_time = as_of(last);

    // The books on both bases, from the start of the wallets' history to the
    // last synced block or the period end, whichever comes first.
    let p = period();
    let opening = day_end(p.start - Days::new(1));
    let (booked, book_error) = if moves.is_empty() {
        (None, None)
    } else {
        moves.sort_by_key(|m| (m.block, m.order));
        let entity = ledger::Entity::new(&data);
        let hand = super::hand::for_books(rules, &super::hand::records(&f.evidence));
        match books::book(
            f,
            rules,
            &entity,
            &data,
            &moves,
            &receipts,
            helper,
            &mut days,
            (as_of_time, to_block),
            opening,
            presentation_currency,
            &hand,
            progress,
        ) {
            Ok(mut b) => match add_adjustments(rules, &f.evidence, &p, &mut b) {
                Ok(()) => (Some(b), None),
                Err(e) => (None, Some(e)),
            },
            Err(e) => (None, Some(e.message)),
        }
    };
    Ok((
        Computed {
            rows,
            scam,
            transactions: hashes.len() as u64,
            movements: moves.len(),
            not_synced,
            booked,
            book_error,
        },
        SyncRecordView {
            to_block: Some(to_block),
            to_time: Some(to_time),
            as_of: Some(as_of_time),
        },
    ))
}

/// The period's adjustments after the lock, added to the books as journals
/// on the bases they apply to.
fn add_adjustments(
    rules: &Rules,
    ev: &dualbook_evidence::Evidence,
    p: &dualbook_types::Period,
    b: &mut Booked,
) -> Result<(), String> {
    let records = super::close::adjustment_records(ev, p)?;
    let Some(books) = b.books.as_mut() else {
        return Ok(());
    };
    for r in &records {
        for (basis, j) in super::close::adjustment_journals(rules, r, books)? {
            let m = match basis {
                dualbook_types::Basis::Ifrs => &mut books.ifrs,
                dualbook_types::Basis::UsGaap => &mut books.us_gaap,
            };
            m.journals.push(j);
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SyncRecordView {
    pub to_block: Option<u64>,
    pub to_time: Option<i64>,
    /// The moment the books are drawn up to.
    pub as_of: Option<i64>,
}

fn roll_forward(
    rules: &Rules,
    moves: &[Movement],
    info: &HashMap<Asset, TokenInfo>,
    on_chain: &HashMap<Asset, Option<BigInt>>,
    checks: &HashMap<Asset, CheckTally>,
    before_period: Option<u64>,
    to_block: u64,
) -> (Vec<RollForwardRow>, Vec<ScamItem>) {
    let mut by_asset: BTreeMap<Asset, Vec<&Movement>> = BTreeMap::new();
    for m in moves {
        by_asset.entry(m.asset.clone()).or_default().push(m);
    }
    let mut rows = Vec::new();
    let mut scam = Vec::new();
    for (asset, ms) in by_asset {
        let address = match &asset {
            Asset::Eth => None,
            Asset::Token(a) | Asset::Nft(a) => Some(a.clone()),
        };
        let rule = match &asset {
            Asset::Eth => Some(rules.eth()),
            Asset::Token(a) => rules.token(a),
            Asset::Nft(_) => None,
        };
        let listed = info.get(&asset);
        let (symbol, decimals) = match (rule, listed) {
            (Some(r), _) => (r.symbol.clone(), r.decimals),
            (None, Some(t)) => (t.symbol.clone(), t.decimals),
            (None, None) => ("(unnamed)".to_string(), 0),
        };
        let in_period =
            |m: &&&Movement| before_period.is_none_or(|b| m.block > b) && m.block <= to_block;
        let opening: BigInt = ms
            .iter()
            .filter(|m| before_period.is_some_and(|b| m.block <= b))
            .map(|m| m.delta.clone())
            .sum();
        let (mut inflows, mut outflows, mut computed) =
            (BigInt::zero(), BigInt::zero(), BigInt::zero());
        for m in ms.iter().filter(in_period) {
            if m.cause == Cause::Computed {
                computed += &m.delta;
            } else if m.delta.is_positive() {
                inflows += &m.delta;
            } else {
                outflows -= &m.delta;
            }
        }
        let closing = &opening + &inflows - &outflows + &computed;
        let chain = on_chain.get(&asset).cloned().flatten();

        if rule.is_none() {
            let called_for = ms
                .iter()
                .any(|m| m.called && m.delta.is_positive() && m.cause == Cause::Transfer);
            if !called_for {
                scam.push(ScamItem {
                    token: symbol,
                    contract: address.unwrap_or_default(),
                    units: units(&closing, decimals),
                    on_chain: chain.as_ref().map(|c| units(c, decimals)),
                });
                continue;
            }
        }
        // A token with nothing in the period and nothing held is no row.
        let idle = opening.is_zero()
            && inflows.is_zero()
            && outflows.is_zero()
            && computed.is_zero()
            && closing.is_zero()
            && chain.as_ref().is_some_and(Zero::is_zero);
        if idle {
            continue;
        }
        let tie = match &chain {
            Some(c) if *c == closing => Tie::Ties,
            Some(c) => Tie::Differs {
                by: units(&(c - &closing), decimals),
            },
            None => Tie::Unreadable,
        };
        let emptied = closing.is_negative()
            && chain.as_ref().is_some_and(Zero::is_zero)
            && address
                .as_deref()
                .is_some_and(|a| rules.emptied(a).is_some());
        let note = match (&asset, rule) {
            (Asset::Nft(_), _) => Some(NFT_NOTE.to_string()),
            (_, None) if emptied => Some(EMPTIED_NOTE.to_string()),
            (_, None) if closing.is_negative() => Some(
                "Not on the price list, and the books show less than nothing: an inflow was missed, so it blocks the close"
                    .to_string(),
            ),
            (_, None) if closing.is_zero() => Some(
                "Not on the price list; none held at the end, so it doesn't block the close"
                    .to_string(),
            ),
            (_, None) => Some(
                "Not on the price list, and the entity holds it at the end: it blocks the close"
                    .to_string(),
            ),
            _ => None,
        };
        rows.push(RollForwardRow {
            token: symbol,
            contract: address,
            opening: units(&opening, decimals),
            inflows: units(&inflows, decimals),
            outflows: units(&outflows, decimals),
            computed: units(&computed, decimals),
            closing: units(&closing, decimals),
            on_chain: units(&chain.unwrap_or_default(), decimals),
            tie,
            rate_check: checks.get(&asset).map(|t| RateCheck {
                days: t.days,
                failed: t.failed,
                largest_gap: units(&t.largest_gap, decimals),
            }),
            note,
        });
    }
    // ETH first, then the priced tokens by name, then anything else.
    rows.sort_by_key(|r| {
        (
            r.contract.is_some(),
            r.note.is_some(),
            r.token.to_ascii_lowercase(),
        )
    });
    scam.sort_by_key(|s| s.token.to_ascii_lowercase());
    (rows, scam)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The books reach a day's end (or
    /// the period's) when the block after the last one read is past it, even
    /// if the last block itself is a few seconds short.
    #[test]
    fn the_books_reach_a_day_end_when_the_next_block_is_past_it() {
        let d = |s: &str| s.parse::<NaiveDate>().unwrap();
        let rec = |to_time: i64, next_time: Option<i64>| SyncRecord {
            finished_at: chrono::Utc::now(),
            to_block: 1,
            to_time,
            before_period_block: None,
            coverage: Vec::new(),
            next_time,
        };
        let end = day_end(d("2026-12-31"));
        assert_eq!(as_of(&rec(end - 12, Some(end + 1))), end);
        assert_eq!(as_of(&rec(end - 12, None)), end - 12);
        let nov = day_end(d("2026-11-30"));
        assert_eq!(as_of(&rec(nov - 5, Some(nov + 7))), nov);
        // An old sync cut mid-day keeps its own time.
        assert_eq!(as_of(&rec(nov - 40_000, None)), nov - 40_000);
    }

    #[test]
    fn days_end_at_the_last_second_utc() {
        let d = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();
        assert_eq!(day_end(d), 1_767_225_599);
        assert_eq!(day_of(1_767_225_599), d);
        assert_eq!(
            day_of(1_767_225_600),
            NaiveDate::from_ymd_opt(2026, 1, 1).unwrap()
        );
    }

    fn mv(asset: Asset, delta: i64, block: u64, cause: Cause, called: bool) -> Movement {
        Movement {
            wallet: "0xa".into(),
            asset,
            delta: BigInt::from(delta),
            block,
            time: 0,
            tx: Some(format!("0x{block}")),
            order: (0, 0),
            cause,
            called,
            counterparty: None,
        }
    }

    #[test]
    fn computed_holdings_come_in_token_then_wallet_order() {
        // Their daily changes share a block and a time, so this order is the
        // order of the events and journals at each day end: it must not
        // depend on the movements' order or on hashing.
        let rules = &*RULES;
        let steth = "0xae7ab96520de3a18e5e111b5eaab095312d7fe84";
        let a_wsteth = "0x0b925ed163218f6662a35e0f0371ac234f9e9371";
        let debt_weth = "0xea51d7853eefb32b6ee06b1c12e6dcca88be0ffe";
        let on = |wallet: &str, token: &str| Movement {
            wallet: wallet.into(),
            ..mv(Asset::Token(token.into()), 1, 1, Cause::Transfer, true)
        };
        let mut moves = vec![
            on("0xb", steth),
            on("0xa", debt_weth),
            on("0xb", a_wsteth),
            on("0xa", steth),
            on("0xa", a_wsteth),
            // A second movement of a holding already listed.
            on("0xb", steth),
            // Neither changes by itself.
            mv(Asset::Eth, 5, 1, Cause::Value, false),
            on("0xa", "0x00000000000000000000000000000000000000dd"),
        ];
        let want: Vec<(String, String)> = [
            ("0xa", a_wsteth),
            ("0xb", a_wsteth),
            ("0xa", steth),
            ("0xb", steth),
            ("0xa", debt_weth),
        ]
        .iter()
        .map(|(w, t)| (w.to_string(), t.to_string()))
        .collect();
        assert_eq!(computed_positions(rules, &moves), want);
        moves.reverse();
        assert_eq!(computed_positions(rules, &moves), want);
    }

    #[test]
    fn the_roll_forward_splits_at_the_period_and_routes_spam() {
        let rules = &*RULES;
        let steth = Asset::Token("0xae7ab96520de3a18e5e111b5eaab095312d7fe84".into());
        let spam = Asset::Token("0x00000000000000000000000000000000000000cc".into());
        let bought = Asset::Token("0x00000000000000000000000000000000000000dd".into());
        let moves = vec![
            // Before the period (block 100 is the last before it).
            mv(Asset::Eth, 1000, 50, Cause::Value, false),
            mv(Asset::Eth, -10, 60, Cause::Fee, true),
            mv(steth.clone(), 500, 70, Cause::Transfer, true),
            mv(steth.clone(), 3, 100, Cause::Computed, false),
            // In the period.
            mv(Asset::Eth, -200, 150, Cause::Value, true),
            mv(Asset::Eth, -5, 150, Cause::Fee, true),
            mv(steth.clone(), 4, 180, Cause::Computed, false),
            mv(spam.clone(), 77, 160, Cause::Transfer, false),
            mv(bought.clone(), 9, 170, Cause::Transfer, true),
        ];
        let mut on_chain = HashMap::new();
        on_chain.insert(Asset::Eth, Some(BigInt::from(785)));
        on_chain.insert(steth.clone(), Some(BigInt::from(508)));
        on_chain.insert(bought.clone(), None);
        let (rows, scam) = roll_forward(
            rules,
            &moves,
            &HashMap::new(),
            &on_chain,
            &HashMap::new(),
            Some(100),
            200,
        );
        let row = |t: &str| rows.iter().find(|r| r.token == t).unwrap();
        let eth = row("ETH");
        assert_eq!(
            (
                eth.opening.raw.as_str(),
                eth.outflows.raw.as_str(),
                eth.closing.raw.as_str()
            ),
            ("990", "205", "785")
        );
        assert_eq!(eth.tie, Tie::Ties);
        let st = row("stETH");
        assert_eq!(
            (
                st.opening.raw.as_str(),
                st.computed.raw.as_str(),
                st.closing.raw.as_str()
            ),
            ("503", "4", "507")
        );
        assert_eq!(
            st.tie,
            Tie::Differs {
                by: Units {
                    raw: "1".into(),
                    decimals: 18
                }
            }
        );
        // Unsolicited and unpriced: scam list. Called for but unpriced: a row that blocks.
        assert_eq!(scam.len(), 1);
        assert_eq!(scam[0].units.raw, "77");
        let b = rows
            .iter()
            .find(|r| r.contract.as_deref() == Some("0x00000000000000000000000000000000000000dd"))
            .unwrap();
        assert!(b.note.is_some());
        assert_eq!(b.tie, Tie::Unreadable);
        assert_eq!(rows[0].token, "ETH");
    }

    #[test]
    fn a_sync_replayed_from_saved_answers_ties_and_rebuilds_offline() {
        use dualbook_chain::transport::Replay;
        use dualbook_chain::{EtherscanConfig, NodeConfig};
        use dualbook_evidence::Evidence;
        use dualbook_types::WalletKind;
        use serde_json::json;

        const W: &str = "0x00000000000000000000000000000000000000aa";
        const OTHER: &str = "0x00000000000000000000000000000000000000bb";
        const USDC: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
        let es = |action: &str, body: &str, r: &mut Replay| {
            r.on_get(
                &format!("https://es.test/api?chainid=1&module=account&action={action}&address={W}&startblock=0&endblock=300&page=1&offset=1000&sort=asc&apikey=K"),
                body,
            );
        };
        let empty = r#"{"status":"0","message":"No transactions found","result":[]}"#;
        let mut r = Replay::default();
        es(
            "txlist",
            &format!(
                r#"{{"status":"1","message":"OK","result":[{{"hash":"0x01","blockNumber":"250","timeStamp":"1767300000","from":"{OTHER}","to":"{W}","value":"1000","isError":"0"}}]}}"#
            ),
            &mut r,
        );
        es(
            "tokentx",
            &format!(
                r#"{{"status":"1","message":"OK","result":[{{"hash":"0x02","blockNumber":"260","timeStamp":"1767300100","from":"{OTHER}","to":"{W}","contractAddress":"{USDC}","value":"5000000","tokenSymbol":"USDC","tokenDecimal":"6"}}]}}"#
            ),
            &mut r,
        );
        for a in [
            "txlistinternal",
            "tokennfttx",
            "token1155tx",
            "txsBeaconWithdrawal",
        ] {
            es(a, empty, &mut r);
        }
        let node = "https://node.test";
        let receipt = |logs: &str, block: &str| {
            format!(
                r#"{{"jsonrpc":"2.0","id":1,"result":{{"status":"0x1","from":"{OTHER}","to":"{W}","blockNumber":"{block}","transactionIndex":"0x0","gasUsed":"0x5208","effectiveGasPrice":"0x1","logs":[{logs}]}}}}"#
            )
        };
        r.on_rpc(
            node,
            "eth_getTransactionReceipt",
            json!(["0x01"]),
            &receipt("", "0xfa"),
        );
        let usdc_log = format!(
            r#"{{"address":"{USDC}","topics":["{}","0x{:0>64}","0x{:0>64}"],"data":"0x{:064x}","logIndex":"0x3"}}"#,
            *topics::TRANSFER,
            &OTHER[2..],
            &W[2..],
            5_000_000u64
        );
        r.on_rpc(
            node,
            "eth_getTransactionReceipt",
            json!(["0x02"]),
            &receipt(&usdc_log, "0x104"),
        );
        r.on_rpc(
            node,
            "eth_getBalance",
            json!([W, "0x12c"]),
            r#"{"jsonrpc":"2.0","id":1,"result":"0x3e8"}"#,
        );
        let call = json!([{ "to": USDC, "data": abi::call("balanceOf(address)", &[Arg::Address(W.into())]), "gas": "0x989680" }, "0x12c"]);
        r.on_rpc(
            node,
            "eth_call",
            call,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"result":"0x{:064x}"}}"#,
                5_000_000u64
            ),
        );

        // Prices: OKX one-minute candles, newest first. ETH at 2,000 and
        // USDC at 0.90 when they arrive; at the last synced moment, 0.80.
        let okx = |pair: &str, after_ms: i64, close: &str, r: &mut Replay| {
            r.on_get(
                &format!("https://www.okx.com/api/v5/market/history-candles?instId={pair}&bar=1m&after={after_ms}&limit=100"),
                &format!(r#"{{"code":"0","data":[["{}","{close}","{close}","{close}","{close}","1","0","0","1"]],"msg":""}}"#, after_ms - 60_000),
            );
        };
        okx("ETH-EUR", 1_767_300_000_000, "2000", &mut r);
        okx("USDC-EUR", 1_767_300_060_000, "0.90", &mut r);
        okx("ETH-EUR", 1_767_399_960_000, "2100", &mut r);
        okx("USDC-EUR", 1_767_399_960_000, "0.80", &mut r);

        // Chainlink at the last synced block, for the cross-check: EUR/USD
        // 1.10, so ETH at USD 2,310 and USDC at 0.88 agree with OKX.
        let feed = |proxy: &str, answer: u64, r: &mut Replay| {
            for (sig, result) in [
                ("decimals()", format!("{:064x}", 8)),
                (
                    "latestRoundData()",
                    [1, answer, 1_767_399_000, 1_767_399_000, 1]
                        .map(|n| format!("{n:064x}"))
                        .concat(),
                ),
            ] {
                r.on_rpc(
                    node,
                    "eth_call",
                    json!([{ "to": proxy, "data": abi::call(sig, &[]), "gas": "0x989680" }, "0x12c"]),
                    &format!(r#"{{"jsonrpc":"2.0","id":1,"result":"0x{result}"}}"#),
                );
            }
        };
        let rules = rules_ref();
        feed(&rules.chainlink.eur_usd, 110_000_000, &mut r);
        feed(
            rules.eth().chainlink.as_deref().unwrap(),
            231_000_000_000,
            &mut r,
        );
        feed(
            rules.token(USDC).unwrap().chainlink.as_deref().unwrap(),
            88_000_000,
            &mut r,
        );

        let wallet = Wallet {
            address: W.into(),
            kind: WalletKind::Ordinary,
            label: "Test".into(),
        };
        let sync = SyncRecord {
            finished_at: chrono::Utc::now(),
            to_block: 300,
            to_time: 1_767_400_000,
            before_period_block: Some(200),
            coverage: vec![super::super::settings::Coverage {
                address: W.into(),
                from: 0,
                to: 300,
            }],
            next_time: None,
        };
        let mut f = Fetcher::new(
            Evidence::in_memory().unwrap(),
            Box::new(r),
            Some(EtherscanConfig {
                base_url: "https://es.test/api".into(),
                chain_id: 1,
                key: "K".into(),
            }),
            NodeConfig {
                name: "node".into(),
                url: node.into(),
            },
        )
        .without_pacing();
        let (online, _) = compute(
            &mut f,
            std::slice::from_ref(&wallet),
            std::slice::from_ref(&sync),
            "EUR",
            None,
            &mut |_, _, _| {},
        )
        .unwrap();
        assert_eq!(online.transactions, 2);
        let eth = online.rows.iter().find(|r| r.token == "ETH").unwrap();
        assert_eq!(
            (
                eth.opening.raw.as_str(),
                eth.inflows.raw.as_str(),
                eth.closing.raw.as_str()
            ),
            ("0", "1000", "1000")
        );
        assert_eq!(eth.tie, Tie::Ties);
        let usdc = online.rows.iter().find(|r| r.token == "USDC").unwrap();
        assert_eq!(usdc.closing.to_decimal_string(), "5");
        assert_eq!(usdc.tie, Tie::Ties);

        // The books: 1,000 wei of ETH from outside is dust at nil; 5 USDC is
        // an owner's contribution at 4.50, impaired under IFRS to 5 × 0.80
        // less 0.1% = 4.00 (3.996); remeasured to 4.00 under US GAAP.
        assert_eq!(online.book_error, None);
        let b = online.booked.as_ref().unwrap();
        assert_eq!(b.prices.missing, 0);
        // Both period-end prices agree with Chainlink.
        assert_eq!(b.checks.len(), 2);
        assert!(b.checks.iter().all(|c| c.passed && c.gap == Some(d0())));
        let p = super::super::settings::period();
        let ifrs = super::super::reports::statements(
            rules_ref(),
            b,
            dualbook_types::Basis::Ifrs,
            dualbook_types::Presenting::Functional,
            &p,
        )
        .unwrap();
        let us = super::super::reports::statements(
            rules_ref(),
            b,
            dualbook_types::Basis::UsGaap,
            dualbook_types::Presenting::Functional,
            &p,
        )
        .unwrap();
        let d = |s: &str| s.parse::<rust_decimal::Decimal>().unwrap();
        assert_eq!(ifrs.closing_equity, d("4.00"));
        assert_eq!(ifrs.net_income, d("-0.50"));
        assert_eq!(us.closing_equity, d("4.00"));
        let eq = &ifrs.statements[3];
        assert_eq!(eq.line("contributions").unwrap().amount, d("4.50"));
        assert_eq!(
            b.books
                .as_ref()
                .unwrap()
                .ifrs
                .dust
                .get("native")
                .map(|x| x.1),
            Some(1)
        );
        let bridge = super::super::reports::bridge(
            rules_ref(),
            b,
            dualbook_types::Presenting::Functional,
            &p,
        )
        .unwrap();
        assert_eq!(
            bridge.ifrs_equity
                + bridge
                    .items
                    .iter()
                    .map(|i| i.amount)
                    .sum::<rust_decimal::Decimal>(),
            bridge.us_gaap_equity
        );

        // The same books again, from the evidence file alone.
        let fetched = f.stats.fetched;
        let mut f = f.offline();
        let (offline, _) =
            compute(&mut f, &[wallet], &[sync], "EUR", None, &mut |_, _, _| {}).unwrap();
        assert_eq!(offline.rows, online.rows);
        assert_eq!(offline.book_error, None);
        let again = offline.booked.as_ref().unwrap();
        assert_eq!(
            again.books.as_ref().unwrap().ifrs.journals,
            b.books.as_ref().unwrap().ifrs.journals
        );
        assert_eq!(f.stats.fetched, fetched, "a rebuild never fetches");
    }

    fn d0() -> rust_decimal::Decimal {
        rust_decimal::Decimal::ZERO
    }

    fn rules_ref() -> &'static Rules {
        &RULES
    }

    #[test]
    fn outside_measures_the_gap() {
        let (lo, hi) = (BigInt::from(10), BigInt::from(20));
        assert_eq!(outside(&BigInt::from(15), &lo, &hi), None);
        assert_eq!(outside(&BigInt::from(7), &lo, &hi), Some(BigInt::from(3)));
        assert_eq!(outside(&BigInt::from(25), &lo, &hi), Some(BigInt::from(5)));
    }
}
