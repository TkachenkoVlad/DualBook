//! The DualBook desktop app. Each command hands one request from the screens
//! to the engine and returns the engine's view unchanged; nothing here
//! computes an amount. The app's own jobs are where the books live (its data
//! folder) and the Etherscan key, which it keeps in a file in that folder
//! that only the user can read (not the Keychain, which asks for the login
//! password again after every rebuild), outside the books
//! and their exports, and never shows to the screens.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::{Mutex, MutexGuard};

use dualbook_engine::real::RealBooks;
use dualbook_engine::{Books, standin::StandIn};
use dualbook_types::{
    AdjustmentInput, AiView, Answer, CloseView, CompanyEdit, HandJournalInput, LockSign, NewWallet,
    ReportsRequest, ReportsView, SetupView, UserError,
};
use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager, State};

/// The key's file, in the app's data folder (next to `books`, not in it).
const KEY_FILE: &str = "etherscan-key";

/// The books behind the screens.
struct Shared(Mutex<Box<dyn Books>>);

impl Shared {
    fn books(&self) -> Result<MutexGuard<'_, Box<dyn Books>>, UserError> {
        // Always in development; in the built app only with DUALBOOK_LOG set,
        // to confirm from a terminal that the window reached the engine.
        if cfg!(debug_assertions) || std::env::var_os("DUALBOOK_LOG").is_some() {
            eprintln!("dualbook-app: the screens called the engine");
        }
        self.0
            .lock()
            .map_err(|_| UserError::new("The engine stopped after an error. Restart the app."))
    }
}

fn key_file(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_data_dir().ok().map(|d| d.join(KEY_FILE))
}

fn saved_etherscan_key(file: Option<&Path>) -> Option<String> {
    let key = std::fs::read_to_string(file?).ok()?;
    let key = key.trim();
    (!key.is_empty()).then(|| key.to_string())
}

/// Writes the key so that only the user can read it.
fn save_etherscan_key(file: &Path, key: &str) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    let mut f = options.open(file)?;
    f.write_all(key.as_bytes())?;
    // An older file keeps its mode: make sure it is the user's alone.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[tauri::command]
fn setup_view(shared: State<'_, Shared>, layout: Option<String>) -> Result<SetupView, UserError> {
    if std::env::var_os("DUALBOOK_LOG").is_some() {
        eprintln!(
            "dualbook-app: workspace display = {} (expected grid)",
            layout.as_deref().unwrap_or("unknown")
        );
    }
    Ok(shared.books()?.setup_view())
}

#[tauri::command]
fn sync(shared: State<'_, Shared>) -> Result<SetupView, UserError> {
    shared.books()?.sync()
}

/// Checks the address on chain, so it runs off the window's thread.
#[tauri::command(async)]
fn add_wallet(shared: State<'_, Shared>, wallet: NewWallet) -> Result<SetupView, UserError> {
    shared.books()?.add_wallet(wallet)
}

#[tauri::command]
fn remove_wallet(shared: State<'_, Shared>, address: String) -> Result<SetupView, UserError> {
    shared.books()?.remove_wallet(address)
}

#[tauri::command]
fn set_company(shared: State<'_, Shared>, edit: CompanyEdit) -> Result<SetupView, UserError> {
    shared.books()?.set_company(edit)
}

/// The engine checks the key with Etherscan; only a key it accepted is saved,
/// in the app's data folder.
#[tauri::command(async)]
fn set_etherscan_key(
    app: AppHandle,
    shared: State<'_, Shared>,
    key: String,
) -> Result<SetupView, UserError> {
    let view = shared.books()?.set_etherscan_key(key.clone())?;
    let file = key_file(&app)
        .ok_or_else(|| UserError::new("The app has no data folder to save the key in."))?;
    save_etherscan_key(&file, key.trim()).map_err(|e| {
        UserError::new(format!(
            "Etherscan accepted the key, but it couldn't be saved ({e}); it works until the app closes."
        ))
    })?;
    Ok(view)
}

#[tauri::command]
fn ai_view(shared: State<'_, Shared>) -> Result<AiView, UserError> {
    Ok(shared.books()?.ai_view())
}

