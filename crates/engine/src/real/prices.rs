//! Fair values in the functional currency (EUR) and the rates to translate
//! them into the presentation currency.
//!
//! - A token with its own market: the close of OKX's one-minute candle that is
//!   the last to end at or before the moment (the Lite version's reference
//!   list), converted through a second pair where the rules say so (stETH
//!   through STETH-USDT and USDT-EUR). OKX returns a candle even for a minute
//!   with no trade, so staleness is read from volume: the minutes since the
//!   last candle that traded.
//! - Look-through (WETH, wstETH, Aave tokens): the underlying's price, times
//!   the token's own rate where it has one (wstETH's `stEthPerToken`), read
//!   at the block. Level 2.
//! - ECB reference rates for the presentation currency, the last published on
//!   or before each date.
//!
//! Every answer comes through the fetcher, so prices are evidence like chain
//! data, and a rebuild never fetches.

use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, Days, NaiveDate};
use dualbook_chain::market::{self, last_minute_open};
use dualbook_chain::{FetchError, Fetcher, abi, node};
use num_bigint::BigInt;
use rust_decimal::Decimal;

use super::rules::{Leg, Price, Rules, legs_text};

/// A fair value per whole token, in the books currency.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quote {
    pub price: Decimal,
    /// The fair-value level: 1 for an OKX pair that traded recently, 2 for a
    /// stale quote or a look-through price.
    pub level: u8,
    /// Minutes since the last trade in the candles used; `None` when none of
    /// the 100 minutes OKX returned traded.
    pub stale_minutes: Option<i64>,
    /// In words, such as "OKX ETH-EUR" or "look-through to stETH".
    pub source: String,
}

fn fetch_err(message: impl Into<String>) -> FetchError {
    FetchError {
        message: message.into(),
    }
}

/// A whole-token amount from base units, exactly.
pub fn to_decimal(units: &BigInt, decimals: u8) -> Result<Decimal, FetchError> {
    let n = i128::try_from(units)
        .map_err(|_| fetch_err(format!("{units} units are too many to value")))?;
    Decimal::try_from_i128_with_scale(n, decimals as u32)
        .map_err(|_| fetch_err(format!("{units} units are too many to value")))
}

#[derive(Clone, Debug)]
struct LegPrice {
    close: Decimal,
    stale: Option<i64>,
}

/// Looks up fair values, each fetched once and remembered.
pub struct Pricer<'a> {
    rules: &'a Rules,
    /// The books currency the prices are in.
    books: String,
    legs: HashMap<(String, i64), Option<LegPrice>>,
    rates: HashMap<(String, u64), Decimal>,
    pub quotes: HashMap<(String, i64), Option<Quote>>,
}

impl<'a> Pricer<'a> {
    /// Prices in the books currency in force.
    pub fn new(rules: &'a Rules) -> Self {
        Self::in_currency(rules, &super::currency::books())
    }

    pub fn in_currency(rules: &'a Rules, books: &str) -> Self {
        Self {
            rules,
            books: books.to_string(),
            legs: HashMap::new(),
            rates: HashMap::new(),
            quotes: HashMap::new(),
        }
    }

    fn leg(&mut self, f: &mut Fetcher, leg: &Leg, t: i64) -> Result<Option<LegPrice>, FetchError> {
        let minute = last_minute_open(t);
        let key = format!("{}:{}", leg.exchange, leg.pair);
        if let Some(l) = self.legs.get(&(key.clone(), minute)) {
            return Ok(l.clone());
        }
        let pair = leg.pair.as_str();
        let candles = match leg.exchange.as_str() {
            "okx" => market::okx_minutes(f, pair, t)?,
            "coinbase" => market::coinbase_minutes(f, pair, t)?,
            "bitstamp" => market::bitstamp_minutes(f, pair, t)?,
            other => {
                return Err(fetch_err(format!(
                    "{other} isn't an exchange the price list reads"
                )));
            }
        };
        let venue = leg.venue();
        let leg_price = match candles.first() {
            None => None,
            Some(c) => {
                let close: Decimal = c.close.parse().map_err(|_| {
                    fetch_err(format!("{venue} {pair}: unreadable close {}", c.close))
                })?;
                let stale = candles
                    .iter()
                    .find(|c| c.traded())
                    .map(|c| (minute - c.open) / 60);
                Some(LegPrice { close, stale })
            }
        };
        self.legs.insert((key, minute), leg_price.clone());
        Ok(leg_price)
    }

