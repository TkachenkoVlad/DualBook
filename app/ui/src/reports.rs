//! Reports: the statements on the chosen basis and currency, the bridge from
//! IFRS to US GAAP equity, the token roll-forward, the judgments, and what
//! the books hold in suspense.

use dualbook_types::{JudgmentEffect, LineKind, NoteCell, Presenting, ReportsView, Statement, Tie};
use leptos::prelude::*;

use crate::{AppState, fmt, links};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Statements,
    Notes,
    TrialBalance,
    Bridge,
    RollForward,
    Judgments,
    NotBooked,
}

const TABS: [(Tab, &str); 7] = [
    (Tab::Statements, "Statements"),
    (Tab::Notes, "Notes"),
    (Tab::TrialBalance, "Trial balance"),
    (Tab::Bridge, "Bridge"),
    (Tab::RollForward, "Roll-forward"),
    (Tab::Judgments, "Judgments"),
    (Tab::NotBooked, "Open items"),
];

#[component]
pub fn ReportsScreen() -> impl IntoView {
    let state = expect_context::<AppState>();
    let tab = RwSignal::new(Tab::Statements);
    let exported = RwSignal::new(None::<Result<String, String>>);
    let sample = move || {
        state.setup.with(|setup| {
            setup
                .as_ref()
                .is_some_and(|s| s.sample.contains(&dualbook_types::Part::Statements))
        })
    };
    let on_export = move |_| {
        leptos::task::spawn_local(async move {
            exported.set(Some(crate::api::export_report().await));
        });
    };

    let chips = TABS
        .into_iter()
        .map(|(t, label)| {
            view! {
                <button class="chip" class:on=move || tab.get() == t on:click=move |_| tab.set(t)>
                    {label}
                </button>
            }
        })
        .collect_view();

    let body = move || {
        state.reports.get().map(|v: ReportsView| {
            let head = view! {
                <p class="muted">
                    {v.basis_note.clone()}
                    {(tab.get() != Tab::TrialBalance).then(|| v.rates_note.clone().map(|r| format!(". {r}.")))}
                </p>
            };
            let content = match tab.get() {
                Tab::Notes | Tab::TrialBalance if sample() => view! {
                    <p class="note">"This tab requires journals from synced books. The demo contains summary figures only."</p>
                }.into_any(),
                Tab::Statements => statements(&v).into_any(),
                Tab::TrialBalance => trial_balance(&v).into_any(),
                Tab::Notes => notes(&v).into_any(),
                Tab::Bridge => bridge(&v).into_any(),
                Tab::RollForward => roll_forward(&v).into_any(),
                Tab::Judgments => judgments(&v).into_any(),
                Tab::NotBooked => not_booked(&v).into_any(),
            };
            view! {
                {head}
                {content}
            }
        })
    };

    view! {
        <section class="screen">
            <div class="section-head">
                <h1>"Reports"</h1>
                {move || {
                    let books = state.currency(Presenting::Functional);
                    let shown = state.currency(Presenting::Presentation);
                    (books != shown && matches!(tab.get(), Tab::Statements | Tab::Notes | Tab::Bridge | Tab::Judgments)).then(|| view! {
                        <div class="seg" role="group" aria-label="Currency">
                            <button
                                class:on=move || state.presenting.get() == Presenting::Functional
                                on:click=move |_| state.presenting.set(Presenting::Functional)
                                title="The currency the books are kept in (functional currency)"
                            >
                                {format!("Books in {books}")}
                            </button>
                            <button
                                class:on=move || state.presenting.get() == Presenting::Presentation
                                on:click=move |_| state.presenting.set(Presenting::Presentation)
                                title="The same books translated at ECB rates (presentation currency)"
                            >
                                {format!("Presented in {shown}")}
                            </button>
                        </div>
                    })
                }}
            </div>
            <div class="chips">
                {chips}
                <button class="chip" on:click=on_export prop:disabled=sample>"Export report (HTML)"</button>
            </div>
            {move || exported.get().map(|r| match r {
                Ok(path) => view! { <p class="good">{format!("Report written to {path}")}</p> }.into_any(),
                Err(e) => view! { <p class="bad">{e}</p> }.into_any(),
            })}
            {body}
        </section>
    }
}

