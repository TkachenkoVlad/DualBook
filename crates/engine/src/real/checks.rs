//! The price cross-check at reporting dates. Every exchange price behind a
//! period-end value is compared with Chainlink's feed, read at the reporting
//! date's block. Chainlink quotes in US dollars: for books in dollars that is
//! the token's USD feed itself; for books in euros, the USD feed divided by
//! the EUR/USD feed, both at the same block. A gap above the rules'
//! tolerance blocks the close until someone checks the price. The books
//! still use the exchange: Chainlink is an aggregate nobody trades at, so it
//! is a check, not a source (IFRS 13.77 / ASC 820-10-35-41C).

use dualbook_chain::{CallResult, FetchError, Fetcher, abi, node};
use num_bigint::BigInt;
use rust_decimal::Decimal;

use super::prices::to_decimal;
use super::rules::{Price, Rules};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PriceCheck {
    /// The reporting moment.
    pub t: i64,
    pub block: u64,
    /// The token with its own OKX market ("native" for ETH).
    pub token: String,
    /// The exchange's price of one token in the books currency, as the books
    /// use it.
    pub okx: Decimal,
    /// Chainlink's, in the books currency; `None` when a feed gave no answer.
    pub chainlink: Option<Decimal>,
    /// When the older of the two Chainlink feeds last updated (unix seconds).
    pub updated: Option<i64>,
    /// |exchange - Chainlink| / Chainlink before display rounding.
    pub gap: Option<Decimal>,
    pub passed: bool,
    /// Why Chainlink couldn't be read, such as an offline rebuild before the
    /// first sync with the cross-check: the books are still drawn up, and the
    /// price stays open until a sync reads it.
    pub error: Option<String>,
}

impl PriceCheck {
    pub fn unread(t: i64, token: &str, okx: Decimal, error: String) -> Self {
        Self {
            t,
            block: 0,
            token: token.to_string(),
            okx,
            chainlink: None,
            updated: None,
            gap: None,
            passed: false,
            error: Some(error),
        }
    }
}

/// The token with its own market behind `token`: itself when it has one,
/// otherwise the token it looks through to (WETH to ETH, an aToken to its
/// reserve, wstETH to stETH).
pub fn own_market_root<'a>(rules: &'a Rules, token: &str) -> Option<&'a str> {
    let mut rule = rules.token(token)?;
    for _ in 0..4 {
        match rule.price {
            Price::Okx => return Some(rule.address.as_str()),
            Price::LookThrough => rule = rules.token(rule.underlying.as_deref()?)?,
        }
    }
    None
}

/// A Chainlink feed's answer at a block, as a decimal, and when it was last
/// updated. `None` when the feed reverts or gives no positive answer.
fn feed(f: &mut Fetcher, proxy: &str, block: u64) -> Result<Option<(Decimal, i64)>, FetchError> {
    let Some(decimals) = node::uint_call(f, proxy, &abi::call("decimals()", &[]), block)? else {
        return Ok(None);
    };
    let data = match f.call_at(proxy, &abi::call("latestRoundData()", &[]), block)? {
        CallResult::Data(d) => d,
        CallResult::Reverted(_) => return Ok(None),
    };
    // (roundId, answer, startedAt, updatedAt, answeredInRound); the answer is
    // a signed number, so a word with its top bit set is negative.
    let w = abi::words(&data);
    if w.len() < 5 || w[1].as_bytes()[0] >= b'8' {
        return Ok(None);
    }
    let (Some(answer), Some(updated)) = (abi::int(w[1]), abi::u64_hex(w[3])) else {
        return Ok(None);
    };
    let decimals = u8::try_from(decimals).unwrap_or(u8::MAX);
    if answer <= BigInt::ZERO || decimals > 28 {
        return Ok(None);
    }
    Ok(Some((to_decimal(&answer, decimals)?, updated as i64)))
}

