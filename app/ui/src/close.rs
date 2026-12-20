//! Close: the checks, green or red; the lock, in the names of who locks and
//! who reviewed the close pack; and, once locked, the adjustments.

use dualbook_types::{
    AccountCode, Adjustment, AdjustmentInput, AdjustmentLine, Basis, Check, CheckStatus, CloseView,
    LockSign, LockState, PackReview, Screen,
};
use leptos::prelude::*;
use leptos::task::spawn_local;
use rust_decimal::Decimal;

use crate::{AppState, api, fmt};

fn check_row(c: Check, state: AppState) -> impl IntoView {
    match c.status {
        CheckStatus::Pass => view! {
            <li class="check">
                <span class="ok mark" aria-label="Passes">"✓"</span>
                <span>{c.label}</span>
            </li>
        }
        .into_any(),
        CheckStatus::Fail { detail, go_to } => {
            let go = go_to.map(|screen: Screen| {
                let label = match screen {
                    Screen::Setup => "Open setup",
                    Screen::AiDecisions => "Open the question",
                    Screen::Reports => "Open reports",
                    Screen::Close => "Open close",
                };
                view! {
                    <button class="small" on:click=move |_| state.screen.set(screen)>
                        {label}
                    </button>
                }
            });
            view! {
                <li class="check">
                    <span class="bad mark" aria-label="Fails">"✕"</span>
                    <span>
                        {c.label}
                        <span class="bad">{format!(": {detail}")}</span>
                    </span>
                    {go}
                </li>
            }
            .into_any()
        }
    }
}

/// The lock dialog: who locks (the name on Setup), and who reviewed the
/// close pack first (someone who recorded their review of this pack) or
/// that the owner reviewed it alone. Over the screen, so nothing moves.
#[component]
fn LockDialog(year: String, open: RwSignal<bool>, reviewers: Vec<String>) -> impl IntoView {
    let state = expect_context::<AppState>();
    let me = state
        .setup
        .with_untracked(|s| s.as_ref().and_then(|s| s.user_name.clone()))
        .unwrap_or_default();
    let by = RwSignal::new(me.clone());
    let reviewer = RwSignal::new(reviewers.first().cloned().unwrap_or_default());
    let none_reviewed = reviewers.is_empty();
    let alone = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let lock = move |_| {
        let sign = LockSign {
            locked_by: by.get_untracked(),
            reviewed_by: Some(reviewer.get_untracked())
                .filter(|r| !r.trim().is_empty() && !alone.get_untracked()),
            reviewed_alone: alone.get_untracked(),
        };
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            match api::lock(sign).await {
                Ok(v) => {
                    state.close.set(Some(v));
                    open.set(false);
                    // Setup shows the books as locked.
                    state.reload_all();
                }
                Err(e) => error.set(Some(e)),
            }
            busy.set(false);
        });
    };
    view! {
        <div class="modal-back">
            <div class="modal" role="dialog" aria-modal="true">
                <h2>{format!("Lock {year}")}</h2>
                <p>"The lock freezes the period's numbered journals, writes the ERP files and the report pack, and records who locked and who reviewed the close pack (every AI decision and every answer) first. After it, nothing that feeds the books can change; a correction is an adjustment journal."</p>
                <label class="modal-label">"Locked by"</label>
                <p>{if me.is_empty() {
                    "Type your name on the Setup screen first: the lock is recorded under it.".to_string()
                } else {
                    format!("{me}, the name on the Setup screen")
                }}</p>
                <label class="modal-label" for="reviewed-by">"Close pack reviewed by"</label>
                {if none_reviewed {
                    view! {
                        <p class="hint">"No one has recorded a review of this close pack yet. The reviewer records it on the Close screen, under their own name, before the lock."</p>
                    }
                    .into_any()
                } else {
                    view! {
                        <select
                            id="reviewed-by"
                            prop:value=move || reviewer.get()
                            prop:disabled=move || alone.get()
                            on:change=move |e| reviewer.set(event_target_value(&e))
                        >
                            {reviewers
                                .iter()
                                .map(|r| view! { <option value=r.clone()>{r.clone()}</option> })
                                .collect_view()}
                        </select>
                    }
                    .into_any()
                }}
                <label class="check-line">
                    <input
                        type="checkbox"
                        prop:checked=move || alone.get()
                        on:change=move |e| alone.set(event_target_checked(&e))
                    />
                    "A one-person company: I am the owner and reviewed the close pack myself"
                </label>
                <p class="field-error" role="alert">{move || error.get().unwrap_or_default()}</p>
                <div class="modal-buttons">
                    <button on:click=move |_| open.set(false)>"Cancel"</button>
                    <button class="primary" prop:disabled=move || busy.get() on:click=lock>
                        {format!("Lock {year}")}
                    </button>
                </div>
            </div>
        </div>
    }
}

