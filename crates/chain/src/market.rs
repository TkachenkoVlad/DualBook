//! Prices and exchange rates from public sources with no key: OKX's
//! one-minute candles for crypto, and the ECB's euro reference rates for
//! translation into a presentation currency. Every answer is kept in the
//! evidence file like a chain answer, so a rebuild never fetches.

use serde::Deserialize;
use serde_json::Value;

use crate::fetch::{FetchError, Fetcher, Judged, Result};

pub const OKX: &str = "okx";
pub const ECB: &str = "ecb";
pub const COINBASE: &str = "coinbase";
pub const BITSTAMP: &str = "bitstamp";

const OKX_CANDLES: &str = "https://www.okx.com/api/v5/market/history-candles?";
const ECB_EXR: &str = "https://data-api.ecb.europa.eu/service/data/EXR/";
const COINBASE_PRODUCTS: &str = "https://api.exchange.coinbase.com/products/";
const BITSTAMP_OHLC: &str = "https://www.bitstamp.net/api/v2/ohlc/";

/// One OKX one-minute candle. Prices stay text until the engine reads them
/// as exact decimals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candle {
    /// The minute it opens, in unix seconds.
    pub open: i64,
    pub close: String,
    /// Volume in the base currency; "0" for a minute with no trade, which OKX
    /// still returns, carrying the last close forward.
    pub volume: String,
}

impl Candle {
    pub fn traded(&self) -> bool {
        self.volume
            .trim_start_matches(['0', '.'])
            .chars()
            .any(|c| c != '0')
    }
}

#[derive(Deserialize)]
struct OkxEnvelope {
    code: String,
    #[serde(default)]
    msg: String,
    #[serde(default)]
    data: Vec<Vec<Value>>,
}

fn judge_okx(status: u16, body: &[u8]) -> Judged {
    match serde_json::from_slice::<OkxEnvelope>(body) {
        Err(_) => Judged::Retry(format!("HTTP {status}, not an OKX answer")),
        Ok(e) if e.code == "0" => Judged::Ok,
        // 50011: too many requests; 50001/50004: service busy or timed out.
        Ok(e) if matches!(e.code.as_str(), "50011" | "50001" | "50004" | "50013") => {
            Judged::Retry(format!("{} ({})", e.msg, e.code))
        }
        Ok(e) => Judged::Fail(format!("{} ({})", e.msg, e.code)),
    }
}

/// The minute candle that is the last to end at or before `t`: a candle's
/// timestamp is its open time, so it ends 60 seconds later.
pub fn last_minute_open(t: i64) -> i64 {
    (t - 60).div_euclid(60) * 60
}

/// Up to 100 one-minute candles of an OKX pair, newest first, the newest
/// being the last to end at or before `t` (unix seconds). Empty before the
/// pair was listed. The request is minute-aligned, so events in the same
/// minute share one saved answer.
pub fn okx_minutes(f: &mut Fetcher, pair: &str, t: i64) -> Result<Vec<Candle>> {
    let after_ms = (last_minute_open(t) + 60) * 1000;
    let request = format!("instId={pair}&bar=1m&after={after_ms}&limit=100");
    let body = f.public_get(OKX, OKX_CANDLES, &request, judge_okx)?;
    parse_candles(&body).map_err(|m| FetchError {
        message: format!("OKX {pair}: {m}"),
    })
}

pub fn parse_candles(body: &[u8]) -> std::result::Result<Vec<Candle>, String> {
    let env: OkxEnvelope =
        serde_json::from_slice(body).map_err(|e| format!("answer unreadable: {e}"))?;
    let text = |c: &[Value], i: usize| c.get(i).and_then(Value::as_str).map(str::to_string);
    env.data
        .iter()
        .map(|c| {
            let open_ms: i64 = text(c, 0)
                .and_then(|t| t.parse().ok())
                .ok_or("a candle without a time")?;
            Ok(Candle {
                open: open_ms / 1000,
                close: text(c, 4).ok_or("a candle without a close")?,
                volume: text(c, 5).unwrap_or_else(|| "0".into()),
            })
        })
        .collect()
}

