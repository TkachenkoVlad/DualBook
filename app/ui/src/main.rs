//! The DualBook screens: one window with a top bar (the company and its basis), a
//! sidebar with the four screens, and the chosen screen. Every figure comes
//! from the engine through `api`; nothing here computes an amount.

use dualbook_types::{
    AiView, Basis, CloseView, LockState, Part, Presenting, ReportsRequest, ReportsView, Screen,
    SetupView,
};
use leptos::prelude::*;
use leptos::task::spawn_local;

mod ai;
mod api;
mod close;
mod fmt;
mod links;
mod reports;
mod setup;

/// What every screen can read and change.
#[derive(Clone, Copy)]
pub struct AppState {
    pub screen: RwSignal<Screen>,
    pub basis: RwSignal<Basis>,
    pub presenting: RwSignal<Presenting>,
    pub setup: RwSignal<Option<SetupView>>,
    pub ai: RwSignal<Option<AiView>>,
    pub reports: RwSignal<Option<ReportsView>>,
    pub close: RwSignal<Option<CloseView>>,
    pub error: RwSignal<Option<String>>,
    /// Bumped to make the reports load again (after a sync, say).
    pub refresh: RwSignal<u32>,
}

impl AppState {
    fn new() -> Self {
        Self {
            screen: RwSignal::new(Screen::Setup),
            basis: RwSignal::new(Basis::Ifrs),
            presenting: RwSignal::new(Presenting::Functional),
            setup: RwSignal::new(None),
            ai: RwSignal::new(None),
            reports: RwSignal::new(None),
            close: RwSignal::new(None),
            error: RwSignal::new(None),
            refresh: RwSignal::new(0),
        }
    }

    /// Loads every screen's view again, after the books changed.
    pub fn reload_all(self) {
        self.load_setup();
        self.load_ai();
        self.load_close();
        self.refresh.update(|n| *n += 1);
    }

    pub fn fail(self, message: String) {
        self.error.set(Some(message));
    }

    pub fn load_setup(self) {
        spawn_local(async move {
            match api::setup_view().await {
                Ok(v) => self.setup.set(Some(v)),
                Err(e) => self.fail(e),
            }
        });
    }

    pub fn load_ai(self) {
        spawn_local(async move {
            match api::ai_view().await {
                Ok(v) => self.ai.set(Some(v)),
                Err(e) => self.fail(e),
            }
        });
    }

    pub fn load_close(self) {
        spawn_local(async move {
            match api::close_view().await {
                Ok(v) => self.close.set(Some(v)),
                Err(e) => self.fail(e),
            }
        });
    }

    pub fn currency(self, presenting: Presenting) -> String {
        self.setup.with(|s| match s {
            Some(s) => match presenting {
                Presenting::Functional => s.company.functional_currency.clone(),
                Presenting::Presentation => s.company.presentation_currency.clone(),
            },
            None => match presenting {
                Presenting::Functional => "Functional".into(),
                Presenting::Presentation => "Presentation".into(),
            },
        })
    }
}