fn adjustment_row(a: Adjustment) -> impl IntoView {
    let lines = a
        .lines
        .iter()
        .map(|l| {
            if l.debit.is_zero() {
                format!("Cr {} {}", l.code, fmt::money(l.credit, &a.currency))
            } else {
                format!("Dr {} {}", l.code, fmt::money(l.debit, &a.currency))
            }
        })
        .collect::<Vec<_>>()
        .join("; ");
    view! {
        <tr>
            <td class="mono">{a.numbers.join(", ")}</td>
            <td>{fmt::date(a.date)}</td>
            <td>{a.reason}</td>
            <td>{a.by}</td>
            <td>{lines}</td>
        </tr>
    }
}

/// One line of a journal being typed: an adjustment, or a journal by hand.
#[derive(Clone, Default)]
pub(crate) struct Draft {
    pub(crate) code: String,
    pub(crate) debit: String,
    pub(crate) credit: String,
}

pub(crate) fn amount(s: &str) -> Result<Decimal, String> {
    let t = s.trim().replace([',', ' '], "");
    if t.is_empty() {
        return Ok(Decimal::ZERO);
    }
    t.parse::<Decimal>()
        .map_err(|_| format!("{s} isn't an amount."))
}

/// The form for an adjustment after the lock: basis, date, reason, lines.
#[component]
fn AdjustForm(accounts: Vec<AccountCode>, period_end: chrono::NaiveDate) -> impl IntoView {
    let state = expect_context::<AppState>();
    let basis = RwSignal::new(String::from("both"));
    let date = RwSignal::new(period_end.to_string());
    let reason = RwSignal::new(String::new());
    let lines = RwSignal::new(vec![Draft::default(), Draft::default()]);
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let accounts = StoredValue::new(accounts);

    let post = move |_| {
        let parsed: Result<Vec<AdjustmentLine>, String> = lines
            .get_untracked()
            .into_iter()
            .filter(|d| {
                !(d.code.is_empty() && d.debit.trim().is_empty() && d.credit.trim().is_empty())
            })
            .map(|d| {
                Ok(AdjustmentLine {
                    code: d.code,
                    debit: amount(&d.debit)?,
                    credit: amount(&d.credit)?,
                })
            })
            .collect();
        let lines_ok = match parsed {
            Ok(l) => l,
            Err(e) => {
                error.set(Some(e));
                return;
            }
        };
        let Ok(d) = date.get_untracked().parse::<chrono::NaiveDate>() else {
            error.set(Some("The date is YYYY-MM-DD.".into()));
            return;
        };
        let input = AdjustmentInput {
            basis: match basis.get_untracked().as_str() {
                "ifrs" => Some(Basis::Ifrs),
                "us_gaap" => Some(Basis::UsGaap),
                _ => None,
            },
            date: d,
            reason: reason.get_untracked(),
            lines: lines_ok,
        };
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            match api::adjust(input).await {
                Ok(v) => {
                    state.close.set(Some(v));
                    reason.set(String::new());
                    lines.set(vec![Draft::default(), Draft::default()]);
                    state.reload_all();
                }
                Err(e) => error.set(Some(e)),
            }
            busy.set(false);
        });
    };

    let line_row = move |i: usize| {
        let set = move |f: fn(&mut Draft, String), v: String| {
            lines.update(|ls| {
                if let Some(d) = ls.get_mut(i) {
                    f(d, v);
                }
            })
        };
        let get =
            move |f: fn(&Draft) -> String| lines.with(|ls| ls.get(i).map(f).unwrap_or_default());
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
                    prop:disabled=move || lines.with(|l| l.len() <= 2)
                    on:click=move |_| lines.update(|l| {
                        if l.len() > 2 && i < l.len() {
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
        <div class="adjust-form">
            <div class="adjust-head">
                <select prop:value=move || basis.get() on:change=move |e| basis.set(event_target_value(&e))>
                    <option value="both">"Both bases"</option>
                    <option value="ifrs">"IFRS only"</option>
                    <option value="us_gaap">"US GAAP only"</option>
                </select>
                <input
                    type="date"
                    prop:value=move || date.get()
                    on:input=move |e| date.set(event_target_value(&e))
                />
                <input
                    placeholder="Reason: the audit finding or adjusting event"
                    maxlength="300"
                    prop:value=move || reason.get()
                    on:input=move |e| reason.set(event_target_value(&e))
                />
            </div>
            {move || (0..lines.with(Vec::len)).map(line_row).collect_view()}
            <div class="lock-row">
                <button class="small" on:click=move |_| lines.update(|l| l.push(Draft::default()))>"Add a line"</button>
                <button class="primary" prop:disabled=move || busy.get() on:click=post>"Post the adjustment"</button>
                <span class="field-error" role="alert">{move || error.get().unwrap_or_default()}</span>
            </div>
        </div>
    }
}

/// The reviewers' marks on the close pack, and the form a reviewer records
/// theirs with, under their own name, before the lock.
#[component]
fn ReviewSection(reviews: Vec<PackReview>) -> impl IntoView {
    let state = expect_context::<AppState>();
    let name = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let record = move |_| {
        let by = name.get_untracked();
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            match api::review(by).await {
                Ok(v) => {
                    state.close.set(Some(v));
                    name.set(String::new());
                }
                Err(e) => error.set(Some(e)),
            }
            busy.set(false);
        });
    };
    let list = reviews
        .into_iter()
        .rev()
        .map(|r| {
            let what = if r.current {
                "this close pack".to_string()
            } else {
                "an earlier close pack, changed since: review again".to_string()
            };
            view! {
                <div class="row">
                    <span class="label">{r.by.clone()}</span>
                    <span class:bad=!r.current>{format!("{}: {what}", fmt::date_time(r.at))}</span>
                </div>
            }
        })
        .collect_view();
    view! {
        <div class="adjust">
            <h2>"Close pack review"</h2>
            <p class="hint">"Before the lock, the reviewer reads the close pack (every AI decision and every answer, in the report pack) and records it here under their own name. The record holds the pack's fingerprint: if the pack changes before the lock, the review no longer counts. An owner alone confirms it in the lock dialog instead."</p>
            <div>{list}</div>
            <div class="lock-row">
                <input
                    placeholder="Your name, as reviewer"
                    maxlength="80"
                    prop:value=move || name.get()
                    on:input=move |e| name.set(event_target_value(&e))
                />
                <button prop:disabled=move || busy.get() on:click=record>"I reviewed this close pack"</button>
                <span class="field-error" role="alert">{move || error.get().unwrap_or_default()}</span>
            </div>
        </div>
    }
}

