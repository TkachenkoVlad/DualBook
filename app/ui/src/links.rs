//! Links that open a transaction or token on Etherscan, in the browser.

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api;

/// `text` as a link that opens `id` on Etherscan: kind "tx" or "token".
pub fn etherscan(kind: &'static str, id: String, text: String) -> impl IntoView {
    let title = format!("Open on Etherscan: {id}");
    view! {
        <a
            href="#"
            class="link"
            title=title
            on:click=move |e| {
                e.prevent_default();
                let id = id.clone();
                spawn_local(async move {
                    let _ = api::open_etherscan(kind, id).await;
                });
            }
        >
            {text}
        </a>
    }
}
