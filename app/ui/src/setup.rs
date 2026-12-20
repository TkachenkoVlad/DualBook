//! Setup: the company, the wallets, the data sources and the sync.

use std::time::Duration;

use dualbook_types::{
    Basis, CompanyChoices, CompanyEdit, Connection, CurrencyChange, KeyState, NewWallet, SetupView,
    Source, WalletKind,
};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::{AppState, api, fmt};

fn row(label: &'static str, value: String) -> impl IntoView {
    view! {
        <div class="row">
            <span class="label">{label}</span>
            <span>{value}</span>
        </div>
    }
}

pub fn basis_name(b: Basis) -> &'static str {
    match b {
        Basis::Ifrs => "IFRS",
        Basis::UsGaap => "US GAAP",
    }
}

/// The company: its name, basis, presentation currency and cut-off time
/// zone can be changed, each change kept in the evidence file as a dated
/// decision. Changes save in place (a pick on a click, the name on Enter or
/// on leaving the field), so nothing appears or moves. Built once, outside
/// the part that redraws during a sync, so typing and open lists aren't lost.
#[component]
fn CompanySection() -> impl IntoView {
    let state = expect_context::<AppState>();
    // The name, the books currency's reason and the user's own name as
    // typed, not saved yet.
    let name = RwSignal::new(None::<String>);
    let reason = RwSignal::new(None::<String>);
    let user = RwSignal::new(None::<String>);
    // A new books currency picked, waiting for its reason in the dialog.
    let pending = RwSignal::new(None::<String>);
    let pending_reason = RwSignal::new(String::new());
    let pending_error = RwSignal::new(None::<String>);
    // Which change it is: the first choice was wrong, or the facts changed.
    let pending_kind = RwSignal::new(None::<CurrencyChange>);

    // Memos: they change only when the value does, not on every refresh
    // during a sync.
    let company = Memo::new(move |_| state.setup.with(|s| s.as_ref().map(|s| s.company.clone())));
    let choices = Memo::new(move |_| {
        state
            .setup
            .with(|s| s.as_ref().map(|s| s.choices.clone()).unwrap_or_default())
    });
    let period = Memo::new(move |_| state.setup.with(|s| s.as_ref().map(|s| s.period.clone())));
    let fixed = Memo::new(move |_| {
        state.setup.with(|s| {
            s.as_ref()
                .is_none_or(|s| s.sample.contains(&dualbook_types::Part::Setup))
        })
    });
    // Once a period is locked nothing that feeds the books changes.
    let locked = Memo::new(move |_| {
        state
            .setup
            .with(|s| s.as_ref().and_then(|s| s.locked.clone()))
    });
    let saved_user = Memo::new(move |_| {
        state.setup.with(|s| {
            s.as_ref()
                .and_then(|s| s.user_name.clone())
                .unwrap_or_default()
        })
    });
    let syncing = Memo::new(move |_| {
        state
            .setup
            .with(|s| s.as_ref().is_some_and(|s| s.sync.running.is_some()))
    });

    let saved = move |f: fn(&dualbook_types::Company) -> String| {
        company.with(|c| c.as_ref().map(f).unwrap_or_default())
    };
    let saved_basis = move || company.with(|c| c.as_ref().map(|c| c.basis).unwrap_or_default());
    let shown_name = move || name.get().unwrap_or_else(|| saved(|c| c.name.clone()));
    let shown_reason = move || {
        reason
            .get()
            .unwrap_or_else(|| saved(|c| c.functional_reason.clone()))
    };
    let frozen = move || fixed.get() || locked.with(Option::is_some);

    // Saves the company with one setting changed (or only the typed name or
    // reason).
    let save = move |change: Change| {
        let Some(c) = company.get_untracked() else {
            return;
        };
        let clean = |s: String| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let typed = name.get_untracked().map(clean);
        let typed_reason = reason.get_untracked().map(clean);
        let mut edit = CompanyEdit {
            name: typed.unwrap_or_else(|| c.name.clone()),
            basis: c.basis,
            functional_currency: c.functional_currency.clone(),
            presentation_currency: c.presentation_currency.clone(),
            cutoff_time_zone: c.cutoff_time_zone.clone(),
            functional_reason: typed_reason.unwrap_or_else(|| c.functional_reason.clone()),
            currency_change: None,
        };
        let from_dialog = matches!(change, Change::Functional(..));
        match change {
            Change::Name | Change::Reason => {}
            Change::Basis(b) => edit.basis = b,
            Change::Functional(f, why, kind) => {
                edit.functional_reason = clean(why);
                edit.currency_change = kind;
                // Books moved into the currency they were shown in: show them
                // in the old one instead (EUR books shown in USD become USD
                // books shown in EUR).
                if f == c.presentation_currency {
                    edit.presentation_currency = c.functional_currency.clone();
                }
                edit.functional_currency = f;
            }
            Change::Presentation(p) => edit.presentation_currency = p,
            Change::Zone(z) => edit.cutoff_time_zone = z,
        }
        if edit.name == c.name
            && edit.basis == c.basis
            && edit.functional_currency == c.functional_currency
            && edit.presentation_currency == c.presentation_currency
            && edit.cutoff_time_zone == c.cutoff_time_zone
            && edit.functional_reason == c.functional_reason
        {
            name.set(None);
            reason.set(None);
            return;
        }
        spawn_local(async move {
            match api::set_company(edit).await {
                Ok(v) => {
                    state.setup.set(Some(v));
                    name.set(None);
                    reason.set(None);
                    pending.set(None);
                    pending_error.set(None);
                    // A new currency or zone starts a sync; the other
                    // screens reload when it ends.
                    state.reload_all();
                }
                // The dialog shows its own refusal and stays open.
                Err(e) if from_dialog => pending_error.set(Some(e)),
                Err(e) => state.fail(format!("The company wasn't saved: {e}")),
            }
        });
    };

    let save_user = move || {
        let Some(typed) = user.get_untracked() else {
            return;
        };
        if typed.split_whitespace().collect::<Vec<_>>().join(" ") == saved_user.get_untracked() {
            user.set(None);
            return;
        }
        spawn_local(async move {
            match api::set_user_name(typed).await {
                Ok(v) => {
                    state.setup.set(Some(v));
                    user.set(None);
                }
                Err(e) => state.fail(format!("Your name wasn't saved: {e}")),
            }
        });
    };

    let pick = move |b: Basis| {
        view! {
            <button
                class:on=move || saved_basis() == b
                prop:disabled=frozen
                on:click=move |_| save(Change::Basis(b))
            >
                {basis_name(b)}
            </button>
        }
    };

    // A list that saves on a pick and shows its value on the right, like
    // the text rows.
    let list = move |options: fn(&CompanyChoices) -> Vec<String>,
                     current: fn(&dualbook_types::Company) -> String,
                     change: fn(String) -> Option<Change>| {
        view! {
            <select
                class="pick"
                prop:disabled=move || frozen() || syncing.get()
                // A cancelled pick goes back to the saved value.
                prop:value=move || {
                    pending.track();
                    saved(current)
                }
                on:change=move |e| match change(event_target_value(&e)) {
                    Some(c) => save(c),
                    // The books currency: its reason first, in the dialog.
                    None => {
                        pending_reason.set(String::new());
                        pending_error.set(None);
                        pending_kind.set(None);
                        pending.set(Some(event_target_value(&e)));
                    }
                }
            >
                {move || {
                    let now = saved(current);
                    choices
                        .with(options)
                        .into_iter()
                        .map(|o| {
                            let selected = o == now;
                            view! { <option value=o.clone() selected=selected>{o.clone()}</option> }
                        })
                        .collect_view()
                }}
            </select>
        }
    };

    view! {
        <h2>"Company"</h2>
        <div class="row edit" title="Click to change; Enter or clicking away saves it, Esc puts it back.">
            <span class="label">"Name"</span>
            <input
                class="name"
                maxlength="120"
                prop:value=shown_name
                prop:disabled=frozen
                on:input=move |e| name.set(Some(event_target_value(&e)))
                on:blur=move |_| save(Change::Name)
                on:keydown=move |e| match e.key().as_str() {
                    "Enter" => save(Change::Name),
                    "Escape" => name.set(None),
                    _ => {}
                }
            />
        </div>
        <div class="row edit" title="Both sets of books are always kept: the Close screen, the Bridge tab and the exported report show both. This picks the one the other screens show.">
            <span class="label">"Reports under"</span>
            <div class="seg" role="group" aria-label="Reports under">
                {pick(Basis::Ifrs)}
                {pick(Basis::UsGaap)}
            </div>
        </div>
        <div class="row edit" title="The functional currency (IAS 21.9, ASC 830-10-45-2): the currency of the economy the company works in, a fact rather than a choice. Every amount is booked in it: euro books are priced from OKX's euro markets, dollar books from Coinbase's dollar markets. Set it once, with the reason below. A change asks which it is: a first choice that was wrong is corrected for every year, with every price read again in a sync; a change in the facts on a date can't be booked in the Lite version. Refused once a period is locked.">
            <span class="label">"Books kept in"</span>
            {list(
                |c| c.functional_currencies.clone(),
                |c| c.functional_currency.clone(),
                |_| None,
            )}
        </div>
        <div class="row edit" title="Why the books are kept in this currency: what the company earns, spends and is funded in (IAS 21.9-12, ASC 830-10-55-5). Kept with the books and printed in the notes and the lock's manifest. Enter or clicking away saves it.">
            <span class="label">"Why"</span>
            <input
                class="name"
                maxlength="600"
                placeholder="What the company earns, spends and is funded in"
                prop:value=shown_reason
                prop:disabled=frozen
                on:input=move |e| reason.set(Some(event_target_value(&e)))
                on:blur=move |_| save(Change::Reason)
                on:keydown=move |e| match e.key().as_str() {
                    "Enter" => save(Change::Reason),
                    "Escape" => reason.set(None),
                    _ => {}
                }
            />
        </div>
        <div class="row edit" title="The presentation currency (IAS 21.38, ASC 830-30): the currency the statements and notes are presented in, every amount translated from the books at ECB reference rates. Picking the books' own currency turns translation off. A change reads the rates in a sync.">
            <span class="label">"Statements presented in"</span>
            {list(
                |c| c.presentation_currencies.clone(),
                |c| c.presentation_currency.clone(),
                |p| Some(Change::Presentation(p)),
            )}
        </div>
        <div class="row edit" title="When the company's days end: the period, the daily interest and the reporting dates follow it. A change reads the balances and prices at the new times in a sync, as long as a first sync.">
            <span class="label">"Cut-off time zone"</span>
            {list(|c| c.time_zones.clone(), |c| c.cutoff_time_zone.clone(), |z| Some(Change::Zone(z)))}
        </div>
        <div class="row">
            <span class="label">"Period"</span>
            <span>{move || period.with(|p| p.as_ref().map(|p| format!("{} to {}", fmt::date(p.start), fmt::date(p.end))).unwrap_or_default())}</span>
        </div>
        <div class="row edit" title="Your answers, wallets, settings, adjustments and the lock are recorded under this name in the evidence file. Enter or clicking away saves it.">
            <span class="label">"Your name"</span>
            <input
                class="name"
                maxlength="80"
                placeholder="Who is deciding"
                prop:value=move || user.get().unwrap_or_else(|| saved_user.get())
                prop:disabled=move || fixed.get()
                on:input=move |e| user.set(Some(event_target_value(&e)))
                on:blur=move |_| save_user()
                on:keydown=move |e| match e.key().as_str() {
                    "Enter" => save_user(),
                    "Escape" => user.set(None),
                    _ => {}
                }
            />
        </div>
        <div class="row">
            <span class="label">"ASU 2023-08"</span>
            <span>
                {move || company.with(|c| {
                    c.as_ref()
                        .and_then(|c| c.asu_2023_08_from)
                        .map_or("Not adopted".into(), |d| format!("Early adopted from {}", fmt::date(d)))
                })}
            </span>
        </div>
        {move || locked.get().map(|why| view! { <p class="hint">{why}</p> })}
        {move || pending.get().map(|cur| {
            let books = saved(|c| c.functional_currency.clone());
            let confirm = {
                let cur = cur.clone();
                move || {
                    save(Change::Functional(
                        cur.clone(),
                        pending_reason.get_untracked(),
                        pending_kind.get_untracked(),
                    ))
                }
            };
            let kind = move |k: CurrencyChange, label: String| {
                view! {
                    <button
                        class:on=move || pending_kind.get() == Some(k)
                        on:click=move |_| {
                            pending_error.set(None);
                            pending_kind.set(Some(k));
                        }
                    >
                        {label}
                    </button>
                }
            };
            let wrong = format!("{books} was wrong from the start");
            let why_label = format!("Why {cur}");
            let restate = format!("Restate the books in {cur}");
            let on_key = {
                let confirm = confirm.clone();
                move |e: leptos::ev::KeyboardEvent| match e.key().as_str() {
                    "Enter" => confirm(),
                    "Escape" => pending.set(None),
                    _ => {}
                }
            };
            view! {
                <div class="modal-back">
                    <div class="modal" role="dialog" aria-modal="true">
                        <h2>{format!("Keep the books in {cur}?")}</h2>
                        <p>"The books currency is a fact, not a choice: the currency the company earns, spends and is funded in (IAS 21.9, ASC 830-10-45-2). Which is it?"</p>
                        <div class="seg" role="group" aria-label="Which change">
                            {kind(CurrencyChange::WrongFromStart, wrong)}
                            {kind(CurrencyChange::FactsChanged, "The facts changed on a date".to_string())}
                        </div>
                        {
                            let (books, cur) = (books.clone(), cur.clone());
                            move || match pending_kind.get() {
                                None => None,
                                Some(CurrencyChange::FactsChanged) => Some(view! {
                                    <p>{format!(
                                        "A change in the facts applies from the day it happened: from then on everything is translated into {cur} at that day's rate, and the figures before it stand (IAS 21.35-37; ASC 830-10-45-7, 45-9 and 45-10). The Lite version can't book a change on a date, so the books stay in {books}."
                                    )}</p>
                                }.into_any()),
                                Some(CurrencyChange::WrongFromStart) => Some(view! {
                                    <p>{format!(
                                        "An error is corrected for every year: {cur} replaces {books} for the whole history, as if it had always applied, and every price is read again in a sync (IAS 8.42; ASC 250-10-45-23). The notes say so. Once a period is locked, it can't change."
                                    )}</p>
                                }.into_any()),
                            }
                        }
                        <Show when=move || pending_kind.get() == Some(CurrencyChange::WrongFromStart)>
                            <label class="modal-label" for="why-currency">{why_label.clone()}</label>
                            <input
                                id="why-currency"
                                class="grow"
                                maxlength="600"
                                placeholder="What the company earns, spends and is funded in"
                                prop:value=move || pending_reason.get()
                                on:input=move |e| pending_reason.set(event_target_value(&e))
                                on:keydown=on_key.clone()
                            />
                        </Show>
                        <p class="field-error" role="alert">{move || pending_error.get().unwrap_or_default()}</p>
                        <div class="modal-buttons">
                            <button on:click=move |_| pending.set(None)>"Cancel"</button>
                            <button
                                class="primary"
                                prop:disabled=move || pending_kind.get() != Some(CurrencyChange::WrongFromStart)
                                on:click=move |_| confirm()
                            >
                                {restate}
                            </button>
                        </div>
                    </div>
                </div>
            }
        })}
    }
}