#[component]
fn App() -> impl IntoView {
    let state = AppState::new();
    provide_context(state);
    state.load_setup();
    state.load_ai();
    state.load_close();

    // This scroll container survives screen changes. Always show the new
    // screen's heading, including when a failed check links to a question.
    let main = NodeRef::<leptos::html::Main>::new();
    Effect::new(move |_| {
        state.screen.track();
        if let Some(element) = main.get() {
            element.set_scroll_top(0);
            element.set_scroll_left(0);
        }
    });

    // The basis is a company setting: the screens follow it.
    Effect::new(move |_| {
        if let Some(b) = state.setup.with(|s| s.as_ref().map(|s| s.company.basis))
            && state.basis.get_untracked() != b
        {
            state.basis.set(b);
        }
    });

    // The reports follow the basis and the currency switch.
    Effect::new(move |_| {
        state.refresh.track();
        // With one currency there is nothing to translate into.
        let one_currency =
            state.currency(Presenting::Functional) == state.currency(Presenting::Presentation);
        let request = ReportsRequest {
            basis: state.basis.get(),
            presenting: if one_currency {
                Presenting::Functional
            } else {
                state.presenting.get()
            },
        };
        spawn_local(async move {
            match api::reports_view(request).await {
                Ok(v) => state.reports.set(Some(v)),
                Err(e) => state.fail(e),
            }
        });
    });

    // The window's own title already says DualBook: the bar names the
    // company and its year.
    let company = move || {
        state.setup.with(|s| {
            s.as_ref()
                .map(|s| s.company.name.clone())
                .unwrap_or_default()
        })
    };
    let year = move || {
        state.setup.with(|s| {
            s.as_ref()
                .map(|s| s.period.end.format("%Y").to_string())
                .unwrap_or_default()
        })
    };
    // Says which parts are still sample figures, so they're never mistaken
    // for real books.
    let banner = move || {
        state.setup.with(|s| {
            let sample = &s.as_ref()?.sample;
            if sample.is_empty() {
                None
            } else if sample.contains(&Part::Setup) {
                Some("Demo mode · Sample figures and simulated decisions. Changes stay in this session.".to_string())
            } else {
                let real: Vec<&str> = Part::ALL
                    .iter()
                    .filter(|p| !sample.contains(p))
                    .map(|p| p.label())
                    .collect();
                let still: Vec<&str> = sample.iter().map(|p| p.label()).collect();
                Some(format!(
                    "Real data: {}. Still sample figures: {}.",
                    fmt::and_list(&real),
                    fmt::and_list(&still)
                ))
            }
        })
    };

    view! {
        <div class="app">
            <header class="top">
                <span class="brand">"DualBook"</span>
                <span class="company">{company}</span>
                <span class="muted">{year}</span>
                <span class="spacer"></span>
                <Show when=move || state.setup.with(Option::is_some)>
                    <span
                        class="basis-tag"
                        title="The basis the company reports under. Change it on the Setup screen."
                    >
                        {move || setup::basis_name(state.basis.get())}
                    </span>
                </Show>
            </header>
            {move || banner().map(|text| view! { <div class="stand-in">{text}</div> })}
            <Show when=move || state.error.with(Option::is_some)>
                <div class="error-bar" role="alert">
                    <span>{move || state.error.get().unwrap_or_default()}</span>
                    <button on:click=move |_| state.error.set(None)>"Dismiss"</button>
                </div>
            </Show>
            <div class="body">
                <nav class="nav" aria-label="Screens">
                    <NavItem screen=Screen::Setup label="Setup" />
                    <NavItem screen=Screen::AiDecisions label="AI decisions" />
                    <NavItem screen=Screen::Reports label="Reports" />
                    <NavItem screen=Screen::Close label="Close" />
                </nav>
                <main class="main" node_ref=main>
                    {move || match state.screen.get() {
                        Screen::Setup => view! { <setup::SetupScreen /> }.into_any(),
                        Screen::AiDecisions => view! { <ai::AiScreen /> }.into_any(),
                        Screen::Reports => view! { <reports::ReportsScreen /> }.into_any(),
                        Screen::Close => view! { <close::CloseScreen /> }.into_any(),
                    }}
                </main>
            </div>
        </div>
    }
}

#[component]
fn NavItem(screen: Screen, label: &'static str) -> impl IntoView {
    let state = expect_context::<AppState>();
    let questions = move || {
        if screen != Screen::AiDecisions {
            return None;
        }
        let n = state
            .ai
            .with(|a| a.as_ref().map_or(0, |a| a.questions.len()));
        (n > 0).then(|| view! { <span class="badge" title="Open questions">{n}</span> })
    };
    let locked = move || {
        screen == Screen::Close
            && state
                .close
                .with(|c| matches!(c, Some(c) if matches!(c.lock, LockState::Locked(_))))
    };
    view! {
        <button
            class="nav-item"
            class:on=move || state.screen.get() == screen
            on:click=move |_| state.screen.set(screen)
        >
            <span class="nav-label">{label}</span>
            {questions}
            <Show when=locked>
                <span class="tag-ok">"Locked"</span>
            </Show>
        </button>
    }
}

fn main() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(App);
}
