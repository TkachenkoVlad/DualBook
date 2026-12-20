//! What the importer reads from the archive node: receipts with their logs,
//! block times, code and balances at past blocks.

use num_bigint::BigUint;
use serde_json::{Value, json};

use crate::abi;
use crate::fetch::{CallResult, FetchError, Fetcher, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Log {
    pub address: String,
    pub topics: Vec<String>,
    pub data: String,
    pub log_index: u64,
}

impl Log {
    pub fn topic0(&self) -> &str {
        self.topics.first().map(String::as_str).unwrap_or("")
    }

    /// The address in topic `i`.
    pub fn topic_address(&self, i: usize) -> Option<String> {
        self.topics.get(i).and_then(|t| abi::word_address(t))
    }

    /// The `i`-th 32-byte word of the data, as a number.
    pub fn word(&self, i: usize) -> Option<BigUint> {
        abi::words(&self.data).get(i).and_then(|w| abi::uint(w))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub hash: String,
    pub succeeded: bool,
    pub from: String,
    pub to: Option<String>,
    pub block: u64,
    pub tx_index: u64,
    /// Gas used × effective gas price, plus any blob fee: what the sender paid.
    pub fee: BigUint,
    pub logs: Vec<Log>,
}

fn field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn bad(what: &str, hash: &str) -> FetchError {
    FetchError {
        message: format!("Receipt {hash}: {what} missing or unreadable"),
    }
}

pub fn receipt(f: &mut Fetcher, hash: &str) -> Result<Receipt> {
    let v = match f.rpc("eth_getTransactionReceipt", json!([hash]))? {
        Ok(v) => v,
        Err(m) => {
            return Err(FetchError {
                message: format!("Receipt {hash}: {m}"),
            });
        }
    };
    parse_receipt(hash, &v)
}

pub fn parse_receipt(hash: &str, v: &Value) -> Result<Receipt> {
    let gas_used = abi::uint(field(v, "gasUsed")).ok_or_else(|| bad("gasUsed", hash))?;
    let price =
        abi::uint(field(v, "effectiveGasPrice")).ok_or_else(|| bad("effectiveGasPrice", hash))?;
    let mut fee = gas_used * price;
    if let (Some(bg), Some(bp)) = (
        abi::uint(field(v, "blobGasUsed")).filter(|_| !field(v, "blobGasUsed").is_empty()),
        abi::uint(field(v, "blobGasPrice")).filter(|_| !field(v, "blobGasPrice").is_empty()),
    ) {
        fee += bg * bp;
    }
    let logs = v
        .get("logs")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("logs", hash))?
        .iter()
        .map(|l| Log {
            address: field(l, "address").to_ascii_lowercase(),
            topics: l
                .get("topics")
                .and_then(Value::as_array)
                .map(|ts| {
                    ts.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_ascii_lowercase)
                        .collect()
                })
                .unwrap_or_default(),
            data: field(l, "data").to_ascii_lowercase(),
            log_index: abi::u64_hex(field(l, "logIndex")).unwrap_or(0),
        })
        .collect();
    Ok(Receipt {
        hash: hash.to_ascii_lowercase(),
        succeeded: field(v, "status") == "0x1",
        from: field(v, "from").to_ascii_lowercase(),
        to: abi::address(field(v, "to")),
        block: abi::u64_hex(field(v, "blockNumber")).ok_or_else(|| bad("blockNumber", hash))?,
        tx_index: abi::u64_hex(field(v, "transactionIndex")).unwrap_or(0),
        fee,
        logs,
    })
}

/// The latest finalized block and its time. A snapshot: kept every time.
pub fn finalized(f: &mut Fetcher) -> Result<(u64, i64)> {
    let v = f.rpc_snapshot("eth_getBlockByNumber", json!(["finalized", false]))?;
    let number = abi::u64_hex(field(&v, "number"));
    let time = abi::u64_hex(field(&v, "timestamp"));
    match (number, time) {
        (Some(n), Some(t)) => Ok((n, t as i64)),
        _ => Err(FetchError {
            message: "Archive node: the finalized block came back unreadable".into(),
        }),
    }
}

pub fn block_time(f: &mut Fetcher, block: u64) -> Result<i64> {
    let v = f
        .rpc(
            "eth_getBlockByNumber",
            json!([format!("0x{block:x}"), false]),
        )?
        .map_err(|m| FetchError {
            message: format!("Block {block}: {m}"),
        })?;
    abi::u64_hex(field(&v, "timestamp"))
        .map(|t| t as i64)
        .ok_or_else(|| FetchError {
            message: format!("Block {block}: no timestamp"),
        })
}

pub fn code(f: &mut Fetcher, address: &str, block: u64) -> Result<String> {
    let v = f
        .rpc("eth_getCode", json!([address, format!("0x{block:x}")]))?
        .map_err(|m| FetchError {
            message: format!("Code of {address}: {m}"),
        })?;
    Ok(v.as_str().unwrap_or("0x").to_ascii_lowercase())
}

pub fn eth_balance(f: &mut Fetcher, address: &str, block: u64) -> Result<BigUint> {
    let v = f
        .rpc("eth_getBalance", json!([address, format!("0x{block:x}")]))?
        .map_err(|m| FetchError {
            message: format!("ETH balance of {address}: {m}"),
        })?;
    abi::uint(v.as_str().unwrap_or("")).ok_or_else(|| FetchError {
        message: format!("ETH balance of {address}: unreadable"),
    })
}

/// A call returning one number, or `None` when it reverts or returns
/// something that isn't one number (as scam tokens often do).
pub fn uint_call(f: &mut Fetcher, to: &str, data: &str, block: u64) -> Result<Option<BigUint>> {
    Ok(match f.call_at(to, data, block)? {
        CallResult::Data(d) => {
            let ws = abi::words(&d);
            if ws.is_empty() {
                None
            } else {
                abi::uint(ws[0])
            }
        }
        CallResult::Reverted(_) => None,
    })
}

pub fn token_balance(
    f: &mut Fetcher,
    token: &str,
    holder: &str,
    block: u64,
) -> Result<Option<BigUint>> {
    let data = abi::call(
        "balanceOf(address)",
        &[abi::Arg::Address(holder.to_string())],
    );
    uint_call(f, token, &data, block)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_receipt() {
        let v: Value = serde_json::from_str(
            r#"{"status":"0x1","from":"0xAB","to":"0xCD00000000000000000000000000000000000000",
                "blockNumber":"0x10","transactionIndex":"0x2","gasUsed":"0x5208",
                "effectiveGasPrice":"0x3b9aca00",
                "logs":[{"address":"0xC02A","topics":["0xDDF2"],"data":"0x01","logIndex":"0x7"}]}"#,
        )
        .unwrap();
        let r = parse_receipt("0xH", &v).unwrap();
        assert!(r.succeeded);
        assert_eq!(r.fee.to_string(), "21000000000000"); // 21,000 gas × 1 gwei
        assert_eq!(r.block, 16);
        assert_eq!(r.logs[0].log_index, 7);
        assert_eq!(r.logs[0].address, "0xc02a");
    }
}
