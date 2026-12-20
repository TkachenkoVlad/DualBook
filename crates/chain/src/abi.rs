//! The little ABI work the importer needs: Keccak-256 for function selectors
//! and event topics, 32-byte words, addresses and hex numbers.

use num_bigint::{BigInt, BigUint, Sign};
use sha3::{Digest, Keccak256};

pub fn keccak(text: &str) -> [u8; 32] {
    Keccak256::digest(text.as_bytes()).into()
}

pub fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(2 + bytes.len() * 2);
    s.push_str("0x");
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// An event's topic 0, from its signature such as "Transfer(address,address,uint256)".
pub fn topic(signature: &str) -> String {
    hex(&keccak(signature))
}

/// A function's 4-byte selector, as hex without the leading "0x".
pub fn selector(signature: &str) -> String {
    hex(&keccak(signature)[..4])[2..].to_string()
}

/// A lower-case 0x address, or `None` when the text isn't 20 bytes of hex.
pub fn address(text: &str) -> Option<String> {
    let t = text.trim();
    let body = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X"))?;
    if body.len() == 40 && body.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(format!("0x{}", body.to_ascii_lowercase()))
    } else {
        None
    }
}

/// The address in a 32-byte topic or word.
pub fn word_address(word: &str) -> Option<String> {
    let body = word.strip_prefix("0x").unwrap_or(word);
    if body.len() != 64 {
        return None;
    }
    address(&format!("0x{}", &body[24..]))
}

/// A function call with address and number arguments, as call data.
pub fn call(signature: &str, args: &[Arg]) -> String {
    let mut data = format!("0x{}", selector(signature));
    for a in args {
        match a {
            Arg::Address(addr) => {
                let body = addr.trim_start_matches("0x");
                data.push_str(&format!("{body:0>64}"));
            }
            Arg::Uint(n) => data.push_str(&format!("{:0>64}", n.to_str_radix(16))),
        }
    }
    data
}

pub enum Arg {
    Address(String),
    Uint(BigUint),
}

/// The 32-byte words in call or event data.
pub fn words(data: &str) -> Vec<&str> {
    let body = data.strip_prefix("0x").unwrap_or(data);
    (0..body.len() / 64)
        .map(|i| &body[i * 64..(i + 1) * 64])
        .collect()
}

/// An unsigned number from hex text ("0x1a", a 32-byte word, or "0x").
pub fn uint(text: &str) -> Option<BigUint> {
    let body = text.strip_prefix("0x").unwrap_or(text);
    if body.is_empty() {
        return Some(BigUint::default());
    }
    BigUint::parse_bytes(body.as_bytes(), 16)
}

pub fn int(text: &str) -> Option<BigInt> {
    uint(text).map(|u| BigInt::from_biguint(Sign::Plus, u))
}

pub fn u64_hex(text: &str) -> Option<u64> {
    u64::from_str_radix(text.strip_prefix("0x").unwrap_or(text), 16).ok()
}

/// Well-known event topics.
pub mod topics {
    use std::sync::LazyLock;

    use super::topic;

