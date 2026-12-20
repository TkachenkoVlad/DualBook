//! Etherscan's history lists for one address, fetched in block ranges.
//!
//! A list call returns at most one page; when a page is full, the next call
//! starts again at the last block seen, and that block's rows from the full
//! page are dropped first, so a block is always read whole from one answer
//! and nothing is counted twice or lost (token transfers carry no log index
//! here, so two identical transfers in one transaction can't be told apart by
//! their fields).

use serde_json::Value;

use crate::fetch::{FetchError, Fetcher, Result};

/// Rows per call. Etherscan caps page × offset at 10,000.
pub const PAGE: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    /// Transactions sent by or to the address.
    Normal,
    /// ETH moved by contracts (internal transactions).
    Internal,
    Erc20,
    Erc721,
    Erc1155,
    /// Validator withdrawals credited to the address (no transaction).
    BeaconWithdrawals,
}

impl List {
    pub const ALL: [List; 6] = [
        List::Normal,
        List::Internal,
        List::Erc20,
        List::Erc721,
        List::Erc1155,
        List::BeaconWithdrawals,
    ];

    pub fn action(self) -> &'static str {
        match self {
            List::Normal => "txlist",
            List::Internal => "txlistinternal",
            List::Erc20 => "tokentx",
            List::Erc721 => "tokennfttx",
            List::Erc1155 => "token1155tx",
            List::BeaconWithdrawals => "txsBeaconWithdrawal",
        }
    }
}

/// One row of a list, with its fields read as text.
#[derive(Clone, Debug, PartialEq)]
pub struct Row(pub Value);

impl Row {
    pub fn text(&self, key: &str) -> &str {
        self.0.get(key).and_then(Value::as_str).unwrap_or("")
    }

    pub fn block(&self) -> u64 {
        self.text("blockNumber").parse().unwrap_or(0)
    }

    pub fn time(&self) -> i64 {
        let t = self.text("timeStamp");
        let t = if t.is_empty() {
            self.text("timestamp")
        } else {
            t
        };
        t.parse().unwrap_or(0)
    }

    pub fn hash(&self) -> String {
        self.text("hash").to_ascii_lowercase()
    }

    pub fn lower(&self, key: &str) -> String {
        self.text(key).to_ascii_lowercase()
    }
}

/// Every row of one list for an address between two blocks, both included.
pub fn fetch(f: &mut Fetcher, list: List, address: &str, from: u64, to: u64) -> Result<Vec<Row>> {
    let mut out: Vec<Row> = Vec::new();
    let mut start = from;
    loop {
        let params = [
            ("module", "account".to_string()),
            ("action", list.action().to_string()),
            ("address", address.to_string()),
            ("startblock", start.to_string()),
            ("endblock", to.to_string()),
            ("page", "1".to_string()),
            ("offset", PAGE.to_string()),
            ("sort", "asc".to_string()),
        ];
        let result = f.etherscan(&params)?;
        let rows: Vec<Row> = match result {
            Value::Array(items) => items.into_iter().map(Row).collect(),
            other => {
                return Err(FetchError {
                    message: format!("Etherscan {}: unexpected answer {other}", list.action()),
                });
            }
        };
        let full = rows.len() >= PAGE;
        let last_block = rows.last().map(Row::block).unwrap_or(start);
        out.extend(rows);
        if !full {
            return Ok(out);
        }
        if last_block <= start {
            return Err(FetchError {
                message: format!(
                    "Etherscan {}: more than {PAGE} rows in block {start} for {address}",
                    list.action()
                ),
            });
        }
        // Read the last block again, whole, in the next call.
        while out.last().is_some_and(|r| r.block() == last_block) {
            out.pop();
        }
        start = last_block;
    }
}

/// The name a contract's source was verified under on Etherscan; for a proxy,
/// the name of the contract behind it. `None` for an address with no
/// verified source (an ordinary address, or an unverified contract). Kept as
/// evidence like every answer.
pub fn contract_name(f: &mut Fetcher, address: &str) -> Result<Option<String>> {
    name_of(f, address, true)
}

fn name_of(f: &mut Fetcher, address: &str, follow_proxy: bool) -> Result<Option<String>> {
    let params = [
        ("module", "contract".to_string()),
        ("action", "getsourcecode".to_string()),
        ("address", address.to_string()),
    ];
    let v = f.etherscan(&params)?;
    let Some(row) = v.as_array().and_then(|a| a.first()) else {
        return Ok(None);
    };
    let text = |k: &str| {
        row.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let name = text("ContractName");
    if name.is_empty() {
        return Ok(None);
    }
    let implementation = text("Implementation").to_ascii_lowercase();
    if follow_proxy
        && text("Proxy") == "1"
        && crate::abi::address(&implementation).is_some()
        && implementation != address
        && let Some(inner) = name_of(f, &implementation, false)?
    {
        return Ok(Some(inner));
    }
    Ok(Some(name))
}

/// The last block at or before a moment (Unix seconds).
pub fn block_at(f: &mut Fetcher, unix_seconds: i64) -> Result<u64> {
    let params = [
        ("module", "block".to_string()),
        ("action", "getblocknobytime".to_string()),
        ("timestamp", unix_seconds.to_string()),
        ("closest", "before".to_string()),
    ];
    let v = f.etherscan(&params)?;
    v.as_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| FetchError {
            message: format!("Etherscan getblocknobytime: unexpected answer {v}"),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::{EtherscanConfig, NodeConfig};
    use crate::transport::Replay;
    use dualbook_evidence::Evidence;

    fn url(start: u64) -> String {
        format!(
            "https://es.test/api?chainid=1&module=account&action=tokentx&address=0xab&startblock={start}&endblock=99&page=1&offset={PAGE}&sort=asc&apikey=K"
        )
    }

    fn rows(blocks: &[u64]) -> String {
        let items: Vec<String> = blocks
            .iter()
            .map(|b| format!(r#"{{"blockNumber":"{b}","hash":"0x{b}","value":"1"}}"#))
            .collect();
        format!(
            r#"{{"status":"1","message":"OK","result":[{}]}}"#,
            items.join(",")
        )
    }

    #[test]
    fn a_full_page_continues_from_its_last_block_without_doubles() {
        // Page 1: blocks 10 (×998) and 11 (×2), full. Page 2 restarts at 11.
        let mut first: Vec<u64> = vec![10; PAGE - 2];
        first.extend([11, 11]);
        let mut r = Replay::default();
        r.on_get(&url(0), &rows(&first));
        r.on_get(&url(11), &rows(&[11, 11, 11, 12]));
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
                url: "https://node.test".into(),
            },
        )
        .without_pacing();
        let got = fetch(&mut f, List::Erc20, "0xab", 0, 99).unwrap();
        assert_eq!(got.len(), PAGE - 2 + 4);
        assert_eq!(got.iter().filter(|r| r.block() == 11).count(), 3);
        assert_eq!(got.last().unwrap().block(), 12);
    }
}
