//! Stage 3 development aid: the labelling sheet for the blind holdout. Takes
//! the selected cases (JSON lines, each with its case number, in sheet order)
//! and writes a workbook with an Answer drop-down from the rules' answer list.
//! Nothing about the AI is in the sheet: the labels are made before it runs.

use std::path::Path;

use dualbook_engine::real::rules::RULES;
use rust_xlsxwriter::{
    Color, DataValidation, Format, FormatAlign, FormatBorder, FormatUnderline, Formula, Url,
    Workbook, XlsxError,
};
use serde_json::Value;

const HEADS: [&str; 9] = [
    "Case",
    "Date",
    "Transaction",
    "Contract called",
    "Function",
    "Went out",
    "Came in",
    "Answer",
    "Note",
];
const WIDTHS: [f64; 9] = [7.0, 11.0, 14.0, 14.0, 34.0, 30.0, 30.0, 30.0, 34.0];

fn legs(case: &Value, outgoing: bool) -> String {
    let lines: Vec<String> = case["legs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| {
            let amount = g["amount"].as_str()?;
            if amount.starts_with('-') != outgoing {
                return None;
            }
            let symbol = g["symbol"].as_str().unwrap_or("?");
            let name = if g["priced"].as_bool() == Some(true) {
                symbol.to_string()
            } else {
                format!("{symbol} (not on the rules' list)")
            };
            Some(format!("{} {name}", amount.trim_start_matches('-')))
        })
        .collect();
    if lines.is_empty() {
        "nothing".into()
    } else {
        lines.join("\n")
    }
}

fn short(s: &str) -> String {
    if s.len() > 10 {
        format!("{}…", &s[..10])
    } else {
        s.to_string()
    }
}

pub fn sheet(selected: &Path, out: &Path, wallets: usize) -> Result<usize, String> {
    let text = std::fs::read_to_string(selected).map_err(|e| e.to_string())?;
    let cases: Vec<Value> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    write(&cases, out, wallets).map_err(|e| e.to_string())?;
    Ok(cases.len())
}

