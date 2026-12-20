//! From events to the books: work out every fair value the books need, read
//! them (through the evidence file), cross-check the reporting-date prices
//! with Chainlink, then run the measurement on both bases, once with the
//! policies applied and once per computable alternative in the judgment
//! register.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{Days, NaiveDate};
use dualbook_chain::node::Receipt;
use dualbook_chain::{FetchError, Fetcher};
use dualbook_types::{Basis, ByBasis};
use num_bigint::BigInt;
use num_traits::{Signed, Zero};

use super::ai::Helper;
use super::checks::{self, PriceCheck};
use super::compute::{DayBlocks, Progress, day_end};
use super::decide::{self, AiCase};
use super::events::{self, Event, Kind};
use super::ledger::{Entity, Movement, WalletData};
use super::measure::{Flags, HandLines, Measured, PriceBook, Run, date_of, reporting_dates};
use super::prices::{Pricer, Rates};
use super::rules::{NATIVE, Rules, UsClass};

#[derive(Clone, Debug, Default)]
pub struct Booked {
    /// The moment the books are drawn up to: the period end once it is over,
    /// otherwise the last synced block's time.
    pub as_of: i64,
    pub as_of_block: u64,
    /// The last second before the period: its books are the opening ones.
    pub opening: i64,
    pub events: Vec<Event>,
    pub books: Option<ByBasis<Measured>>,
    /// Each computable alternative from the register, by its effect name.
    pub alternatives: BTreeMap<String, ByBasis<Measured>>,
    pub rates: Rates,
    pub prices: PriceStats,
    /// Each OKX price behind a reporting-date value, against Chainlink.
    pub checks: Vec<PriceCheck>,
    /// Each transaction the rules couldn't book, and what became of it.
    pub ai: Vec<AiCase>,
    /// For each listed receipt token the company moved, its underlying's
    /// price at the as-of moment: the shortfall's value in the close pack.
    pub shortfall_prices: HashMap<String, rust_decimal::Decimal>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PriceStats {
    /// Prices read (each token at each moment once).
    pub used: u64,
    /// Of those, with no OKX trade in the minutes before beyond the rules'
    /// staleness limit.
    pub stale: u64,
    pub missing: u64,
}

/// A price the books need: token, moment, and the block when the moment is
/// an event's (day ends find theirs only if a look-through rate needs it).
struct Need {
    token: String,
    t: i64,
    block: Option<u64>,
}

/// Every fair value the measurement can ask for, on any basis and under any
/// alternative: each event's tokens at its moment; the ASC 350-30 tokens at
/// each day end they are held; every holding at each reporting date.
fn price_needs(rules: &Rules, events: &[Event], as_of: i64, as_of_block: u64) -> Vec<Need> {
    let mut needs: BTreeMap<(String, i64), Option<u64>> = BTreeMap::new();
    let mut add = |token: &str, t: i64, block: Option<u64>| {
        needs.entry((token.to_string(), t)).or_insert(block);
    };
    let mut units: BTreeMap<String, BigInt> = BTreeMap::new();
    let cost_class = |p: &str| rules.token(p).is_some_and(|t| t.us_gaap == UsClass::Cost);
    let held = |units: &BTreeMap<String, BigInt>| {
        units
            .iter()
            .filter(|(_, u)| !u.is_zero())
            .map(|(p, _)| p.clone())
            .collect::<Vec<_>>()
    };
    let Some(first) = events.first().map(|e| e.time) else {
        return Vec::new();
    };
    let reporting: BTreeSet<i64> = reporting_dates(first, as_of).into_iter().collect();
    let mut day = date_of(first);
    let close = |d: NaiveDate,
                 units: &BTreeMap<String, BigInt>,
                 add: &mut dyn FnMut(&str, i64, Option<u64>)| {
        let t = day_end(d);
        for p in held(units) {
            if cost_class(&p) && units[&p].is_positive() {
                add(&p, t, None);
            }
        }
        if reporting.contains(&t) {
            for p in held(units) {
                add(&p, t, None);
            }
        }
    };
    for e in events.iter().filter(|e| e.time <= as_of) {
        let d = date_of(e.time);
        while day < d {
            close(day, &units, &mut add);
            day = day + Days::new(1);
        }
        for leg in &e.legs {
            add(&leg.pool, e.time, Some(e.block));
            *units.entry(leg.pool.clone()).or_default() += &leg.units;
        }
        if e.fee.is_positive() || e.fee_by_owner.is_positive() {
            add(NATIVE, e.time, Some(e.block));
        }
        *units.entry(NATIVE.into()).or_default() -= &e.fee;
    }
    let last = date_of(as_of);
    while day < last {
        close(day, &units, &mut add);
        day = day + Days::new(1);
    }
    // The as-of moment: every holding, and the ASC 350-30 tokens' last day.
    for p in held(&units) {
        add(&p, as_of, Some(as_of_block));
    }
    // Look-through tokens need their underlying at the same moments.
    let mut out: Vec<Need> = needs
        .into_iter()
        .map(|((token, t), block)| Need { token, t, block })
        .collect();
    out.sort_by_key(|n| (n.t, n.token.clone()));
    out
}

#[allow(clippy::too_many_arguments)]
pub fn book(
    f: &mut Fetcher,
    rules: &Rules,
    entity: &Entity,
    data: &[WalletData],
    moves: &[Movement],
    receipts: &HashMap<String, Receipt>,
    helper: Option<&mut Helper>,
    days: &mut DayBlocks,
    as_of: (i64, u64),
    opening: i64,
    presentation_currency: &str,
    hand: &ByBasis<BTreeMap<String, HandLines>>,
    progress: Progress,
) -> Result<Booked, FetchError> {
    progress("Sorting transactions into events", 0, 1);
    let mut events = events::classify(f, rules, entity, moves, receipts)?;
    let (as_of, as_of_block) = as_of;
    // What the rules couldn't book goes to the AI, or waits for the user's
    // answer; what can now be booked is, before anything is priced.
    let ai = decide::ai_pass(
        f,
        rules,
        data,
        moves,
        receipts,
        &mut events,
        helper,
        &mut |step, done, total| progress(step, done, total),
    );

    let needs = price_needs(rules, &events, as_of, as_of_block);
    let mut pricer = Pricer::new(rules);
    let mut stats = PriceStats::default();
    let stale_after = rules.measurement.stale_after_minutes as i64;
    for (i, n) in needs.iter().enumerate() {
        if i % 20 == 0 {
            progress("Reading prices", i as u64, needs.len() as u64);
        }
        let day = date_of(n.t);
        let mut block = |f: &mut Fetcher| match n.block {
            Some(b) => Ok(b),
            None => days.end_block(f, day),
        };
        let q = pricer.quote(f, &n.token, n.t, &mut block)?;
        stats.used += 1;
        match &q {
            None => stats.missing += 1,
            Some(q) if q.stale_minutes.is_none_or(|m| m > stale_after) => stats.stale += 1,
            Some(_) => {}
        }
    }

    // The cross-check: at each reporting date, every token with its own
    // market that a period-end value rests on, directly or by look-through.
    let reporting: BTreeSet<i64> = events
        .first()
        .map(|e| reporting_dates(e.time, as_of).into_iter().collect())
        .unwrap_or_default();
    let mut to_check: BTreeMap<(i64, String), Option<u64>> = BTreeMap::new();
    for n in needs.iter().filter(|n| reporting.contains(&n.t)) {
        if let Some(root) = checks::own_market_root(rules, &n.token) {
            to_check.entry((n.t, root.to_string())).or_insert(n.block);
        }
    }
    let mut price_checks = Vec::new();
    let total = to_check.len() as u64;
    for (i, ((t, token), block)) in to_check.into_iter().enumerate() {
        progress("Cross-checking prices with Chainlink", i as u64, total);
        let day = date_of(t);
        // A token with its own market needs no block for its price.
        let mut at = |f: &mut Fetcher| days.end_block(f, day);
        let Some(q) = pricer.quote(f, &token, t, &mut at)? else {
            continue;
        };
        let read = match block {
            Some(b) => Ok(b),
            None => days.end_block(f, day),
        }
        .and_then(|b| checks::check(f, rules, &token, q.price, t, b));
        price_checks.push(match read {
            Ok(c) => c,
            Err(e) => PriceCheck::unread(t, &token, q.price, e.message),
        });
    }
    // The listed receipt tokens the company moved, valued at their
    // underlying's price at the as-of moment, for the close pack.
    let mut shortfall_prices = HashMap::new();
    for e in &rules.emptied {
        let moved = moves
            .iter()
            .any(|m| m.asset == super::ledger::Asset::Token(e.contract.clone()));
        if !moved {
            continue;
        }
        // Not read yet (books synced before this was asked): the close pack
        // shows the units only, until the next sync reads the price.
        let mut at = |_: &mut Fetcher| Ok(as_of_block);
        if let Ok(Some(q)) = pricer.quote(f, &e.underlying, as_of, &mut at) {
            shortfall_prices.insert(e.contract.clone(), q.price);
        }
    }
    let prices: PriceBook = pricer.quotes.clone();

    progress("Reading exchange rates", 0, 1);
    let rates = match events.first() {
        Some(e) if presentation_currency != super::currency::books() => {
            let from = date_of(e.time);
            // The closing rate is the cut day's fixing once it is published:
            // once the period is over (IAS 21.39(a)), and for an interim cut
            // at a day's end after the ECB's 16:00 publication. Otherwise
            // (a cut before it) the day before's, the last published then.
            let over = as_of == super::compute::day_end(super::settings::period().end);
            let cut = date_of(as_of);
            let published = cut
                .and_hms_opt(16, 0, 0)
                .map(|t| t.and_utc().timestamp())
                .unwrap_or(i64::MAX);
            let day_end = as_of == super::compute::day_end(cut);
            let to = if over || (day_end && as_of >= published) {
                cut
            } else {
                cut - Days::new(1)
            };
            Rates::fetch(
                f,
                &super::currency::books(),
                presentation_currency,
                from,
                to.max(from),
            )?
        }
        _ => Rates::identity(&super::currency::books()),
    };

    progress("Booking both bases", 0, 1);
    // The owner's journals by hand go into every run; an alternative from
    // the register posts them even where it leaves a different amount in
    // suspense, so its profit effect is the alternative's alone.
    let run = |flags: Flags| {
        let loose = flags != Flags::default();
        ByBasis {
            ifrs: Run::new(Basis::Ifrs, flags, rules, &prices)
                .with_hand(hand.ifrs.clone(), loose)
                .run(&events, as_of),
            us_gaap: Run::new(Basis::UsGaap, flags, rules, &prices)
                .with_hand(hand.us_gaap.clone(), loose)
                .run(&events, as_of),
        }
    };
    let books = run(Flags::default());
    let mut alternatives = BTreeMap::new();
    for j in &rules.judgments {
        if let Some(flags) = Flags::named(&j.effect) {
            alternatives
                .entry(j.effect.clone())
                .or_insert_with(|| run(flags));
        }
    }
    Ok(Booked {
        as_of,
        as_of_block,
        opening,
        events,
        books: Some(books),
        alternatives,
        rates,
        prices: stats,
        checks: price_checks,
        ai,
        shortfall_prices,
    })
}

/// Events no rule could book: held in suspense, they block the close. One
/// the owner's journal by hand books on both bases isn't.
pub fn unbooked(b: &Booked) -> impl Iterator<Item = (&Event, &str)> {
    b.events
        .iter()
        .filter(|e| e.time <= b.as_of)
        .filter(|e| e.tx.as_deref().is_none_or(|t| !super::hand::cleared(b, t)))
        .filter_map(|e| match &e.kind {
            Kind::Unbooked { why } | Kind::ManualReview { why } => Some((e, why.as_str())),
            _ => None,
        })
}
