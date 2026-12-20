//! What the user and the app decided, read back from the evidence file: the
//! company settings, the wallets (each added or removed as a dated decision)
//! and the syncs (what each fetched, up to which block).

use chrono::{DateTime, NaiveDate, Utc};
use dualbook_evidence::{Evidence, Kind};
use dualbook_types::{
    Basis, Company, CompanyChoices, CompanyEdit, CurrencyChange, Period, Wallet, WalletKind,
};
use serde::{Deserialize, Serialize};

pub const USER: &str = "user";
pub const APP: &str = "app";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum WalletDecision {
    Add {
        address: String,
        label: String,
        kind: WalletKind,
        /// The block the address's code was checked at.
        checked_at_block: u64,
        /// Who added it, by name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    Remove {
        address: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
}

/// One wallet's history fetched by a sync: blocks `from` to `to`, both included.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    pub address: String,
    pub from: u64,
    pub to: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncRecord {
    pub finished_at: DateTime<Utc>,
    /// The block everything was read up to: the period-end block once the
    /// period is over, otherwise the latest finalized block at the sync.
    pub to_block: u64,
    pub to_time: i64,
    /// The last block before the period starts, if the period has started.
    pub before_period_block: Option<u64>,
    pub coverage: Vec<Coverage>,
    /// The time of the block after `to_block`, when the sync read it: a
    /// next block after a day's end shows `to_block` is that day's last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_time: Option<i64>,
}

pub fn demo_company() -> Company {
    Company {
        name: "Demo company (illustrative)".into(),
        functional_currency: "EUR".into(),
        presentation_currency: "USD".into(),
        cutoff_time_zone: "UTC".into(),
        asu_2023_08_from: NaiveDate::from_ymd_opt(2023, 1, 1),
        basis: Basis::Ifrs,
        functional_reason: String::new(),
        corrected_from: None,
        decided_by: None,
    }
}

/// The longest reason kept for the books currency.
pub const REASON_MAX: usize = 600;

/// The longest company name kept.
pub const NAME_MAX: usize = 120;

/// The currencies with an ECB euro reference rate, as published in 2026
/// (the Bulgarian lev left the list when Bulgaria joined the euro on
/// 1 Jan 2026). Statements in one of them are translated at those rates.
pub const ECB_CURRENCIES: [&str; 29] = [
    "AUD", "BRL", "CAD", "CHF", "CNY", "CZK", "DKK", "GBP", "HKD", "HUF", "IDR", "ILS", "INR",
    "ISK", "JPY", "KRW", "MXN", "MYR", "NOK", "NZD", "PHP", "PLN", "RON", "SEK", "SGD", "THB",
    "TRY", "USD", "ZAR",
];

/// The currencies statements in `functional` books can be shown in: the
/// books' own, then the euro and every currency with an ECB euro rate.
pub fn presentation_choices(functional: &str) -> Vec<String> {
    let mut out = vec![functional.to_string()];
    out.extend(
        std::iter::once("EUR")
            .chain(ECB_CURRENCIES)
            .filter(|c| *c != functional)
            .map(str::to_string),
    );
    out
}

/// What the company settings can be changed to. The books can be kept in
/// the currencies the price list quotes in (rules/ethereum.toml).
pub fn choices(company: &Company) -> CompanyChoices {
    CompanyChoices {
        presentation_currencies: presentation_choices(&company.functional_currency),
        time_zones: super::days::zones(),
        functional_currencies: super::currency::SUPPORTED
            .iter()
            .map(|c| c.to_string())
            .collect(),
    }
}

/// What a company edit changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Changed {
    /// Anything at all.
    pub any: bool,
    /// A currency or the time zone: the books need new prices, rates or
    /// dates read before they can be drawn up again.
    pub data: bool,
}

