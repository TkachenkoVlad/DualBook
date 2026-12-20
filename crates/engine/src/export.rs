//! The report pack as one static HTML file: the statements on both bases in
//! both currencies, the trial balances, the bridge, the roll-forward, the
//! judgment register, the AI decisions and the close. Built only from the
//! views the screens show, so the file says what the app says. It needs no
//! script and no network, so it can be printed, mailed or served as is.

use std::fmt::Write as _;

use chrono::{DateTime, Utc};
use dualbook_types::{
    AiView, Basis, CheckStatus, CloseView, DecidedBy, JudgmentEffect, LineKind, LockState,
    Presenting, ReportsRequest, ReportsView, SetupView, Tie, Units, UserError,
};
use rust_decimal::{Decimal, RoundingStrategy};

use crate::Books;

/// Escapes text for HTML.
pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// A transaction hash as a link to its Etherscan page.
fn tx_link(hash: &str) -> String {
    match dualbook_types::etherscan_url("tx", hash) {
        Some(url) => format!("<a href=\"{url}\">{}</a>", esc(hash)),
        None => esc(hash),
    }
}

fn group(digits: &str) -> String {
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Money in cents with thousands separators, such as "EUR 12,345.67" or
/// "EUR −1,234.50": the pack shows the amounts the books hold, so its lines
/// add up to its totals.
pub fn money(x: Decimal, currency: &str) -> String {
    let c = x.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);
    if c.is_zero() {
        return format!("{currency} 0.00");
    }
    let sign = if c.is_sign_negative() { "−" } else { "" };
    let s = format!("{:.2}", c.abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, "00"));
    format!("{currency} {sign}{}.{frac}", group(int))
}

/// Exact money with cents, for the trial balance.
fn cents(x: Decimal) -> String {
    if x.is_zero() {
        return String::new();
    }
    let s = format!("{:.2}", x.abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, "00"));
    let sign = if x.is_sign_negative() { "−" } else { "" };
    format!("{sign}{}.{frac}", group(int))
}

fn units(u: &Units) -> String {
    let neg = u.raw.starts_with('-');
    let digits = u.raw.trim_start_matches('-');
    let d = u.decimals as usize;
    let padded = format!("{digits:0>width$}", width = d + 1);
    let (int, frac) = padded.split_at(padded.len() - d);
    let frac: String = frac
        .chars()
        .take(6)
        .collect::<String>()
        .trim_end_matches('0')
        .to_string();
    let sign = if neg { "−" } else { "" };
    if frac.is_empty() {
        format!("{sign}{}", group(int))
    } else {
        format!("{sign}{}.{frac}", group(int))
    }
}