    fn rate(
        &mut self,
        f: &mut Fetcher,
        token: &str,
        call: &str,
        block: u64,
    ) -> Result<Decimal, FetchError> {
        if let Some(r) = self.rates.get(&(token.to_string(), block)) {
            return Ok(*r);
        }
        let n = node::uint_call(f, token, &abi::call(call, &[]), block)?.ok_or_else(|| {
            fetch_err(format!("{call} on {token} at block {block} didn't answer"))
        })?;
        let r = to_decimal(&BigInt::from(n), 18)?;
        self.rates.insert((token.to_string(), block), r);
        Ok(r)
    }

    /// The fair value of one whole `token` (a rules address, or "native") at
    /// unix time `t`. `block` gives the block for look-through rates; it is
    /// asked for only when needed. `None` when there is no price, such as
    /// before a pair was listed.
    pub fn quote(
        &mut self,
        f: &mut Fetcher,
        token: &str,
        t: i64,
        block: &mut dyn FnMut(&mut Fetcher) -> Result<u64, FetchError>,
    ) -> Result<Option<Quote>, FetchError> {
        if let Some(q) = self.quotes.get(&(token.to_string(), t)) {
            return Ok(q.clone());
        }
        let rules = self.rules;
        let rule = rules
            .token(token)
            .ok_or_else(|| fetch_err(format!("{token} has no price rule")))?;
        let stale_after = rules.measurement.stale_after_minutes as i64;
        let fresh = |s: Option<i64>| s.is_some_and(|m| m <= stale_after);
        let q = match rule.price {
            Price::Okx => {
                let Some((legs, level_2)) = rule.legs(&self.books) else {
                    // No market for this token in the books currency.
                    self.quotes.insert((token.to_string(), t), None);
                    return Ok(None);
                };
                // Another asset's market (WBTC at Bitcoin's), or a market the
                // company doesn't trade in this currency: never Level 1.
                let similar = rule.market_of.clone();
                let only_2 = similar.is_some() || level_2.is_some();
                let mut price = Decimal::ONE;
                let mut all_fresh = true;
                let mut stale: Option<i64> = Some(0);
                for leg in &legs {
                    let Some(l) = self.leg(f, leg, t)? else {
                        self.quotes.insert((token.to_string(), t), None);
                        return Ok(None);
                    };
                    if leg.inverse {
                        if l.close.is_zero() {
                            self.quotes.insert((token.to_string(), t), None);
                            return Ok(None);
                        }
                        price /= l.close;
                    } else {
                        price *= l.close;
                    }
                    all_fresh &= fresh(l.stale);
                    stale = match (stale, l.stale) {
                        (Some(x), Some(y)) => Some(x.max(y)),
                        _ => None,
                    };
                }
                let text = legs_text(&legs);
                Some(Quote {
                    price,
                    level: if all_fresh && !only_2 { 1 } else { 2 },
                    stale_minutes: stale,
                    source: match &similar {
                        Some(m) => format!("{text} ({m}'s market)"),
                        None => text,
                    },
                })
            }
            Price::LookThrough => {
                let under = rule.underlying.clone().unwrap_or_default();
                match self.quote(f, &under, t, block)? {
                    None => None,
                    Some(u) => {
                        let factor = match &rule.rate {
                            Some(call) => {
                                let b = block(f)?;
                                self.rate(f, &rule.address, call, b)?
                            }
                            None => Decimal::ONE,
                        };
                        let under_symbol = rules
                            .token(&under)
                            .map(|t| t.symbol.clone())
                            .unwrap_or(under);
                        Some(Quote {
                            price: u.price * factor,
                            level: 2,
                            stale_minutes: u.stale_minutes,
                            source: format!("look-through to {under_symbol}"),
                        })
                    }
                }
            }
        };
        self.quotes.insert((token.to_string(), t), q.clone());
        Ok(q)
    }
}

