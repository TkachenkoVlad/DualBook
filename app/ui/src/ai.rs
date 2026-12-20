//! AI decisions: the open questions first, then what the AI booked.

use dualbook_types::{
    AccountCode, AdjustmentLine, AiView, Answer, Booking, ByBasis, Choice, DecidedBy, Flow,
    HandJournal, HandJournalInput, Money, Question,
};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::close::{Draft, amount};
use crate::{AppState, api, fmt, links};

fn flows(list: &[Flow]) -> String {
    list.iter()
        .map(|f| format!("{} {}", fmt::units(&f.units, 6), f.token))
        .collect::<Vec<_>>()
        .join(" and ")
}

#[component]
pub fn AiScreen() -> impl IntoView {
    let state = expect_context::<AppState>();
    let body = move || {
        state.ai.get().map(|ai: AiView| {
            let bar = ai.bar.clone();
            let status = ai.status.clone();
            let model = ai.model.clone().unwrap_or_default();
            let questions = ai
                .questions
                .into_iter()
                .map(|q| view! { <QuestionCard q=q /> })
                .collect_view();
            let accounts = ai.hand_accounts.clone();
            let rows = ai
                .booked
                .into_iter()
                .map(|b| view! { <BookingRow b=b accounts=accounts.clone() /> })
                .collect_view();
            view! {
                <p class="muted" title=model>{status}</p>
                {questions}
                <div class="section-head">
                    <h2>"Decided"</h2>
                    <span class="muted">{bar}</span>
                </div>
                <table class="data">
                    <colgroup>
                        <col style="width:12%" />
                        <col style="width:30%" />
                        <col style="width:34%" />
                        <col style="width:10%" />
                        <col style="width:14%" />
                    </colgroup>
                    <thead>
                        <tr>
                            <th>"Date"</th>
                            <th>"What happened"</th>
                            <th>"Booked as, and why"</th>
                            <th>"Decided by"</th>
                            <th class="num">{move || match state.basis.get() {
                                dualbook_types::Basis::Ifrs => "IFRS",
                                dualbook_types::Basis::UsGaap => "US GAAP",
                            }}</th>
                        </tr>
                    </thead>
                    <tbody>{rows}</tbody>
                </table>
            }
        })
    };
    view! {
        <section class="screen">
            <h1>"AI decisions"</h1>
            {body}
        </section>
    }
}

#[component]
fn BookingRow(b: Booking, accounts: Vec<AccountCode>) -> impl IntoView {
    let state = expect_context::<AppState>();
    // An answer with no Lite rule: the owner's journal by hand, or the form
    // to enter one.
    let hand = b.in_suspense.clone().map(|held| {
        view! {
            <tr class="hand-row">
                <td></td>
                <td colspan="4">
                    <HandSection
                        tx=b.tx.hash.clone()
                        held=held
                        existing=b.by_hand.clone()
                        accounts=accounts.clone()
                    />
                </td>
            </tr>
        }
    });
    let decided = match &b.decided_by {
        DecidedBy::Ai { agreement, .. } => {
            format!("AI, {} of {}", agreement.agreed, agreement.runs)
        }
        DecidedBy::User { name, .. } => name
            .clone()
            .unwrap_or_else(|| "A person, name not recorded".to_string()),
    };
    let model = match &b.decided_by {
        DecidedBy::Ai { model, .. } => model.clone(),
        DecidedBy::User { .. } => "A person's answer to a question".into(),
    };
    let amount = b.amount.clone();
    let shown = move || {
        let m = amount.get(state.basis.get());
        fmt::money(m.amount, &m.currency)
    };
    view! {
        <tr>
            <td>{fmt::date(b.tx.date)}</td>
            <td>
                {b.what_happened}
                <div class="muted mono">{links::etherscan("tx", b.tx.hash.clone(), fmt::short(&b.tx.hash))}</div>
            </td>
            <td>
                {if b.open {
                    view! { <span class="bad">{format!("Open: {}", b.booked_as.label)}</span> }.into_any()
                } else {
                    view! { <span>{b.booked_as.label.clone()}</span> }.into_any()
                }}
                <div class="muted">{b.why}</div>
            </td>
            <td title=model>{decided}</td>
            <td class="num">{shown}</td>
        </tr>
        {hand}
    }
}