#[component]
pub fn CloseScreen() -> impl IntoView {
    let state = expect_context::<AppState>();
    let dialog = RwSignal::new(false);

    let body = move || {
        state.close.get().map(|c: CloseView| {
            let year = c.period.end.format("%Y").to_string();
            let period_end = c.period.end;
            let ready = c.all_pass();
            let checks = c.checks.into_iter().map(|ch| check_row(ch, state)).collect_view();
            let reviews = c.reviews;
            let lock = match c.lock {
                LockState::Open => {
                    let y = year.clone();
                    let reviewers: Vec<String> = reviews
                        .iter()
                        .rev()
                        .filter(|r| r.current)
                        .map(|r| r.by.clone())
                        .fold(Vec::new(), |mut v, r| {
                            if !v.iter().any(|x: &String| x.eq_ignore_ascii_case(&r)) {
                                v.push(r);
                            }
                            v
                        });
                    view! {
                        <div class="lock-row">
                            <button class="primary" disabled=!ready on:click=move |_| dialog.set(true)>
                                {format!("Lock {year}")}
                            </button>
                            {(!ready).then(|| view! {
                                <span class="muted">"Resolve the failed checks before locking this period."</span>
                            })}
                        </div>
                        {move || {
                            (ready && dialog.get()).then(|| {
                                view! { <LockDialog year=y.clone() open=dialog reviewers=reviewers.clone() /> }
                            })
                        }}
                        {(!state.setup.with(|s| s.as_ref().is_some_and(|s|
                            s.sample.contains(&dualbook_types::Part::Close)
                        ))).then(|| view! { <ReviewSection reviews=reviews /> })}
                    }
                    .into_any()
                }
                LockState::Unreadable { detail } => view! {
                    <div class="locked"><div class="locked-title bad">{detail}</div></div>
                }
                .into_any(),
                LockState::Locked(period) => {
                    let dualbook_types::LockedPeriod {
                    at,
                    manifest_fingerprint,
                    journal_file,
                    control,
                    close_pack,
                    still_matches,
                    locked_by,
                    reviewed,
                    evidence_record,
                    adjustments,
                    accounts,
                    ..
                } = *period;
                    let file = journal_file
                        .unwrap_or_else(|| "none: the stand-in engine writes no file".to_string());
                    let basis = |name: &str, j: u32, l: u32, n: &str, d: &dualbook_types::Money| {
                        format!(
                            "{name}: {}, {}, {n}, debits {}",
                            fmt::plural(j, "journal"),
                            fmt::plural(l, "line"),
                            fmt::money(d.amount, &d.currency)
                        )
                    };
                    let control_ifrs = basis("IFRS", control.journals.ifrs, control.lines.ifrs, &control.numbers.ifrs, &control.debits.ifrs);
                    let control_us = basis("US GAAP", control.journals.us_gaap, control.lines.us_gaap, &control.numbers.us_gaap, &control.debits.us_gaap);
                    let matches = still_matches.map(|m| {
                        if m {
                            view! { <span class="good">"Yes: the books, drawn up again, give the locked journals"</span> }.into_any()
                        } else {
                            view! { <span class="bad">"No: the books, drawn up again, give different journals. The lock stands, and the report pack prints the locked figures; correct an error with an adjustment below."</span> }.into_any()
                        }
                    });
                    let who = if locked_by.is_empty() { String::new() } else { format!(" by {locked_by}") };
                    let record = evidence_record.map(|(seq, hash)| {
                        let cmd = format!("dualbook verify --expect {seq}:{hash}");
                        let title = cmd.clone();
                        view! {
                            <div class="row">
                                <span class="label">"For the auditor"</span>
                                <span title=title>
                                    {format!("Evidence record {}, fingerprint {}. Send it with the manifest fingerprint: ", fmt::count(seq as u64), fmt::short(&hash))}
                                    <span class="mono small">{cmd}</span>
                                    " shows the evidence file still holds the lock unchanged."
                                </span>
                            </div>
                        }
                    });
                    let list = (!adjustments.is_empty()).then(|| {
                        let rows = adjustments.into_iter().map(adjustment_row).collect_view();
                        view! {
                            <table>
                                <thead><tr><th>"Number"</th><th>"Date"</th><th>"Reason"</th><th>"By"</th><th>"Lines"</th></tr></thead>
                                <tbody>{rows}</tbody>
                            </table>
                        }
                    });
                    view! {
                        <div class="locked">
                            <div class="locked-title">{format!("{year} locked{who}, {}", fmt::date_time(at))}</div>
                            <div class="row">
                                <span class="label">"Review"</span>
                                <span>{reviewed}</span>
                            </div>
                            <div class="row">
                                <span class="label">"Manifest fingerprint"</span>
                                <span class="mono" title=manifest_fingerprint.clone()>{fmt::short(&manifest_fingerprint)}</span>
                            </div>
                            {record}
                            <div class="row">
                                <span class="label">"Journal files"</span>
                                <span>{file}</span>
                            </div>
                            <div class="row">
                                <span class="label">"Control record"</span>
                                <span>{control_ifrs}<br/>{control_us}</span>
                            </div>
                            {matches.map(|m| view! {
                                <div class="row">
                                    <span class="label">"Still matches"</span>
                                    {m}
                                </div>
                            })}
                            <div class="row">
                                <span class="label">"Close pack"</span>
                                <span>{format!(
                                    "{}, {}, {}, {}",
                                    fmt::plural(close_pack.ai_decisions, "AI decision"),
                                    fmt::plural(close_pack.your_answers, "answer"),
                                    fmt::plural(close_pack.changes, "change"),
                                    fmt::plural(close_pack.dust_transfers, "dust transfer")
                                )}</span>
                            </div>
                        </div>
                        <div class="adjust">
                            <h2>"Adjustments after the lock"</h2>
                            <p class="hint">"An audit adjustment or an adjusting event found after the lock (IAS 10.9, ASC 855-10-25-1): numbered on from the last locked journal, kept with its reason and your name, and written to its own ERP file next to the locked ones. The locked journals stay as they are."</p>
                            {list}
                            <AdjustForm accounts=accounts period_end=period_end />
                        </div>
                    }
                    .into_any()
                }
            };
            view! {
                <ul class="checks">{checks}</ul>
                {lock}
            }
        })
    };

    view! {
        <section class="screen">
            <h1>"Close"</h1>
            {body}
        </section>
    }
}