fn judge_coinbase(status: u16, body: &[u8]) -> Judged {
    match status {
        200 if body.first() == Some(&b'[') => Judged::Ok,
        200 => Judged::Retry("not a Coinbase answer".into()),
        // An unknown pair: no retry helps.
        400 | 404 => Judged::Fail(format!(
            "HTTP {status}: {}",
            String::from_utf8_lossy(body)
                .chars()
                .take(120)
                .collect::<String>()
        )),
        _ => Judged::Retry(format!("HTTP {status}")),
    }
}

/// Up to 100 one-minute candles of a Coinbase pair (such as ETH-USD), newest
/// first, the newest being the last to end at or before `t`, as for OKX.
/// Coinbase's public candles need no key. Empty before the pair was listed.
pub fn coinbase_minutes(f: &mut Fetcher, pair: &str, t: i64) -> Result<Vec<Candle>> {
    let end = last_minute_open(t);
    let start = end - 99 * 60;
    // Coinbase takes unix seconds for the window, both ends included.
    let request = format!("{pair}/candles?granularity=60&start={start}&end={end}");
    let body = f.public_get(COINBASE, COINBASE_PRODUCTS, &request, judge_coinbase)?;
    parse_coinbase(&body).map_err(|m| FetchError {
        message: format!("Coinbase {pair}: {m}"),
    })
}

/// Coinbase's candles: [time, low, high, open, close, volume], numbers,
/// newest first. Prices are kept as the text the number prints as.
pub fn parse_coinbase(body: &[u8]) -> std::result::Result<Vec<Candle>, String> {
    let rows: Vec<Vec<Value>> =
        serde_json::from_slice(body).map_err(|e| format!("answer unreadable: {e}"))?;
    let mut out: Vec<Candle> = rows
        .iter()
        .map(|c| {
            let open = c
                .first()
                .and_then(Value::as_i64)
                .ok_or("a candle without a time")?;
            let num = |i: usize| c.get(i).filter(|v| v.is_number()).map(|v| v.to_string());
            Ok(Candle {
                open,
                close: num(4).ok_or("a candle without a close")?,
                volume: num(5).unwrap_or_else(|| "0".into()),
            })
        })
        .collect::<std::result::Result<_, String>>()?;
    out.sort_by_key(|c| std::cmp::Reverse(c.open));
    Ok(out)
}

fn judge_bitstamp(status: u16, body: &[u8]) -> Judged {
    match status {
        200 if body.starts_with(b"{\"data\"") => Judged::Ok,
        200 => Judged::Retry("not a Bitstamp answer".into()),
        // An unknown pair: no retry helps.
        400 | 404 => Judged::Fail(format!("HTTP {status}: no such pair")),
        _ => Judged::Retry(format!("HTTP {status}")),
    }
}

/// Up to 100 one-minute candles of a Bitstamp pair (written "USDC-USD"),
/// newest first, the newest being the last to end at or before `t`, as for
/// OKX. Bitstamp's public candles need no key; a minute with no trade
/// carries the last close forward with no volume.
pub fn bitstamp_minutes(f: &mut Fetcher, pair: &str, t: i64) -> Result<Vec<Candle>> {
    let end = last_minute_open(t);
    let start = end - 99 * 60;
    let market = pair.replace('-', "").to_ascii_lowercase();
    let request = format!("{market}/?step=60&limit=100&start={start}&end={end}");
    let body = f.public_get(BITSTAMP, BITSTAMP_OHLC, &request, judge_bitstamp)?;
    parse_bitstamp(&body).map_err(|m| FetchError {
        message: format!("Bitstamp {pair}: {m}"),
    })
}

