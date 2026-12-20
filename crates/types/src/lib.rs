//! The screen data agreement.
//!
//! Each screen of the app shows exactly one of the views below, and the engine
//! (the real one, or the stand-in with sample figures) is the only thing that
//! fills them. The screens never compute an amount: they format and display.
//! Because the engine and the screens compile against this one crate, a screen
//! can't read a figure the engine names differently.
//!
//! - Setup: [`SetupView`]
//! - AI decisions: [`AiView`], answered with [`Answer`]
//! - Reports: [`ReportsView`], asked for with [`ReportsRequest`]
//! - Close: [`CloseView`]

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

mod units;
pub use units::Units;

// ---------------------------------------------------------------------------
// Shared pieces
// ---------------------------------------------------------------------------

/// The four screens of the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Screen {
    Setup,
    AiDecisions,
    Reports,
    Close,
}

/// The two accounting bases.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    #[default]
    Ifrs,
    UsGaap,
}

/// Which currency the reports are shown in: the functional currency the books
/// are kept in, or the presentation currency they are translated into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Presenting {
    Functional,
    Presentation,
}

/// One value per basis.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByBasis<T> {
    pub ifrs: T,
    pub us_gaap: T,
}

impl<T> ByBasis<T> {
    pub fn get(&self, basis: Basis) -> &T {
        match basis {
            Basis::Ifrs => &self.ifrs,
            Basis::UsGaap => &self.us_gaap,
        }
    }
}

/// An exact amount of money in one currency (an ISO code such as "EUR").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Money {
    pub amount: Decimal,
    pub currency: String,
}

/// A part of the books. The setup view lists the parts still on sample
/// figures, so the screens can say so and sample figures are never mistaken
/// for real books. Each part switches to real data in its own milestone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Setup,
    RollForward,
    Statements,
    Bridge,
    Judgments,
    AiDecisions,
    Close,
}

impl Part {
    pub const ALL: [Part; 7] = [
        Part::Setup,
        Part::RollForward,
        Part::Statements,
        Part::Bridge,
        Part::Judgments,
        Part::AiDecisions,
        Part::Close,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Part::Setup => "setup",
            Part::RollForward => "the roll-forward",
            Part::Statements => "the statements",
            Part::Bridge => "the bridge",
            Part::Judgments => "the judgments",
            Part::AiDecisions => "the AI decisions",
            Part::Close => "the close",
        }
    }
}

/// The open period, both dates included.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Period {
    pub start: NaiveDate,
    pub end: NaiveDate,
}

/// A transaction on a chain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxRef {
    pub chain: String,
    pub hash: String,
    pub block: u64,
    pub date: NaiveDate,
}

/// A refusal the user can act on, such as "write a reason first".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserError {
    pub message: String,
}

impl UserError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for UserError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for UserError {}

// ---------------------------------------------------------------------------
// Setup screen
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupView {
    /// The parts still on sample figures; empty when everything is real.
    pub sample: Vec<Part>,
    pub company: Company,
    pub period: Period,
    pub wallets: Vec<Wallet>,
    pub sources: Sources,
    pub sync: SyncStatus,
    /// What the company settings can be changed to.
    #[serde(default)]
    pub choices: CompanyChoices,
    /// The name decisions are recorded under (answers, wallets, settings,
    /// adjustments), as typed on the Setup screen.
    #[serde(default)]
    pub user_name: Option<String>,
    /// Set once a period is locked: why nothing that feeds the books can
    /// change any more.
    #[serde(default)]
    pub locked: Option<String>,
}