/// Daily rates of the presentation currency per unit of the books currency,
/// from the ECB's euro reference rates: as published when the books are in
/// euros, otherwise crossed through the euro (GBP per USD is GBP per EUR
/// divided by USD per EUR).
#[derive(Clone, Debug, Default)]
pub struct Rates {
    pub currency: String,
    /// The books currency the rates translate from.
    pub from: String,
    by_day: BTreeMap<NaiveDate, Decimal>,
}

impl Rates {
    /// The identity, for books shown in their own currency.
    pub fn identity(currency: &str) -> Self {
        Self {
            currency: currency.into(),
            from: currency.into(),
            by_day: BTreeMap::new(),
        }
    }

    /// The identity for euro books.
    pub fn euro() -> Self {
        Self::identity("EUR")
    }

    /// Rates set by day, for tests.
    #[cfg(test)]
    pub(crate) fn by_day(currency: &str, from: &str, by_day: BTreeMap<NaiveDate, Decimal>) -> Self {
        Self {
            currency: currency.into(),
            from: from.into(),
            by_day,
        }
    }

    /// The last rate published on or before `day`.
    pub fn on(&self, day: NaiveDate) -> Option<Decimal> {
        if self.currency == self.from {
            return Some(Decimal::ONE);
        }
        self.by_day.range(..=day).next_back().map(|(_, r)| *r)
    }

    /// The day of the rate used for `day`.
    pub fn fixing_for(&self, day: NaiveDate) -> Option<NaiveDate> {
        self.by_day.range(..=day).next_back().map(|(d, _)| *d)
    }

    /// Reads the ECB's rates per euro of `currency` from `from` to `to`, one
    /// request per calendar year, so each finished year is a request that
    /// can't change.
    fn per_euro(
        f: &mut Fetcher,
        currency: &str,
        from: NaiveDate,
        to: NaiveDate,
    ) -> Result<BTreeMap<NaiveDate, Decimal>, FetchError> {
        let mut by_day = BTreeMap::new();
        // Start a week early, so the first day has a rate from before it.
        let mut start = from - Days::new(7);
        while start <= to {
            let year_end = NaiveDate::from_ymd_opt(start.year(), 12, 31).expect("valid date");
            let end = year_end.min(to);
            for (d, r) in market::ecb_per_euro(f, currency, &start.to_string(), &end.to_string())? {
                let day: NaiveDate = d
                    .parse()
                    .map_err(|_| fetch_err(format!("ECB: unreadable date {d}")))?;
                let rate: Decimal = r
                    .parse()
                    .map_err(|_| fetch_err(format!("ECB: unreadable rate {r}")))?;
                by_day.insert(day, rate);
            }
            start = year_end + Days::new(1);
        }
        Ok(by_day)
    }

    /// The rates from the books currency `books` into `currency`, from `from`
    /// to `to`.
    pub fn fetch(
        f: &mut Fetcher,
        books: &str,
        currency: &str,
        from: NaiveDate,
        to: NaiveDate,
    ) -> Result<Self, FetchError> {
        let by_day = if books == currency {
            BTreeMap::new()
        } else if books == "EUR" {
            Self::per_euro(f, currency, from, to)?
        } else {
            let base = Self::per_euro(f, books, from, to)?;
            let quote = if currency == "EUR" {
                None
            } else {
                Some(Self::per_euro(f, currency, from, to)?)
            };
            cross(&base, quote.as_ref())
        };
        Ok(Self {
            currency: currency.to_string(),
            from: books.to_string(),
            by_day,
        })
    }
}