const STYLE: &str = r#"
body{font:15px/1.45 -apple-system,BlinkMacSystemFont,"Segoe UI",Helvetica,Arial,sans-serif;color:#1d1d1f;max-width:980px;margin:2rem auto;padding:0 1.25rem}
h1{font-size:1.7rem;margin:0 0 .25rem}h2{font-size:1.3rem;margin:2.5rem 0 .5rem;border-bottom:1px solid #d2d2d7;padding-bottom:.25rem}
h3{font-size:1.05rem;margin:1.5rem 0 .4rem}.muted{color:#6e6e73}.bad{color:#b3261e}.good{color:#1b7a3a}
table{border-collapse:collapse;width:100%;margin:.4rem 0 1rem}td,th{padding:.25rem .5rem;border-bottom:1px solid #ececf0;text-align:left;vertical-align:top}
th{font-weight:600;color:#424245}.num{text-align:right;white-space:nowrap;font-variant-numeric:tabular-nums}
tr.subtotal td{font-weight:600}tr.total td{font-weight:700;border-top:2px solid #1d1d1f}
.mono{font-family:ui-monospace,Menlo,monospace;font-size:.85em}.cols{display:grid;grid-template-columns:1fr 1fr;gap:1.5rem}
nav a{margin-right:1rem}.box{border:1px solid #d2d2d7;border-radius:8px;padding:.75rem 1rem;margin:1rem 0}
@media print{nav{display:none}h2{break-before:page}}
"#;

fn statement(out: &mut String, s: &dualbook_types::Statement, currency: &str) {
    let _ = write!(out, "<h3>{}</h3><table><tbody>", esc(&s.title));
    for l in &s.lines {
        let class = match l.kind {
            LineKind::Item => "",
            LineKind::Subtotal => " class=\"subtotal\"",
            LineKind::Total => " class=\"total\"",
        };
        let _ = write!(
            out,
            "<tr{class}><td>{}</td><td class=\"num\">{}</td></tr>",
            esc(&l.label),
            money(l.amount, currency)
        );
    }
    out.push_str("</tbody></table>");
}

fn basis_name(b: Basis) -> &'static str {
    match b {
        Basis::Ifrs => "IFRS",
        Basis::UsGaap => "US GAAP",
    }
}

fn statements(out: &mut String, v: &ReportsView) {
    let _ = write!(
        out,
        "<p class=\"muted\">{}{}</p>",
        esc(&v.basis_note),
        v.rates_note
            .as_ref()
            .map(|r| format!(". {}.", esc(r)))
            .unwrap_or_default()
    );
    for s in &v.statements {
        statement(out, s, &v.currency);
    }
}

fn trial_balance(out: &mut String, v: &ReportsView) {
    let Some(tb) = &v.trial_balance else {
        out.push_str("<p class=\"muted\">No trial balance yet.</p>");
        return;
    };
    let _ = write!(
        out,
        "<h3>Trial balance, {}</h3><p class=\"muted\">At {}, in {}. Results and distributions before the period are in retained earnings.</p>\
         <table><thead><tr><th>Code</th><th>Account</th><th class=\"num\">Debit</th><th class=\"num\">Credit</th></tr></thead><tbody>",
        basis_name(v.basis),
        tb.as_of,
        esc(&tb.currency)
    );
    for r in &tb.rows {
        let _ = write!(
            out,
            "<tr><td class=\"mono\">{}</td><td>{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr>",
            esc(&r.code),
            esc(&r.name),
            cents(r.debit),
            cents(r.credit)
        );
    }
    let _ = write!(
        out,
        "<tr class=\"total\"><td></td><td>Total</td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr></tbody></table>",
        cents(tb.debit),
        cents(tb.credit)
    );
}

fn notes(out: &mut String, v: &ReportsView) {
    for n in &v.notes {
        let _ = write!(
            out,
            "<h3>{} <span class=\"muted\">({})</span></h3>",
            esc(&n.title),
            esc(&n.reference)
        );
        for t in &n.text {
            let _ = write!(out, "<p>{}</p>", esc(t));
        }
        for t in &n.tables {
            if let Some(c) = &t.caption {
                let _ = write!(out, "<p class=\"muted\">{}</p>", esc(c));
            }
            out.push_str("<table><thead><tr><th></th>");
            for c in &t.columns {
                let _ = write!(out, "<th class=\"num\">{}</th>", esc(c));
            }
            out.push_str("</tr></thead><tbody>");
            for r in &t.rows {
                let class = match r.kind {
                    LineKind::Item => "",
                    LineKind::Subtotal => " class=\"subtotal\"",
                    LineKind::Total => " class=\"total\"",
                };
                let _ = write!(out, "<tr{class}><td>{}</td>", esc(&r.label));
                for c in &r.cells {
                    let s = match c {
                        dualbook_types::NoteCell::Empty => String::new(),
                        dualbook_types::NoteCell::Money(x) => money(*x, &n.currency),
                        dualbook_types::NoteCell::Text(t) => esc(t),
                    };
                    let _ = write!(out, "<td class=\"num\">{s}</td>");
                }
                out.push_str("</tr>");
            }
            out.push_str("</tbody></table>");
        }
    }
}

fn bridge(out: &mut String, v: &ReportsView) {
    let b = &v.bridge;
    let _ = write!(
        out,
        "<h3>In {}</h3><table><tbody><tr class=\"subtotal\"><td>IFRS equity</td><td class=\"num\">{}</td></tr>",
        esc(&v.currency),
        money(b.ifrs_equity, &v.currency)
    );
    for i in &b.items {
        let _ = write!(
            out,
            "<tr><td>{}{}</td><td class=\"num\">{}</td></tr>",
            esc(&i.label),
            i.driver
                .as_ref()
                .map(|d| format!(" <span class=\"muted\">({})</span>", esc(d)))
                .unwrap_or_default(),
            money(i.amount, &v.currency)
        );
    }
    let _ = write!(
        out,
        "<tr class=\"total\"><td>US GAAP equity</td><td class=\"num\">{}</td></tr></tbody></table>",
        money(b.us_gaap_equity, &v.currency)
    );
}

fn roll_forward(out: &mut String, v: &ReportsView) {
    let r = &v.roll_forward_range;
    let _ = write!(
        out,
        "<p class=\"muted\">Units, from {} to {}{}, tied to each token's on-chain balance.</p>\
         <table><thead><tr><th>Token</th><th class=\"num\">Opening</th><th class=\"num\">In</th><th class=\"num\">Out</th>\
         <th class=\"num\">Computed</th><th class=\"num\">Closing</th><th class=\"num\">On-chain</th><th>Ties</th></tr></thead><tbody>",
        r.from,
        r.to,
        if r.period_over {
            ""
        } else {
            " (the period is still open)"
        }
    );
    for row in &v.roll_forward {
        let tie = match &row.tie {
            Tie::Ties => "<span class=\"good\">yes</span>".to_string(),
            Tie::Differs { by } => format!("<span class=\"bad\">by {}</span>", units(by)),
            Tie::Unreadable => "<span class=\"bad\">unreadable</span>".into(),
        };
        let _ = write!(
            out,
            "<tr><td>{}{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td>{tie}</td></tr>",
            esc(&row.token),
            row.note
                .as_ref()
                .map(|n| format!("<br><span class=\"muted\">{}</span>", esc(n)))
                .unwrap_or_default(),
            units(&row.opening),
            units(&row.inflows),
            units(&row.outflows),
            units(&row.computed),
            units(&row.closing),
            units(&row.on_chain),
        );
    }
    out.push_str("</tbody></table>");
    let s = &v.scam_list;
    if s.tokens > 0 {
        let _ = write!(
            out,
            "<p class=\"muted\">Scam-token list: {} tokens. {}.</p>",
            s.tokens,
            esc(&s.note)
        );
    }
}

fn judgments(out: &mut String, v: &ReportsView) {
    for j in &v.judgments {
        let effect = match &j.effect {
            JudgmentEffect::Computed { ifrs, us_gaap } => format!(
                "Effect on profit of the alternative: IFRS {}, US GAAP {}.",
                money(*ifrs, &v.currency),
                money(*us_gaap, &v.currency)
            ),
            JudgmentEffect::NotComputed { reason } => format!("Effect: {}", esc(reason)),
        };
        let _ = write!(
            out,
            "<div class=\"box\"><strong>{}</strong> <span class=\"muted\">({})</span><p>{}</p><p><em>Alternative:</em> {}</p><p class=\"muted\">{}</p></div>",
            esc(&j.title),
            esc(&j.reference),
            esc(&j.text),
            esc(&j.alternative),
            effect
        );
    }
}

fn ai(out: &mut String, a: &AiView) {
    let _ = write!(out, "<p>{}</p>", esc(&a.bar));
    if let Some(m) = &a.model {
        let _ = write!(out, "<p class=\"muted\">Model: {}</p>", esc(m));
    }
    let answered_open = a.booked.iter().filter(|b| b.open).count();
    let open = a.questions.len() + answered_open;
    if open > 0 {
        let mut parts = Vec::new();
        if !a.questions.is_empty() {
            parts.push(format!("{} waiting for an answer", a.questions.len()));
        }
        if answered_open > 0 {
            parts.push(format!(
                "{answered_open} answered that the books can't take, held in suspense"
            ));
        }
        let _ = write!(
            out,
            "<p class=\"bad\">{} open: {}.</p>",
            if open == 1 {
                "1 item".to_string()
            } else {
                format!("{open} items")
            },
            parts.join("; ")
        );
    }
    out.push_str(
        "<table><thead><tr><th>Date</th><th>What happened</th><th>Booked as</th><th>Decided by</th><th class=\"num\">IFRS</th><th class=\"num\">US GAAP</th></tr></thead><tbody>",
    );
    for b in &a.booked {
        let who = match &b.decided_by {
            DecidedBy::Ai { agreement, .. } => {
                format!("AI, {} of {} runs", agreement.agreed, agreement.runs)
            }
            DecidedBy::User { reason, name } => {
                let who = name
                    .as_deref()
                    .map(esc)
                    .unwrap_or_else(|| "A person, name not recorded".into());
                match reason {
                    Some(r) => format!("{who}: {}", esc(r)),
                    None => who,
                }
            }
        };
        let _ = write!(
            out,
            "<tr><td>{}</td><td>{}<br><span class=\"mono muted\">{}</span></td><td>{}</td><td>{who}</td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr>",
            b.tx.date,
            esc(&b.what_happened),
            tx_link(&b.tx.hash),
            match (&b.by_hand, b.open) {
                (_, true) => format!("Open: {}", esc(&b.booked_as.label)),
                (Some(h), false) if h.in_force => format!(
                    "Booked by hand: {}<br><span class=\"muted\">Journal by hand by {}</span>",
                    esc(&b.booked_as.label),
                    esc(&crate::real::close::hand_words(h))
                ),
                _ => esc(&b.booked_as.label),
            },
            money(b.amount.ifrs.amount, &b.amount.ifrs.currency),
            money(b.amount.us_gaap.amount, &b.amount.us_gaap.currency),
        );
    }
    out.push_str("</tbody></table>");
}

fn open_items(out: &mut String, v: &ReportsView) {
    if v.open_items.is_empty() {
        out.push_str("<p class=\"good\">None.</p>");
        return;
    }
    out.push_str(
        "<table><thead><tr><th>Date</th><th>What</th><th>Why it's open</th></tr></thead><tbody>",
    );
    for o in &v.open_items {
        let _ = write!(
            out,
            "<tr><td>{}</td><td>{}{}</td><td>{}</td></tr>",
            o.date,
            esc(&o.what),
            o.tx.as_ref()
                .map(|t| format!("<br><span class=\"mono muted\">{}</span>", tx_link(&t.hash)))
                .unwrap_or_default(),
            esc(&o.why)
        );
    }
    out.push_str("</tbody></table>");
}

fn close(out: &mut String, c: &CloseView) {
    out.push_str("<table><tbody>");
    for ch in &c.checks {
        let (mark, detail) = match &ch.status {
            CheckStatus::Pass => ("<span class=\"good\">✓</span>".to_string(), String::new()),
            CheckStatus::Fail { detail, .. } => {
                ("<span class=\"bad\">✗</span>".to_string(), esc(detail))
            }
        };
        let _ = write!(
            out,
            "<tr><td>{mark}</td><td>{}</td><td class=\"muted\">{detail}</td></tr>",
            esc(&ch.label)
        );
    }
    out.push_str("</tbody></table>");
    match &c.lock {
        LockState::Open => {
            out.push_str("<p>Not locked.</p>");
            for r in &c.reviews {
                let _ = write!(
                    out,
                    "<p>Close pack reviewed by {}, {}: {}.</p>",
                    esc(&r.by),
                    r.at.format("%-d %b %Y, %H:%M UTC"),
                    if r.current {
                        "this close pack"
                    } else {
                        "an earlier close pack, changed since"
                    }
                );
            }
        }
        LockState::Unreadable { detail } => {
            let _ = write!(out, "<p class=\"bad\">{}</p>", esc(detail));
        }
        LockState::Locked(period) => {
            let dualbook_types::LockedPeriod {
                at,
                manifest_fingerprint,
                control,
                close_pack,
                still_matches,
                locked_by,
                reviewed,
                evidence_record,
                adjustments,
                locked_movements,
                ..
            } = period.as_ref();
            let who = if locked_by.is_empty() {
                String::new()
            } else {
                format!(" by {}", esc(locked_by))
            };
            let _ = write!(
                out,
                "<div class=\"box\"><strong>Locked {}{who}</strong><p>{}.</p><p>Manifest fingerprint: <span class=\"mono\">{}</span></p>",
                at.format("%Y-%m-%d %H:%M UTC"),
                esc(reviewed),
                esc(manifest_fingerprint),
            );
            if let Some((seq, hash)) = evidence_record {
                let _ = write!(
                    out,
                    "<p>The lock is evidence record {seq}, fingerprint <span class=\"mono\">{}</span>: <span class=\"mono\">dualbook verify --expect {seq}:{}</span> checks the evidence file still holds it unchanged.</p>",
                    esc(hash),
                    esc(hash)
                );
            }
            let _ = write!(
                out,
                "<p>IFRS: {} journals, {}; US GAAP: {} journals, {}.</p>\
                 <p>Close pack: {} AI decisions, {} answers, {} with a reason, {} dust transfers.</p>",
                control.journals.ifrs,
                esc(&control.numbers.ifrs),
                control.journals.us_gaap,
                esc(&control.numbers.us_gaap),
                close_pack.ai_decisions,
                close_pack.your_answers,
                close_pack.changes,
                close_pack.dust_transfers
            );
            match still_matches {
                Some(true) => out.push_str("<p class=\"good\">Still matches: the books, drawn up again for this pack, give the locked journals, so the figures in this pack are the locked ones.</p>"),
                Some(false) => out.push_str("<p class=\"bad\">Doesn't match: the books, drawn up again for this pack, give different journals from the locked ones. The lock stands; the locked figures, by account, are below.</p>"),
                None => {}
            }
            out.push_str("</div>");
            if let Some(m) = locked_movements {
                for (name, rows) in [("IFRS", &m.ifrs), ("US GAAP", &m.us_gaap)] {
                    let _ = write!(
                        out,
                        "<h3>Locked journals by account, {name}</h3><table><thead><tr><th>Code</th><th>Account</th><th class=\"num\">Debit</th><th class=\"num\">Credit</th></tr></thead><tbody>"
                    );
                    for r in rows {
                        let _ = write!(
                            out,
                            "<tr><td class=\"mono\">{}</td><td>{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr>",
                            esc(&r.code),
                            esc(&r.name),
                            cents(r.debit),
                            cents(r.credit)
                        );
                    }
                    out.push_str("</tbody></table>");
                }
            }
            if !adjustments.is_empty() {
                out.push_str("<h3>Adjustments after the lock</h3><table><thead><tr><th>Number</th><th>Date</th><th>Reason</th><th>By</th><th>Lines</th></tr></thead><tbody>");
                for a in adjustments {
                    let lines: Vec<String> = a
                        .lines
                        .iter()
                        .map(|l| {
                            if l.debit.is_zero() {
                                format!("Cr {} {}", esc(&l.code), cents(l.credit))
                            } else {
                                format!("Dr {} {}", esc(&l.code), cents(l.debit))
                            }
                        })
                        .collect();
                    let _ = write!(
                        out,
                        "<tr><td class=\"mono\">{}</td><td>{}</td><td>{}</td><td>{}</td><td>{} ({})</td></tr>",
                        esc(&a.numbers.join(", ")),
                        a.date,
                        esc(&a.reason),
                        esc(&a.by),
                        lines.join("; "),
                        esc(&a.currency)
                    );
                }
                out.push_str("</tbody></table>");
            }
        }
    }
}

/// The report pack, from the books' own views.
pub fn report_html(books: &dyn Books, generated: DateTime<Utc>) -> Result<String, UserError> {
    let setup: SetupView = books.setup_view();
    let ai_view = books.ai_view();
    let close_view = books.close_view();
    let view = |basis, presenting| books.reports_view(ReportsRequest { basis, presenting });
    let ifrs = view(Basis::Ifrs, Presenting::Functional)?;
    let ifrs_p = view(Basis::Ifrs, Presenting::Presentation)?;
    let us = view(Basis::UsGaap, Presenting::Functional)?;
    let us_p = view(Basis::UsGaap, Presenting::Presentation)?;
    let c = &setup.company;
    let p = &setup.period;

    let mut out = String::new();
    let _ = write!(
        out,
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{} — report pack {} to {}</title><style>{STYLE}</style></head><body>",
        esc(&c.name),
        p.start,
        p.end
    );
    let same = c.functional_currency == c.presentation_currency;
    let currencies = if same {
        format!(
            "Functional and presentation currency {}.",
            esc(&c.functional_currency)
        )
    } else {
        format!(
            "Presented in {}, the presentation currency, with every amount translated, notes included; the books are kept in {}, the functional currency, shown alongside (IAS 21.38).",
            esc(&c.presentation_currency),
            esc(&c.functional_currency)
        )
    };
    let lock = match &close_view.lock {
        LockState::Open => "not locked".to_string(),
        LockState::Locked(period) => format!("locked {}", period.at.format("%Y-%m-%d")),
        LockState::Unreadable { .. } => "locked".to_string(),
    };
    let _ = write!(
        out,
        "<h1>{}</h1><p>Report pack for the period {} to {}, on IFRS and US GAAP. {currencies} Days end at midnight {}. \
         The period is {lock}.</p>\
         <p class=\"muted\">Illustrative company. Ordinary external transfers are assumed to be owner contributions or distributions. Generated {}. \
         One period with no comparatives and no cash-flow statement, because the company holds no cash (IAS 1.10(d); ASC 230-10-15-3); \
         so the pack makes no statement of compliance with IFRS or US GAAP (IAS 1.16). IFRS 18, issued and not yet applied, is in the IFRS notes.</p>",
        esc(&c.name),
        p.start,
        p.end,
        esc(&c.cutoff_time_zone),
        generated.format("%Y-%m-%d %H:%M UTC")
    );
    if !setup.sample.is_empty() {
        out.push_str("<p class=\"bad\">Parts of these figures are the stand-in engine's samples, not real books.</p>");
    }
    out.push_str(
        "<nav><a href=\"#ifrs\">IFRS</a><a href=\"#usgaap\">US GAAP</a><a href=\"#tb\">Trial balances</a><a href=\"#bridge\">Bridge</a>\
         <a href=\"#rollforward\">Roll-forward</a><a href=\"#judgments\">Judgments</a><a href=\"#ai\">AI decisions</a>\
         <a href=\"#open\">Open items</a><a href=\"#close\">Close</a></nav>",
    );
    for (id, title, f, pr) in [
        ("ifrs", "IFRS", &ifrs, &ifrs_p),
        ("usgaap", "US GAAP", &us, &us_p),
    ] {
        let _ = write!(
            out,
            "<h2 id=\"{id}\">{title} statements</h2><div class=\"cols\"><div>"
        );
        statements(&mut out, f);
        // A second column only when the statements are also translated.
        if !same {
            out.push_str("</div><div>");
            statements(&mut out, pr);
        }
        out.push_str("</div></div>");
        // The notes in the currency the statements are presented in.
        let shown = if same { f } else { pr };
        let _ = write!(
            out,
            "<h2 id=\"{id}-notes\">{title} notes</h2><p class=\"muted\">In {}{}.</p>",
            esc(&shown.currency),
            if same {
                ", the functional currency"
            } else {
                ", the presentation currency, translated as the statements are"
            }
        );
        notes(&mut out, shown);
    }
    out.push_str("<h2 id=\"tb\">Trial balances</h2>");
    trial_balance(&mut out, &ifrs);
    trial_balance(&mut out, &us);
    out.push_str(
        "<h2 id=\"bridge\">Bridge from IFRS to US GAAP equity</h2><div class=\"cols\"><div>",
    );
    bridge(&mut out, &ifrs);
    if !same {
        out.push_str("</div><div>");
        bridge(&mut out, &ifrs_p);
    }
    out.push_str("</div></div>");
    out.push_str("<h2 id=\"rollforward\">Token roll-forward</h2>");
    roll_forward(&mut out, &ifrs);
    out.push_str("<h2 id=\"judgments\">Judgment register</h2>");
    judgments(&mut out, &ifrs);
    out.push_str("<h2 id=\"ai\">AI decisions</h2>");
    ai(&mut out, &ai_view);
    out.push_str("<h2 id=\"open\">Open items</h2>");
    open_items(&mut out, &ifrs);
    out.push_str("<h2 id=\"close\">Close</h2>");
    close(&mut out, &close_view);
    out.push_str("</body></html>\n");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_and_units_read_like_the_screens() {
        assert_eq!(
            money(Decimal::new(-123456789, 2), "EUR"),
            "EUR −1,234,567.89"
        );
        assert_eq!(money(Decimal::new(42, 2), "EUR"), "EUR 0.42");
        assert_eq!(money(Decimal::ZERO, "EUR"), "EUR 0.00");
        assert_eq!(cents(Decimal::new(123456789, 2)), "1,234,567.89");
        assert_eq!(
            units(&Units {
                raw: "-32691030".into(),
                decimals: 6
            }),
            "−32.69103"
        );
        assert_eq!(esc("<a & 'b'>"), "&lt;a &amp; &#39;b&#39;&gt;");
    }

    #[test]
    fn the_stand_in_books_export_as_one_html_page() {
        let books = crate::standin::StandIn::default();
        let html = report_html(&books, Utc::now()).unwrap();
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("no statement of compliance"));
        assert!(html.contains("stand-in engine's samples"));
        assert!(!html.contains("<script"));
    }
}
