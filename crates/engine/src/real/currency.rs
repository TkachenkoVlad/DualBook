//! The books' own currency (the functional currency, IAS 21.8 / ASC 830),
//! which every price, the costs of disposal, the Chainlink check and the
//! texts follow. The books set it, like the cut-off time zone, when they
//! open, rebuild or sync; EUR until then, and in tests.

use std::sync::RwLock;

/// The currencies the price list quotes in: EUR from OKX's euro markets, USD
/// from Coinbase's dollar markets (rules/ethereum.toml).
pub const SUPPORTED: [&str; 2] = ["EUR", "USD"];

static BOOKS: RwLock<Option<String>> = RwLock::new(None);

/// Makes `code` the currency every amount is booked in.
pub fn set(code: &str) -> Result<(), String> {
    if !SUPPORTED.contains(&code) {
        return Err(format!(
            "The price list has no {code} prices, so the books can't be kept in {code}."
        ));
    }
    *BOOKS.write().unwrap_or_else(|p| p.into_inner()) = Some(code.to_string());
    Ok(())
}

/// The currency the books are kept in.
pub fn books() -> String {
    BOOKS
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .unwrap_or_else(|| "EUR".into())
}
