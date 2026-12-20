//! Fetching through the evidence file. A request whose answer can't change
//! (a list up to a finalized block, a balance at a past block) is looked up in
//! the evidence file first and fetched only if it was never fetched before;
//! the answer is saved byte for byte as received, and only once it is known to
//! be a real answer, never an error or a rate-limit refusal. Keys are never
//! part of the saved request.

use std::collections::HashMap;
use std::thread::sleep;
use std::time::{Duration, Instant};

use dualbook_evidence::{Evidence, Kind};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::transport::Transport;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchError {
    pub message: String,
}

impl FetchError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FetchError {}

impl From<dualbook_evidence::Error> for FetchError {
    fn from(e: dualbook_evidence::Error) -> Self {
        FetchError::new(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, FetchError>;

/// Where history lists come from: Etherscan API V2 with the user's key.
#[derive(Clone)]
pub struct EtherscanConfig {
    pub base_url: String,
    pub chain_id: u64,
    pub key: String,
}

impl EtherscanConfig {
    pub fn mainnet(key: String) -> Self {
        Self {
            base_url: "https://api.etherscan.io/v2/api".into(),
            chain_id: 1,
            key,
        }
    }
}

/// Where state at past blocks comes from: an archive node.
#[derive(Clone)]
pub struct NodeConfig {
    /// The name saved with each answer, such as "drpc".
    pub name: String,
    pub url: String,
}

impl NodeConfig {
    /// dRPC's public Ethereum node: archive data with no key.
    pub fn drpc_public() -> Self {
        Self {
            name: "drpc".into(),
            url: "https://eth.drpc.org".into(),
        }
    }
}

pub const ETHERSCAN: &str = "etherscan";

/// The answer to a contract call at a past block: its return data, or the
/// fact that it reverted (a scam token's `balanceOf` often does). Both are
/// facts worth keeping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallResult {
    Data(String),
    Reverted(String),
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    /// Answers fetched from the network and saved.
    pub fetched: u64,
    /// Answers read back from the evidence file instead of fetched again.
    pub reused: u64,
}

/// What a sync is waiting for, while a source asks it to slow down: shown on
/// the setup screen so a long wait doesn't look like a stall. One sync runs at
/// a time, so one note is enough.
pub static WAITING: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn set_waiting(note: Option<String>) {
    if let Ok(mut w) = WAITING.lock() {
        *w = note;
    }
}

/// The current wait, if any.
pub fn waiting() -> Option<String> {
    WAITING.lock().ok().and_then(|w| w.clone())
}

pub struct Fetcher {
    pub evidence: Evidence,
    transport: Box<dyn Transport>,
    etherscan: Option<EtherscanConfig>,
    node: NodeConfig,
    pace: HashMap<&'static str, (Duration, Option<Instant>)>,
    /// Each lane's usual gap, which a slowed lane eases back to.
    base: HashMap<&'static str, Duration>,
    retries: u32,
    offline: bool,
    pub stats: Stats,
}

#[derive(Deserialize)]
struct Envelope {
    status: String,
    message: String,
    result: Value,
}

#[derive(Deserialize)]
struct RpcEnvelope {
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<RpcError>,
}

#[derive(Deserialize)]
struct RpcError {
    code: i64,
    message: String,
}

/// Whether a public source's answer is a real one.
pub enum Judged {
    Ok,
    Retry(String),
    Fail(String),
}

enum Attempt<T> {
    Done(T),
    Retry(String),
    Fail(String),
}

impl Fetcher {
    pub fn new(
        evidence: Evidence,
        transport: Box<dyn Transport>,
        etherscan: Option<EtherscanConfig>,
        node: NodeConfig,
    ) -> Self {
        let mut pace = HashMap::new();
        // Etherscan's free plan allows 3 calls a second.
        pace.insert("etherscan", (Duration::from_millis(360), None));
        pace.insert("node", (Duration::from_millis(120), None));
        // OKX allows 20 candle calls per 2 seconds; the ECB asks for restraint.
        pace.insert(crate::market::OKX, (Duration::from_millis(110), None));
        pace.insert(crate::market::ECB, (Duration::from_millis(500), None));
        // Coinbase allows 10 public requests a second.
        pace.insert(crate::market::COINBASE, (Duration::from_millis(120), None));
        // Bitstamp allows 8,000 requests per 10 minutes.
        pace.insert(crate::market::BITSTAMP, (Duration::from_millis(150), None));
        Self {
            evidence,
            transport,
            etherscan,
            node,
            base: pace.iter().map(|(k, (g, _))| (*k, *g)).collect(),
            pace,
            retries: 8,
            offline: false,
            stats: Stats::default(),
        }
    }

    /// Answers only from the evidence file: rebuilding the books never goes
    /// to the network, and a missing answer is an error.
    /// Whether this fetcher only reads the evidence file.
    pub fn is_offline(&self) -> bool {
        self.offline
    }

    pub fn offline(mut self) -> Self {
        self.offline = true;
        self
    }

    fn not_fetched(&self, request: &str) -> FetchError {
        FetchError::new(format!(
            "Not in the evidence file yet: {request}. Sync to fetch it."
        ))
    }

    /// For tests: no waiting between calls and no retries.
    pub fn without_pacing(mut self) -> Self {
        for v in self.pace.values_mut() {
            v.0 = Duration::ZERO;
        }
        self.retries = 0;
        self
    }

    pub fn node_name(&self) -> &str {
        &self.node.name
    }

    pub fn has_etherscan(&self) -> bool {
        self.etherscan.is_some()
    }

    fn wait_turn(&mut self, lane: &'static str) {
        if let Some((gap, last)) = self.pace.get_mut(lane) {
            if let Some(t) = last {
                let since = t.elapsed();
                if since < *gap {
                    sleep(*gap - since);
                }
            }
            *last = Some(Instant::now());
        }
    }

    fn with_retries<T>(
        &mut self,
        lane: &'static str,
        what: &str,
        mut attempt: impl FnMut(&mut Self) -> Attempt<T>,
    ) -> Result<T> {
        let mut delay = Duration::from_secs(1);
        let mut tries = 0;
        loop {
            self.wait_turn(lane);
            match attempt(self) {
                Attempt::Done(v) => {
                    if tries > 0 {
                        set_waiting(None);
                    }
                    // A slowed lane eases back toward its usual gap.
                    if let (Some((gap, _)), Some(base)) =
                        (self.pace.get_mut(lane), self.base.get(lane))
                        && *gap > *base
                    {
                        *gap = (*gap * 9 / 10).max(*base);
                    }
                    return Ok(v);
                }
                Attempt::Fail(m) => {
                    set_waiting(None);
                    return Err(FetchError::new(format!("{what}: {m}")));
                }
                Attempt::Retry(m) => {
                    if tries >= self.retries {
                        set_waiting(None);
                        return Err(FetchError::new(format!(
                            "{what}: still refused after {tries} retries ({m})"
                        )));
                    }
                    tries += 1;
                    // A source that asks us to slow down gets fewer calls for
                    // the rest of this run: twice the gap, up to 2 seconds.
                    if let Some((gap, _)) = self.pace.get_mut(lane) {
                        *gap = (*gap * 2).min(Duration::from_secs(2));
                    }
                    if self.retries > 0 {
                        set_waiting(Some(format!(
                            "{what} is busy ({m}): trying again in {} s, attempt {} of {}",
                            delay.as_secs(),
                            tries + 1,
                            self.retries + 1
                        )));
                    }
                    sleep(delay);
                    delay = (delay * 2).min(Duration::from_secs(30));
                }
            }
        }
    }

    /// One Etherscan call. `params` are in a fixed order and never include the
    /// key; they are the saved request. Returns the `result` of the answer.
    pub fn etherscan(&mut self, params: &[(&str, String)]) -> Result<Value> {
        let chain_id = self.etherscan.as_ref().map(|c| c.chain_id).unwrap_or(1);
        let mut request = format!("chainid={chain_id}");
        for (k, v) in params {
            request.push_str(&format!("&{k}={v}"));
        }
        if let Some(body) = self.evidence.response(ETHERSCAN, &request)? {
            self.stats.reused += 1;
            return parse_envelope(&body).map_err(FetchError::new);
        }
        if self.offline {
            return Err(self.not_fetched(&request));
        }
        let Some(cfg) = self.etherscan.clone() else {
            return Err(FetchError::new(
                "No Etherscan key is saved. Enter it on the Setup screen.",
            ));
        };
        let url = format!("{}?{}&apikey={}", cfg.base_url, request, cfg.key);
        let body = self.with_retries("etherscan", "Etherscan", |me| {
            match me.transport.get(&url) {
                Err(e) => Attempt::Retry(e),
                Ok((status, body)) if status == 429 || status >= 500 => {
                    let _ = body;
                    Attempt::Retry(format!("HTTP {status}"))
                }
                Ok((status, body)) => match serde_json::from_slice::<Envelope>(&body) {
                    Err(_) => Attempt::Retry(format!("HTTP {status}, not a JSON answer")),
                    Ok(env) => match envelope_outcome(&env) {
                        Outcome::Ok => Attempt::Done(body),
                        Outcome::Retry(m) => Attempt::Retry(m),
                        Outcome::Fail(m) => Attempt::Fail(m),
                    },
                },
            }
        })?;
        self.evidence
            .add(Kind::Response, ETHERSCAN, &request, &body)?;
        self.stats.fetched += 1;
        parse_envelope(&body).map_err(FetchError::new)
    }

    /// One JSON-RPC call to the archive node whose answer can't change, such
    /// as a receipt or a call at a past block. Reverted calls are kept too.
    pub fn rpc(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<std::result::Result<Value, String>> {
        let request = json!({ "method": method, "params": params }).to_string();
        let name = self.node.name.clone();
        if let Some(body) = self.evidence.response(&name, &request)? {
            self.stats.reused += 1;
            return parse_rpc(&body).map_err(FetchError::new);
        }
        if self.offline {
            return Err(self.not_fetched(&request));
        }
        let body = self.rpc_fetch(method, &params)?;
        self.evidence.add(Kind::Response, &name, &request, &body)?;
        self.stats.fetched += 1;
        parse_rpc(&body).map_err(FetchError::new)
    }

    /// A reading that depends on when it is taken (the latest finalized
    /// block). Saved every time, as a snapshot.
    pub fn rpc_snapshot(&mut self, method: &str, params: Value) -> Result<Value> {
        let request = json!({ "method": method, "params": params }).to_string();
        if self.offline {
            return Err(self.not_fetched(&request));
        }
        let body = self.rpc_fetch(method, &params)?;
        let name = self.node.name.clone();
        self.evidence.add(Kind::Snapshot, &name, &request, &body)?;
        self.stats.fetched += 1;
        match parse_rpc(&body).map_err(FetchError::new)? {
            Ok(v) => Ok(v),
            Err(m) => Err(FetchError::new(format!("{method}: {m}"))),
        }
    }

    fn rpc_fetch(&mut self, method: &str, params: &Value) -> Result<Vec<u8>> {
        let payload = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
            .to_string()
            .into_bytes();
        let url = self.node.url.clone();
        let what = format!("Archive node ({}) {method}", self.node.name);
        self.with_retries("node", &what, |me| {
            match me.transport.post(&url, &payload) {
                Err(e) => Attempt::Retry(e),
                Ok((status, _)) if status == 429 || status >= 500 => {
                    Attempt::Retry(format!("HTTP {status}"))
                }
                Ok((status, body)) => match serde_json::from_slice::<RpcEnvelope>(&body) {
                    Err(_) => Attempt::Retry(format!("HTTP {status}, not a JSON-RPC answer")),
                    Ok(env) => match (&env.result, &env.error) {
                        (Some(Value::Null), None) | (None, None) => {
                            Attempt::Retry("empty answer".into())
                        }
                        (Some(_), None) => Attempt::Done(body),
                        (_, Some(e)) if is_revert(e) => Attempt::Done(body),
                        (_, Some(e)) if is_limit(e) => {
                            Attempt::Retry(format!("{} ({})", e.message, e.code))
                        }
                        (_, Some(e)) => Attempt::Fail(format!("{} ({})", e.message, e.code)),
                    },
                },
            }
        })
    }

    /// One call to a public source with no key (OKX candles, ECB rates):
    /// `base` and `request` together are the URL, and `request` alone is what
    /// is saved. `judge` says whether an answer is a real one, worth keeping.
    pub fn public_get(
        &mut self,
        source: &'static str,
        base: &str,
        request: &str,
        judge: fn(u16, &[u8]) -> Judged,
    ) -> Result<Vec<u8>> {
        if let Some(body) = self.evidence.response(source, request)? {
            self.stats.reused += 1;
            return Ok(body);
        }
        if self.offline {
            return Err(self.not_fetched(&format!("{source} {request}")));
        }
        let url = format!("{base}{request}");
        let what = match source {
            crate::market::OKX => "OKX",
            crate::market::ECB => "ECB",
            crate::market::COINBASE => "Coinbase",
            crate::market::BITSTAMP => "Bitstamp",
            other => other,
        };
        let body = self.with_retries(source, what, |me| match me.transport.get(&url) {
            Err(e) => Attempt::Retry(e),
            Ok((status, _)) if status == 429 || status >= 500 => {
                Attempt::Retry(format!("HTTP {status}"))
            }
            Ok((status, body)) => match judge(status, &body) {
                Judged::Ok => Attempt::Done(body),
                Judged::Retry(m) => Attempt::Retry(m),
                Judged::Fail(m) => Attempt::Fail(m),
            },
        })?;
        self.evidence.add(Kind::Response, source, request, &body)?;
        self.stats.fetched += 1;
        Ok(body)
    }

    /// `eth_call` at a block, with a gas cap so a hostile token can't run long.
    pub fn call_at(&mut self, to: &str, data: &str, block: u64) -> Result<CallResult> {
        let params = json!([{ "to": to, "data": data, "gas": "0x989680" }, format!("0x{block:x}")]);
        Ok(match self.rpc("eth_call", params)? {
            Ok(v) => CallResult::Data(v.as_str().unwrap_or("0x").to_string()),
            Err(m) => CallResult::Reverted(m),
        })
    }
}

/// Checks a key with one call that is never saved (it proves only that the
/// key works). Returns Etherscan's own words when it refuses.
pub fn check_etherscan_key(
    transport: &dyn Transport,
    cfg: &EtherscanConfig,
) -> std::result::Result<(), String> {
    let url = format!(
        "{}?chainid={}&module=block&action=getblocknobytime&timestamp=1700000000&closest=before&apikey={}",
        cfg.base_url, cfg.chain_id, cfg.key
    );
    let (_, body) = transport.get(&url)?;
    let env: Envelope = serde_json::from_slice(&body)
        .map_err(|_| "Etherscan's answer was unreadable".to_string())?;
    if env.status == "1" {
        Ok(())
    } else {
        Err(env
            .result
            .as_str()
            .map(str::to_string)
            .unwrap_or(env.message))
    }
}

enum Outcome {
    Ok,
    Retry(String),
    Fail(String),
}

fn envelope_outcome(env: &Envelope) -> Outcome {
    if env.status == "1" {
        return Outcome::Ok;
    }
    // Status 0 with an empty list is a valid answer: nothing in that range.
    if env.result.as_array().is_some_and(|a| a.is_empty()) {
        return Outcome::Ok;
    }
    let text = env
        .result
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| env.message.clone());
    let lower = text.to_ascii_lowercase();
    if lower.contains("rate limit") || lower.contains("timeout") || lower.contains("temporar") {
        Outcome::Retry(text)
    } else {
        Outcome::Fail(text)
    }
}

fn parse_envelope(body: &[u8]) -> std::result::Result<Value, String> {
    let env: Envelope =
        serde_json::from_slice(body).map_err(|e| format!("Etherscan answer unreadable: {e}"))?;
    Ok(env.result)
}

fn parse_rpc(body: &[u8]) -> std::result::Result<std::result::Result<Value, String>, String> {
    let env: RpcEnvelope =
        serde_json::from_slice(body).map_err(|e| format!("Node answer unreadable: {e}"))?;
    Ok(match (env.result, env.error) {
        (Some(v), None) => Ok(v),
        (_, Some(e)) => Err(e.message),
        (None, None) => Err("empty answer".into()),
    })
}

fn is_revert(e: &RpcError) -> bool {
    e.code == 3 || e.message.to_ascii_lowercase().contains("revert")
}

fn is_limit(e: &RpcError) -> bool {
    let m = e.message.to_ascii_lowercase();
    matches!(e.code, -32005 | -32090 | 429 | 31)
        || m.contains("limit")
        || m.contains("timeout")
        || m.contains("too many")
        || m.contains("temporar")
        || m.contains("unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::Replay;

    fn fetcher(replay: Replay) -> Fetcher {
        Fetcher::new(
            Evidence::in_memory().unwrap(),
            Box::new(replay),
            Some(EtherscanConfig {
                base_url: "https://es.test/api".into(),
                chain_id: 1,
                key: "SECRETKEY".into(),
            }),
            NodeConfig {
                name: "node".into(),
                url: "https://node.test".into(),
            },
        )
        .without_pacing()
    }

    #[test]
    fn saves_once_without_the_key_and_reuses() {
        let mut r = Replay::default();
        r.on_get(
            "https://es.test/api?chainid=1&module=account&action=txlist&address=0xab&apikey=SECRETKEY",
            r#"{"status":"1","message":"OK","result":[{"hash":"0x1"}]}"#,
        );
        let mut f = fetcher(r);
        let params = [
            ("module", "account".to_string()),
            ("action", "txlist".to_string()),
            ("address", "0xab".to_string()),
        ];
        let first = f.etherscan(&params).unwrap();
        let again = f.etherscan(&params).unwrap();
        assert_eq!(first, again);
        assert_eq!(
            f.stats,
            Stats {
                fetched: 1,
                reused: 1
            }
        );
        let saved = f.evidence.find(Kind::Response, ETHERSCAN, "").unwrap();
        assert_eq!(saved.len(), 1);
        assert!(!saved[0].request.contains("SECRETKEY"));
    }

    #[test]
    fn an_empty_list_is_an_answer_and_an_error_is_not_saved() {
        let mut r = Replay::default();
        r.on_get(
            "https://es.test/api?chainid=1&module=account&action=tokentx&address=0xab&apikey=SECRETKEY",
            r#"{"status":"0","message":"No transactions found","result":[]}"#,
        );
        r.on_get(
            "https://es.test/api?chainid=1&module=account&action=txlist&address=0xbad&apikey=SECRETKEY",
            r#"{"status":"0","message":"NOTOK","result":"Invalid API Key"}"#,
        );
        let mut f = fetcher(r);
        let empty = f
            .etherscan(&[
                ("module", "account".into()),
                ("action", "tokentx".into()),
                ("address", "0xab".into()),
            ])
            .unwrap();
        assert_eq!(empty, json!([]));
        let err = f
            .etherscan(&[
                ("module", "account".into()),
                ("action", "txlist".into()),
                ("address", "0xbad".into()),
            ])
            .unwrap_err();
        assert!(err.message.contains("Invalid API Key"));
        assert_eq!(f.evidence.count().unwrap(), 1);
    }

    #[test]
    fn a_reverted_call_is_kept_as_a_fact() {
        let mut r = Replay::default();
        r.on_any_post(
            "https://node.test",
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":3,"message":"execution reverted"}}"#,
        );
        let mut f = fetcher(r);
        let res = f.call_at("0xab", "0x70a08231", 100).unwrap();
        assert_eq!(res, CallResult::Reverted("execution reverted".into()));
        assert_eq!(f.evidence.count().unwrap(), 1);
    }
}