fn statement_table(s: &Statement, currency: &str) -> impl IntoView {
    let rows = s
        .lines
        .iter()
        .map(|l| {
            let class = match l.kind {
                LineKind::Item => "",
                LineKind::Subtotal => "subtotal",
                LineKind::Total => "total",
            };
            view! {
                <tr class=class>
                    <td>{l.label.clone()}</td>
                    <td class="num">{fmt::money(l.amount, currency)}</td>
                </tr>
            }
        })
        .collect_view();
    view! {
        <div class="statement">
            <h2>{s.title.clone()}</h2>
            <table class="data lines">
                <tbody>{rows}</tbody>
            </table>
        </div>
    }
}

fn statements(v: &ReportsView) -> impl IntoView {
    let tables = v
        .statements
        .iter()
        .map(|s| statement_table(s, &v.currency))
        .collect_view();
    let open = v.open_items.len();
    view! {
        {(open > 0).then(|| view! {
            <p class="bad">
                {format!(
                    "{} awaiting review. See Open items before closing the period.",
                    fmt::plural(open as u32, "item")
                )}
            </p>
        })}
        <div class="statements">{tables}</div>
        <p class="hint">
            "The notes are on their own tab. Every journal is listed by the command-line tool (dualbook journals), each with its transaction and the rule that booked it."
        </p>
    }
}

fn notes(v: &ReportsView) -> impl IntoView {
    if v.notes.is_empty() {
        return view! { <p class="muted">"No notes yet: sync first."</p> }.into_any();
    }
    let currency = v.notes[0].currency.clone();
    let list = v
        .notes
        .iter()
        .map(|n| {
            let cur = n.currency.clone();
            let paras = n.text.iter().map(|t| view! { <p>{t.clone()}</p> }).collect_view();
            let tables = n
                .tables
                .iter()
                .map(|t| {
                    let head = t.columns.iter().map(|c| view! { <th class="num">{c.clone()}</th> }).collect_view();
                    let rows = t
                        .rows
                        .iter()
                        .map(|r| {
                            let class = match r.kind {
                                LineKind::Item => "",
                                LineKind::Subtotal => "subtotal",
                                LineKind::Total => "total",
                            };
                            let cells = r
                                .cells
                                .iter()
                                .map(|c| {
                                    let s = match c {
                                        NoteCell::Empty => String::new(),
                                        NoteCell::Money(x) => fmt::money(*x, &cur),
                                        NoteCell::Text(t) => t.clone(),
                                    };
                                    view! { <td class="num">{s}</td> }
                                })
                                .collect_view();
                            view! { <tr class=class><td>{r.label.clone()}</td>{cells}</tr> }
                        })
                        .collect_view();
                    view! {
                        {t.caption.clone().map(|c| view! { <p class="muted">{c}</p> })}
                        <div class="table-wrap">
                            <table class="data note-table"><thead><tr><th></th>{head}</tr></thead><tbody>{rows}</tbody></table>
                        </div>
                    }
                })
                .collect_view();
            view! {
                <div class="note">
                    <h2>{format!("{} ", n.title)}<span class="muted">{format!("({})", n.reference)}</span></h2>
                    {paras}
                    {tables}
                </div>
            }
        })
        .collect_view();
    view! {
        <p class="muted">{format!("Amounts in {currency}. These illustrative notes cover one period without comparatives and make no statement of compliance (IAS 1.16).")}</p>
        {list}
    }
    .into_any()
}

fn trial_balance(v: &ReportsView) -> impl IntoView {
    let Some(tb) = v.trial_balance.clone() else {
        return view! { <p class="muted">"No trial balance yet: sync first."</p> }.into_any();
    };
    let cur = tb.currency.clone();
    let cell = move |x: rust_decimal::Decimal| {
        if x.is_zero() {
            String::new()
        } else {
            fmt::money(x, &cur)
        }
    };
    let rows = tb
        .rows
        .iter()
        .map(|r| {
            view! {
                <tr>
                    <td class="mono">{r.code.clone()}</td>
                    <td>{r.name.clone()}</td>
                    <td class="num">{cell(r.debit)}</td>
                    <td class="num">{cell(r.credit)}</td>
                </tr>
            }
        })
        .collect_view();
    view! {
        <p class="muted">
            {format!(
                "At {}, in {}, on this basis, in the chart of accounts' codes (rules/accounts.toml). Results and distributions before the period are in retained earnings, so profit and loss and distributions show the period only.",
                fmt::date(tb.as_of),
                tb.currency
            )}
        </p>
        <table class="data">
            <thead>
                <tr><th>"Code"</th><th>"Account"</th><th class="num">"Debit"</th><th class="num">"Credit"</th></tr>
            </thead>
            <tbody>
                {rows}
                <tr class="total">
                    <td></td>
                    <td>"Total"</td>
                    <td class="num">{fmt::money(tb.debit, &tb.currency)}</td>
                    <td class="num">{fmt::money(tb.credit, &tb.currency)}</td>
                </tr>
            </tbody>
        </table>
    }
    .into_any()
}

