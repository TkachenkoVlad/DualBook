//! Score label agreement, fit candidate thresholds, and independently
//! check production eligibility when current cases are available. Group
//! cases by wallet for evaluation. Historical exports with no wallet data
//! support only a case split and label agreement.

use dualbook_engine::real::{ai::Moved, decide, harvest::Case};

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use calamine::{Data, Reader, open_workbook_auto};
use dualbook_engine::real::rules::RULES;
use serde_json::Value;

/// A case's label: the answer id and any note.
pub struct Label {
    pub answer: String,
    pub note: String,
}

/// Labels from the workbook (the Cases tab: case, then the Answer and Note
/// columns, by their headers) or from a tab-separated file (id, answer id,
/// note). An answer may be given by its label or its id.
pub fn labels(path: &Path) -> Result<BTreeMap<String, Label>, String> {
    let to_id = |text: &str| -> Option<String> {
        let t = text.trim();
        if t.is_empty() {
            return None;
        }
        RULES
            .answers
            .iter()
            .find(|a| a.id == t || a.label == t)
            .map(|a| a.id.clone())
    };
    let mut out = BTreeMap::new();
    let is_sheet = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e, "xlsx" | "xls" | "ods" | "numbers"));
    if is_sheet {
        let mut wb = open_workbook_auto(path).map_err(|e| e.to_string())?;
        let range = wb
            .worksheet_range("Cases")
            .map_err(|e| format!("the Cases tab: {e}"))?;
        let mut rows = range.rows();
        let head: Vec<String> = rows
            .next()
            .ok_or("the Cases tab is empty")?
            .iter()
            .map(|c| c.to_string())
            .collect();
        let col = |name: &str| {
            head.iter()
                .position(|h| h.trim() == name)
                .ok_or(format!("no {name} column"))
        };
        let (case, answer, note) = (col("Case")?, col("Answer")?, col("Note")?);
        for r in rows {
            let cell = |i: usize| match r.get(i) {
                Some(Data::Empty) | None => String::new(),
                Some(d) => d.to_string(),
            };
            let id = cell(case);
            let given = cell(answer);
            if id.is_empty() || given.trim().is_empty() {
                continue;
            }
            let a = to_id(&given).ok_or(format!("{id}: \"{given}\" isn't on the answer list"))?;
            out.insert(
                id,
                Label {
                    answer: a,
                    note: cell(note),
                },
            );
        }
    } else {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 2 {
                continue;
            }
            if let Some(a) = to_id(f[1]) {
                out.insert(
                    f[0].to_string(),
                    Label {
                        answer: a,
                        note: f.get(2).unwrap_or(&"").to_string(),
                    },
                );
            }
        }
    }
    Ok(out)
}

/// The 95% Wilson interval of `k` right out of `n`.
pub fn wilson(k: usize, n: usize) -> (f64, f64) {
    if n == 0 {
        return (0.0, 0.0);
    }
    let (k, n, z) = (k as f64, n as f64, 1.96f64);
    let p = k / n;
    let d = 1.0 + z * z / n;
    let c = (p + z * z / (2.0 * n)) / d;
    let h = z * (p * (1.0 - p) / n + z * z / (4.0 * n * n)).sqrt() / d;
    ((c - h).max(0.0), (c + h).min(1.0))
}

/// A repeatable shuffle (splitmix64), so the split is the same every run.
fn shuffle<T>(items: &mut [T], seed: u64) {
    let mut state = seed;
    let mut next = || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    for i in (1..items.len()).rev() {
        let j = (next() % (i as u64 + 1)) as usize;
        items.swap(i, j);
    }
}

struct Verdict {
    model: String,
    answer: String,
    agreement: u8,
    runs: u8,
}

fn verdicts(path: &Path) -> Result<HashMap<String, Verdict>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut out = HashMap::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let v: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        out.insert(
            v["id"].as_str().unwrap_or("").to_string(),
            Verdict {
                model: v["model"].as_str().unwrap_or_default().to_owned(),
                answer: v["answer"].as_str().unwrap_or("unsure").to_string(),
                agreement: v["agreement"].as_u64().unwrap_or(0) as u8,
                runs: v["runs"].as_u64().unwrap_or(0) as u8,
            },
        );
    }
    Ok(out)
}