/// The values the Setup screen offers for the company settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanyChoices {
    /// Currencies the statements can also be shown in: the functional
    /// currency itself, then those with an ECB reference rate.
    pub presentation_currencies: Vec<String>,
    /// IANA time zone names, UTC first.
    pub time_zones: Vec<String>,
    /// Currencies the books can be kept in: those the price list covers.
    pub functional_currencies: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Company {
    pub name: String,
    /// ISO code of the currency the books are kept in, such as "EUR".
    pub functional_currency: String,
    /// ISO code of the currency the statements are also presented in.
    pub presentation_currency: String,
    /// IANA name of the cut-off time zone, such as "UTC".
    pub cutoff_time_zone: String,
    /// The date ASU 2023-08 applies from, when it is early-adopted.
    pub asu_2023_08_from: Option<NaiveDate>,
    /// The basis the company reports under, which the screens show. Both
    /// bases are always kept; the Close screen, the bridge and the exported
    /// report show both. Books saved before this setting existed are IFRS.
    #[serde(default)]
    pub basis: Basis,
    /// Why the books are kept in the functional currency: what the company
    /// earns, spends and is funded in (IAS 21.9-12, ASC 830-10-55-3 to 55-5).
    /// Empty in books set up before it was asked.
    #[serde(default)]
    pub functional_reason: String,
    /// The currency the books were first kept in, when that was an error
    /// and every year was restated (IAS 8.42; ASC 250-10-45-23).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corrected_from: Option<String>,
    /// Who saved these settings, as typed on the Setup screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
}

/// The company settings the user can change on the Setup screen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanyEdit {
    pub name: String,
    pub basis: Basis,
    pub functional_currency: String,
    pub presentation_currency: String,
    pub cutoff_time_zone: String,
    /// Why the books are kept in the functional currency; needed when it
    /// changes.
    #[serde(default)]
    pub functional_reason: String,
    /// Which change a new books currency is; needed when it changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency_change: Option<CurrencyChange>,
}