/// Rates from a currency whose ECB rates per euro are `base` into one whose
/// are `quote` (`None`: into the euro itself), for each day both published.
fn cross(
    base: &BTreeMap<NaiveDate, Decimal>,
    quote: Option<&BTreeMap<NaiveDate, Decimal>>,
) -> BTreeMap<NaiveDate, Decimal> {
    base.iter()
        .filter(|(_, b)| !b.is_zero())
        .filter_map(|(d, b)| {
            let q = match quote {
                None => Decimal::ONE,
                Some(q) => *q.get(d)?,
            };
            Some((*d, q / b))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::real::rules::RULES;
    use dualbook_chain::transport::Replay;
    use dualbook_chain::{EtherscanConfig, NodeConfig};
    use dualbook_evidence::Evidence;

    fn candles(rows: &[(i64, &str, &str)]) -> String {
        let data: Vec<String> = rows
            .iter()
            .map(|(open, close, vol)| {
                format!(
                    r#"["{}","{close}","{close}","{close}","{close}","{vol}","0","0","1"]"#,
                    open * 1000
                )
            })
            .collect();
        format!(r#"{{"code":"0","data":[{}],"msg":""}}"#, data.join(","))
    }

    #[test]
    fn own_market_converted_and_look_through_prices() {
        let t = 1_767_225_599; // 31 Dec 2025 23:59:59
        let m = last_minute_open(t); // the 23:58 candle
        let url = |pair: &str| {
            format!(
                "https://www.okx.com/api/v5/market/history-candles?instId={pair}&bar=1m&after={}&limit=100",
                (m + 60) * 1000
            )
        };
        let mut r = Replay::default();
        // ETH-EUR last traded 2 minutes before.
        r.on_get(
            &url("ETH-EUR"),
            &candles(&[
                (m, "2500", "0"),
                (m - 60, "2500", "0"),
                (m - 120, "2500", "0.4"),
            ]),
        );
        r.on_get(&url("STETH-USDT"), &candles(&[(m, "2900", "1")]));
        // USDT-EUR: no trade in the window.
        r.on_get(&url("USDT-EUR"), &candles(&[(m, "0.85", "0")]));
        let mut f = Fetcher::new(
            Evidence::in_memory().unwrap(),
            Box::new(r),
            None::<EtherscanConfig>,
            NodeConfig {
                name: "node".into(),
                url: "https://node.test".into(),
            },
        )
        .without_pacing();
        let mut p = Pricer::new(&RULES);
        let mut no_block =
            |_: &mut Fetcher| -> Result<u64, FetchError> { panic!("no block needed") };
        let eth = p
            .quote(&mut f, "native", t, &mut no_block)
            .unwrap()
            .unwrap();
        assert_eq!(eth.price, Decimal::from(2500));
        assert_eq!((eth.level, eth.stale_minutes), (1, Some(2)));
        let weth = p
            .quote(
                &mut f,
                "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2",
                t,
                &mut no_block,
            )
            .unwrap()
            .unwrap();
        assert_eq!((weth.price, weth.level), (Decimal::from(2500), 2));
        let steth = p
            .quote(
                &mut f,
                "0xae7ab96520de3a18e5e111b5eaab095312d7fe84",
                t,
                &mut no_block,
            )
            .unwrap()
            .unwrap();
        assert_eq!(steth.price, "2465.00".parse::<Decimal>().unwrap());
        assert_eq!((steth.level, steth.stale_minutes), (2, None));
    }

    #[test]
    fn dollar_books_are_priced_from_coinbase() {
        let t = 1_767_225_599; // 31 Dec 2025 23:59:59
        let m = last_minute_open(t);
        let coinbase = |pair: &str| {
            format!(
                "https://api.exchange.coinbase.com/products/{pair}/candles?granularity=60&start={}&end={m}",
                m - 99 * 60
            )
        };
        let okx = |pair: &str| {
            format!(
                "https://www.okx.com/api/v5/market/history-candles?instId={pair}&bar=1m&after={}&limit=100",
                (m + 60) * 1000
            )
        };
        let bitstamp = |market: &str| {
            format!(
                "https://www.bitstamp.net/api/v2/ohlc/{market}/?step=60&limit=100&start={}&end={m}",
                m - 99 * 60
            )
        };
        let mut r = Replay::default();
        r.on_get(
            &coinbase("ETH-USD"),
            &format!("[[{m}, 2899, 2901, 2900, 2900.5, 3.2]]"),
        );
        r.on_get(
            &coinbase("USDT-USD"),
            &format!("[[{m}, 1.0001, 1.0002, 1.0001, 1.0002, 50000]]"),
        );
        // USDC's own dollar market: the last minute had no trade, the one
        // 40 minutes before did.
        r.on_get(
            &bitstamp("usdcusd"),
            &format!(
                r#"{{"data": {{"pair": "USDC/USD", "ohlc": [{{"timestamp": "{}", "close": "0.99960", "volume": "1500.0"}}, {{"timestamp": "{m}", "close": "0.99970", "volume": "0.00000"}}]}}}}"#,
                m - 40 * 60
            ),
        );
        r.on_get(&okx("STETH-USDT"), &candles(&[(m, "2890", "1")]));
        let mut f = Fetcher::new(
            Evidence::in_memory().unwrap(),
            Box::new(r),
            None::<EtherscanConfig>,
            NodeConfig {
                name: "node".into(),
                url: "https://node.test".into(),
            },
        )
        .without_pacing();
        let mut p = Pricer::in_currency(&RULES, "USD");
        let mut no_block =
            |_: &mut Fetcher| -> Result<u64, FetchError> { panic!("no block needed") };
        let mut q = |token: &str| p.quote(&mut f, token, t, &mut no_block).unwrap().unwrap();
        let eth = q("native");
        assert_eq!((eth.price, eth.level), ("2900.5".parse().unwrap(), 1));
        assert_eq!(eth.source, "Coinbase ETH-USD");
        // USDC: its own rate to the dollar on Bitstamp, not one for one;
        // a trade 40 minutes before: Level 1.
        let usdc = q("0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48");
        assert_eq!(usdc.price, "0.99970".parse::<Decimal>().unwrap());
        assert_eq!((usdc.level, usdc.stale_minutes), (1, Some(40)));
        assert_eq!(usdc.source, "Bitstamp USDC-USD");
        // stETH: OKX's own market at Coinbase's USDT-USD, always Level 2.
        let steth = q("0xae7ab96520de3a18e5e111b5eaab095312d7fe84");
        assert_eq!(steth.price, "2890.578".parse::<Decimal>().unwrap());
        assert_eq!(steth.level, 2);
        assert_eq!(steth.source, "OKX STETH-USDT × Coinbase USDT-USD");
    }

    #[test]
    fn dollar_costs_of_disposal_follow_each_trade() {
        let fee = |token: &str| -> Vec<Decimal> {
            let (legs, _) = RULES.token(token).unwrap().legs("USD").unwrap();
            legs.iter().map(|l| RULES.trade_fee(l)).collect()
        };
        let cb = RULES.measurement.coinbase_disposal_cost;
        assert_eq!(fee("native"), vec![cb]);
        // USDC sold on Bitstamp's USDC/USD: its stablecoin fee, 0.080%.
        assert_eq!(
            fee("0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48"),
            vec!["0.0008".parse::<Decimal>().unwrap()]
        );
        // stETH: OKX's fee, then a dollar pair.
        assert_eq!(
            fee("0xae7ab96520de3a18e5e111b5eaab095312d7fe84"),
            vec![RULES.measurement.disposal_cost, Decimal::ZERO]
        );
        // Every token with its own market has a dollar market.
        for t in RULES.tokens().filter(|t| t.price == Price::Okx) {
            assert!(t.legs("USD").is_some(), "{} has no USD market", t.symbol);
        }
    }

    #[test]
    fn dollar_books_translate_through_the_euro() {
        let d = |s: &str| s.parse::<NaiveDate>().unwrap();
        let mut usd = BTreeMap::new();
        usd.insert(d("2025-12-31"), "1.25".parse::<Decimal>().unwrap());
        let mut gbp = BTreeMap::new();
        gbp.insert(d("2025-12-31"), "0.85".parse::<Decimal>().unwrap());
        // GBP per USD = GBP per EUR / USD per EUR.
        let r = Rates {
            currency: "GBP".into(),
            from: "USD".into(),
            by_day: cross(&usd, Some(&gbp)),
        };
        assert_eq!(r.on(d("2026-01-02")), Some("0.68".parse().unwrap()));
        // EUR per USD = 1 / USD per EUR.
        let r = Rates {
            currency: "EUR".into(),
            from: "USD".into(),
            by_day: cross(&usd, None),
        };
        assert_eq!(r.on(d("2026-01-02")), Some("0.8".parse().unwrap()));
        assert_eq!(
            Rates::identity("USD").on(d("2026-01-02")),
            Some(Decimal::ONE)
        );
    }

    #[test]
    fn wrapped_bitcoin_takes_bitcoins_price_at_level_2() {
        let t = 1_767_225_599;
        let m = last_minute_open(t);
        let url = format!(
            "https://www.okx.com/api/v5/market/history-candles?instId=BTC-EUR&bar=1m&after={}&limit=100",
            (m + 60) * 1000
        );
        let mut r = Replay::default();
        // BTC-EUR traded in the last minute: Level 1 for Bitcoin itself.
        r.on_get(&url, &candles(&[(m, "80000", "0.5")]));
        let mut f = Fetcher::new(
            Evidence::in_memory().unwrap(),
            Box::new(r),
            None::<EtherscanConfig>,
            NodeConfig {
                name: "node".into(),
                url: "https://node.test".into(),
            },
        )
        .without_pacing();
        let mut p = Pricer::new(&RULES);
        let mut no_block =
            |_: &mut Fetcher| -> Result<u64, FetchError> { panic!("no block needed") };
        for token in [
            "0x2260fac5e5542a773aa44fbcfedf7c193bc2c599",
            "0xcbb7c0000ab88b473b1f5afd9ef808440eed33bf",
        ] {
            let q = p.quote(&mut f, token, t, &mut no_block).unwrap().unwrap();
            assert_eq!((q.price, q.level), (Decimal::from(80000), 2));
            assert_eq!(q.source, "OKX BTC-EUR (Bitcoin's market)");
        }
    }

    #[test]
    fn units_become_exact_decimals() {
        assert_eq!(
            to_decimal(&BigInt::from(1_500_000u64), 6).unwrap(),
            "1.5".parse::<Decimal>().unwrap()
        );
        assert_eq!(
            to_decimal(&BigInt::from(1u64), 18).unwrap().to_string(),
            "0.000000000000000001"
        );
    }

    #[test]
    fn rates_carry_the_last_fixing_forward() {
        let mut r = Rates {
            currency: "USD".into(),
            from: "EUR".into(),
            by_day: BTreeMap::new(),
        };
        let d = |s: &str| s.parse::<NaiveDate>().unwrap();
        r.by_day.insert(d("2025-12-31"), "1.04".parse().unwrap());
        assert_eq!(r.on(d("2026-01-01")), Some("1.04".parse().unwrap()));
        assert_eq!(r.on(d("2025-12-30")), None);
        assert_eq!(Rates::euro().on(d("2025-12-30")), Some(Decimal::ONE));
    }
}
