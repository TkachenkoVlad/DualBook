//! The stand-in engine: fixed sample figures for an illustrative company, in the
//! shape the real engine will return. Every figure here is made up, and the
//! screens label them as sample figures. The figures still add up (the
//! balance sheet balances, the equity statement rolls, the bridge ties), so
//! the screens are built against books that behave like real ones.

use chrono::{DateTime, NaiveDate, Utc};
use dualbook_types::*;

use crate::real::rules::RULES;
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};

use crate::Books;

const FUNCTIONAL: &str = "EUR";
const PRESENTATION: &str = "USD";
/// Sample USD-per-EUR rates: closing, the year's average, and the rate the
/// opening equity was translated at.
const CLOSING_RATE: &str = "1.16";
const AVERAGE_RATE: &str = "1.12";
const OPENING_RATE: &str = "1.04";
const CONTRIBUTIONS: &str = "31500";
const DISTRIBUTIONS: &str = "5500";
const QUESTION_ID: &str = "q-1";

fn d(text: &str) -> Decimal {
    text.parse().expect("sample figure")
}

fn date(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).expect("sample date")
}

fn units(text: &str, decimals: u8) -> Units {
    Units::parse(text, decimals).expect("sample units")
}

fn money(text: &str) -> Money {
    Money {
        amount: d(text),
        currency: FUNCTIONAL.into(),
    }
}