fn bridge(v: &ReportsView) -> impl IntoView {
    let c = v.currency.as_str();
    let items = v
        .bridge
        .items
        .iter()
        .map(|i| {
            view! {
                <tr>
                    <td>
                        {i.label.clone()}
                        {i.driver.clone().map(|d| view! { <span class="muted small">{format!(" · {d}")}</span> })}
                    </td>
                    <td class="num">{fmt::signed_money(i.amount, c)}</td>
                </tr>
            }
        })
        .collect_view();
    view! {
        <h2>"IFRS equity to US GAAP equity"</h2>
        <table class="data lines">
            <tbody>
                <tr class="subtotal">
                    <td>"IFRS equity"</td>
                    <td class="num">{fmt::money(v.bridge.ifrs_equity, c)}</td>
                </tr>
                {items}
                <tr class="total">
                    <td>"US GAAP equity"</td>
                    <td class="num">{fmt::money(v.bridge.us_gaap_equity, c)}</td>
                </tr>
            </tbody>
        </table>
        <p class="hint">
            "The bridge reconciles closing equity across both bases. See Judgments for the assumptions and alternative treatments behind the differences."
        </p>
    }
}

fn roll_forward(v: &ReportsView) -> impl IntoView {
    let r = &v.roll_forward_range;
    let heading = match (r.period_over, r.to_block) {
        (true, _) | (false, None) => format!("Units, {} to {}", fmt::date(r.from), fmt::date(r.to)),
        (false, Some(_)) => format!(
            "Units, {} to {} (the period is still open)",
            fmt::date(r.from),
            fmt::date(r.to)
        ),
    };
    let tied_at = match (r.period_over, r.to_block) {
        (_, None) => "Tied to each token's on-chain balance at the period-end block.".to_string(),
        (true, Some(b)) => format!(
            "Tied to each token's on-chain balance at the period-end block, {}.",
            fmt::count(b)
        ),
        (false, Some(b)) => format!(
            "Tied to each token's on-chain balance at block {}, the last synced; the period-end block comes after 31 December.",
            fmt::count(b)
        ),
    };
    let empty = v.roll_forward.is_empty();
    let rows = v
        .roll_forward
        .iter()
        .map(|r| {
            let tie = match &r.tie {
                Tie::Ties => view! { <span class="ok">"Ties"</span> }.into_any(),
                Tie::Differs { by } => {
                    view! { <span class="bad">{format!("Differs by {}", fmt::units(by, 6))}</span> }
                        .into_any()
                }
                Tie::Unreadable => view! { <span class="bad">"Unreadable"</span> }.into_any(),
            };
            let check = r.rate_check.as_ref().map(|c| {
                if c.failed == 0 {
                    view! {
                        <div class="muted small rate-ok">
                            {format!("Daily changes checked against the protocol's rate: {} days, all agree", fmt::count(c.days as u64))}
                        </div>
                    }
                    .into_any()
                } else {
                    view! {
                        <div class="bad small">
                            {format!(
                                "Rate check: {} of {} days disagree, by up to {}",
                                c.failed,
                                c.days,
                                fmt::units(&c.largest_gap, 6)
                            )}
                        </div>
                    }
                    .into_any()
                }
            });
            let note = r.note.clone().map(|n| view! { <div class="bad small">{n}</div> });
            view! {
                <tr>
                    <td>
                        <div>
                            {match r.contract.clone() {
                                Some(c) => links::etherscan("token", c, r.token.clone()).into_any(),
                                None => r.token.clone().into_any(),
                            }}
                        </div>
                        {check}
                        {note}
                    </td>
                    <td class="num">{fmt::units(&r.opening, 4)}</td>
                    <td class="num">{fmt::units(&r.inflows, 4)}</td>
                    <td class="num">{fmt::units(&r.outflows, 4)}</td>
                    <td class="num">{fmt::units(&r.computed, 4)}</td>
                    <td class="num">{fmt::units(&r.closing, 4)}</td>
                    <td class="num">{fmt::units(&r.on_chain, 4)}</td>
                    <td>{tie}</td>
                </tr>
            }
        })
        .collect_view();
    let scam_rows = v
        .scam_list
        .items
        .iter()
        .map(|i| {
            view! {
                <tr class="scam">
                    <td>{i.token.clone()}</td>
                    <td class="mono">{links::etherscan("token", i.contract.clone(), fmt::short(&i.contract))}</td>
                    <td class="num">{fmt::units(&i.units, 4)}</td>
                    <td class="num">{i.on_chain.as_ref().map_or("No answer".to_string(), |u| fmt::units(u, 4))}</td>
                </tr>
            }
        })
        .collect_view();
    let has_scam_items = !v.scam_list.items.is_empty();
    view! {
        <h2>{heading}</h2>
        {empty.then(|| view! { <p class="muted">"Nothing yet: add a wallet and sync on the Setup screen."</p> })}
        <div class="table-wrap">
        <table class="data roll-forward">
            <colgroup>
                <col style="width:26%" />
                <col /><col /><col /><col /><col /><col />
                <col style="width:10%" />
            </colgroup>
            <thead>
                <tr>
                    <th>"Token"</th>
                    <th class="num">"Opening"</th>
                    <th class="num">"In"</th>
                    <th class="num">"Out"</th>
                    <th class="num">"Rebases, interest"</th>
                    <th class="num">"Closing"</th>
                    <th class="num">"On-chain"</th>
                    <th>""</th>
                </tr>
            </thead>
            <tbody>{rows}</tbody>
        </table>
        </div>
        <p class="hint">{tied_at}</p>
        <h2>{format!("Scam-token list: {}", fmt::plural(v.scam_list.tokens, "token"))}</h2>
        <p class="muted">
            {format!(
                "{}. The names are the tokens' own: many are bait, so never visit them.",
                v.scam_list.note
            )}
        </p>
        {has_scam_items.then(|| view! {
            <table class="data">
                <colgroup><col style="width:40%" /><col /><col /><col /></colgroup>
                <thead>
                    <tr>
                        <th>"Calls itself"</th>
                        <th>"Contract"</th>
                        <th class="num">"Units by its transfers"</th>
                        <th class="num">"Its contract reports"</th>
                    </tr>
                </thead>
                <tbody>{scam_rows}</tbody>
            </table>
        })}
    }
}

