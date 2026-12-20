use serde::{Deserialize, Serialize};

/// A coin quantity in whole base units (wei for ETH), kept as decimal text so
/// a full 256-bit amount fits, with the coin's on-chain decimals. Never rounded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Units {
    /// Base units as an integer in decimal text, optionally with a leading '-'.
    pub raw: String,
    pub decimals: u8,
}

impl Units {
    pub fn zero(decimals: u8) -> Self {
        Self {
            raw: "0".into(),
            decimals,
        }
    }

    /// Parses a decimal amount such as "23.75" into base units. Returns `None`
    /// when the text isn't a number or has more fraction digits than the coin.
    pub fn parse(text: &str, decimals: u8) -> Option<Self> {
        let (negative, body) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let (int_part, frac_part) = match body.split_once('.') {
            Some((i, f)) => (i, f),
            None => (body, ""),
        };
        if int_part.is_empty() && frac_part.is_empty() {
            return None;
        }
        if !int_part.bytes().all(|b| b.is_ascii_digit())
            || !frac_part.bytes().all(|b| b.is_ascii_digit())
            || frac_part.len() > decimals as usize
        {
            return None;
        }
        let mut digits = String::with_capacity(int_part.len() + decimals as usize);
        digits.push_str(int_part);
        digits.push_str(frac_part);
        for _ in frac_part.len()..decimals as usize {
            digits.push('0');
        }
        let digits = digits.trim_start_matches('0');
        let raw = if digits.is_empty() {
            "0".to_string()
        } else if negative {
            format!("-{digits}")
        } else {
            digits.to_string()
        };
        Some(Self { raw, decimals })
    }

    pub fn is_negative(&self) -> bool {
        self.raw.starts_with('-')
    }

    /// The exact amount as decimal text, with trailing zeros dropped.
    pub fn to_decimal_string(&self) -> String {
        let (sign, digits) = match self.raw.strip_prefix('-') {
            Some(rest) => ("-", rest),
            None => ("", self.raw.as_str()),
        };
        let d = self.decimals as usize;
        if d == 0 {
            return format!("{sign}{digits}");
        }
        let padded = format!("{digits:0>width$}", width = d + 1);
        let (int_part, frac_part) = padded.split_at(padded.len() - d);
        let frac_part = frac_part.trim_end_matches('0');
        if frac_part.is_empty() {
            format!("{sign}{int_part}")
        } else {
            format!("{sign}{int_part}.{frac_part}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_into_base_units() {
        assert_eq!(
            Units::parse("23.75", 18).unwrap().raw,
            "23750000000000000000"
        );
        assert_eq!(Units::parse("7656.2", 6).unwrap().raw, "7656200000");
        assert_eq!(Units::parse("0", 6).unwrap().raw, "0");
        assert_eq!(Units::parse("0.000001", 6).unwrap().raw, "1");
        assert_eq!(Units::parse("-1.5", 2).unwrap().raw, "-150");
    }

    #[test]
    fn refuses_bad_text_and_extra_digits() {
        assert!(Units::parse("1.2345678", 6).is_none());
        assert!(Units::parse("1,5", 6).is_none());
        assert!(Units::parse("", 6).is_none());
        assert!(Units::parse(".", 6).is_none());
    }

    #[test]
    fn prints_exactly() {
        assert_eq!(
            Units::parse("23.75", 18).unwrap().to_decimal_string(),
            "23.75"
        );
        assert_eq!(
            Units::parse("0.000001", 6).unwrap().to_decimal_string(),
            "0.000001"
        );
        assert_eq!(Units::parse("7300", 6).unwrap().to_decimal_string(), "7300");
        assert_eq!(
            Units::parse("-0.5", 18).unwrap().to_decimal_string(),
            "-0.5"
        );
        assert_eq!(
            Units {
                raw: "5".into(),
                decimals: 0
            }
            .to_decimal_string(),
            "5"
        );
    }

    #[test]
    fn keeps_amounts_beyond_128_bits() {
        let max = "115792089237316195423570985008687907853269984665640564039457584007913129639935";
        let u = Units {
            raw: max.into(),
            decimals: 18,
        };
        assert_eq!(Units::parse(&u.to_decimal_string(), 18).unwrap(), u);
    }
}