/// Why the books currency changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurrencyChange {
    /// The first choice was an error: every year is restated (IAS 8.42;
    /// ASC 250-10-45-23).
    WrongFromStart,
    /// The facts changed on a date: applies from then on (IAS 21.35-37;
    /// ASC 830-10-45-7, 45-9 and 45-10), which the Lite version can't book.
    FactsChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WalletKind {
    Ordinary,
    Safe,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wallet {
    pub address: String,
    pub kind: WalletKind,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sources {
    /// Where the wallets' history comes from (Etherscan).
    pub history: Source,
    /// Where balances and contract state at past blocks come from.
    pub archive: Source,
    /// Where prices come from, in words, such as "OKX one-minute candles".
    pub prices: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    /// In words, such as "Etherscan API V2".
    pub name: String,
    pub key: KeyState,
    pub connection: Connection,
}

/// Whether a source's key is saved. The key itself never reaches a screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyState {
    NotNeeded,
    Saved,
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Connection {
    NotSet,
    Connected,
    Failing { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStatus {
    pub last_sync: Option<DateTime<Utc>>,
    /// The block the books are synced to.
    pub to_block: Option<u64>,
    pub transactions: u64,
    pub prices: u64,
    pub evidence_records: u64,
    /// Set while a sync runs.
    pub running: Option<SyncProgress>,
    /// Why the last sync stopped, if it failed.
    pub failed: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncProgress {
    pub step: String,
    pub done: u64,
    pub total: u64,
    /// While a source asks the sync to slow down: what it waits for.
    #[serde(default)]
    pub waiting: Option<String>,
}

/// A wallet to add on the setup screen. The engine checks the address and
/// finds out itself whether it is an ordinary address or a Safe.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewWallet {
    pub address: String,
    pub label: String,
}

// ---------------------------------------------------------------------------
// AI decisions screen
// ---------------------------------------------------------------------------

/// One answer a case can be given, from the rules' answer list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub meaning: String,
    /// Whether the rules book it; otherwise the case is recognised but the
    /// close waits for it.
    pub booked: bool,
}

/// How many of the sampled runs gave the same answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agreement {
    pub agreed: u8,
    pub runs: u8,
}

/// A token movement in a transaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flow {
    pub token: String,
    /// The token's contract; none for ETH itself.
    pub contract: Option<String>,
    pub units: Units,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiView {
    /// When the AI books without asking, in one sentence.
    pub bar: String,
    /// The model the verdicts came from, when any have.
    pub model: Option<String>,
    /// One sentence on where the AI stands, such as how many cases wait for
    /// a sync to be classified.
    pub status: String,
    /// Cases neither the rules nor the AI could settle, asked once.
    pub questions: Vec<Question>,
    /// What the AI booked, plus the user's answers.
    pub booked: Vec<Booking>,
    /// The accounts a journal by hand can post to: profit or loss and
    /// equity, not a token's account or suspense.
    #[serde(default)]
    pub hand_accounts: Vec<AccountCode>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub tx: TxRef,
    /// The contract called, in words.
    pub counterparty: String,
    /// The function called, as decoded.
    pub function: String,
    pub went_out: Vec<Flow>,
    pub came_back: Vec<Flow>,
    /// What kind of protocol the model read from the names.
    pub kind: Option<String>,
    /// The answer the AI gave, when it gave one.
    pub most_likely: Option<String>,
    pub agreement: Agreement,
    /// Why it is asked: below the bar, a code check failed, or no rule yet.
    pub why_asked: String,
    pub allowed: Vec<Choice>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum DecidedBy {
    Ai {
        agreement: Agreement,
        model: String,
    },
    User {
        reason: Option<String>,
        /// Who answered, by name, when one was recorded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Booking {
    pub id: String,
    pub tx: TxRef,
    pub what_happened: String,
    pub booked_as: Choice,
    pub why: String,
    pub decided_by: DecidedBy,
    /// In the functional currency.
    pub amount: ByBasis<Money>,
    /// Answered, but the books can't take the answer: held in suspense, an
    /// open item the close waits for, as the close calls it.
    #[serde(default)]
    pub open: bool,
    /// Answered with no rule in the Lite version: what the transaction
    /// leaves in suspense on each basis (debit positive), which a journal by
    /// hand must take. None for anything else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_suspense: Option<ByBasis<Money>>,
    /// The owner's journal by hand for it, once one is entered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_hand: Option<HandJournal>,
}

/// A journal by hand before the lock, for a transaction answered with no
/// rule in the Lite version, such as a liquidity-pool move. The tokens it moved are booked from the chain; these lines
/// say where what they leave in suspense goes, on each basis, so they must
/// come to that amount. Every line empty on both bases takes the journal
/// out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandJournalInput {
    /// The transaction's hash.
    pub tx: String,
    pub reason: String,
    pub lines: ByBasis<Vec<AdjustmentLine>>,
}

/// A journal by hand as the screens and the close pack show it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandJournal {
    pub reason: String,
    /// The name on Setup when it was entered.
    pub by: String,
    pub at: DateTime<Utc>,
    pub lines: ByBasis<Vec<AdjustmentLine>>,
    /// In the books: false when the transaction, drawn up again, leaves a
    /// different amount in suspense than the lines take on a basis, so it
    /// is open again until the journal is entered again.
    pub in_force: bool,
}

/// The user's answer to a question. A reason is needed when the answer
/// differs from the most likely type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub question: String,
    /// The answer's id from the rules' list.
    pub booked_as: String,
    pub reason: Option<String>,
}

// ---------------------------------------------------------------------------
// Reports screen
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportsRequest {
    pub basis: Basis,
    pub presenting: Presenting,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportsView {
    pub basis: Basis,
    /// ISO code every amount in this view is in.
    pub currency: String,
    pub period: Period,
    /// One line on the measurement model, such as "IAS 38, cost model".
    pub basis_note: String,
    /// The rates used, when translated into the presentation currency.
    pub rates_note: Option<String>,
    pub statements: Vec<Statement>,
    /// Always IFRS equity to US GAAP equity, whichever basis is chosen.
    pub bridge: Bridge,
    /// What the roll-forward covers: the whole period once it is over, or
    /// from its start to the last synced block while it is still open.
    pub roll_forward_range: RollForwardRange,
    pub roll_forward: Vec<RollForwardRow>,
    pub scam_list: ScamList,
    pub judgments: Vec<Judgment>,
    /// What the close waits for: transactions no rule could book yet (held
    /// in suspense, they wait for the AI or a question), missing prices, and
    /// period-end prices where OKX and Chainlink disagree.
    pub open_items: Vec<OpenItem>,
    /// The Chainlink cross-check of reporting-date prices, in one sentence,
    /// such as "14 period-end prices at 3 reporting dates, all within 2%".
    #[serde(default)]
    pub price_check: Option<String>,
    /// The trial balance at the date the books are drawn up to, in the
    /// chart of accounts' codes, in the functional currency.
    #[serde(default)]
    pub trial_balance: Option<TrialBalance>,
    /// The notes on this basis, in the functional currency.
    #[serde(default)]
    pub notes: Vec<Note>,
}

/// One note to the statements: text and tables.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub key: String,
    pub title: String,
    /// The standard it answers, such as "IAS 38.118".
    pub reference: String,
    pub currency: String,
    pub text: Vec<String>,
    pub tables: Vec<NoteTable>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteTable {
    pub caption: Option<String>,
    /// The header of each column after the row label's.
    pub columns: Vec<String>,
    pub rows: Vec<NoteRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteRow {
    pub label: String,
    pub cells: Vec<NoteCell>,
    pub kind: LineKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum NoteCell {
    Empty,
    Money(Decimal),
    Text(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialBalance {
    pub currency: String,
    pub as_of: NaiveDate,
    pub rows: Vec<TrialBalanceRow>,
    pub debit: Decimal,
    pub credit: Decimal,
}

/// One account's balance: a debit or a credit, the other zero.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialBalanceRow {
    pub code: String,
    pub name: String,
    pub debit: Decimal,
    pub credit: Decimal,
}

/// A transaction the books hold in suspense, a price that is missing, or a
/// period-end price that failed the Chainlink cross-check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenItem {
    pub date: NaiveDate,
    pub tx: Option<TxRef>,
    /// What moved, in words, such as "out 2 WETH; in 1.98 fvWETH".
    pub what: String,
    /// Why no rule booked it.
    pub why: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    Item,
    Subtotal,
    Total,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    /// A stable name for the line, for tests and links.
    pub key: String,
    pub label: String,
    pub amount: Decimal,
    pub kind: LineKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Statement {
    pub key: String,
    pub title: String,
    pub lines: Vec<Line>,
}

impl Statement {
    pub fn line(&self, key: &str) -> Option<&Line> {
        self.lines.iter().find(|l| l.key == key)
    }
}

impl ReportsView {
    pub fn statement(&self, key: &str) -> Option<&Statement> {
        self.statements.iter().find(|s| s.key == key)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeItem {
    pub label: String,
    pub amount: Decimal,
    /// What drives it: "Standard" when any policy set would give it, or the
    /// policy election it comes from, such as "Policy election".
    pub driver: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bridge {
    pub ifrs_equity: Decimal,
    pub items: Vec<BridgeItem>,
    pub us_gaap_equity: Decimal,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollForwardRange {
    pub from: NaiveDate,
    pub to: NaiveDate,
    /// The block the closing balances are read at; `None` before a sync.
    pub to_block: Option<u64>,
    /// Whether the period is over, so `to` is its end.
    pub period_over: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Tie {
    Ties,
    /// On-chain minus the books' closing units.
    Differs {
        by: Units,
    },
    /// The chain's balance couldn't be read (a token whose `balanceOf`
    /// reverts or returns nonsense).
    Unreadable,
}

/// One token's units for the period, tied to its on-chain balance at the
/// period-end block (or the last synced block while the period is open).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollForwardRow {
    pub token: String,
    /// The token's contract, or `None` for ETH.
    pub contract: Option<String>,
    pub opening: Units,
    pub inflows: Units,
    pub outflows: Units,
    /// Changes with no transaction: rebases and interest.
    pub computed: Units,
    pub closing: Units,
    pub on_chain: Units,
    pub tie: Tie,
    /// For rebasing and interest-bearing tokens: each day's computed change
    /// checked against the protocol's own rate, so a missed transfer can't be
    /// booked as income or expense.
    pub rate_check: Option<RateCheck>,
    /// Why this row needs attention, if it does.
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateCheck {
    pub days: u32,
    pub failed: u32,
    /// The largest difference on a failed day, in the token's units.
    pub largest_gap: Units,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScamList {
    pub tokens: u32,
    pub note: String,
    pub items: Vec<ScamItem>,
}

/// An unsolicited token with no price: kept in units only, never valued.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScamItem {
    /// The name the token gives itself, which may imitate a real one.
    pub token: String,
    pub contract: String,
    /// The units its transfer events add up to. Scam tokens often emit
    /// transfers that move nothing, so this can even be negative.
    pub units: Units,
    /// What the token's own contract reports, if it answers.
    pub on_chain: Option<Units>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Judgment {
    pub title: String,
    /// The policy applied.
    pub text: String,
    /// What a different policy would do.
    pub alternative: String,
    pub reference: String,
    pub effect: JudgmentEffect,
}

/// The alternative's effect on the period's profit, per basis.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JudgmentEffect {
    /// The books run again under the alternative: its profit minus this one's.
    Computed { ifrs: Decimal, us_gaap: Decimal },
    /// Why there is no figure.
    NotComputed { reason: String },
}

// ---------------------------------------------------------------------------
// Close screen
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckId {
    /// The period is over and the books are drawn up to its end.
    PeriodEnded,
    /// Every wallet in the books is read to the period-end block, and no
    /// sync is running or has failed.
    WalletsComplete,
    PricesComplete,
    TokensTie,
    /// The books currency is recorded with why (IAS 21.9-12; ASC
    /// 830-10-55-3 to 55-5): no year is locked without it.
    CurrencyRecorded,
    NoOpenItems,
    JournalsBalance,
    IdsUnique,
    TotalsMatchTrialBalance,
    /// Nothing is left in suspense (1900) on either basis.
    SuspenseNil,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Fail {
        detail: String,
        go_to: Option<Screen>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub id: CheckId,
    pub label: String,
    pub status: CheckStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlRecord {
    /// Journals and lines in the journal file, per basis.
    pub journals: ByBasis<u32>,
    pub lines: ByBasis<u32>,
    /// Total debits, which equal total credits, per basis.
    pub debits: ByBasis<Money>,
    /// The first and last gap-free numbers, per basis.
    pub numbers: ByBasis<String>,
    /// SHA-256 of each journal file.
    pub journals_fingerprint: ByBasis<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosePack {
    pub ai_decisions: u32,
    pub your_answers: u32,
    pub changes: u32,
    pub dust_transfers: u32,
    /// Answered transactions with no Lite rule, booked by the owner's
    /// journal by hand.
    #[serde(default)]
    pub hand_journals: u32,
}

/// Who locks the period and who reviewed the close pack first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockSign {
    /// The person locking, by name.
    pub locked_by: String,
    /// The person who reviewed the close pack (every AI decision and every
    /// answer) before the lock: someone other than the one locking.
    #[serde(default)]
    pub reviewed_by: Option<String>,
    /// A one-person company: the owner, locking, reviewed the close pack.
    #[serde(default)]
    pub reviewed_alone: bool,
}

/// One line of an adjustment journal, in the chart's codes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdjustmentLine {
    pub code: String,
    pub debit: Decimal,
    pub credit: Decimal,
}

/// An adjustment journal after the lock: an audit adjustment or an
/// adjusting event (IAS 10.8-9, ASC 855-10-25-1) found once the period's
/// journals are frozen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdjustmentInput {
    /// The basis it applies to; none for both.
    pub basis: Option<Basis>,
    pub date: NaiveDate,
    pub reason: String,
    pub lines: Vec<AdjustmentLine>,
}

/// A posted adjustment, as the Close screen lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adjustment {
    /// Its number on each basis it applies to, numbered on from the lock.
    pub numbers: Vec<String>,
    pub date: NaiveDate,
    pub reason: String,
    pub by: String,
    pub at: DateTime<Utc>,
    pub lines: Vec<AdjustmentLine>,
    pub currency: String,
}

/// An account an adjustment can post to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountCode {
    pub code: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LockState {
    Open,
    Locked(Box<LockedPeriod>),
    /// A lock record that can't be read: the period counts as locked.
    Unreadable {
        detail: String,
    },
}

/// Only a locked period needs the full control record and adjustment history.
/// The internally tagged LockState keeps these fields flat in the JSON view.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedPeriod {
    pub at: DateTime<Utc>,
    pub manifest_fingerprint: String,
    /// Where the journal file was written; none from the stand-in.
    pub journal_file: Option<String>,
    pub control: ControlRecord,
    pub close_pack: ClosePack,
    /// Whether the books, drawn up again now, still give the locked
    /// journals (none from the stand-in).
    #[serde(default)]
    pub still_matches: Option<bool>,
    /// Who locked, and who reviewed the close pack.
    #[serde(default)]
    pub locked_by: String,
    #[serde(default)]
    pub reviewed: String,
    /// The lock's own record in the evidence file: its number and
    /// fingerprint, for the auditor to check the file against
    /// (`dualbook verify --expect <seq>:<fingerprint>`).
    #[serde(default)]
    pub evidence_record: Option<(i64, String)>,
    /// Adjustments posted after the lock, oldest first.
    #[serde(default)]
    pub adjustments: Vec<Adjustment>,
    /// The accounts an adjustment can post to.
    #[serde(default)]
    pub accounts: Vec<AccountCode>,
    /// The locked journals summed by account, per basis: printed when
    /// the books drawn up now no longer give them.
    #[serde(default)]
    pub locked_movements: Option<ByBasis<Vec<TrialBalanceRow>>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseView {
    pub period: Period,
    pub checks: Vec<Check>,
    pub lock: LockState,
    /// The reviewers' marks on the close pack before the lock, oldest first.
    #[serde(default)]
    pub reviews: Vec<PackReview>,
}

/// A reviewer's mark on the close pack, left under their own name before
/// the lock.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackReview {
    pub by: String,
    pub at: DateTime<Utc>,
    /// Whether it is of the close pack as it stands now: a review of an
    /// earlier pack doesn't count for the lock.
    pub current: bool,
}

impl CloseView {
    pub fn all_pass(&self) -> bool {
        self.checks.iter().all(|c| c.status == CheckStatus::Pass)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tagged_enums_round_trip_through_json() {
        let s = CheckStatus::Fail {
            detail: "1 open question".into(),
            go_to: Some(Screen::AiDecisions),
        };
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(
            json,
            r#"{"status":"fail","detail":"1 open question","go_to":"ai_decisions"}"#
        );
        assert_eq!(serde_json::from_str::<CheckStatus>(&json).unwrap(), s);
    }

    #[test]
    fn money_keeps_exact_decimals_as_text() {
        let m = Money {
            amount: "1234.56".parse().unwrap(),
            currency: "EUR".into(),
        };
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(json, r#"{"amount":"1234.56","currency":"EUR"}"#);
    }
}

/// The Etherscan page for a transaction ("tx") or a token contract ("token"),
/// built only from a checked hash (0x and 64 hex digits) or address (0x and 40
/// hex digits); anything else gives no URL.
pub fn etherscan_url(kind: &str, id: &str) -> Option<String> {
    let hex = |s: &str, n: usize| {
        s.len() == n + 2 && s.starts_with("0x") && s[2..].chars().all(|c| c.is_ascii_hexdigit())
    };
    let id = id.to_ascii_lowercase();
    match kind {
        "tx" if hex(&id, 64) => Some(format!("https://etherscan.io/tx/{id}")),
        "token" if hex(&id, 40) => Some(format!("https://etherscan.io/token/{id}")),
        _ => None,
    }
}

#[cfg(test)]
mod etherscan_tests {
    use super::etherscan_url;

    #[test]
    fn only_a_checked_hash_or_address_makes_a_url() {
        let tx = format!("0x{}", "a".repeat(64));
        assert_eq!(
            etherscan_url("tx", &tx),
            Some(format!("https://etherscan.io/tx/{tx}"))
        );
        assert_eq!(etherscan_url("tx", "0x12"), None);
        assert_eq!(
            etherscan_url("tx", &format!("0x{}?x=1", "a".repeat(60))),
            None
        );
        let a = format!("0x{}", "B".repeat(40));
        assert_eq!(
            etherscan_url("token", &a),
            Some(format!("https://etherscan.io/token/0x{}", "b".repeat(40)))
        );
        assert_eq!(etherscan_url("address", &a), None);
    }
}