    pub static TRANSFER: LazyLock<String> =
        LazyLock::new(|| topic("Transfer(address,address,uint256)"));
    pub static TRANSFER_SINGLE: LazyLock<String> =
        LazyLock::new(|| topic("TransferSingle(address,address,address,uint256,uint256)"));
    pub static TRANSFER_BATCH: LazyLock<String> =
        LazyLock::new(|| topic("TransferBatch(address,address,address,uint256[],uint256[])"));
    /// WETH9 emits these instead of a Transfer when wrapping and unwrapping.
    pub static WETH_DEPOSIT: LazyLock<String> = LazyLock::new(|| topic("Deposit(address,uint256)"));
    pub static WETH_WITHDRAWAL: LazyLock<String> =
        LazyLock::new(|| topic("Withdrawal(address,uint256)"));
    /// Aave v3 aTokens and debt tokens (IScaledBalanceToken).
    pub static AAVE_MINT: LazyLock<String> =
        LazyLock::new(|| topic("Mint(address,address,uint256,uint256,uint256)"));
    pub static AAVE_BURN: LazyLock<String> =
        LazyLock::new(|| topic("Burn(address,address,uint256,uint256,uint256)"));
    /// Aave v3 Pool: Repay(reserve, user, repayer, amount, useATokens).
    pub static AAVE_REPAY: LazyLock<String> =
        LazyLock::new(|| topic("Repay(address,address,address,uint256,bool)"));
    /// Aave v3 Pool: LiquidationCall(collateralAsset, debtAsset, user,
    /// debtToCover, liquidatedCollateralAmount, liquidator, receiveAToken).
    pub static AAVE_LIQUIDATION: LazyLock<String> = LazyLock::new(|| {
        topic("LiquidationCall(address,address,address,uint256,uint256,address,bool)")
    });
    // Morpho Blue, src/libraries/EventsLib.sol. The market Id is bytes32.
    pub static MORPHO_REPAY: LazyLock<String> =
        LazyLock::new(|| topic("Repay(bytes32,address,address,uint256,uint256)"));
    pub static MORPHO_BORROW: LazyLock<String> =
        LazyLock::new(|| topic("Borrow(bytes32,address,address,address,uint256,uint256)"));
    pub static MORPHO_SUPPLY_COLLATERAL: LazyLock<String> =
        LazyLock::new(|| topic("SupplyCollateral(bytes32,address,address,uint256)"));
    pub static MORPHO_WITHDRAW_COLLATERAL: LazyLock<String> =
        LazyLock::new(|| topic("WithdrawCollateral(bytes32,address,address,address,uint256)"));
    /// Lido stETH.
    pub static TRANSFER_SHARES: LazyLock<String> =
        LazyLock::new(|| topic("TransferShares(address,address,uint256)"));
    /// Safe: the same signature in v1.3.0 and v1.4.1, so the same topic; only
    /// which fields are indexed differs.
    pub static SAFE_EXECUTION_SUCCESS: LazyLock<String> =
        LazyLock::new(|| topic("ExecutionSuccess(bytes32,uint256)"));
    pub static SAFE_MODULE_SUCCESS: LazyLock<String> =
        LazyLock::new(|| topic("ExecutionFromModuleSuccess(address)"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_topics_and_selectors() {
        // Values every Ethereum tool agrees on.
        assert_eq!(
            *topics::TRANSFER,
            "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef"
        );
        assert_eq!(selector("balanceOf(address)"), "70a08231");
        assert_eq!(
            *topics::WETH_DEPOSIT,
            "0xe1fffcc4923d04b559f4d29a8bfc6cda04eb5b0d3c460751c2402c5c5cc9109c"
        );
        assert_eq!(
            *topics::WETH_WITHDRAWAL,
            "0x7fcf532c15f0a6db0bd6d0e038bea71d30d808c7d98cb3bf7268a95bf5081b65"
        );
    }

    #[test]
    fn addresses_and_numbers() {
        assert_eq!(
            address("0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2").unwrap(),
            "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2"
        );
        assert!(address("0x123").is_none());
        let w = "000000000000000000000000c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2";
        assert_eq!(
            word_address(w).unwrap(),
            "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2"
        );
        assert_eq!(
            uint("0x0de0b6b3a7640000").unwrap().to_string(),
            "1000000000000000000"
        );
        assert_eq!(uint("0x").unwrap().to_string(), "0");
        assert_eq!(
            call(
                "balanceOf(address)",
                &[Arg::Address(
                    "0xd8da6bf26964af9d7eed9e03e53415d37aa96045".into()
                )]
            ),
            "0x70a08231000000000000000000000000d8da6bf26964af9d7eed9e03e53415d37aa96045"
        );
    }
}