/// Saves the edited settings as one dated decision under `by`; the others
/// stay as they were. Returns the company now in force and what changed.
/// The books currency is a fact, not a choice. A change needs to say which
/// it is: the first choice was an error, so
/// every year is restated in the new one, with the reason (IAS 8.42; ASC
/// 250-10-45-23); or the facts changed on a date, which applies only from
/// then on (IAS 21.35-37; ASC 830-10-45-7, 45-9 and 45-10) and which the
/// Lite version can't book, so it is refused.
pub fn edit_company(
    ev: &Evidence,
    edit: &CompanyEdit,
    by: Option<&str>,
) -> Result<(Company, Changed), String> {
    let name = edit.name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err("The company needs a name.".into());
    }
    if name.chars().count() > NAME_MAX {
        return Err(format!("A company name is at most {NAME_MAX} characters."));
    }
    let mut c = company(ev).map_err(|e| e.to_string())?;
    let functional = edit.functional_currency.trim().to_ascii_uppercase();
    if !super::currency::SUPPORTED.contains(&functional.as_str()) {
        return Err(format!(
            "The price list has no {functional} prices, so the books can't be kept in {functional}."
        ));
    }
    let presentation = edit.presentation_currency.trim().to_ascii_uppercase();
    if !presentation_choices(&functional).contains(&presentation) {
        return Err(format!(
            "{presentation} has no ECB reference rate, so the statements can't be translated into it."
        ));
    }
    let zone = edit.cutoff_time_zone.trim().to_string();
    super::days::zone(&zone)?;
    let reason = edit
        .functional_reason
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if reason.chars().count() > REASON_MAX {
        return Err(format!("The reason is at most {REASON_MAX} characters."));
    }
    let old = c.functional_currency.clone();
    if functional != old {
        match edit.currency_change {
            None => {
                return Err(format!(
                    "Say which it is: {old} was wrong from the start, or the facts changed on a date."
                ));
            }
            Some(CurrencyChange::FactsChanged) => {
                return Err(format!(
                    "A change in the facts applies from the day it happened: from then on everything is translated into {functional} at that day's rate, and the figures before it stand (IAS 21.35-37; ASC 830-10-45-7, 45-9 and 45-10). The Lite version can't book a change on a date, so the books stay in {old}."
                ));
            }
            Some(CurrencyChange::WrongFromStart) => {
                if reason.is_empty() || reason == c.functional_reason {
                    return Err(format!(
                        "Say why the books are kept in {functional}: what the company earns, spends and is funded in, so why {old} was wrong (IAS 21.9, ASC 830-10-45-2)."
                    ));
                }
                c.corrected_from = Some(old.clone());
            }
        }
    }
    if reason.is_empty() && !c.functional_reason.is_empty() {
        return Err(
            "Say why the books are kept in this currency: the reason can't be left empty.".into(),
        );
    }
    let data = functional != c.functional_currency
        || presentation != c.presentation_currency
        || zone != c.cutoff_time_zone;
    if c.name == name && c.basis == edit.basis && reason == c.functional_reason && !data {
        return Ok((c, Changed::default()));
    }
    c.name = name;
    c.basis = edit.basis;
    c.functional_currency = functional;
    c.presentation_currency = presentation;
    c.cutoff_time_zone = zone;
    c.functional_reason = reason;
    c.decided_by = by.map(str::to_string);
    let body = serde_json::to_vec(&c).expect("company serialises");
    ev.add(Kind::Decision, USER, "company", &body)
        .map_err(|e| e.to_string())?;
    Ok((c, Changed { any: true, data }))
}

/// The Lite version books one period: the 2026 calendar year. In debug
/// builds only, DUALBOOK_PERIOD_YEAR books another calendar year, so the
/// lock can be tried end to end on a year that is over; a release build
/// never reads it, so it can't move the lock to another year.
pub fn period() -> Period {
    #[cfg(debug_assertions)]
    let year = std::env::var("DUALBOOK_PERIOD_YEAR")
        .ok()
        .and_then(|y| y.parse::<i32>().ok())
        .filter(|y| (2023..=2026).contains(y))
        .unwrap_or(2026);
    #[cfg(not(debug_assertions))]
    let year = 2026;
    Period {
        start: NaiveDate::from_ymd_opt(year, 1, 1).expect("valid date"),
        end: NaiveDate::from_ymd_opt(year, 12, 31).expect("valid date"),
    }
}