/// Compares one OKX price with Chainlink at `block`.
pub fn check(
    f: &mut Fetcher,
    rules: &Rules,
    token: &str,
    okx: Decimal,
    t: i64,
    block: u64,
) -> Result<PriceCheck, FetchError> {
    let mut error = None;
    let mut read = |proxy: &str, max_hours: u16| -> Result<_, FetchError> {
        let value = feed(f, proxy, block)?;
        if let Some((_, updated)) = value
            && (updated <= 0 || updated > t || t - updated > i64::from(max_hours) * 3600)
        {
            error = Some(format!(
                "Chainlink feed {proxy} has an invalid or stale update at {updated} for cut-off {t} (maximum age {max_hours} hours)"
            ));
        }
        Ok(value)
    };
    let rule = rules.token(token);
    let mut usd = match rule.and_then(|r| r.chainlink.as_deref()) {
        Some(proxy) => read(proxy, rules.chainlink.crypto_max_age_hours)?,
        None => None,
    };
    // A second feed to reach USD (WBTC / BTC times BTC / USD).
    if let (Some((u, ut)), Some(via)) = (usd, rule.and_then(|r| r.chainlink_via.as_deref())) {
        usd = read(via, rules.chainlink.crypto_max_age_hours)?.map(|(v, vt)| (u * v, ut.min(vt)));
    }
    let (chainlink, updated) = match super::currency::books().as_str() {
        "USD" => (usd.map(|(u, _)| u), usd.map(|(_, ut)| ut)),
        "EUR" => {
            let eur_usd = match usd {
                Some(_) => read(&rules.chainlink.eur_usd, rules.chainlink.fx_max_age_hours)?,
                None => None,
            };
            match (usd, eur_usd) {
                (Some((u, ut)), Some((e, et))) if !e.is_zero() => (Some(u / e), Some(ut.min(et))),
                _ => (None, None),
            }
        }
        // No Chainlink feed for other books currencies.
        _ => (None, None),
    };
    let gap = chainlink
        .filter(|c| !c.is_zero())
        .map(|c| (okx - c).abs() / c);
    let passed =
        error.is_none() && gap.is_some_and(|g| g <= rules.measurement.cross_check_tolerance);
    Ok(PriceCheck {
        t,
        block,
        token: token.to_string(),
        okx,
        chainlink: chainlink.map(|c| c.round_dp(6)),
        updated,
        gap,
        passed,
        error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::real::rules::{NATIVE, RULES};
    use dualbook_chain::fetch::NodeConfig;
    use dualbook_chain::transport::Replay;
    use dualbook_evidence::Evidence;

    const ETH_USD: &str = "0x5f4ec3df9cbd43714fe2740f5e3616155c5b8419";

    #[test]
    fn look_through_tokens_are_checked_through_their_market() {
        let r = &*RULES;
        let weth = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2";
        let aweth = "0x4d5f47fa6a74757f35c14fd3a6ef8e3c9bc514e8";
        let wsteth = "0x7f39c581f595b53c5cb19bd0b3f8da6c935e2ca0";
        let steth = "0xae7ab96520de3a18e5e111b5eaab095312d7fe84";
        assert_eq!(own_market_root(r, weth), Some(NATIVE));
        assert_eq!(own_market_root(r, aweth), Some(NATIVE));
        assert_eq!(own_market_root(r, wsteth), Some(steth));
        assert_eq!(own_market_root(r, NATIVE), Some(NATIVE));
    }

    fn word(n: u128) -> String {
        format!("{n:064x}")
    }

    /// Answers `decimals()` and `latestRoundData()` for a feed at block 0x64.
    fn feed_answers(r: &mut Replay, proxy: &str, answer: u128, updated: u128) {
        let mut on = |sig: &str, result: String| {
            r.on_rpc(
                "https://node.test",
                "eth_call",
                serde_json::json!([{ "to": proxy, "data": abi::call(sig, &[]), "gas": "0x989680" }, "0x64"]),
                &format!(r#"{{"jsonrpc":"2.0","id":1,"result":"0x{result}"}}"#),
            );
        };
        on("decimals()", word(8));
        on(
            "latestRoundData()",
            [1, answer, updated, updated, 1].map(word).concat(),
        );
    }

    fn fetcher(r: Replay) -> Fetcher {
        Fetcher::new(
            Evidence::in_memory().unwrap(),
            Box::new(r),
            None,
            NodeConfig {
                name: "node".into(),
                url: "https://node.test".into(),
            },
        )
        .without_pacing()
    }

    #[test]
    fn okx_and_chainlink_are_compared_in_euros() {
        let rules = &*RULES;
        let mut r = Replay::default();
        // ETH at USD 3,300 and EUR/USD 1.10: EUR 3,000.
        feed_answers(&mut r, ETH_USD, 330_000_000_000, 1_000);
        feed_answers(&mut r, &rules.chainlink.eur_usd, 110_000_000, 900);
        let mut f = fetcher(r);
        let ok = check(&mut f, rules, NATIVE, Decimal::from(3030), 2_000, 100).unwrap();
        assert_eq!(ok.chainlink, Some(Decimal::from(3000)));
        assert_eq!(ok.gap, Some("0.01".parse().unwrap()));
        assert_eq!(ok.updated, Some(900));
        assert!(ok.passed);
        let bad = check(&mut f, rules, NATIVE, Decimal::from(3090), 2_000, 100).unwrap();
        assert_eq!(bad.gap, Some("0.03".parse().unwrap()));
        assert!(!bad.passed);
    }

    #[test]
    fn tolerance_uses_unrounded_prices_and_each_feed_must_be_fresh() {
        let t = 500_000;
        let run = |usd, eur, exchange: &str| {
            let mut r = Replay::default();
            feed_answers(&mut r, ETH_USD, 100_000_000_000, usd);
            feed_answers(&mut r, &RULES.chainlink.eur_usd, 100_000_000, eur);
            check(
                &mut fetcher(r),
                &RULES,
                NATIVE,
                exchange.parse().unwrap(),
                t,
                100,
            )
            .unwrap()
        };
        assert!(run(500_000, 500_000, "1020").passed);
        assert!(!run(500_000, 500_000, "1020.04").passed);
        assert!(run(500_000, 240_800, "1000").passed);
        for (usd, eur) in [
            (400_000, 500_000),
            (500_000, 100_000),
            (500_001, 499_999),
            (0, 500_000),
        ] {
            let c = run(usd, eur, "1000");
            assert!(!c.passed && c.error.is_some());
        }
    }

    #[test]
    fn wbtc_is_checked_through_its_peg_and_bitcoin() {
        let rules = &*RULES;
        let wbtc = "0x2260fac5e5542a773aa44fbcfedf7c193bc2c599";
        let rule = rules.token(wbtc).unwrap();
        let mut r = Replay::default();
        // WBTC / BTC 1.002, BTC / USD 66,000, EUR / USD 1.10: EUR 60,120.
        feed_answers(
            &mut r,
            rule.chainlink.as_deref().unwrap(),
            100_200_000,
            1_000,
        );
        feed_answers(
            &mut r,
            rule.chainlink_via.as_deref().unwrap(),
            6_600_000_000_000,
            950,
        );
        feed_answers(&mut r, &rules.chainlink.eur_usd, 110_000_000, 900);
        let mut f = fetcher(r);
        let ok = check(&mut f, rules, wbtc, Decimal::from(60_000), 2_000, 100).unwrap();
        assert_eq!(ok.chainlink, Some(Decimal::from(60_120)));
        assert_eq!(ok.gap, Some(Decimal::from(120) / Decimal::from(60_120)));
        assert_eq!(ok.updated, Some(900));
        assert!(ok.passed);
        // Off its peg by 5%: the check fails, so the close waits.
        let mut r = Replay::default();
        feed_answers(
            &mut r,
            rule.chainlink.as_deref().unwrap(),
            95_000_000,
            1_000,
        );
        feed_answers(
            &mut r,
            rule.chainlink_via.as_deref().unwrap(),
            6_600_000_000_000,
            950,
        );
        feed_answers(&mut r, &rules.chainlink.eur_usd, 110_000_000, 900);
        let mut f = fetcher(r);
        let bad = check(&mut f, rules, wbtc, Decimal::from(60_000), 2_000, 100).unwrap();
        assert!(!bad.passed);
    }
}