fn judgments(v: &ReportsView) -> impl IntoView {
    let c = v.currency.clone();
    let items = v
        .judgments
        .iter()
        .map(|j| {
            let effect = match &j.effect {
                JudgmentEffect::Computed { ifrs, us_gaap } => {
                    if ifrs.is_zero() && us_gaap.is_zero() {
                        "Effect of the alternative on this period's profit: none.".to_string()
                    } else {
                        format!(
                            "Effect of the alternative on this period's profit: IFRS {}, US GAAP {}.",
                            fmt::signed_money(*ifrs, &c),
                            fmt::signed_money(*us_gaap, &c)
                        )
                    }
                }
                JudgmentEffect::NotComputed { reason } => reason.clone(),
            };
            view! {
                <div class="judgment">
                    <div class="judgment-title">{j.title.clone()}</div>
                    <div>{j.text.clone()}</div>
                    <div><span class="muted">"Alternative: "</span>{j.alternative.clone()}</div>
                    <div>{effect}</div>
                    <div class="muted small">{j.reference.clone()}</div>
                </div>
            }
        })
        .collect_view();
    view! {
        <h2>"Judgments and estimates"</h2>
        {items}
    }
}

fn not_booked(v: &ReportsView) -> impl IntoView {
    let rows = v
        .open_items
        .iter()
        .map(|o| {
            view! {
                <tr>
                    <td>{fmt::date(o.date)}</td>
                    <td class="mono">
                        {o.tx.as_ref().map(|t| links::etherscan("tx", t.hash.clone(), fmt::short(&t.hash)))}
                    </td>
                    <td>{o.what.clone()}</td>
                    <td>{o.why.clone()}</td>
                </tr>
            }
        })
        .collect_view();
    let empty = v.open_items.is_empty();
    let check = v.price_check.clone();
    view! {
        <h2>"Open items"</h2>
        <p class="muted">
            "Review unresolved transactions, unsupported positions and price exceptions before closing. Unbooked transactions remain in suspense."
        </p>
        {check.map(|c| view! { <p class="muted">{c}</p> })}
        {empty.then(|| view! { <p class="ok">"No open items in this report."</p> })}
        {(!empty).then(|| view! {
            <table class="data">
                <colgroup><col style="width:12%" /><col style="width:14%" /><col style="width:30%" /><col /></colgroup>
                <thead>
                    <tr><th>"Date"</th><th>"Transaction"</th><th>"What"</th><th>"Why it is open"</th></tr>
                </thead>
                <tbody>{rows}</tbody>
            </table>
        })}
    }
}