/// Journal lines in words: "Dr 4400 206.28, Cr 4300 10.00".
fn hand_lines(ls: &[AdjustmentLine], currency: &str) -> String {
    ls.iter()
        .map(|l| {
            if l.credit.is_zero() {
                format!("Dr {} {}", l.code, fmt::money(l.debit, currency))
            } else {
                format!("Cr {} {}", l.code, fmt::money(l.credit, currency))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// What a transaction leaves in suspense, as the side it is on.
fn side(m: &Money) -> String {
    if m.amount.is_sign_negative() {
        format!("{} (a credit)", fmt::money(-m.amount, &m.currency))
    } else {
        format!("{} (a debit)", fmt::money(m.amount, &m.currency))
    }
}

/// The lines a journal by hand starts with on one basis: its own, or one
/// line taking the whole amount, its account to choose.
fn drafts(existing: Option<&[AdjustmentLine]>, held: &Money) -> Vec<Draft> {
    match existing {
        Some(ls) if !ls.is_empty() => ls
            .iter()
            .map(|l| Draft {
                code: l.code.clone(),
                debit: if l.debit.is_zero() {
                    String::new()
                } else {
                    format!("{:.2}", l.debit)
                },
                credit: if l.credit.is_zero() {
                    String::new()
                } else {
                    format!("{:.2}", l.credit)
                },
            })
            .collect(),
        _ => vec![Draft {
            code: String::new(),
            debit: if held.amount.is_sign_negative() {
                String::new()
            } else {
                format!("{:.2}", held.amount)
            },
            credit: if held.amount.is_sign_negative() {
                format!("{:.2}", -held.amount)
            } else {
                String::new()
            },
        }],
    }
}

fn parse(ds: Vec<Draft>) -> Result<Vec<AdjustmentLine>, String> {
    ds.into_iter()
        .filter(|d| !(d.code.is_empty() && d.debit.trim().is_empty() && d.credit.trim().is_empty()))
        .map(|d| {
            Ok(AdjustmentLine {
                code: d.code,
                debit: amount(&d.debit)?,
                credit: amount(&d.credit)?,
            })
        })
        .collect()
}

/// The owner's journal by hand for a transaction answered with no Lite
/// rule: before the lock, with a reason, under the name on Setup; its lines
/// on each basis say where what the transaction leaves in suspense goes,
/// and must come to that amount.
#[component]
fn HandSection(
    tx: String,
    held: ByBasis<Money>,
    existing: Option<HandJournal>,
    accounts: Vec<AccountCode>,
) -> impl IntoView {
    let state = expect_context::<AppState>();
    let editing = RwSignal::new(false);
    let reason = RwSignal::new(
        existing
            .as_ref()
            .map(|h| h.reason.clone())
            .unwrap_or_default(),
    );
    let ifrs = RwSignal::new(drafts(
        existing.as_ref().map(|h| h.lines.ifrs.as_slice()),
        &held.ifrs,
    ));
    let us_gaap = RwSignal::new(drafts(
        existing.as_ref().map(|h| h.lines.us_gaap.as_slice()),
        &held.us_gaap,
    ));
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let accounts = StoredValue::new(accounts);
    let tx = StoredValue::new(tx);
    let currency = held.ifrs.currency.clone();

    let send = move |remove: bool| {
        let lines = if remove {
            Ok(ByBasis {
                ifrs: Vec::new(),
                us_gaap: Vec::new(),
            })
        } else {
            parse(ifrs.get_untracked()).and_then(|i| {
                parse(us_gaap.get_untracked()).map(|u| ByBasis {
                    ifrs: i,
                    us_gaap: u,
                })
            })
        };
        let lines = match lines {
            Ok(l) => l,
            Err(e) => {
                error.set(Some(e));
                return;
            }
        };
        let input = HandJournalInput {
            tx: tx.get_value(),
            reason: reason.get_untracked(),
            lines,
        };
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            match api::journal_by_hand(input).await {
                Ok(v) => {
                    state.ai.set(Some(v));
                    editing.set(false);
                    state.reload_all();
                }
                Err(e) => error.set(Some(e)),
            }
            busy.set(false);
        });
    };

    let editor = move |lines: RwSignal<Vec<Draft>>| {
        let row = move |i: usize| {
            let set = move |f: fn(&mut Draft, String), v: String| {
                lines.update(|ls| {
                    if let Some(d) = ls.get_mut(i) {
                        f(d, v);
                    }
                })
            };
            let get = move |f: fn(&Draft) -> String| {
                lines.with(|ls| ls.get(i).map(f).unwrap_or_default())
            };
            view! {
                <div class="adjust-line">
                    <select
                        prop:value=move || get(|d| d.code.clone())
                        on:change=move |e| set(|d, v| d.code = v, event_target_value(&e))
                    >
                        <option value="">"Account…"</option>
                        {accounts.with_value(|a| {
                            a.iter()
                                .map(|a| view! { <option value=a.code.clone()>{format!("{} {}", a.code, a.name)}</option> })
                                .collect_view()
                        })}
                    </select>
                    <input
                        placeholder="Debit"
                        prop:value=move || get(|d| d.debit.clone())
                        on:input=move |e| set(|d, v| d.debit = v, event_target_value(&e))
                    />
                    <input
                        placeholder="Credit"
                        prop:value=move || get(|d| d.credit.clone())
                        on:input=move |e| set(|d, v| d.credit = v, event_target_value(&e))
                    />
                    <button
                        class="small"
                        title="Remove this line"
                        prop:disabled=move || lines.with(|l| l.len() <= 1)
                        on:click=move |_| lines.update(|l| {
                            if l.len() > 1 && i < l.len() {
                                l.remove(i);
                            }
                        })
                    >
                        "✕"
                    </button>
                </div>
            }
        };
        view! {
            {move || (0..lines.with(Vec::len)).map(row).collect_view()}
            <div>
                <button class="small" on:click=move |_| lines.update(|l| l.push(Draft::default()))>"Add a line"</button>
            </div>
        }
    };

    let in_force = existing.as_ref().is_some_and(|h| h.in_force);
    let summary = existing.as_ref().map(|h| {
        format!(
            "Journal by hand by {}, {}: {}. IFRS: {}. US GAAP: {}.",
            h.by,
            fmt::date_time(h.at),
            h.reason.trim_end_matches('.'),
            hand_lines(&h.lines.ifrs, &currency),
            hand_lines(&h.lines.us_gaap, &currency)
        )
    });
    let suspense = format!(
        "In suspense: IFRS {}, US GAAP {}. The tokens are booked from the chain; a journal by hand says where this goes, to profit or loss or equity, and must come to it on each basis.",
        side(&held.ifrs),
        side(&held.us_gaap)
    );
    let has_existing = existing.is_some();
    view! {
        <div class="hand">
            {summary.map(|t| view! { <div class=if in_force { "" } else { "bad" }>{t}</div> })}
            <Show when=move || !in_force fallback=|| ()>
                <div class="muted">{suspense.clone()}</div>
            </Show>
            <Show
                when=move || editing.get()
                fallback=move || view! {
                    <div class="lock-row">
                        <button class="small" on:click=move |_| editing.set(true)>
                            {if has_existing { "Change the journal by hand" } else { "Journal by hand…" }}
                        </button>
                    </div>
                }
            >
                <div class="adjust-form">
                    <input
                        placeholder="Reason: what the transaction was, and why these accounts"
                        maxlength="300"
                        prop:value=move || reason.get()
                        on:input=move |e| reason.set(event_target_value(&e))
                    />
                    <div class="muted small">"IFRS"</div>
                    {editor(ifrs)}
                    <div class="muted small">"US GAAP"</div>
                    {editor(us_gaap)}
                    <div class="lock-row">
                        <button class="primary" prop:disabled=move || busy.get() on:click=move |_| send(false)>
                            "Book it by hand"
                        </button>
                        <Show when=move || has_existing fallback=|| ()>
                            <button
                                class="small"
                                title="Takes the journal out: the transaction is open again. The reason is kept."
                                prop:disabled=move || busy.get()
                                on:click=move |_| send(true)
                            >
                                "Take it out"
                            </button>
                        </Show>
                        <button class="small" on:click=move |_| editing.set(false)>"Cancel"</button>
                        <span class="field-error" role="alert">{move || error.get().unwrap_or_default()}</span>
                    </div>
                </div>
            </Show>
        </div>
    }
}

#[component]
fn QuestionCard(q: Question) -> impl IntoView {
    let state = expect_context::<AppState>();
    let id = StoredValue::new(q.id.clone());
    // The AI's answer, when it gave one other than "unsure".
    let likely: Option<Choice> = q
        .most_likely
        .as_ref()
        .and_then(|m| q.allowed.iter().find(|c| &c.id == m).cloned());
    let likely_id = likely.as_ref().map(|c| c.id.clone()).unwrap_or_default();
    let others: Vec<Choice> = q
        .allowed
        .iter()
        .filter(|c| Some(&c.id) != likely.as_ref().map(|l| &l.id))
        .cloned()
        .collect();
    let choosing = RwSignal::new(likely.is_none());
    let choice = RwSignal::new(others.first().map(|c| c.id.clone()).unwrap_or_default());
    let reason = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let likely_for_save = StoredValue::new(likely_id.clone());

    let submit = move |booked_as: String, reason: Option<String>| {
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let answer = Answer {
                question: id.get_value(),
                booked_as,
                reason,
            };
            match api::answer(answer).await {
                Ok(v) => {
                    state.ai.set(Some(v));
                    state.load_close();
                    state.refresh.update(|n| *n += 1);
                }
                Err(e) => error.set(Some(e)),
            }
            busy.set(false);
        });
    };

    let save = move |_| {
        let text = reason.get().trim().to_string();
        let chosen = choice.get();
        if chosen != likely_for_save.get_value() && text.is_empty() {
            error.set(Some(
                "Write a reason first: it's kept with the decision.".into(),
            ));
            return;
        }
        submit(chosen, (!text.is_empty()).then_some(text));
    };

    let went = if q.went_out.is_empty() {
        "Nothing went out".to_string()
    } else {
        format!("{} went out", flows(&q.went_out))
    };
    let came = if q.came_back.is_empty() {
        "nothing came back".to_string()
    } else {
        format!("{} came back", flows(&q.came_back))
    };
    let others = StoredValue::new(others);
    let options = move || {
        others
            .get_value()
            .into_iter()
            .map(|c| {
                let id = c.id.clone();
                let note = if c.booked { "" } else { " (the close waits)" };
                view! {
                    <option value=c.id.clone() prop:selected=move || choice.get() == id>
                        {format!("{}{note}", c.label)}
                    </option>
                }
            })
            .collect_view()
    };
    let kind = q
        .kind
        .clone()
        .map(|k| format!("Suggested protocol type: {}. ", k.replace('_', " ")))
        .unwrap_or_default();
    let likely_label = likely.as_ref().map(|c| c.label.clone());
    // "Swap: one token given for another" -> "Book as swap".
    let book_label = likely
        .as_ref()
        .map(|c| {
            format!(
                "Book as {}",
                c.label.split(':').next().unwrap_or(&c.label).to_lowercase()
            )
        })
        .unwrap_or_default();
    let has_likely = likely.is_some();
    let review_only = q.allowed.len() == 1 && q.allowed[0].id == "other";
    let likely_id = StoredValue::new(likely_id);

    view! {
        <div class="question">
            <div class="question-title">"Review transaction"</div>
            <p>
                {format!("{went} and {came}, calling {} on {}.", q.function, q.counterparty)}
            </p>
            <p class="muted">{format!("{kind}{}", q.why_asked)}</p>
            <p>
                <b>{if review_only {
                    "Manual review required".to_string()
                } else {
                    format!("Most likely: {}", likely_label.unwrap_or_else(|| "the AI couldn't tell".into()))
                }}</b>
                {format!(" · {} · ", fmt::date(q.tx.date))}
                <span class="mono">{links::etherscan("tx", q.tx.hash.clone(), fmt::short(&q.tx.hash))}</span>
            </p>
            <div class="actions">
                <Show when=move || has_likely>
                    <button
                        class="primary"
                        prop:disabled=move || busy.get()
                        on:click=move |_| submit(likely_id.get_value(), None)
                    >
                        {book_label.clone()}
                    </button>
                </Show>
                <button hidden=review_only prop:disabled=move || busy.get() on:click=move |_| choosing.update(|c| *c = !*c)>
                    "Choose another answer"
                </button>
            </div>
            <Show when=move || choosing.get()>
                <div class="other">
                    <select on:change=move |ev| choice.set(event_target_value(&ev))>{options}</select>
                    <input
                        type="text"
                        placeholder="Why this answer (kept with the decision)"
                        prop:value=move || reason.get()
                        on:input=move |ev| {
                            reason.set(event_target_value(&ev));
                            error.set(None);
                        }
                    />
                    <button prop:disabled=move || busy.get() on:click=save>
                        "Save"
                    </button>
                </div>
            </Show>
            <Show when=move || error.with(Option::is_some)>
                <p class="field-error" role="alert">{move || error.get().unwrap_or_default()}</p>
            </Show>
        </div>
    }
}