/// Use the same cases that were classified, with the receipt review flag.
/// Older exports can still be scored for agreement without --selected.
fn selected_cases(path: &Path) -> Result<HashMap<String, Case>, String> {
    let mut out = HashMap::new();
    for line in std::fs::read_to_string(path)
        .map_err(|e| e.to_string())?
        .lines()
        .filter(|l| !l.trim().is_empty())
    {
        let row: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        let id = row["case"]
            .as_str()
            .or(row["tx"].as_str())
            .ok_or("Missing case ID")?
            .to_owned();
        if !row["review_only"].is_boolean() {
            return Err(format!(
                "{id}: missing review flag. Re-harvest with the current rules or omit --selected for historical agreement only."
            ));
        }
        let case: Case = serde_json::from_value(row).map_err(|e| e.to_string())?;
        if case.wallet.trim().is_empty() || out.insert(id.clone(), case).is_some() {
            return Err(format!("{id}: missing wallet or duplicate case ID"));
        }
    }
    Ok(out)
}

fn wallet_split(
    ids: &mut [&String],
    cases: &HashMap<String, Case>,
    seed: u64,
) -> Result<usize, String> {
    let mut groups = BTreeMap::<String, Vec<_>>::new();
    for &id in ids.iter() {
        let case = cases
            .get(id)
            .ok_or_else(|| format!("{id}: no matching selected case"))?;
        groups
            .entry(case.wallet.to_ascii_lowercase())
            .or_default()
            .push(id);
    }
    let mut groups: Vec<_> = groups.into_values().collect();
    if groups.len() < 2 {
        return Err("A wallet split needs at least two wallets".into());
    }
    shuffle(&mut groups, seed);
    let split = groups[..groups.len() / 2].iter().map(Vec::len).sum();
    for (slot, id) in ids.iter_mut().zip(groups.into_iter().flatten()) {
        *slot = id;
    }
    Ok(split)
}

// This is the deployed decision, independent of newly fitted candidate bars.
// Only swaps are stateless and eligible in the current rules.
fn eligible(v: &Verdict, case: &Case) -> bool {
    v.answer == "swap"
        && v.runs == RULES.prompt.runs
        && v.agreement <= v.runs
        && v.agreement >= RULES.bar_for(&v.answer, &v.model)
        && decide::settle(
            &RULES,
            case,
            &Moved::of(&RULES, case),
            &v.answer,
            false,
            &mut Default::default(),
        )
        .is_ok()
}

fn pct(x: f64) -> String {
    format!("{:.0}%", x * 100.0)
}

fn rate(k: usize, n: usize) -> String {
    if n == 0 {
        return "none".into();
    }
    let (lo, hi) = wilson(k, n);
    format!(
        "{k} of {n} = {} (95%: {} to {})",
        pct(k as f64 / n as f64),
        pct(lo),
        pct(hi)
    )
}

/// What the operating figures need beyond the labels: how many transactions
/// the sampled wallets have, and how many of them the rules couldn't book.
pub struct Population {
    pub transactions: usize,
    pub uncovered: usize,
    pub wallets: usize,
}