/// The one setting a save changes.
#[derive(Clone)]
enum Change {
    Name,
    Reason,
    Basis(Basis),
    /// A new books currency, with why and which change it is.
    Functional(String, String, Option<CurrencyChange>),
    Presentation(String),
    Zone(String),
}

fn connection(c: &Connection) -> String {
    match c {
        Connection::NotSet => "Not checked yet".to_string(),
        Connection::Connected => "Working at the last sync".to_string(),
        Connection::Failing { reason } => format!("Failing: {reason}"),
    }
}

fn source_line(s: &Source) -> String {
    let key = match s.key {
        KeyState::NotNeeded => "no key needed",
        KeyState::Saved => "key saved",
        KeyState::Missing => "no key yet",
    };
    format!("{} ({key}). {}.", s.name, connection(&s.connection))
}

/// Asks for the setup view every second while a sync runs; when it ends,
/// reloads the other screens.
fn watch_sync(state: AppState) {
    set_timeout(
        move || {
            spawn_local(async move {
                match api::setup_view().await {
                    Ok(v) => {
                        let running = v.sync.running.is_some();
                        state.setup.set(Some(v));
                        if running {
                            watch_sync(state);
                        } else {
                            state.reload_all();
                        }
                    }
                    Err(e) => state.fail(e),
                }
            });
        },
        Duration::from_secs(1),
    );
}