#[tauri::command]
fn answer(shared: State<'_, Shared>, answer: Answer) -> Result<AiView, UserError> {
    shared.books()?.answer(answer)
}

#[tauri::command]
fn reports_view(
    shared: State<'_, Shared>,
    request: ReportsRequest,
) -> Result<ReportsView, UserError> {
    shared.books()?.reports_view(request)
}

#[tauri::command]
fn close_view(shared: State<'_, Shared>) -> Result<CloseView, UserError> {
    Ok(shared.books()?.close_view())
}

#[tauri::command]
fn lock(shared: State<'_, Shared>, sign: LockSign) -> Result<CloseView, UserError> {
    shared.books()?.lock(sign)
}

#[tauri::command]
fn review(shared: State<'_, Shared>, by: String) -> Result<CloseView, UserError> {
    shared.books()?.review(by)
}

#[tauri::command]
fn adjust(shared: State<'_, Shared>, input: AdjustmentInput) -> Result<CloseView, UserError> {
    shared.books()?.adjust(input)
}

#[tauri::command]
fn journal_by_hand(
    shared: State<'_, Shared>,
    input: HandJournalInput,
) -> Result<AiView, UserError> {
    shared.books()?.journal_by_hand(input)
}

#[tauri::command]
fn set_user_name(shared: State<'_, Shared>, name: String) -> Result<SetupView, UserError> {
    shared.books()?.set_user_name(name)
}

/// Opens a transaction's or token's Etherscan page in the default browser,
/// not in the app's window. The URL is built here from the checked hash.
#[tauri::command]
fn open_etherscan(kind: String, id: String) -> Result<(), UserError> {
    let url = dualbook_types::etherscan_url(&kind, &id)
        .ok_or_else(|| UserError::new("That isn't a transaction hash or a token address."))?;
    open_in_browser(&url).map_err(|e| UserError::new(format!("The browser didn't open: {e}")))
}

fn open_in_browser(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("/usr/bin/open");
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", ""]);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(url).spawn().map(|_| ())
}

/// Writes the report pack as one HTML file and says where.
#[tauri::command]
fn export_report(shared: State<'_, Shared>) -> Result<String, UserError> {
    shared.books()?.export_report()
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let dir = app.path().app_data_dir()?.join("books").join("demo");
            // DUALBOOK_STAND_IN shows the stand-in's sample figures instead.
            let books: Box<dyn Books> = if std::env::var_os("DUALBOOK_STAND_IN").is_some() {
                Box::new(StandIn::new())
            } else {
                match RealBooks::open(&dir, saved_etherscan_key(key_file(app.handle()).as_deref()))
                {
                    Ok(b) => Box::new(b),
                    Err(e) => {
                        eprintln!("dualbook-app: {}; showing the stand-in instead", e.message);
                        Box::new(StandIn::new())
                    }
                }
            };
            app.manage(Shared(Mutex::new(books)));
            // The version and build in the window title, such as
            // "DualBook 0.1.0-beta.2 (build 98df265+, 2026-12-01)".
            if let Some(window) = app.get_webview_window("main") {
                let title = format!(
                    "DualBook {} ({})",
                    app.package_info().version,
                    env!("DUALBOOK_BUILD")
                );
                let _ = window.set_title(&title);
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            setup_view,
            sync,
            add_wallet,
            remove_wallet,
            set_etherscan_key,
            set_company,
            ai_view,
            answer,
            reports_view,
            close_view,
            lock,
            review,
            adjust,
            journal_by_hand,
            set_user_name,
            export_report,
            open_etherscan
        ])
        .run(tauri::generate_context!())
        .expect("DualBook couldn't start");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_saved_for_the_user_alone_and_read_back() {
        let dir = std::env::temp_dir().join(format!("dualbook-key-{}", std::process::id()));
        let file = dir.join(KEY_FILE);
        assert_eq!(saved_etherscan_key(Some(&file)), None);
        save_etherscan_key(&file, "ABC123").unwrap();
        assert_eq!(saved_etherscan_key(Some(&file)).as_deref(), Some("ABC123"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        // A second key replaces the first.
        save_etherscan_key(&file, "XYZ").unwrap();
        assert_eq!(saved_etherscan_key(Some(&file)).as_deref(), Some("XYZ"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
