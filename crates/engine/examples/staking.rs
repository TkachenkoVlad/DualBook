//! Rebuild the README example with the real measurement and reporting code.
//! All prices and events are synthetic. No files, wallets or network required.
use chrono::NaiveDate;
use dualbook_engine::real::{
    accounts,
    books::Booked,
    compute::day_end,
    events::{Event, Kind, Leg},
    measure::{Flags, PriceBook, Run},
    prices::Quote,
    reports,
    rules::{NATIVE, RULES},
};
use dualbook_types::{Basis, ByBasis, Period, Presenting};
use rust_decimal::Decimal;

const STETH: &str = "0xae7ab96520de3a18e5e111b5eaab095312d7fe84";
const ETH: i64 = 1_000_000_000_000_000_000;

fn event(time: i64, kind: Kind, legs: &[(&str, i64)]) -> Event {
    Event {
        tx: None,
        block: 0,
        time,
        order: (0, 0),
        called: matches!(kind, Kind::Conversion),
        kind,
        legs: legs
            .iter()
            .map(|(pool, units)| Leg {
                pool: pool.to_string(),
                units: (*units).into(),
                counterparty: None,
            })
            .collect(),
        fee: 0.into(),
        fee_by_owner: 0.into(),
        unpriced: vec![],
    }
}

fn main() {
    let period = Period {
        start: NaiveDate::from_ymd_opt(2025, 1, 1).unwrap(),
        end: NaiveDate::from_ymd_opt(2025, 12, 31).unwrap(),
    };
    let end = day_end(period.end);
    let buy = end - 86_400;
    let stake = end - 3600;
    let events = vec![
        event(buy, Kind::Contribution, &[(NATIVE, ETH)]),
        event(stake, Kind::Conversion, &[(NATIVE, -ETH), (STETH, ETH - 1)]),
    ];
    let quote = |price: i64| {
        Some(Quote {
            price: price.into(),
            source: "Illustration".into(),
            stale_minutes: Some(0),
            level: 1,
        })
    };
    let prices = PriceBook::from([
        ((NATIVE.into(), buy), quote(2000)),
        ((NATIVE.into(), stake), quote(3000)),
        ((STETH.into(), stake), quote(2990)),
        ((STETH.into(), end), quote(2990)),
    ]);
    let run = |basis, flags| Run::new(basis, flags, &RULES, &prices).run(&events, end);
    let books = ByBasis {
        ifrs: run(Basis::Ifrs, Flags::default()),
        us_gaap: run(Basis::UsGaap, Flags::default()),
    };
    let alt = run(
        Basis::Ifrs,
        Flags::named("ifrs_conversion_at_fair_value").unwrap(),
    );
    println!("# DualBook · Liquid staking\n");
    println!(
        "Illustrative EUR journals for 2025. The owner contributes one ETH at €2,000. The company stakes it when ETH is worth €3,000 and receives stETH worth €2,990. Gas and rewards are zero in this example."
    );
    for (label, m, expected) in [
        ("IFRS", &books.ifrs, 0),
        ("US GAAP", &books.us_gaap, 99000),
        ("Alternative IFRS treatment", &alt, 98402),
    ] {
        assert!(m.missing_prices.is_empty());
        println!(
            "\n## {label}\n\n| Date | Event | Account | Debit | Credit |\n|---|---|---|---:|---:|"
        );
        let mut income = Decimal::ZERO;
        for j in &m.journals {
            assert!(j.lines.iter().map(|l| l.amount).sum::<Decimal>().is_zero());
            for l in &j.lines {
                let (code, name) = accounts::code(&RULES, &l.account);
                println!(
                    "| {} | {} | {code} · {name} | {:.2} | {:.2} |",
                    j.date,
                    j.what,
                    l.amount.max(Decimal::ZERO),
                    (-l.amount).max(Decimal::ZERO)
                );
                if l.account.is_profit_or_loss() {
                    income -= l.amount;
                }
            }
        }
        assert_eq!(income, Decimal::new(expected, 2));
        println!("\n**Profit €{income:.2}**");
    }
    let b = Booked {
        events,
        books: Some(books),
        as_of: end,
        opening: day_end(period.start.pred_opt().unwrap()),
        ..Default::default()
    };
    let bridge = reports::bridge(&RULES, &b, Presenting::Functional, &period).unwrap();
    assert_eq!(
        bridge.us_gaap_equity - bridge.ifrs_equity,
        Decimal::from(990)
    );
    println!(
        "\n## Closing equity bridge\n\n| Component | EUR |\n|---|---:|\n| IFRS equity | {:.2} |",
        bridge.ifrs_equity
    );
    for row in bridge.items {
        println!("| {} | {:.2} |", row.label, row.amount);
    }
    println!("| US GAAP equity | {:.2} |", bridge.us_gaap_equity);
}