/// Bitstamp's candles: {"data": {"ohlc": [{"timestamp", "close", "volume",
/// ...}]}}, text fields, oldest first.
pub fn parse_bitstamp(body: &[u8]) -> std::result::Result<Vec<Candle>, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("answer unreadable: {e}"))?;
    let rows = v
        .get("data")
        .and_then(|d| d.get("ohlc"))
        .and_then(Value::as_array)
        .ok_or("no candles in the answer")?;
    let text = |c: &Value, k: &str| c.get(k).and_then(Value::as_str).map(str::to_string);
    let mut out: Vec<Candle> = rows
        .iter()
        .map(|c| {
            let open = text(c, "timestamp")
                .and_then(|t| t.parse::<i64>().ok())
                .ok_or("a candle without a time")?;
            Ok(Candle {
                open,
                close: text(c, "close").ok_or("a candle without a close")?,
                volume: text(c, "volume").unwrap_or_else(|| "0".into()),
            })
        })
        .collect::<std::result::Result<_, String>>()?;
    out.sort_by_key(|c| std::cmp::Reverse(c.open));
    Ok(out)
}

fn judge_ecb(status: u16, body: &[u8]) -> Judged {
    // An empty body is the ECB's answer for a range with no fixing (a weekend).
    if status == 200 && (body.is_empty() || body.starts_with(b"KEY,")) {
        Judged::Ok
    } else {
        Judged::Fail(format!("HTTP {status}"))
    }
}

/// The ECB's daily reference rates of `currency` per euro (such as USD per
/// EUR), as (date, rate) text pairs, from `from` to `to` (YYYY-MM-DD, both
/// included). A range that is over can't change, so it is fetched once.
pub fn ecb_per_euro(
    f: &mut Fetcher,
    currency: &str,
    from: &str,
    to: &str,
) -> Result<Vec<(String, String)>> {
    let request =
        format!("D.{currency}.EUR.SP00.A?startPeriod={from}&endPeriod={to}&format=csvdata");
    let body = f.public_get(ECB, ECB_EXR, &request, judge_ecb)?;
    parse_ecb_csv(&body).map_err(|m| FetchError {
        message: format!("ECB {currency}: {m}"),
    })
}

/// Splits one CSV line, keeping commas inside quotes.
fn csv_fields(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}