/// Scores the verdicts against the labels and writes the report. Returns
/// the report and the bars set on the first half, one per answer the AI may
/// book alone (an answer missing: never safe to book alone).
pub fn score(
    labels: &BTreeMap<String, Label>,
    verdicts_path: &Path,
    seed: u64,
    population: Option<&Population>,
    selected: Option<&Path>,
) -> Result<(String, BTreeMap<String, u8>), String> {
    let v = verdicts(verdicts_path)?;
    let auto: BTreeSet<&str> = RULES
        .answers
        .iter()
        .filter(|a| a.auto)
        .map(|a| a.id.as_str())
        .collect();
    let blocks: BTreeSet<&str> = RULES
        .answers
        .iter()
        .filter(|a| a.books != "rule")
        .map(|a| a.id.as_str())
        .collect();
    let target = RULES
        .booking
        .min_precision_lower_bound
        .to_string()
        .parse::<f64>()
        .unwrap_or(0.9);
    let mut ids: Vec<&String> = labels.keys().filter(|id| v.contains_key(*id)).collect();
    let missing = labels.len() - ids.len();
    let cases = selected.map(selected_cases).transpose()?;
    let (half, split) = if let Some(c) = &cases {
        (wallet_split(&mut ids, c, seed)?, "wallet")
    } else {
        shuffle(&mut ids, seed);
        (ids.len() / 2, "case")
    };
    let (bar_half, report_half) = ids.split_at(half);
    let runs = v.values().map(|x| x.runs).max().unwrap_or(5);

    let right = |id: &str| v[id].answer == labels[id].answer;

    let mut r = String::new();
    let _ = writeln!(
        r,
        "# DualBook: the on-device AI against the blind holdout\n"
    );
    let _ = writeln!(
        r,
        "Scores measure agreement with the supplied labels. Record their provenance and review status separately.\n"
    );
    let _ = writeln!(
        r,
        "{} labelled cases with a verdict ({} labelled without one). Split by {split} with seed {seed}: {} set the bar, {} are reported. Target: the lower end of the 95% interval of precision at least {}.\n",
        ids.len(),
        missing,
        bar_half.len(),
        report_half.len(),
        pct(target)
    );

    // 1. A bar per answer the AI may book alone, from the first half: the
    // lowest agreement at which that answer's interval, counting every case
    // at or above it, stays above the target.
    let _ = writeln!(r, "## The bars (first half)\n");
    let mut bars: BTreeMap<String, u8> = BTreeMap::new();
    for a in &auto {
        let _ = writeln!(r, "{a}:");
        for k in (1..=runs).rev() {
            let said: Vec<&&String> = bar_half
                .iter()
                .filter(|id| v[id.as_str()].answer == *a && v[id.as_str()].agreement >= k)
                .collect();
            let ok = said.iter().filter(|id| right(id)).count();
            let (lo, _) = wilson(ok, said.len());
            let _ = writeln!(r, "- at {k} of {runs} or more: {}", rate(ok, said.len()));
            if !said.is_empty() && lo >= target {
                bars.insert(a.to_string(), k);
            }
        }
        let _ = writeln!(
            r,
            "\n{}\n",
            match bars.get(*a) {
                Some(k) => format!("Candidate threshold for {a} is {k} of {runs}."),
                None => format!("No candidate threshold for {a} met the target."),
            }
        );
    }
    if bars.is_empty() {
        let _ = writeln!(r, "No candidate threshold reached the target.\n");
    }
    // A candidate threshold is not a booking decision.
    let meets_bar = |id: &str| {
        let x = &v[id];
        bars.get(&x.answer).is_some_and(|k| x.agreement >= *k)
    };

    // 2. The second half, untouched by the choice.
    let _ = writeln!(r, "## Measured on the second half\n");
    let answered: Vec<&&String> = report_half
        .iter()
        .filter(|id| v[id.as_str()].answer != "unsure")
        .collect();
    let ok = answered.iter().filter(|id| right(id)).count();
    let _ = writeln!(
        r,
        "- Answered (not unsure or tied): {} of {}",
        answered.len(),
        report_half.len()
    );
    let _ = writeln!(
        r,
        "- Matched a reference label when answered: {}",
        rate(ok, answered.len())
    );
    if !bars.is_empty() {
        let booked: Vec<&&String> = report_half.iter().filter(|id| meets_bar(id)).collect();
        let ok = booked.iter().filter(|id| right(id)).count();
        let _ = writeln!(
            r,
            "- Met candidate agreement thresholds before settlement checks: {} of {} cases ({}), matched: {}",
            booked.len(),
            report_half.len(),
            pct(booked.len() as f64 / report_half.len().max(1) as f64),
            rate(ok, booked.len())
        );
        for (a, k) in &bars {
            let said: Vec<&&String> = report_half
                .iter()
                .filter(|id| v[id.as_str()].answer == *a && v[id.as_str()].agreement >= *k)
                .collect();
            let ok = said.iter().filter(|id| right(id)).count();
            let _ = writeln!(
                r,
                "  - {a} at {k} of {runs} or more: {}",
                rate(ok, said.len())
            );
        }
    }
    let eligible_count = cases.as_ref().map(|cases| {
        let booked: Vec<_> = report_half
            .iter()
            .filter(|id| eligible(&v[id.as_str()], &cases[id.as_str()]))
            .collect();
        let matches = booked.iter().filter(|id| right(id)).count();
        let _ = writeln!(r, "- Eligible under the configured model and settlement checks: {} of {}. Agreement with reference labels: {}", booked.len(), report_half.len(), rate(matches, booked.len()));
        booked.len()
    });
    if eligible_count.is_none() {
        let _ = writeln!(
            r,
            "- Booking eligibility unavailable. Supply --selected for a wallet split and settlement checks."
        );
    }
    let recognised = answered
        .iter()
        .filter(|id| right(id) && blocks.contains(labels[id.as_str()].answer.as_str()))
        .count();
    let _ = writeln!(
        r,
        "- Label matches requiring review because no booking rule applies: {recognised}"
    );
    let _ = writeln!(
        r,
        "\nThe rules alone book none of these cases (each is one they couldn't book), so the rules-only baseline answers 0 of {} and asks every one.\n",
        report_half.len()
    );

    // Per answer.
    let _ = writeln!(
        r,
        "| Answer | Precision (when the AI said it) | Recall (of the labelled) |"
    );
    let _ = writeln!(r, "|---|---|---|");
    let mut all: BTreeSet<&str> = report_half
        .iter()
        .map(|id| labels[id.as_str()].answer.as_str())
        .collect();
    all.extend(answered.iter().map(|id| v[id.as_str()].answer.as_str()));
    for a in all {
        let said: Vec<&&&String> = answered
            .iter()
            .filter(|id| v[id.as_str()].answer == a)
            .collect();
        let said_ok = said.iter().filter(|id| right(id)).count();
        let truth: Vec<&&String> = report_half
            .iter()
            .filter(|id| labels[id.as_str()].answer == a)
            .collect();
        let found = truth.iter().filter(|id| v[id.as_str()].answer == a).count();
        let _ = writeln!(
            r,
            "| {a} | {} | {} |",
            rate(said_ok, said.len()),
            rate(found, truth.len())
        );
    }

    // List disagreements separately for review.
    let disagreements: Vec<&&&String> = answered.iter().filter(|id| !right(id)).collect();
    if !disagreements.is_empty() {
        let _ = writeln!(
            r,
            "\nDisagreements with reference labels on the reporting split\n"
        );
        for id in disagreements {
            let x = &v[id.as_str()];
            let l = &labels[id.as_str()];
            let note = if l.note.is_empty() {
                String::new()
            } else {
                format!(" ({})", l.note)
            };
            let _ = writeln!(
                r,
                "- {id}: labelled {}{note}; the AI said {} ({} of {})",
                l.answer, x.answer, x.agreement, x.runs
            );
        }
    }

    // Operating figures, from the sampled wallets as a whole.
    if let (Some(p), Some(count)) = (population, eligible_count) {
        if p.transactions == 0 || p.uncovered > p.transactions {
            return Err(
                "Incomplete population data. Check the harvest books and wallet list.".into(),
            );
        }
        let booked_share = count as f64 / report_half.len().max(1) as f64;
        let t = p.transactions.max(1) as f64;
        let asked_rules = p.uncovered as f64;
        let asked_ai = p.uncovered as f64 * (1.0 - booked_share);
        let _ = writeln!(
            r,
            "\n## Estimated operating figures assuming a representative sample ({} wallets, {} transactions, {} the rules couldn't book)\n",
            p.wallets, p.transactions, p.uncovered
        );
        let _ = writeln!(
            r,
            "- Booked with no question: rules alone {}, rules and AI {}",
            pct(1.0 - asked_rules / t),
            pct(1.0 - asked_ai / t)
        );
        let _ = writeln!(
            r,
            "- Questions per 1,000 transactions: rules alone {:.0}, rules and AI {:.0}",
            asked_rules / t * 1000.0,
            asked_ai / t * 1000.0
        );
    }
    Ok((r, bars))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallet_split_and_production_checks_are_independent_of_threshold_fitting() {
        let mut cases = HashMap::new();
        for (id, wallet) in [("1", "A"), ("2", "a"), ("3", "B"), ("4", "C")] {
            let c: Case = serde_json::from_value(serde_json::json!({
                "wallet":wallet,"tx":id,"block":1,"time":1,"date":"","function":"","logs_from":[],"why":"",
                "legs":[{"token":"native","symbol":"ETH","amount":"-1","priced":true},
                    {"token":"token","symbol":"X","amount":"2","priced":true}]
            })).unwrap();
            cases.insert(id.to_owned(), c);
        }
        let mut ids: Vec<_> = cases.keys().collect();
        let split = wallet_split(&mut ids, &cases, 42).unwrap();
        assert_eq!(
            ids[..split].contains(&&"1".to_owned()),
            ids[..split].contains(&&"2".to_owned())
        );
        let mut v = Verdict {
            answer: "swap".into(),
            agreement: 5,
            runs: 5,
            model: RULES.tested_model("swap").unwrap().into(),
        };
        let mut case = cases["1"].clone();
        assert!(eligible(&v, &case));
        case.review_only = true;
        assert!(!eligible(&v, &case));
        case.review_only = false;
        case.legs[1].priced = false;
        assert!(!eligible(&v, &case));
        case.legs[1].priced = true;
        v.agreement = 4;
        assert!(!eligible(&v, &case));
        v.agreement = 5;
        v.model = "different".into();
        assert!(!eligible(&v, &case));
    }

    #[test]
    fn the_wilson_interval_and_the_split_are_stable() {
        let (lo, hi) = wilson(36, 38);
        assert!(
            (lo - 0.827).abs() < 0.01 && (hi - 0.986).abs() < 0.01,
            "{lo} {hi}"
        );
        assert_eq!(wilson(0, 0), (0.0, 0.0));
        let mut a: Vec<u32> = (0..10).collect();
        let mut b = a.clone();
        shuffle(&mut a, 7);
        shuffle(&mut b, 7);
        assert_eq!(a, b);
        assert_ne!(a, (0..10).collect::<Vec<_>>());
    }
}
