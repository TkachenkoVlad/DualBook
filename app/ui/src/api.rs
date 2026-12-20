//! The screens' only way to the books: one call per Tauri command. Requests
//! and answers travel as JSON in the shapes of the screen data agreement.

use dualbook_types::{
    AdjustmentInput, AiView, Answer, CloseView, CompanyEdit, HandJournalInput, LockSign, NewWallet,
    ReportsRequest, ReportsView, SetupView, UserError,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = ["window", "__TAURI__", "core"], js_name = invoke, catch)]
    async fn tauri_invoke(cmd: &str, args: JsValue) -> Result<JsValue, JsValue>;
}

// Debug builds only: outside the app window (screens served by `trunk serve`
// in a browser), calls go to `dualbook bridge`, the stand-in on 127.0.0.1.
#[cfg(debug_assertions)]
#[wasm_bindgen(inline_js = "export async function bridge_invoke(cmd, args) {
    const r = await fetch('http://127.0.0.1:1421/invoke/' + cmd, {
        method: 'POST', headers: { 'Content-Type': 'text/plain' }, body: JSON.stringify(args),
    });
    const text = await r.text();
    if (!r.ok) { throw JSON.parse(text); }
    return JSON.parse(text);
}")]
extern "C" {
    #[wasm_bindgen(catch)]
    async fn bridge_invoke(cmd: &str, args: JsValue) -> Result<JsValue, JsValue>;
}

async fn invoke(cmd: &str, args: JsValue) -> Result<JsValue, JsValue> {
    #[cfg(debug_assertions)]
    {
        let in_app = js_sys::Reflect::has(&js_sys::global(), &JsValue::from_str("__TAURI__"))
            .unwrap_or(false);
        if !in_app {
            return bridge_invoke(cmd, args).await;
        }
    }
    tauri_invoke(cmd, args).await
}

async fn call<T: DeserializeOwned>(cmd: &str, args: Value) -> Result<T, String> {
    let args = js_sys::JSON::parse(&args.to_string())
        .map_err(|_| "The request couldn't be sent.".to_string())?;
    let value = invoke(cmd, args).await.map_err(error_message)?;
    let text = js_sys::JSON::stringify(&value)
        .ok()
        .and_then(|s| s.as_string())
        .unwrap_or_default();
    serde_json::from_str(&text).map_err(|e| {
        format!("The engine's answer to {cmd} doesn't match the screen data agreement: {e}")
    })
}

/// The engine refuses with a [`UserError`]; anything else (such as the screens
/// running outside the app) arrives as plain text or an exception.
fn error_message(err: JsValue) -> String {
    if let Some(text) = err.as_string() {
        return text;
    }
    let text = js_sys::JSON::stringify(&err)
        .ok()
        .and_then(|s| s.as_string())
        .unwrap_or_default();
    match serde_json::from_str::<UserError>(&text) {
        Ok(e) => e.message,
        Err(_) if text == "{}" || text.is_empty() => {
            "The engine can't be reached. Open the screens inside the DualBook app.".to_string()
        }
        Err(_) => text,
    }
}

pub async fn setup_view() -> Result<SetupView, String> {
    // Report only layout state for the desktop startup log. A successful
    // IPC call alone does not show whether the webview applied the CSS.
    let layout = leptos::prelude::document()
        .query_selector(".app > .body")
        .ok()
        .flatten()
        .and_then(|body| {
            leptos::prelude::window()
                .get_computed_style(&body)
                .ok()
                .flatten()
        })
        .and_then(|style| style.get_property_value("display").ok());
    call("setup_view", json!({ "layout": layout })).await
}

pub async fn sync() -> Result<SetupView, String> {
    call("sync", json!({})).await
}

pub async fn add_wallet(wallet: NewWallet) -> Result<SetupView, String> {
    call("add_wallet", json!({ "wallet": wallet })).await
}

pub async fn remove_wallet(address: String) -> Result<SetupView, String> {
    call("remove_wallet", json!({ "address": address })).await
}

/// The key goes to the app, which checks it with Etherscan and keeps it in
/// a file only the user can read; it never comes back to the screens.
pub async fn set_etherscan_key(key: String) -> Result<SetupView, String> {
    call("set_etherscan_key", json!({ "key": key })).await
}

/// Saved as a dated decision in the evidence file.
pub async fn set_company(edit: CompanyEdit) -> Result<SetupView, String> {
    call("set_company", json!({ "edit": edit })).await
}

pub async fn ai_view() -> Result<AiView, String> {
    call("ai_view", json!({})).await
}

pub async fn answer(answer: Answer) -> Result<AiView, String> {
    call("answer", json!({ "answer": answer })).await
}

pub async fn reports_view(request: ReportsRequest) -> Result<ReportsView, String> {
    call("reports_view", json!({ "request": request })).await
}

pub async fn close_view() -> Result<CloseView, String> {
    call("close_view", json!({})).await
}

pub async fn lock(sign: LockSign) -> Result<CloseView, String> {
    call("lock", json!({ "sign": sign })).await
}

/// An adjustment journal after the lock.
pub async fn review(by: String) -> Result<CloseView, String> {
    call("review", json!({ "by": by })).await
}

pub async fn adjust(input: AdjustmentInput) -> Result<CloseView, String> {
    call("adjust", json!({ "input": input })).await
}

/// Enters, replaces or takes out the owner's journal by hand for a
/// transaction answered with no Lite rule.
pub async fn journal_by_hand(input: HandJournalInput) -> Result<AiView, String> {
    call("journal_by_hand", json!({ "input": input })).await
}

/// The name decisions are recorded under.
pub async fn set_user_name(name: String) -> Result<SetupView, String> {
    call("set_user_name", json!({ "name": name })).await
}

/// Opens a transaction ("tx") or token ("token") on Etherscan in the default
/// browser.
pub async fn open_etherscan(kind: &str, id: String) -> Result<(), String> {
    call("open_etherscan", json!({ "kind": kind, "id": id })).await
}

/// Writes the report pack as one HTML file; returns where.
pub async fn export_report() -> Result<String, String> {
    call("export_report", json!({})).await
}