pub fn parse_ecb_csv(body: &[u8]) -> std::result::Result<Vec<(String, String)>, String> {
    let text = std::str::from_utf8(body).map_err(|_| "not text".to_string())?;
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let Some(header) = lines.next() else {
        return Ok(Vec::new());
    };
    let header = csv_fields(header);
    let col = |name: &str| {
        header
            .iter()
            .position(|h| h == name)
            .ok_or(format!("no {name} column"))
    };
    let (date, value) = (col("TIME_PERIOD")?, col("OBS_VALUE")?);
    lines
        .map(|l| {
            let f = csv_fields(l);
            match (f.get(date), f.get(value)) {
                (Some(d), Some(v)) if !v.is_empty() => Ok((d.clone(), v.clone())),
                _ => Err(format!("a row without a date or rate: {l}")),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn bitstamp_candles_read_newest_first() {
        let body = br#"{"data": {"pair": "USDC/USD", "ohlc": [{"timestamp": "1678525200", "open": "0.92001", "high": "0.92001", "low": "0.91807", "close": "0.91923", "volume": "4534.47368"}, {"timestamp": "1678525260", "open": "0.91925", "high": "0.91925", "low": "0.91441", "close": "0.91441", "volume": "0.00000"}]}}"#;
        let c = super::parse_bitstamp(body).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].open, c[0].close.as_str()), (1678525260, "0.91441"));
        assert!(!c[0].traded());
        assert!(c[1].traded());
        assert!(super::parse_bitstamp(br#"{"code": "x"}"#).is_err());
    }

    #[test]
    fn coinbase_candles_read_newest_first() {
        let body = br#"[[1700908740, 2076.93, 2077.27, 2077.2, 2077.25, 5.88071553], [1700908800, 2077, 2078, 2077.25, 2077.5, 0]]"#;
        let c = super::parse_coinbase(body).unwrap();
        assert_eq!(c[0].open, 1700908800);
        assert_eq!(c[0].close, "2077.5");
        assert!(!c[0].traded());
        assert_eq!(c[1].close, "2077.25");
        assert!(c[1].traded());
        assert!(super::parse_coinbase(b"[]").unwrap().is_empty());
    }

    use super::*;
    use crate::fetch::{EtherscanConfig, NodeConfig};
    use crate::transport::Replay;
    use dualbook_evidence::{Evidence, Kind};

    fn fetcher(r: Replay) -> Fetcher {
        Fetcher::new(
            Evidence::in_memory().unwrap(),
            Box::new(r),
            None::<EtherscanConfig>,
            NodeConfig {
                name: "node".into(),
                url: "https://node.test".into(),
            },
        )
        .without_pacing()
    }

    #[test]
    fn the_candle_for_an_event_is_the_last_to_end_before_it() {
        // 12:00:30 -> the 11:59 candle ends at 12:00:00, at or before the event.
        let t = 1_702_641_630; // 2023-12-15 12:00:30 UTC
        assert_eq!(last_minute_open(t), 1_702_641_540);
        // Exactly 12:00:00 -> still the 11:59 candle.
        assert_eq!(last_minute_open(1_702_641_600), 1_702_641_540);
        // A day's end, 23:59:59 -> the 23:58 candle.
        assert_eq!(last_minute_open(1_767_225_599) % 86_400, 86_280);
    }

    #[test]
    fn candles_are_read_saved_once_and_reused_offline() {
        let mut r = Replay::default();
        r.on_get(
            "https://www.okx.com/api/v5/market/history-candles?instId=ETH-EUR&bar=1m&after=1702641600000&limit=100",
            r#"{"code":"0","data":[["1702641540000","2075","2075","2075","2075","0","0","0","1"],["1702641480000","2070","2080","2069","2074.5","0.31","643","643","1"]],"msg":""}"#,
        );
        let mut f = fetcher(r);
        let c = okx_minutes(&mut f, "ETH-EUR", 1_702_641_630).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].close, "2075");
        assert!(!c[0].traded());
        assert!(c[1].traded());
        let mut f = f.offline();
        let again = okx_minutes(&mut f, "ETH-EUR", 1_702_641_600).unwrap();
        assert_eq!(again, c);
        assert_eq!(f.evidence.find(Kind::Response, OKX, "").unwrap().len(), 1);
    }

    #[test]
    fn an_unknown_pair_is_an_error_and_not_saved() {
        let mut r = Replay::default();
        r.on_get(
            "https://www.okx.com/api/v5/market/history-candles?instId=NOPE-EUR&bar=1m&after=60000&limit=100",
            r#"{"code":"51001","data":[],"msg":"Instrument ID doesn't exist."}"#,
        );
        let mut f = fetcher(r);
        let e = okx_minutes(&mut f, "NOPE-EUR", 61).unwrap_err();
        assert!(e.message.contains("51001"), "{e}");
        assert_eq!(f.evidence.count().unwrap(), 0);
    }

    #[test]
    fn ecb_rates_read_from_csv_with_quoted_commas() {
        let csv = "KEY,FREQ,CURRENCY,TIME_PERIOD,OBS_VALUE,TITLE_COMPL\n\
                   EXR.D.USD.EUR.SP00.A,D,USD,2023-12-14,1.0919,\"ECB reference exchange rate, US dollar/Euro\"\n\
                   EXR.D.USD.EUR.SP00.A,D,USD,2023-12-15,1.0946,\"a, b\"\n";
        assert_eq!(
            parse_ecb_csv(csv.as_bytes()).unwrap(),
            vec![
                ("2023-12-14".to_string(), "1.0919".to_string()),
                ("2023-12-15".to_string(), "1.0946".to_string())
            ]
        );
        assert!(parse_ecb_csv(b"").unwrap().is_empty());
    }
}