fn write(cases: &[Value], out: &Path, wallets: usize) -> Result<(), XlsxError> {
    let answers = &RULES.answers;
    let base = Format::new().set_font_name("Arial").set_font_size(10);
    let body = base
        .clone()
        .set_text_wrap()
        .set_align(FormatAlign::Top)
        .set_border(FormatBorder::Thin)
        .set_border_color(Color::RGB(0xD9D9D9));
    let input = body.clone().set_background_color(Color::RGB(0xFFF2CC));
    let link = body
        .clone()
        .set_font_color(Color::RGB(0x0563C1))
        .set_underline(FormatUnderline::Single);
    let head = base
        .clone()
        .set_bold()
        .set_font_color(Color::White)
        .set_background_color(Color::RGB(0x44546A))
        .set_text_wrap()
        .set_border(FormatBorder::Thin);
    let bold = base.clone().set_bold();
    let title = base.clone().set_bold().set_font_size(14);
    let para = base.clone().set_text_wrap().set_align(FormatAlign::Top);

    let mut wb = Workbook::new();
    let n = cases.len();
    let last_row = n as u32; // cases on rows 1..=n (0-based), header on row 0

    // --- How to label ---
    let guide = wb.add_worksheet();
    guide.set_name("How to label")?;
    guide.set_column_width(0, 30)?;
    guide.set_column_width(1, 70)?;
    guide.set_column_width(2, 34)?;
    for c in 3..9 {
        guide.set_column_width(c, 22)?;
    }
    guide.write_string_with_format(0, 0, "Labelling the AI test cases", &title)?;
    let lines = [
        format!(
            "{n} real Ethereum transactions from {wallets} public wallets (a seeded random sample of 2026 Aave borrowers; none is yours). DualBook's rules couldn't book any of them."
        ),
        "For each case on the Cases tab, pick what the transaction really was in the Answer column (yellow). Add a Note only when it helps, and always for \"Something else\".".into(),
        "Click the Transaction link to see it on Etherscan. \"Went out\" and \"Came in\" are what the wallet itself gave and got, net, as DualBook read them.".into(),
        "Label from the transaction, not from what you think the AI would say: the AI never sees your answers, and half the cases are kept back to measure it.".into(),
        "Only the yellow cells are yours to fill in. Everything else comes from the chain.".into(),
    ];
    for (i, t) in lines.iter().enumerate() {
        let r = 2 + i as u32;
        guide.merge_range(r, 0, r, 2, t, &para)?;
        guide.set_row_height(r, 28)?;
    }
    let r0 = 2 + lines.len() as u32 + 1;
    guide.write_string_with_format(r0, 0, "Labelled so far", &bold)?;
    guide.write_formula_with_format(
        r0,
        1,
        Formula::new(format!("=COUNTA(Cases!H2:H{})&\" of {n}\"", last_row + 1))
            .set_result(format!("0 of {n}")),
        &base,
    )?;
    let r1 = r0 + 2;
    for (i, h) in ["Answer", "What it means", "What the books do with it"]
        .iter()
        .enumerate()
    {
        guide.write_string_with_format(r1, i as u16, *h, &head)?;
    }
    for (j, a) in answers.iter().enumerate() {
        let r = r1 + 1 + j as u32;
        let effect = if a.books == "rule" {
            "Booked by the existing rules"
        } else {
            "Recognised, but no rule yet: the close waits for it"
        };
        guide.write_string_with_format(r, 0, &a.label, &body)?;
        guide.write_string_with_format(r, 1, &a.meaning, &body)?;
        guide.write_string_with_format(r, 2, effect, &body)?;
    }
    let (first_answer, last_answer) = (r1 + 2, r1 + 1 + answers.len() as u32); // 1-based rows
    let r2 = r1 + answers.len() as u32 + 2;
    guide.write_string_with_format(
        r2,
        0,
        "Example (not a case): how a filled-in row looks",
        &bold,
    )?;
    let example = [
        "C000",
        "2026-03-04",
        "0x5f1c9a…",
        "0x6131b5…",
        "deposit(uint256 assets, address receiver)",
        "1500 USDC",
        "1498.2 mUSDC (not on the rules' list)",
        "Deposit into a protocol",
        "A lending vault; its shares came back",
    ];
    for (i, h) in HEADS.iter().enumerate() {
        guide.write_string_with_format(r2 + 1, i as u16, *h, &head)?;
        guide.write_string_with_format(r2 + 2, i as u16, example[i], &body)?;
    }

    // --- Cases ---
    let sheet = wb.add_worksheet();
    sheet.set_name("Cases")?;
    for (i, (h, w)) in HEADS.iter().zip(WIDTHS).enumerate() {
        sheet.write_string_with_format(0, i as u16, *h, &head)?;
        sheet.set_column_width(i as u16, w)?;
    }
    sheet.set_freeze_panes(1, 1)?;
    for (k, c) in cases.iter().enumerate() {
        let r = 1 + k as u32;
        let s = |key: &str| c[key].as_str().unwrap_or("").to_string();
        let tx = s("tx");
        let contract = s("contract");
        sheet.write_string_with_format(r, 0, s("case"), &body)?;
        sheet.write_string_with_format(r, 1, s("date"), &body)?;
        sheet.write_url_with_format(
            r,
            2,
            Url::new(format!("https://etherscan.io/tx/{tx}")).set_text(short(&tx)),
            &link,
        )?;
        if contract.is_empty() {
            sheet.write_string_with_format(r, 3, "", &body)?;
        } else {
            sheet.write_url_with_format(
                r,
                3,
                Url::new(format!("https://etherscan.io/address/{contract}"))
                    .set_text(short(&contract)),
                &link,
            )?;
        }
        let function = match s("function") {
            f if f.is_empty() => "(none)".to_string(),
            f => f,
        };
        sheet.write_string_with_format(r, 4, function, &body)?;
        sheet.write_string_with_format(r, 5, legs(c, true), &body)?;
        sheet.write_string_with_format(r, 6, legs(c, false), &body)?;
        sheet.write_blank(r, 7, &input)?;
        sheet.write_blank(r, 8, &input)?;
    }
    let dv = DataValidation::new()
        .allow_list_formula(Formula::new(format!(
            "='How to label'!$A${first_answer}:$A${last_answer}"
        )))
        .set_error_title("Pick from the list")?
        .set_error_message("Choose one of the answers on the How to label tab.")?;
    if n > 0 {
        sheet.add_data_validation(1, 7, last_row, 7, &dv)?;
    }
    wb.save(out)?;
    Ok(())
}