fn fingerprint(bytes: &[u8]) -> String {
    let hash = Sha256::digest(bytes);
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

fn sample_hash(label: &str) -> String {
    format!("0x{}", fingerprint(label.as_bytes()))
}

fn period() -> Period {
    Period {
        start: date(2026, 1, 1),
        end: date(2026, 12, 31),
    }
}

/// The stand-in's state: only what the user can change on the screens.
pub struct StandIn {
    last_sync: Option<DateTime<Utc>>,
    answer: Option<Booking>,
    lock: Option<LockState>,
}

impl Default for StandIn {
    fn default() -> Self {
        Self::new()
    }
}

impl StandIn {
    pub fn new() -> Self {
        Self {
            last_sync: None,
            answer: None,
            lock: None,
        }
    }

    fn is_locked(&self) -> bool {
        self.lock.is_some()
    }

    fn question(&self) -> Option<Question> {
        if self.answer.is_some() {
            return None;
        }
        Some(Question {
            id: QUESTION_ID.into(),
            tx: TxRef {
                chain: "ethereum".into(),
                hash: sample_hash("sample question 1"),
                block: 24_318_402,
                date: date(2026, 9, 8),
            },
            counterparty: "0x7a9e…c310, a contract that isn't mapped".into(),
            went_out: vec![Flow {
                token: "ETH".into(),
                contract: None,
                units: units("0.42", 18),
            }],
            came_back: vec![],
            function: "deposit(uint256 amount)".into(),
            kind: Some("vault_or_staking".into()),
            most_likely: Some("deposit".into()),
            agreement: Agreement { agreed: 3, runs: 5 },
            why_asked: "3 of 5 runs agreed. Protocol deposits require your review.".into(),
            allowed: crate::real::ai::choices(&RULES),
        })
    }

    fn ai_bookings() -> Vec<Booking> {
        let model = "Apple on-device model (stand-in)".to_string();
        let ai = |agreed| DecidedBy::Ai {
            agreement: Agreement { agreed, runs: 5 },
            model: model.clone(),
        };
        let reviewer = || DecidedBy::User {
            name: Some("Reviewer".into()),
            reason: None,
        };
        let tx = |label: &str, block, day| TxRef {
            chain: "ethereum".into(),
            hash: sample_hash(label),
            block,
            date: day,
        };
        vec![
            Booking {
                id: "b-1".into(),
                tx: tx("sample booking 1", 22_051_377, date(2026, 3, 14)),
                what_happened: "ETH deposited with a lending protocol".into(),
                booked_as: crate::real::ai::choice(&RULES, "deposit"),
                why: "The reviewer matched the ETH transfer to the protocol deposit.".into(),
                decided_by: reviewer(),
                amount: ByBasis { ifrs: money("18400"), us_gaap: money("19050") },
                open: false,
                in_suspense: None,
                by_hand: None,
            },
            Booking {
                id: "b-2".into(),
                tx: tx("sample booking 2", 22_401_960, date(2026, 5, 2)),
                what_happened: "USDT out, USDC in, through a router that isn't mapped".into(),
                booked_as: crate::real::ai::choice(&RULES, "swap"),
                why: "Both tokens have their own OKX price, and nothing was minted in the transaction".into(),
                decided_by: ai(5),
                amount: ByBasis { ifrs: money("3100"), us_gaap: money("3100") },
                open: false,
                in_suspense: None,
                by_hand: None,
            },
            Booking {
                id: "b-3".into(),
                tx: tx("sample booking 3", 22_930_114, date(2026, 7, 19)),
                what_happened: "wstETH from 0x9d04…, where the company holds a position".into(),
                booked_as: crate::real::ai::choice(&RULES, "yield"),
                why: "The company has a deposit in this contract".into(),
                decided_by: reviewer(),
                amount: ByBasis { ifrs: money("212"), us_gaap: money("212") },
                open: false,
                in_suspense: None,
                by_hand: None,
            },
        ]
    }

    fn check(&self, id: CheckId) -> Check {
        let (label, status) = match id {
            CheckId::PeriodEnded => (
                "The period is over and the books reach its end",
                CheckStatus::Pass,
            ),
            CheckId::WalletsComplete => (
                "Every wallet is read to the period end, and the last sync finished",
                CheckStatus::Pass,
            ),
            CheckId::SuspenseNil => ("Nothing left in suspense, on both bases", CheckStatus::Pass),
            CheckId::PricesComplete => ("Every price found", CheckStatus::Pass),
            CheckId::TokensTie => (
                "Every token ties to its on-chain balance",
                CheckStatus::Pass,
            ),
            CheckId::CurrencyRecorded => (
                "The books currency is recorded, with why",
                CheckStatus::Pass,
            ),
            CheckId::NoOpenItems => (
                "No open questions or events without a rule",
                if self.answer.is_some() {
                    CheckStatus::Pass
                } else {
                    CheckStatus::Fail {
                        detail: "1 open question".into(),
                        go_to: Some(Screen::AiDecisions),
                    }
                },
            ),
            CheckId::JournalsBalance => ("Each journal balances", CheckStatus::Pass),
            CheckId::IdsUnique => ("Each journal ID appears once", CheckStatus::Pass),
            CheckId::TotalsMatchTrialBalance => (
                "The ERP files add up to the trial balance and the statements, on both bases",
                CheckStatus::Pass,
            ),
        };
        Check {
            id,
            label: label.into(),
            status,
        }
    }
}

// ---------------------------------------------------------------------------
// Sample books, in the functional currency (EUR)
// ---------------------------------------------------------------------------

struct Figures {
    assets: Vec<(&'static str, &'static str, Decimal)>,
    liabilities: Vec<(&'static str, &'static str, Decimal)>,
    profit: Vec<(&'static str, &'static str, Decimal)>,
    opening_equity: Decimal,
}

fn figures(basis: Basis) -> Figures {
    let liabilities = vec![("aave_borrowing", "Aave borrowing (USDC)", d("6600"))];
    match basis {
        Basis::Ifrs => Figures {
            assets: vec![
                ("eth", "ETH", d("62400")),
                ("staked_eth", "stETH and wstETH", d("33100")),
                ("stablecoins", "USDC and USDT", d("11610")),
                ("aave_deposits", "Aave deposits (aTokens)", d("21000")),
            ],
            liabilities,
            profit: vec![
                (
                    "staking_interest",
                    "Staking rewards and interest income",
                    d("2150"),
                ),
                ("gain_disposal", "Gain on disposal", d("800")),
                (
                    "gain_distribution",
                    "Gain on distributions to the owner",
                    d("600"),
                ),
                ("impairment", "Impairment losses", d("-5900")),
                ("impairment_reversal", "Impairment reversals", d("900")),
                ("network_fees", "Network fees", d("-310")),
                (
                    "borrowing_remeasurement",
                    "Remeasurement of crypto borrowing",
                    d("180"),
                ),
                ("finance_cost", "Finance cost on Aave borrowing", d("-240")),
            ],
            opening_equity: d("97330"),
        },
        Basis::UsGaap => Figures {
            assets: vec![
                ("eth", "ETH", d("79300")),
                ("staked_eth", "stETH and wstETH", d("33100")),
                ("stablecoins", "USDC and USDT", d("12760")),
                ("aave_deposits", "Aave deposits (aTokens)", d("21000")),
            ],
            liabilities,
            profit: vec![
                (
                    "staking_interest",
                    "Staking rewards and interest income",
                    d("2150"),
                ),
                ("gain_disposal", "Gain on disposal", d("500")),
                (
                    "gain_distribution",
                    "Gain on distributions to the owner",
                    d("400"),
                ),
                ("fair_value", "Fair-value remeasurement", d("4450")),
                ("network_fees", "Network fees", d("-310")),
                (
                    "borrowing_remeasurement",
                    "Remeasurement of crypto borrowing",
                    d("180"),
                ),
                ("finance_cost", "Finance cost on Aave borrowing", d("-240")),
            ],
            opening_equity: d("106430"),
        },
    }
}

/// The bridge items, in EUR. IFRS equity plus these is US GAAP equity.
fn bridge_items() -> Vec<(&'static str, Decimal)> {
    vec![
        (
            "ETH at fair value under US GAAP, at cost under IFRS",
            d("16900"),
        ),
        (
            "USDC and USDT at fair value under US GAAP, at impaired cost under IFRS",
            d("1150"),
        ),
    ]
}

fn item(key: &str, label: &str, amount: Decimal) -> Line {
    Line {
        key: key.into(),
        label: label.into(),
        amount,
        kind: LineKind::Item,
    }
}

fn subtotal(key: &str, label: &str, amount: Decimal) -> Line {
    Line {
        key: key.into(),
        label: label.into(),
        amount,
        kind: LineKind::Subtotal,
    }
}

fn total(key: &str, label: &str, amount: Decimal) -> Line {
    Line {
        key: key.into(),
        label: label.into(),
        amount,
        kind: LineKind::Total,
    }
}

/// Rates for one view: balance sheet, profit or loss and owner flows, and
/// opening equity. All 1 in the functional currency.
struct Rates {
    closing: Decimal,
    average: Decimal,
    opening: Decimal,
}

impl Rates {
    fn for_view(presenting: Presenting) -> Self {
        match presenting {
            Presenting::Functional => Rates {
                closing: Decimal::ONE,
                average: Decimal::ONE,
                opening: Decimal::ONE,
            },
            Presenting::Presentation => Rates {
                closing: d(CLOSING_RATE),
                average: d(AVERAGE_RATE),
                opening: d(OPENING_RATE),
            },
        }
    }
}

fn at(amount: Decimal, rate: Decimal) -> Decimal {
    (amount * rate).round_dp(2)
}

fn build_statements(basis: Basis, presenting: Presenting) -> (Vec<Statement>, Decimal) {
    let f = figures(basis);
    let r = Rates::for_view(presenting);
    let year_end = "31 Dec 2026";

    // Balance sheet, at the closing rate.
    let mut bs = Vec::new();
    let mut total_assets = Decimal::ZERO;
    for (key, label, amount) in &f.assets {
        let a = at(*amount, r.closing);
        total_assets += a;
        bs.push(item(key, label, a));
    }
    bs.push(subtotal("total_assets", "Total assets", total_assets));
    let mut total_liabilities = Decimal::ZERO;
    for (key, label, amount) in &f.liabilities {
        let a = at(*amount, r.closing);
        total_liabilities += a;
        bs.push(item(key, label, a));
    }
    bs.push(subtotal(
        "total_liabilities",
        "Total liabilities",
        total_liabilities,
    ));
    let equity = total_assets - total_liabilities;
    bs.push(total("equity", "Equity", equity));

    // Profit or loss, at the average rate.
    let net_income_label = match basis {
        Basis::Ifrs => "Profit or loss for the year",
        Basis::UsGaap => "Net income",
    };
    let mut pl = Vec::new();
    let mut net_income = Decimal::ZERO;
    for (key, label, amount) in &f.profit {
        let a = at(*amount, r.average);
        net_income += a;
        pl.push(item(key, label, a));
    }
    pl.push(total("net_income", net_income_label, net_income));

    // Owner flows at the average rate, opening equity at its own rate; the
    // translation difference is what's left, and goes to OCI.
    let opening = at(f.opening_equity, r.opening);
    let contributions = at(d(CONTRIBUTIONS), r.average);
    let distributions = at(d(DISTRIBUTIONS), r.average);
    let translation = equity - (opening + contributions - distributions + net_income);

    let mut ci = vec![item("net_income", net_income_label, net_income)];
    if presenting == Presenting::Presentation {
        let label = match basis {
            Basis::Ifrs => "Translation difference (IAS 21.39)",
            Basis::UsGaap => "Translation difference (ASC 830-30)",
        };
        ci.push(item("translation", label, translation));
    }
    ci.push(total(
        "total_comprehensive_income",
        "Total comprehensive income",
        net_income + translation,
    ));

    let mut eq = vec![
        item("opening", "Equity at 1 Jan 2026", opening),
        item("contributions", "Owner contributions", contributions),
        item(
            "distributions",
            "Distributions to the owner",
            -distributions,
        ),
        item("net_income", net_income_label, net_income),
    ];
    if presenting == Presenting::Presentation {
        eq.push(item(
            "translation",
            "Other comprehensive income: translation",
            translation,
        ));
    }
    eq.push(total("closing", &format!("Equity at {year_end}"), equity));

    let statements = vec![
        Statement {
            key: "balance_sheet".into(),
            title: format!("Balance sheet at {year_end}"),
            lines: bs,
        },
        Statement {
            key: "profit_or_loss".into(),
            title: "Profit or loss, 2026".into(),
            lines: pl,
        },
        Statement {
            key: "comprehensive_income".into(),
            title: "Comprehensive income, 2026".into(),
            lines: ci,
        },
        Statement {
            key: "changes_in_equity".into(),
            title: "Changes in equity, 2026".into(),
            lines: eq,
        },
    ];
    (statements, equity)
}

pub(crate) fn roll_forward() -> Vec<RollForwardRow> {
    let row =
        |token: &str, decimals, opening, inflows, outflows, computed, closing| RollForwardRow {
            token: token.into(),
            contract: None,
            opening: units(opening, decimals),
            inflows: units(inflows, decimals),
            outflows: units(outflows, decimals),
            computed: units(computed, decimals),
            closing: units(closing, decimals),
            on_chain: units(closing, decimals),
            tie: Tie::Ties,
            rate_check: None,
            note: None,
        };
    vec![
        row("ETH", 18, "12.4", "30.1", "18.75", "0", "23.75"),
        row("stETH", 18, "10", "0", "0", "0.31", "10.31"),
        row("wstETH", 18, "0", "0.18", "0", "0", "0.18"),
        row("USDC", 6, "4000", "21500", "18200", "0", "7300"),
        row("USDT", 6, "2000", "9000", "3500", "0", "7500"),
        row(
            "aEthWETH (Aave deposit)",
            18,
            "0",
            "6.248",
            "0",
            "0.041",
            "6.289",
        ),
        row("Aave USDC debt", 6, "0", "7600", "0", "56.2", "7656.2"),
    ]
}

fn judgments() -> Vec<Judgment> {
    let j = |title: &str, text: &str, reference: &str| Judgment {
        title: title.into(),
        text: text.into(),
        alternative: "Sample figures: the alternative is shown with the real books.".into(),
        reference: reference.into(),
        effect: JudgmentEffect::NotComputed {
            reason: "Sample figures".into(),
        },
    };
    vec![
        j(
            "Owner assumption",
            "Crypto from outside addresses is an owner contribution at fair value; crypto sent to them is a distribution to the owner at fair value.",
            "Rules row 20; IFRIC 17 and ASC 845 by analogy",
        ),
        j(
            "OKX as the market",
            "The company is assumed to have access to OKX, used as its market rather than its main DEX.",
            "IFRS 13.17 and 13.19",
        ),
        j(
            "The EUR pairs",
            "Prices come from the thinner EUR pairs rather than ETH-USDT, the market with the most activity.",
            "IFRS 13.16 and 13.17",
        ),
        j(
            "Distributions at fair value",
            "Carrying amount is the alternative; for stETH and wstETH under US GAAP it would book no gain.",
            "IFRIC 17.11 and 17.14; ASC 845-10-30-1 by analogy",
        ),
        j(
            "ASU 2023-08 early adopted",
            "Applied from 1 Jan 2023. The company held no crypto before 21 Nov 2023, so no transition is booked.",
            "ASC 350-60-65-1",
        ),
    ]
}

// ---------------------------------------------------------------------------
// The Books interface
// ---------------------------------------------------------------------------

impl Books for StandIn {
    fn setup_view(&self) -> SetupView {
        SetupView {
            sample: Part::ALL.to_vec(),
            company: Company {
                name: "Demo company".into(),
                functional_currency: FUNCTIONAL.into(),
                presentation_currency: PRESENTATION.into(),
                cutoff_time_zone: "UTC".into(),
                asu_2023_08_from: Some(date(2023, 1, 1)),
                basis: Basis::Ifrs,
                functional_reason: "Revenue, costs and funding are in euros.".into(),
                corrected_from: None,
                decided_by: None,
            },
            period: period(),
            wallets: vec![
                Wallet {
                    address: "0x3f5c00000000000000000000000000000000a91e".into(),
                    kind: WalletKind::Ordinary,
                    label: "Main wallet".into(),
                },
                Wallet {
                    address: "0x8b21000000000000000000000000000000004cd0".into(),
                    kind: WalletKind::Safe,
                    label: "Treasury Safe".into(),
                },
            ],
            sources: Sources {
                history: Source {
                    name: "Etherscan API V2".into(),
                    key: KeyState::Saved,
                    connection: Connection::Connected,
                },
                archive: Source {
                    name: "dRPC public node".into(),
                    key: KeyState::NotNeeded,
                    connection: Connection::Connected,
                },
                prices: "OKX one-minute candles; ECB rates".into(),
            },
            sync: SyncStatus {
                last_sync: self.last_sync,
                to_block: None,
                transactions: 4_120,
                prices: 9_870,
                evidence_records: 14_532,
                running: None,
                failed: None,
            },
            choices: CompanyChoices {
                functional_currencies: vec![FUNCTIONAL.into()],
                presentation_currencies: vec![PRESENTATION.into()],
                time_zones: vec!["UTC".into()],
            },
            user_name: Some("Reviewer".into()),
            locked: self.is_locked().then(|| "2026 is locked.".to_string()),
        }
    }

    fn sync(&mut self) -> Result<SetupView, UserError> {
        self.last_sync = Some(Utc::now());
        Ok(self.setup_view())
    }

    fn add_wallet(&mut self, _wallet: NewWallet) -> Result<SetupView, UserError> {
        Err(UserError::new(
            "The stand-in engine has fixed sample wallets; open real books to add one.",
        ))
    }

    fn remove_wallet(&mut self, _address: String) -> Result<SetupView, UserError> {
        Err(UserError::new(
            "The stand-in engine has fixed sample wallets; open real books to remove one.",
        ))
    }

    fn set_etherscan_key(&mut self, _key: String) -> Result<SetupView, UserError> {
        Err(UserError::new(
            "The stand-in engine fetches nothing; open real books to use a key.",
        ))
    }

    fn set_company(&mut self, _edit: CompanyEdit) -> Result<SetupView, UserError> {
        Err(UserError::new(
            "Settings are read-only on the stand-in engine; open real books to change them.",
        ))
    }

    fn set_user_name(&mut self, _name: String) -> Result<SetupView, UserError> {
        Err(UserError::new(
            "Settings are read-only on the stand-in engine; open real books to change them.",
        ))
    }

    fn adjust(&mut self, _input: AdjustmentInput) -> Result<CloseView, UserError> {
        Err(UserError::new(
            "The stand-in engine's sample figures take no adjustment; open real books.",
        ))
    }

    fn journal_by_hand(&mut self, _input: HandJournalInput) -> Result<AiView, UserError> {
        Err(UserError::new(
            "The stand-in engine's sample figures take no journal by hand; open real books.",
        ))
    }

    fn ai_view(&self) -> AiView {
        let mut booked = Self::ai_bookings();
        if let Some(answer) = &self.answer {
            booked.push(answer.clone());
        }
        AiView {
            bar: "Only eligible swaps can post automatically.".into(),
            model: Some("Apple on-device model (stand-in)".into()),
            status: "These sample decisions illustrate how suggestions are reviewed. No model is running.".into(),
            questions: self.question().into_iter().collect(),
            booked,
            hand_accounts: Vec::new(),
        }
    }

    fn answer(&mut self, answer: Answer) -> Result<AiView, UserError> {
        if self.is_locked() {
            return Err(UserError::new("2026 is locked, so answers can't change."));
        }
        let Some(question) = self.question() else {
            return Err(UserError::new("That question is already answered."));
        };
        if answer.question != question.id {
            return Err(UserError::new("There's no open question with that ID."));
        }
        if !question.allowed.iter().any(|c| c.id == answer.booked_as) {
            return Err(UserError::new("That type isn't one this question allows."));
        }
        let reason = answer
            .reason
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty());
        let likely = question.most_likely.clone().unwrap_or_default();
        if answer.booked_as != likely && reason.is_none() {
            return Err(UserError::new(format!(
                "Write a reason: your answer differs from the most likely type ({}).",
                crate::real::ai::choice(&RULES, &likely).label
            )));
        }
        self.answer = Some(Booking {
            id: "b-4".into(),
            tx: question.tx,
            what_happened: "0.42 ETH to 0x7a9e…c310, nothing came back".into(),
            booked_as: crate::real::ai::choice(&RULES, &answer.booked_as),
            why: reason
                .clone()
                .unwrap_or_else(|| "Your answer: the most likely type".into()),
            decided_by: DecidedBy::User { reason, name: None },
            amount: ByBasis {
                ifrs: money("1103"),
                us_gaap: money("1402"),
            },
            open: false,
            in_suspense: None,
            by_hand: None,
        });
        Ok(self.ai_view())
    }

    fn reports_view(&self, request: ReportsRequest) -> Result<ReportsView, UserError> {
        let (statements, _) = build_statements(request.basis, request.presenting);
        let rates = Rates::for_view(request.presenting);
        let (_, ifrs_equity) = build_statements(Basis::Ifrs, request.presenting);
        let (_, us_equity) = build_statements(Basis::UsGaap, request.presenting);
        let bridge = Bridge {
            ifrs_equity,
            items: bridge_items()
                .into_iter()
                .map(|(label, amount)| BridgeItem {
                    label: label.into(),
                    amount: at(amount, rates.closing),
                    driver: Some("Measurement policy".into()),
                })
                .collect(),
            us_gaap_equity: us_equity,
        };
        Ok(ReportsView {
            basis: request.basis,
            currency: match request.presenting {
                Presenting::Functional => FUNCTIONAL.into(),
                Presenting::Presentation => PRESENTATION.into(),
            },
            period: period(),
            basis_note: match request.basis {
                Basis::Ifrs => "IFRS: IAS 38, cost model with impairment".into(),
                Basis::UsGaap => {
                    "US GAAP: ASC 350-60 at fair value through net income; stETH and wstETH under ASC 350-30".into()
                }
            },
            rates_note: match request.presenting {
                Presenting::Functional => None,
                Presenting::Presentation => Some(format!(
                    "Translated from EUR at sample rates in USD per EUR: closing {CLOSING_RATE}, average {AVERAGE_RATE}, opening equity {OPENING_RATE}"
                )),
            },
            statements,
            bridge,
            roll_forward_range: RollForwardRange {
                from: period().start,
                to: period().end,
                to_block: None,
                period_over: true,
            },
            roll_forward: roll_forward(),
            scam_list: ScamList {
                tokens: 14,
                note: "Units only, no value; listed, never blocks the close".into(),
                items: Vec::new(),
            },
            judgments: judgments(),
            open_items: self.question().map(|q| OpenItem {
                date: q.tx.date,
                tx: Some(q.tx),
                what: "0.42 ETH sent to an unmapped contract".into(),
                why: q.why_asked,
            }).into_iter().collect(),
            price_check: None,
            trial_balance: None,
            notes: Vec::new(),
        })
    }

    fn close_view(&self) -> CloseView {
        let checks = [
            CheckId::PeriodEnded,
            CheckId::WalletsComplete,
            CheckId::PricesComplete,
            CheckId::TokensTie,
            CheckId::CurrencyRecorded,
            CheckId::NoOpenItems,
            CheckId::SuspenseNil,
            CheckId::JournalsBalance,
            CheckId::IdsUnique,
            CheckId::TotalsMatchTrialBalance,
        ]
        .into_iter()
        .map(|id| self.check(id))
        .collect();
        CloseView {
            period: period(),
            checks,
            lock: self.lock.clone().unwrap_or(LockState::Open),
            reviews: Vec::new(),
        }
    }

    fn review(&mut self, _by: String) -> Result<CloseView, UserError> {
        Err(UserError::new(
            "The stand-in engine's sample close pack can't be reviewed: sync real books first.",
        ))
    }

    fn lock(&mut self, sign: LockSign) -> Result<CloseView, UserError> {
        if sign.locked_by.trim().is_empty() {
            return Err(UserError::new(
                "Type your name: the lock is recorded under it.",
            ));
        }
        if self.is_locked() {
            return Err(UserError::new("2026 is already locked."));
        }
        let close = self.close_view();
        let failing: Vec<&str> = close
            .checks
            .iter()
            .filter(|c| c.status != CheckStatus::Pass)
            .map(|c| c.label.as_str())
            .collect();
        if !failing.is_empty() {
            return Err(UserError::new(format!(
                "2026 can't lock while a check fails: {}.",
                failing.join("; ")
            )));
        }

        // The manifest fingerprint covers every view the lock freezes.
        let mut manifest = Vec::new();
        let ai = self.ai_view();
        manifest.extend(serde_json::to_vec(&ai).expect("views serialise"));
        for basis in [Basis::Ifrs, Basis::UsGaap] {
            for presenting in [Presenting::Functional, Presenting::Presentation] {
                let view = self.reports_view(ReportsRequest { basis, presenting })?;
                manifest.extend(serde_json::to_vec(&view).expect("views serialise"));
            }
        }
        let journals = serde_json::to_vec(&ai.booked).expect("views serialise");
        let count = |user: bool| {
            ai.booked
                .iter()
                .filter(|b| matches!(b.decided_by, DecidedBy::User { .. }) == user)
                .count() as u32
        };

        self.lock = Some(LockState::Locked(Box::new(LockedPeriod {
            at: Utc::now(),
            manifest_fingerprint: fingerprint(&manifest),
            journal_file: None,
            control: ControlRecord {
                journals: ByBasis {
                    ifrs: 206,
                    us_gaap: 206,
                },
                lines: ByBasis {
                    ifrs: 618,
                    us_gaap: 650,
                },
                debits: ByBasis {
                    ifrs: money("486220.40"),
                    us_gaap: money("503918.75"),
                },
                numbers: ByBasis {
                    ifrs: "2026/000001 to 2026/000206".into(),
                    us_gaap: "2026/000001 to 2026/000206".into(),
                },
                journals_fingerprint: ByBasis {
                    ifrs: fingerprint(&journals),
                    us_gaap: fingerprint(&journals),
                },
            },
            close_pack: ClosePack {
                ai_decisions: count(false),
                your_answers: count(true),
                changes: 0,
                dust_transfers: 3,
                hand_journals: 0,
            },
            still_matches: None,
            locked_by: sign.locked_by.trim().to_string(),
            reviewed: if sign.reviewed_alone {
                "The owner reviewed the close pack alone".into()
            } else {
                sign.reviewed_by
                    .map(|r| format!("Close pack reviewed by {r}"))
                    .unwrap_or_default()
            },
            evidence_record: None,
            adjustments: Vec::new(),
            accounts: Vec::new(),
            locked_movements: None,
        })));
        Ok(self.close_view())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEWS: [(Basis, Presenting); 4] = [
        (Basis::Ifrs, Presenting::Functional),
        (Basis::Ifrs, Presenting::Presentation),
        (Basis::UsGaap, Presenting::Functional),
        (Basis::UsGaap, Presenting::Presentation),
    ];

    fn amount(view: &ReportsView, statement: &str, line: &str) -> Decimal {
        view.statement(statement)
            .and_then(|s| s.line(line))
            .unwrap_or_else(|| panic!("{statement}.{line} missing"))
            .amount
    }

    fn sum_items(view: &ReportsView, statement: &str) -> Decimal {
        view.statement(statement)
            .unwrap()
            .lines
            .iter()
            .filter(|l| l.kind == LineKind::Item)
            .map(|l| l.amount)
            .sum()
    }

    #[test]
    fn statements_add_up_in_every_view() {
        let books = StandIn::new();
        for (basis, presenting) in VIEWS {
            let v = books
                .reports_view(ReportsRequest { basis, presenting })
                .unwrap();
            let equity = amount(&v, "balance_sheet", "equity");
            assert_eq!(
                amount(&v, "balance_sheet", "total_assets")
                    - amount(&v, "balance_sheet", "total_liabilities"),
                equity,
                "{basis:?} {presenting:?}: balance sheet"
            );
            assert_eq!(
                sum_items(&v, "profit_or_loss"),
                amount(&v, "profit_or_loss", "net_income")
            );
            assert_eq!(
                sum_items(&v, "comprehensive_income"),
                amount(&v, "comprehensive_income", "total_comprehensive_income")
            );
            assert_eq!(
                sum_items(&v, "changes_in_equity"),
                equity,
                "{basis:?} {presenting:?}: equity roll"
            );
            assert_eq!(amount(&v, "changes_in_equity", "closing"), equity);
        }
    }

    #[test]
    fn functional_currency_has_no_translation_difference() {
        let books = StandIn::new();
        for basis in [Basis::Ifrs, Basis::UsGaap] {
            let v = books
                .reports_view(ReportsRequest {
                    basis,
                    presenting: Presenting::Functional,
                })
                .unwrap();
            assert!(
                v.statement("comprehensive_income")
                    .unwrap()
                    .line("translation")
                    .is_none()
            );
            assert_eq!(v.currency, "EUR");
        }
    }

    #[test]
    fn bridge_ties_to_both_bases() {
        let books = StandIn::new();
        for (basis, presenting) in VIEWS {
            let v = books
                .reports_view(ReportsRequest { basis, presenting })
                .unwrap();
            let ifrs = books
                .reports_view(ReportsRequest {
                    basis: Basis::Ifrs,
                    presenting,
                })
                .unwrap();
            let us = books
                .reports_view(ReportsRequest {
                    basis: Basis::UsGaap,
                    presenting,
                })
                .unwrap();
            let b = &v.bridge;
            assert_eq!(b.ifrs_equity, amount(&ifrs, "balance_sheet", "equity"));
            assert_eq!(b.us_gaap_equity, amount(&us, "balance_sheet", "equity"));
            let items: Decimal = b.items.iter().map(|i| i.amount).sum();
            assert_eq!(
                b.ifrs_equity + items,
                b.us_gaap_equity,
                "{presenting:?}: bridge"
            );
        }
    }

    #[test]
    fn roll_forward_rows_add_up_and_tie() {
        let n = |u: &Units| u.raw.parse::<i128>().unwrap();
        for row in roll_forward() {
            assert_eq!(
                n(&row.opening) + n(&row.inflows) - n(&row.outflows) + n(&row.computed),
                n(&row.closing),
                "{}",
                row.token
            );
            if row.tie == Tie::Ties {
                assert_eq!(row.closing, row.on_chain, "{}", row.token);
            }
        }
    }

    #[test]
    fn demo_settings_and_decisions_match_the_visible_controls() {
        let books = StandIn::new();
        let setup = books.setup_view();
        assert!(
            setup
                .choices
                .functional_currencies
                .contains(&setup.company.functional_currency)
        );
        assert!(
            setup
                .choices
                .presentation_currencies
                .contains(&setup.company.presentation_currency)
        );
        assert!(
            setup
                .choices
                .time_zones
                .contains(&setup.company.cutoff_time_zone)
        );
        for booking in books.ai_view().booked {
            if let DecidedBy::Ai { agreement, .. } = booking.decided_by {
                assert_eq!(booking.booked_as.id, "swap");
                assert_eq!(agreement.agreed, agreement.runs);
            }
        }
    }

    #[test]
    fn sample_open_items_follow_the_question_and_close_status() {
        let mut books = StandIn::new();
        let request = ReportsRequest {
            basis: Basis::Ifrs,
            presenting: Presenting::Functional,
        };
        let open = books.reports_view(request).unwrap().open_items;
        assert_eq!(open.len(), 1);
        let q = books.ai_view().questions.remove(0);
        assert_eq!(open[0].tx.as_ref(), Some(&q.tx));
        assert!(!books.close_view().all_pass());
        books
            .answer(Answer {
                question: q.id,
                booked_as: "deposit".into(),
                reason: None,
            })
            .unwrap();
        assert!(books.reports_view(request).unwrap().open_items.is_empty());
        assert!(books.close_view().all_pass());
    }

    #[test]
    fn the_lock_waits_for_the_open_question() {
        let mut books = StandIn::new();
        assert!(!books.close_view().all_pass());
        assert!(
            books
                .lock(LockSign {
                    locked_by: "Sample".into(),
                    reviewed_by: None,
                    reviewed_alone: true
                })
                .is_err()
        );

        let differs = Answer {
            question: QUESTION_ID.into(),
            booked_as: "withdrawal".into(),
            reason: None,
        };
        assert!(
            books
                .answer(differs)
                .unwrap_err()
                .message
                .contains("Write a reason")
        );

        let blank = Answer {
            question: QUESTION_ID.into(),
            booked_as: "withdrawal".into(),
            reason: Some("  ".into()),
        };
        assert!(books.answer(blank).is_err());

        let ai = books
            .answer(Answer {
                question: QUESTION_ID.into(),
                booked_as: "deposit".into(),
                reason: None,
            })
            .unwrap();
        assert!(ai.questions.is_empty());
        assert_eq!(ai.booked.len(), 4);
        assert!(books.close_view().all_pass());

        let sign = LockSign {
            locked_by: "Sample".into(),
            reviewed_by: None,
            reviewed_alone: true,
        };
        let close = books.lock(sign.clone()).unwrap();
        let wire = serde_json::to_value(&close.lock).unwrap();
        assert_eq!(wire["state"], "locked");
        assert_eq!(wire["close_pack"]["ai_decisions"], 1);
        assert_eq!(
            serde_json::from_value::<LockState>(wire).unwrap(),
            close.lock
        );
        let LockState::Locked(period) = close.lock else {
            panic!("not locked");
        };
        let LockedPeriod {
            manifest_fingerprint,
            close_pack,
            journal_file,
            ..
        } = *period;
        assert_eq!(manifest_fingerprint.len(), 64);
        assert_eq!(close_pack.ai_decisions, 1);
        assert_eq!(close_pack.your_answers, 3);
        assert_eq!(journal_file, None, "the stand-in writes no journal file");

        assert!(books.lock(sign).is_err(), "a second lock is refused");
        let late = Answer {
            question: QUESTION_ID.into(),
            booked_as: "deposit".into(),
            reason: None,
        };
        assert!(
            books.answer(late).is_err(),
            "answers are refused after the lock"
        );
    }

    #[test]
    fn a_different_answer_with_a_reason_is_kept() {
        let mut books = StandIn::new();
        let answer = Answer {
            question: QUESTION_ID.into(),
            booked_as: "withdrawal".into(),
            reason: Some("Return of an earlier deposit".into()),
        };
        let ai = books.answer(answer).unwrap();
        let mine = ai.booked.last().unwrap();
        assert_eq!(mine.booked_as.id, "withdrawal");
        assert_eq!(
            mine.decided_by,
            DecidedBy::User {
                reason: Some("Return of an earlier deposit".into()),
                name: None,
            }
        );
    }
}
