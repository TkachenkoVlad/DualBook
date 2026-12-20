//! `dualbook bridge`: a development aid that serves the books on 127.0.0.1,
//! so the screens can be checked in an ordinary browser (served by `trunk
//! serve`) without the app window. It answers only the screens' own origin
//! and never runs in the app.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};

use dualbook_engine::Books;
use dualbook_types::{
    AdjustmentInput, Answer, CompanyEdit, HandJournalInput, LockSign, NewWallet, ReportsRequest,
    UserError,
};
use serde::Serialize;
use serde_json::{Value, json};

pub const PORT: u16 = 1421;
const SCREENS_ORIGIN: &str = "http://127.0.0.1:1420";
const MAX_BODY: usize = 64 * 1024;

pub fn serve(mut books: Box<dyn Books>) -> std::io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", PORT))?;
    eprintln!(
        "dualbook bridge: the books on http://127.0.0.1:{PORT}, for screens at {SCREENS_ORIGIN}"
    );
    for stream in listener.incoming() {
        let mut stream = stream?;
        if let Err(e) = handle(&mut stream, books.as_mut()) {
            eprintln!("dualbook bridge: {e}");
        }
    }
    Ok(())
}

fn handle(stream: &mut TcpStream, books: &mut dyn Books) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header == "\r\n" {
            break;
        }
        if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            length = v.trim().parse().unwrap_or(0);
        }
    }
    if length > MAX_BODY {
        return respond(stream, 413, &json!({ "message": "Request too large." }));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    if method == "OPTIONS" {
        return respond(stream, 204, &Value::Null);
    }
    let Some(cmd) = path.strip_prefix("/invoke/").filter(|_| method == "POST") else {
        return respond(stream, 404, &json!({ "message": "Not found." }));
    };
    let args: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    match dispatch(books, cmd, &args) {
        Ok(value) => respond(stream, 200, &value),
        Err(e) => respond(stream, 400, &serde_json::to_value(e).unwrap_or(Value::Null)),
    }
}

/// The same commands as the app, by the same names and arguments.
fn dispatch(books: &mut dyn Books, cmd: &str, args: &Value) -> Result<Value, UserError> {
    fn to<T: Serialize>(v: T) -> Result<Value, UserError> {
        serde_json::to_value(v).map_err(|e| UserError::new(e.to_string()))
    }
    fn arg<T: serde::de::DeserializeOwned>(args: &Value, name: &str) -> Result<T, UserError> {
        serde_json::from_value(args[name].clone())
            .map_err(|e| UserError::new(format!("Bad {name}: {e}")))
    }
    match cmd {
        "setup_view" => to(books.setup_view()),
        "sync" => to(books.sync()?),
        "ai_view" => to(books.ai_view()),
        "answer" => to(books.answer(arg::<Answer>(args, "answer")?)?),
        "reports_view" => to(books.reports_view(arg::<ReportsRequest>(args, "request")?)?),
        "close_view" => to(books.close_view()),
        "lock" => to(books.lock(arg::<LockSign>(args, "sign")?)?),
        "review" => to(books.review(arg::<String>(args, "by")?)?),
        "adjust" => to(books.adjust(arg::<AdjustmentInput>(args, "input")?)?),
        "journal_by_hand" => to(books.journal_by_hand(arg::<HandJournalInput>(args, "input")?)?),
        "set_user_name" => to(books.set_user_name(arg::<String>(args, "name")?)?),
        "export_report" => to(books.export_report()?),
        "open_etherscan" => {
            let kind: String = arg(args, "kind")?;
            let id: String = arg(args, "id")?;
            let url = dualbook_types::etherscan_url(&kind, &id).ok_or_else(|| {
                UserError::new("That isn't a transaction hash or a token address.")
            })?;
            std::process::Command::new("/usr/bin/open")
                .arg(&url)
                .spawn()
                .map_err(|e| UserError::new(format!("The browser didn't open: {e}")))?;
            to(())
        }
        "add_wallet" => to(books.add_wallet(arg::<NewWallet>(args, "wallet")?)?),
        "remove_wallet" => to(books.remove_wallet(arg::<String>(args, "address")?)?),
        // Checked and kept for this run only: the bridge has no Keychain.
        "set_etherscan_key" => to(books.set_etherscan_key(arg::<String>(args, "key")?)?),
        "set_company" => to(books.set_company(arg::<CompanyEdit>(args, "edit")?)?),
        other => Err(UserError::new(format!("Unknown command: {other}"))),
    }
}

fn respond(stream: &mut TcpStream, status: u16, body: &Value) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Payload Too Large",
    };
    let text = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Access-Control-Allow-Origin: {SCREENS_ORIGIN}\r\nAccess-Control-Allow-Methods: POST, OPTIONS\r\n\
         Access-Control-Allow-Headers: Content-Type\r\nConnection: close\r\n\r\n",
        text.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(text.as_bytes())?;
    stream.flush()
}
