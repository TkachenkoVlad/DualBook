//! Display formatting. The screens round only for display; the engine's
//! amounts stay exact.

use chrono::{DateTime, NaiveDate, Utc};
use dualbook_types::Units;
use rust_decimal::{Decimal, RoundingStrategy};

fn symbol(currency: &str) -> String {
    match currency {
        "EUR" => "€".into(),
        "USD" => "$".into(),
        "GBP" => "£".into(),
        "JPY" => "¥".into(),
        other => format!("{other} "),
    }
}

/// Groups the digits of a whole number in threes: "1234567" → "1,234,567".
fn group(digits: &str) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Money in whole units, such as "€12,345" or "−$1,234". An amount that
/// isn't zero is never shown as zero: under one unit it shows its cents.
pub fn money(amount: Decimal, currency: &str) -> String {
    let whole = amount.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero);
    if whole.is_zero() && !amount.round_dp(2).is_zero() {
        let cents = amount.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);
        let sign = if cents.is_sign_negative() { "−" } else { "" };
        return format!("{sign}{}{:.2}", symbol(currency), cents.abs());
    }
    let rounded = whole;
    let sign = if rounded.is_sign_negative() && !rounded.is_zero() {
        "−"
    } else {
        ""
    };
    format!(
        "{sign}{}{}",
        symbol(currency),
        group(&rounded.abs().trunc().to_string())
    )
}

/// Money with a "+" on positive amounts, for bridge items.
pub fn signed_money(amount: Decimal, currency: &str) -> String {
    let text = money(amount, currency);
    if amount.is_sign_positive() && !amount.is_zero() {
        format!("+{text}")
    } else {
        text
    }
}

/// Coin units, cut (not rounded) to at most `max_dp` decimals for display.
pub fn units(u: &Units, max_dp: usize) -> String {
    let exact = u.to_decimal_string();
    let (sign, body) = match exact.strip_prefix('-') {
        Some(rest) => ("−", rest),
        None => ("", exact.as_str()),
    };
    let (int_part, frac_part) = body.split_once('.').unwrap_or((body, ""));
    let mut take = max_dp;
    // A small amount is never shown as zero: keep going to its first two
    // significant digits.
    if int_part == "0"
        && frac_part.chars().take(max_dp).all(|c| c == '0')
        && let Some(first) = frac_part.find(|c| c != '0')
    {
        take = first + 2;
    }
    let frac: String = frac_part.chars().take(take).collect();
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() {
        format!("{sign}{}", group(int_part))
    } else {
        format!("{sign}{}.{frac}", group(int_part))
    }
}

/// "0x3f5c…a91e" for long addresses and hashes.
pub fn short(hex: &str) -> String {
    if hex.len() > 14 && hex.is_char_boundary(6) && hex.is_char_boundary(hex.len() - 4) {
        format!("{}…{}", &hex[..6], &hex[hex.len() - 4..])
    } else {
        hex.to_string()
    }
}

pub fn date(d: NaiveDate) -> String {
    d.format("%-d %b %Y").to_string()
}

pub fn date_time(t: DateTime<Utc>) -> String {
    t.format("%-d %b %Y, %H:%M UTC").to_string()
}

pub fn count(n: u64) -> String {
    group(&n.to_string())
}

/// "1 answer", "3 answers".
pub fn plural(n: u32, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

/// "a", "a and b", "a, b and c".
pub fn and_list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}