fn read<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Option<T> {
    serde_json::from_slice(body).ok()
}

/// The company settings; the demo company is saved as the first decision of
/// new books, so even the defaults are a dated input.
pub fn company(ev: &Evidence) -> Result<Company, dualbook_evidence::Error> {
    if let Some(c) = ev
        .latest(Kind::Decision, USER, "company")?
        .and_then(|r| read(&r.body))
    {
        return Ok(c);
    }
    let c = demo_company();
    let body = serde_json::to_vec(&c).expect("company serialises");
    ev.add(Kind::Decision, USER, "company", &body)?;
    Ok(c)
}

/// The longest name kept for the person deciding.
pub const USER_NAME_MAX: usize = 80;

/// The name decisions are recorded under, as last typed on Setup.
pub fn user_name(ev: &Evidence) -> Option<String> {
    ev.latest(Kind::Decision, USER, "user name")
        .ok()
        .flatten()
        .and_then(|r| String::from_utf8(r.body).ok())
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
}

/// Keeps the name decisions are recorded under, as a dated decision.
pub fn set_user_name(ev: &Evidence, name: &str) -> Result<String, String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err("Type a name: decisions are recorded under it.".into());
    }
    if name.chars().count() > USER_NAME_MAX {
        return Err(format!("A name is at most {USER_NAME_MAX} characters."));
    }
    if user_name(ev).as_deref() != Some(name.as_str()) {
        ev.add(Kind::Decision, USER, "user name", name.as_bytes())
            .map_err(|e| e.to_string())?;
    }
    Ok(name)
}

/// The wallets now in the books, in the order they were added.
pub fn wallets(ev: &Evidence) -> Result<Vec<Wallet>, dualbook_evidence::Error> {
    let mut out: Vec<Wallet> = Vec::new();
    for r in ev.find(Kind::Decision, USER, "wallet")? {
        if r.request != "wallet" {
            continue;
        }
        match read::<WalletDecision>(&r.body) {
            Some(WalletDecision::Add {
                address,
                label,
                kind,
                ..
            }) => {
                out.retain(|w| w.address != address);
                out.push(Wallet {
                    address,
                    kind,
                    label,
                });
            }
            Some(WalletDecision::Remove { address, .. }) => out.retain(|w| w.address != address),
            None => {}
        }
    }
    Ok(out)
}

pub fn add_wallet_decision(
    ev: &Evidence,
    decision: &WalletDecision,
) -> Result<(), dualbook_evidence::Error> {
    let body = serde_json::to_vec(decision).expect("decision serialises");
    ev.add(Kind::Decision, USER, "wallet", &body)?;
    Ok(())
}

pub fn syncs(ev: &Evidence) -> Result<Vec<SyncRecord>, dualbook_evidence::Error> {
    Ok(ev
        .find(Kind::Decision, APP, "sync")?
        .into_iter()
        .filter(|r| r.request == "sync")
        .filter_map(|r| read(&r.body))
        .collect())
}

pub fn add_sync(ev: &Evidence, record: &SyncRecord) -> Result<(), dualbook_evidence::Error> {
    let body = serde_json::to_vec(record).expect("sync record serialises");
    ev.add(Kind::Decision, APP, "sync", &body)?;
    Ok(())
}