#[component]
pub fn SetupScreen() -> impl IntoView {
    let state = expect_context::<AppState>();
    let address = RwSignal::new(String::new());
    let label = RwSignal::new(String::new());
    let key = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let note = RwSignal::new(None::<String>);
    // What happened to the key, shown under its field.
    let key_note = RwSignal::new(None::<Result<String, String>>);

    let running = move || {
        state
            .setup
            .with(|s| s.as_ref().is_some_and(|s| s.sync.running.is_some()))
    };

    // A sync started elsewhere (or before a reload) is still followed.
    Effect::new(move |started: Option<bool>| {
        let now = running();
        if now && started != Some(true) {
            watch_sync(state);
        }
        now
    });

    let on_sync = move |_| {
        note.set(None);
        spawn_local(async move {
            match api::sync().await {
                Ok(v) => state.setup.set(Some(v)),
                Err(e) => note.set(Some(e)),
            }
        });
    };

    let on_add = move |_| {
        let wallet = NewWallet {
            address: address.get_untracked(),
            label: label.get_untracked(),
        };
        busy.set(true);
        note.set(None);
        spawn_local(async move {
            match api::add_wallet(wallet).await {
                Ok(v) => {
                    state.setup.set(Some(v));
                    state.load_close();
                    address.set(String::new());
                    label.set(String::new());
                    note.set(Some("Added. Sync to read its history.".into()));
                }
                Err(e) => note.set(Some(e)),
            }
            busy.set(false);
        });
    };

    let on_key = move |_| {
        let k = key.get_untracked();
        busy.set(true);
        key_note.set(Some(Ok("Checking the key with Etherscan…".into())));
        spawn_local(async move {
            match api::set_etherscan_key(k).await {
                Ok(v) => {
                    state.setup.set(Some(v));
                    key.set(String::new());
                    key_note.set(Some(Ok(
                        "Etherscan accepted the key; it is saved on this Mac, readable only by you. Sync to read the history.".into(),
                    )));
                }
                Err(e) => key_note.set(Some(Err(e))),
            }
            busy.set(false);
        });
    };

    let body = move || {
        state.setup.get().map(|s: SetupView| {
            let fixed = s.sample.contains(&dualbook_types::Part::Setup);
            let wallets = s
                .wallets
                .into_iter()
                .map(|w| {
                    let kind = match w.kind {
                        WalletKind::Ordinary => "Ordinary wallet",
                        WalletKind::Safe => "Safe",
                    };
                    let addr = w.address.clone();
                    let remove = move |_| {
                        let addr = addr.clone();
                        spawn_local(async move {
                            match api::remove_wallet(addr).await {
                                Ok(v) => {
                                    state.setup.set(Some(v));
                                    state.reload_all();
                                }
                                Err(e) => note.set(Some(e)),
                            }
                        });
                    };
                    view! {
                        <div class="row">
                            <span class="label mono" title=w.address.clone()>{fmt::short(&w.address)}</span>
                            <span>{format!("{} · {kind}", w.label)}</span>
                            <span class="spacer"></span>
                            <Show when=move || !fixed>
                                <button class="link" on:click=remove.clone()>"Remove"</button>
                            </Show>
                        </div>
                    }
                })
                .collect_view();
            let no_wallets = s.sync.to_block.is_none() && !fixed;
            let last_sync = match (s.sync.last_sync, s.sync.to_block) {
                (Some(t), Some(b)) => format!("Last sync {}, to block {}.", fmt::date_time(t), fmt::count(b)),
                (Some(t), None) => format!("Last sync {}.", fmt::date_time(t)),
                _ if fixed => "Sample activity.".to_string(),
                _ => "Not synced yet.".to_string(),
            };
            let counts = format!(
                "{} transactions, {} prices and {} evidence records.",
                fmt::count(s.sync.transactions),
                fmt::count(s.sync.prices),
                fmt::count(s.sync.evidence_records)
            );
            let key_missing = s.sources.history.key == KeyState::Missing;
            // How far the current step is: a share when it counts, otherwise
            // a moving stripe.
            let bar = s.sync.running.clone().map(|p| {
                let share = (p.total > 1)
                    .then(|| (p.done as f64 / p.total as f64 * 100.0).clamp(0.0, 100.0));
                view! {
                    <div class="progress" class:indeterminate=share.is_none()>
                        <div
                            class="progress-fill"
                            style=format!("width: {:.1}%", share.unwrap_or(30.0))
                        ></div>
                    </div>
                    {p.waiting.map(|w| view! { <p class="muted">{format!("Waiting: {w}. The sync carries on by itself.")}</p> })}
                }
            });
            let progress = s.sync.running.clone().map(|p| {
                if p.total > 1 {
                    format!("{}: {} of {}", p.step, fmt::count(p.done), fmt::count(p.total))
                } else {
                    format!("{}…", p.step)
                }
            });
            let failed = s.sync.failed.clone();
            view! {
                <h2>"Wallets on Ethereum"</h2>
                <p class="hint">"Illustrative books assume ordinary external transfers are owner contributions or distributions. Check the counterparty and purpose before relying on a report."</p>
                {wallets}
                <Show when=move || !fixed>
                    <div class="form-row">
                        <input
                            class="mono grow"
                            placeholder="0x… address"
                            prop:value=move || address.get()
                            on:input=move |e| address.set(event_target_value(&e))
                        />
                        <input
                            placeholder="Label"
                            prop:value=move || label.get()
                            on:input=move |e| label.set(event_target_value(&e))
                        />
                        <button on:click=on_add prop:disabled=move || busy.get()>"Add wallet"</button>
                    </div>
                </Show>
                {no_wallets.then(|| view! {
                    <p class="hint">"Add each wallet once; the app checks whether it is an ordinary address or a Safe."</p>
                })}
                <h2>"Data"</h2>
                {row("History", source_line(&s.sources.history))}
                <Show when=move || key_missing || !fixed>
                    <div class="form-row">
                        <input
                            class="mono grow"
                            class:saved=move || !key_missing
                            type="password"
                            autocomplete="off"
                            // The key itself never reaches the screen: a saved
                            // key shows as a fixed row of asterisks in the empty
                            // field, whatever its length; typing replaces it.
                            placeholder=if key_missing { "Etherscan key" } else { "********************" }
                            title=if key_missing { "Etherscan key" } else { "A key is saved on this Mac. Type a new one to replace it." }
                            prop:value=move || key.get()
                            on:input=move |e| key.set(event_target_value(&e))
                        />
                        <button on:click=on_key prop:disabled=move || busy.get() || key.with(String::is_empty)>
                            "Save key"
                        </button>
                    </div>
                </Show>
                {move || key_note.get().map(|n| match n {
                    Ok(m) => view! { <p class="good">{m}</p> }.into_any(),
                    Err(e) => view! { <p class="bad">{format!("The key wasn't saved: {e}")}</p> }.into_any(),
                })}
                {row("Balances at past blocks", source_line(&s.sources.archive))}
                {row("Prices", s.sources.prices)}
                <div class="sync">
                    <button on:click=on_sync prop:disabled=running>
                        {move || if running() { "Syncing…" } else { "Sync" }}
                    </button>
                    <span class="muted">
                        {progress.unwrap_or_else(|| format!("{last_sync} {counts}"))}
                    </span>
                </div>
                {bar}
                {failed.map(|f| view! { <p class="bad">{format!("The last sync stopped: {f}")}</p> })}
                <p class="hint">
                    {if fixed {
                        "Settings are read-only in the demo."
                    } else {
                        "The ASU 2023-08 date is fixed in this version. Every change to the company or the wallets is kept in the evidence file as a dated decision."
                    }}
                </p>
            }
        })
    };

    view! {
        <section class="screen">
            <h1>"Setup"</h1>
            <CompanySection />
            {body}
            {move || note.get().map(|n| view! { <p class="note">{n}</p> })}
        </section>
    }
}