/// Every block range fetched for an address, over all syncs.
pub fn coverage_of(syncs: &[SyncRecord], address: &str) -> Vec<(u64, u64)> {
    syncs
        .iter()
        .flat_map(|s| s.coverage.iter())
        .filter(|c| c.address == address)
        .map(|c| (c.from, c.to))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallets_follow_the_decisions_in_order() {
        let ev = Evidence::in_memory().unwrap();
        let add = |a: &str| WalletDecision::Add {
            address: a.into(),
            label: a.into(),
            kind: WalletKind::Ordinary,
            checked_at_block: 1,
            by: Some("Vlad".into()),
        };
        add_wallet_decision(&ev, &add("0xa")).unwrap();
        add_wallet_decision(&ev, &add("0xb")).unwrap();
        add_wallet_decision(
            &ev,
            &WalletDecision::Remove {
                address: "0xa".into(),
                by: None,
            },
        )
        .unwrap();
        let ws = wallets(&ev).unwrap();
        assert_eq!(ws.len(), 1);
        assert_eq!(ws[0].address, "0xb");
        // The company defaults are saved once, as a decision.
        assert_eq!(company(&ev).unwrap().functional_currency, "EUR");
        company(&ev).unwrap();
        assert_eq!(ev.find(Kind::Decision, USER, "company").unwrap().len(), 1);
    }

    #[test]
    fn a_company_edit_is_a_new_dated_decision() {
        let ev = Evidence::in_memory().unwrap();
        let edit = |name: &str, basis| CompanyEdit {
            name: name.into(),
            basis,
            functional_currency: "EUR".into(),
            presentation_currency: "USD".into(),
            cutoff_time_zone: "UTC".into(),
            functional_reason: String::new(),
            currency_change: None,
        };
        let (c, changed) = edit_company(
            &ev,
            &edit("  Acme   Holdings ", Basis::UsGaap),
            Some("Vlad"),
        )
        .unwrap();
        assert_eq!(c.decided_by.as_deref(), Some("Vlad"));
        assert_eq!(
            changed,
            Changed {
                any: true,
                data: false
            }
        );
        assert_eq!(c.name, "Acme Holdings");
        assert_eq!(c.basis, Basis::UsGaap);
        // The other settings stay as they were.
        assert_eq!(c.functional_currency, "EUR");
        assert_eq!(company(&ev).unwrap(), c);
        // The same values again add nothing.
        assert!(
            !edit_company(&ev, &edit("Acme Holdings", Basis::UsGaap), None)
                .unwrap()
                .1
                .any
        );
        // The defaults, then the edit.
        assert_eq!(ev.find(Kind::Decision, USER, "company").unwrap().len(), 2);
        assert!(edit_company(&ev, &edit("   ", Basis::Ifrs), None).is_err());
        assert!(edit_company(&ev, &edit(&"x".repeat(NAME_MAX + 1), Basis::Ifrs), None).is_err());
    }

    #[test]
    fn a_new_currency_or_zone_needs_the_books_read_again() {
        let ev = Evidence::in_memory().unwrap();
        let edit = |cur: &str, zone: &str| CompanyEdit {
            name: "Demo company (illustrative)".into(),
            basis: Basis::Ifrs,
            functional_currency: "EUR".into(),
            presentation_currency: cur.into(),
            cutoff_time_zone: zone.into(),
            functional_reason: String::new(),
            currency_change: None,
        };
        let (c, changed) = edit_company(&ev, &edit("gbp", "Europe/Berlin"), None).unwrap();
        assert_eq!(
            changed,
            Changed {
                any: true,
                data: true
            }
        );
        assert_eq!(c.presentation_currency, "GBP");
        assert_eq!(c.cutoff_time_zone, "Europe/Berlin");
        // The books' own currency: no translation.
        assert!(
            edit_company(&ev, &edit("EUR", "Europe/Berlin"), None)
                .unwrap()
                .1
                .data
        );
        // No ECB rate, or no such zone: refused, nothing saved.
        assert!(edit_company(&ev, &edit("BGN", "UTC"), None).is_err());
        assert!(edit_company(&ev, &edit("USD", "Mars/Olympus"), None).is_err());
        assert_eq!(company(&ev).unwrap().presentation_currency, "EUR");
        // EUR first, then the ECB list.
        let ch = choices(&company(&ev).unwrap());
        assert_eq!(ch.presentation_currencies[0], "EUR");
        assert_eq!(ch.presentation_currencies.len(), 1 + ECB_CURRENCIES.len());
    }

    #[test]
    fn books_can_be_kept_in_dollars_and_shown_in_euros() {
        let ev = Evidence::in_memory().unwrap();
        let edit = |books: &str, shown: &str, why: &str| CompanyEdit {
            name: "Demo company (illustrative)".into(),
            basis: Basis::Ifrs,
            functional_currency: books.into(),
            presentation_currency: shown.into(),
            cutoff_time_zone: "UTC".into(),
            functional_reason: why.into(),
            currency_change: Some(CurrencyChange::WrongFromStart),
        };
        // A new books currency needs its reason.
        assert!(edit_company(&ev, &edit("usd", "EUR", "  "), None).is_err());
        let why = "Earns and spends in dollars; funded in USDC";
        // And which change it is: a change in the facts on a date can't be
        // booked in Lite, so it is refused.
        let untold = CompanyEdit {
            currency_change: None,
            ..edit("usd", "EUR", why)
        };
        assert!(
            edit_company(&ev, &untold, None)
                .unwrap_err()
                .contains("wrong from the start")
        );
        let dated = CompanyEdit {
            currency_change: Some(CurrencyChange::FactsChanged),
            ..edit("usd", "EUR", why)
        };
        assert!(
            edit_company(&ev, &dated, None)
                .unwrap_err()
                .contains("can't book a change on a date")
        );
        assert_eq!(company(&ev).unwrap().functional_currency, "EUR");
        // Wrong from the start: every year restated in dollars.
        let (c, changed) = edit_company(&ev, &edit("usd", "EUR", why), None).unwrap();
        assert_eq!(c.corrected_from.as_deref(), Some("EUR"));
        assert_eq!(c.functional_reason, why);
        assert!(changed.data);
        assert_eq!(
            (
                c.functional_currency.as_str(),
                c.presentation_currency.as_str()
            ),
            ("USD", "EUR")
        );
        // USD first, then EUR, then the ECB list without USD.
        let ch = choices(&c);
        assert_eq!(
            &ch.presentation_currencies[..2],
            &["USD".to_string(), "EUR".to_string()]
        );
        assert_eq!(ch.presentation_currencies.len(), 1 + ECB_CURRENCIES.len());
        assert_eq!(ch.functional_currencies, vec!["EUR", "USD"]);
        // No price list in pounds.
        assert!(edit_company(&ev, &edit("GBP", "GBP", "Earns pounds"), None).is_err());
        // Back to euros: the dollar reason doesn't explain it.
        assert!(edit_company(&ev, &edit("EUR", "USD", why), None).is_err());
        // The reason can't be cleared once given.
        assert!(edit_company(&ev, &edit("USD", "EUR", ""), None).is_err());
    }

    #[test]
    fn the_user_name_is_a_dated_decision() {
        let ev = Evidence::in_memory().unwrap();
        assert_eq!(user_name(&ev), None);
        assert!(set_user_name(&ev, "   ").is_err());
        assert_eq!(set_user_name(&ev, " Vlad   T ").unwrap(), "Vlad T");
        set_user_name(&ev, "Vlad T").unwrap();
        assert_eq!(user_name(&ev).as_deref(), Some("Vlad T"));
        assert_eq!(ev.find(Kind::Decision, USER, "user name").unwrap().len(), 1);
    }

    #[test]
    fn books_saved_before_the_basis_setting_are_ifrs() {
        let old = br#"{"name":"Old","functional_currency":"EUR","presentation_currency":"USD","cutoff_time_zone":"UTC","asu_2023_08_from":"2023-01-01"}"#;
        let c: Company = serde_json::from_slice(old).unwrap();
        assert_eq!(c.basis, Basis::Ifrs);
    }
}
