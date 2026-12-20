//! The rules files shipped with the app: the Ethereum token list (which
//! contracts are priced and how, which rebase or accrue interest, each one's
//! class on each basis, the Aave pool), the policy file (measurement
//! parameters and the judgment register) and the AI's answer list. The rules
//! version is the files' fingerprint.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::Deserialize;

const ETHEREUM: &str = include_str!("../../../../rules/ethereum.toml");
const POLICY: &str = include_str!("../../../../rules/policy.toml");
const AI: &str = include_str!("../../../../rules/ai.toml");
const ACCOUNTS: &str = include_str!("../../../../rules/accounts.toml");

pub const NATIVE: &str = "native";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Price {
    Okx,
    LookThrough,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Behaviour {
    Plain,
    Weth,
    Steth,
    AaveSupply,
    AaveDebt,
}

impl Behaviour {
    /// Whether the balance changes with no transaction, so the importer books
    /// a computed daily change.
    pub fn computed(self) -> bool {
        matches!(
            self,
            Behaviour::Steth | Behaviour::AaveSupply | Behaviour::AaveDebt
        )
    }
}

/// A token's class under IFRS.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IfrsClass {
    Ias38,
    Borrowing,
}

/// A token's class under US GAAP.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum UsClass {
    #[serde(rename = "350-60")]
    FairValue,
    #[serde(rename = "350-30")]
    Cost,
    #[serde(rename = "receivable")]
    Receivable,
    #[serde(rename = "borrowing")]
    Borrowing,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TokenRule {
    pub address: String,
    pub symbol: String,
    pub decimals: u8,
    pub price: Price,
    pub pair: Option<String>,
    /// A second OKX pair that converts `pair`'s quote currency into euros.
    pub via: Option<String>,
    pub underlying: Option<String>,
    /// For look-through: a call returning underlying units per token.
    pub rate: Option<String>,
    /// For tokens with their own market: 1 is the most liquid.
    pub liquidity: Option<u8>,
    /// For tokens with their own market: the Chainlink USD feed that
    /// cross-checks the OKX price at reporting dates.
    pub chainlink: Option<String>,
    /// A second Chainlink feed multiplied with `chainlink` to reach USD
    /// (WBTC: WBTC / BTC times BTC / USD).
    pub chainlink_via: Option<String>,
    /// For a token no OKX market trades, priced at the market of the asset it
    /// claims (WBTC and cbBTC at Bitcoin's): that asset's
    /// name. The price is then Level 2, a quoted price for a similar asset,
    /// and the Chainlink check at reporting dates also tests the peg.
    pub market_of: Option<String>,
    /// Markets for books kept in another currency than EUR (whose market is
    /// `pair` and `via` on OKX), by currency code.
    #[serde(default)]
    pub markets: BTreeMap<String, MarketRule>,
    /// The pool it belongs to, when not its own.
    pub pool: Option<String>,
    /// A look-through token the swap rule still accepts (a plain wrapper).
    #[serde(default)]
    pub swap_rule: bool,
    /// A stablecoin (USDC, USDT): its own balance-sheet line.
    #[serde(default)]
    pub stablecoin: bool,
    /// Wrapping `underlying` into it, or back, keeps control (call 2).
    #[serde(default)]
    pub keeps_control: bool,
    pub behaviour: Behaviour,
    pub ifrs: IfrsClass,
    pub us_gaap: UsClass,
    pub effective_from: NaiveDate,
    pub source: String,
}

/// A token's market in one books currency: the legs whose prices multiply
/// into the price, each "exchange:PAIR", or "1/exchange:PAIR" to divide.
#[derive(Clone, Debug, Deserialize)]
pub struct MarketRule {
    pub legs: Vec<String>,
    /// Set when the price is never Level 1 in this currency, with the reason
    /// (stETH in dollars: its only market is on an exchange the company
    /// doesn't trade dollars on).
    pub level_2: Option<String>,
}

/// One price in a market path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leg {
    /// "okx", "coinbase" or "bitstamp".
    pub exchange: String,
    pub pair: String,
    /// Divide by this leg's price instead of multiplying.
    pub inverse: bool,
}

impl Leg {
    pub fn parse(s: &str) -> Option<Leg> {
        let (inverse, rest) = match s.strip_prefix("1/") {
            Some(r) => (true, r),
            None => (false, s),
        };
        let (exchange, pair) = rest.split_once(':')?;
        Some(Leg {
            exchange: exchange.to_string(),
            pair: pair.to_string(),
            inverse,
        })
    }

    /// The exchange's name as written: "OKX", "Coinbase".
    pub fn venue(&self) -> &str {
        match self.exchange.as_str() {
            "okx" => "OKX",
            "coinbase" => "Coinbase",
            "bitstamp" => "Bitstamp",
            other => other,
        }
    }

    /// Both sides are dollars or dollar stablecoins (USDT-USD, USDT-USDC).
    pub fn is_dollar_pair(&self) -> bool {
        let dollars = ["USD", "USDT", "USDC"];
        self.pair
            .split_once('-')
            .is_some_and(|(a, b)| dollars.contains(&a) && dollars.contains(&b))
    }
}

/// The legs in words: "OKX STETH-USDT × USDT-EUR", "OKX STETH-USDT ×
/// Coinbase USDT-USD", "Coinbase USDT-USD ÷ USDT-USDC".
pub fn legs_text(legs: &[Leg]) -> String {
    let mut out = String::new();
    let mut last = "";
    for (i, l) in legs.iter().enumerate() {
        if i > 0 {
            out.push_str(if l.inverse { " ÷ " } else { " × " });
        }
        if l.exchange != last {
            out.push_str(l.venue());
            out.push(' ');
        }
        out.push_str(&l.pair);
        last = &l.exchange;
    }
    out
}

impl TokenRule {
    /// The legs of this token's own market in the books currency, and the
    /// reason it is never Level 1 there, if any. `None` when the price list
    /// has no market for it in that currency.
    pub fn legs(&self, currency: &str) -> Option<(Vec<Leg>, Option<String>)> {
        if self.price != Price::Okx {
            return None;
        }
        if currency == "EUR" {
            let mut legs = vec![Leg {
                exchange: "okx".into(),
                pair: self.pair.clone()?,
                inverse: false,
            }];
            if let Some(v) = &self.via {
                legs.push(Leg {
                    exchange: "okx".into(),
                    pair: v.clone(),
                    inverse: false,
                });
            }
            return Some((legs, None));
        }
        let m = self.markets.get(currency)?;
        let legs: Option<Vec<Leg>> = m.legs.iter().map(|l| Leg::parse(l)).collect();
        Some((legs?, m.level_2.clone()))
    }

    /// The pool key: the token's own address, or the pool it is named into.
    pub fn pool_key(&self) -> &str {
        self.pool.as_deref().unwrap_or(&self.address)
    }

    pub fn is_liability(&self) -> bool {
        self.ifrs == IfrsClass::Borrowing
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Protocols {
    pub morpho_blue: String,
    pub aave_v3_pool: String,
}

/// Chainlink feeds for the reporting-date cross-check.
#[derive(Clone, Debug, Deserialize)]
pub struct Chainlink {
    pub crypto_max_age_hours: u16,
    pub fx_max_age_hours: u16,
    pub eur_usd: String,
    pub source: String,
}

#[derive(Clone, Debug, Deserialize)]
struct EthereumFile {
    protocols: Protocols,
    chainlink: Chainlink,
    token: Vec<TokenRule>,
    #[serde(default)]
    emptied: Vec<EmptiedRule>,
}

/// A receipt token with no price whose emptying may leave the books short
/// of the chain's nil without blocking the close (rules/ethereum.toml).
#[derive(Clone, Debug, Deserialize)]
pub struct EmptiedRule {
    pub contract: String,
    pub symbol: String,
    /// The token its shortfall is valued at.
    pub underlying: String,
    pub valued_as: String,
    pub reason: String,
    pub source: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Measurement {
    pub effective_from: NaiveDate,
    /// OKX's taker fee, per trade.
    pub disposal_cost: Decimal,
    pub disposal_cost_source: String,
    /// Coinbase's taker fee, per trade, for books priced from Coinbase.
    pub coinbase_disposal_cost: Decimal,
    /// Coinbase's fee between dollars and dollar stablecoins.
    pub coinbase_dollar_pair_cost: Decimal,
    pub coinbase_disposal_cost_source: String,
    /// Bitstamp's taker fees: on stablecoin pairs (USDC-USD), and standard.
    pub bitstamp_stablecoin_cost: Decimal,
    pub bitstamp_disposal_cost: Decimal,
    pub bitstamp_cost_source: String,
    pub dust_threshold: Decimal,
    pub stale_after_minutes: u32,
    /// The largest gap between OKX and Chainlink at a reporting date, as a
    /// share of the Chainlink value, before the close is blocked.
    pub cross_check_tolerance: Decimal,
}

#[derive(Clone, Debug, Deserialize)]
pub struct JudgmentRule {
    pub id: String,
    pub title: String,
    pub policy: String,
    pub alternative: String,
    pub reference: String,
    pub effect: String,
    pub effect_note: Option<String>,
    /// "both", "ifrs" or "us_gaap": the basis it belongs to.
    #[serde(default = "both")]
    pub basis: String,
    /// "policy" (an accounting policy) or "judgment".
    #[serde(default = "judgment")]
    pub kind: String,
    /// Token addresses or behaviours (such as "aave-debt"): it matters in a
    /// period only if one of them is held or moves. Empty: always.
    #[serde(default)]
    pub needs: Vec<String>,
    /// The books currency it applies to (its text names that currency's
    /// markets); empty: every currency. "{currency}" in its texts is the
    /// books currency.
    pub currency: Option<String>,
}

impl JudgmentRule {
    pub fn applies_to_currency(&self, books: &str) -> bool {
        self.currency.as_deref().is_none_or(|c| c == books)
    }

    /// A text of this judgment with the books currency filled in.
    pub fn say(&self, text: &str, books: &str) -> String {
        text.replace("{currency}", books)
    }
}

fn both() -> String {
    "both".into()
}

fn judgment() -> String {
    "judgment".into()
}

/// One answer the on-device AI may give (and the holdout's answer sheet).
#[derive(Clone, Debug, Deserialize)]
pub struct AnswerRule {
    pub id: String,
    pub label: String,
    pub meaning: String,
    /// "rule": an event type the rules already have; "blocks": recognised,
    /// but the close waits for it.
    pub books: String,
    /// Whether the AI may book it with no question, once confident and the
    /// code check passes.
    pub auto: bool,
    pub check: String,
    /// Runs that must agree for the AI to book this answer alone, set from
    /// the blind holdout; none: the default in `[booking]`.
    #[serde(default)]
    pub min_agreement: Option<u8>,
    /// The model the bar was measured on, as the helper names it (the macOS
    /// build included): an answer from any other model is asked.
    #[serde(default)]
    pub tested_model: Option<String>,
}

/// The model's standing instructions and sampling.
#[derive(Clone, Debug, Deserialize)]
pub struct PromptRule {
    pub runs: u8,
    pub temperature: f64,
    pub instructions: String,
}

/// A kind of protocol the model can name.
#[derive(Clone, Debug, Deserialize)]
pub struct KindRule {
    pub id: String,
    pub meaning: String,
}

/// One row of the map from kind and what moved to an answer.
#[derive(Clone, Debug, Deserialize)]
pub struct MapRule {
    pub kind: String,
    pub when: String,
    pub answer: String,
    /// When given, the row fits only if the function the wallet called
    /// starts with one of these names.
    #[serde(default)]
    pub function: Vec<String>,
}

/// The conditions a map row can test, read from what moved.
pub const MAP_CONDITIONS: [&str; 10] = [
    "any",
    "debt_up",
    "debt_down",
    "gave_only",
    "got_only",
    "gave_and_got",
    "minted",
    "burned",
    "gave_and_minted",
    "got_and_burned",
];

/// When an AI answer may be booked without asking.
#[derive(Clone, Debug, Deserialize)]
pub struct BookingRule {
    /// Runs that must agree on the kind; above the runs, nothing is booked
    /// automatically.
    pub min_agreement: u8,
    /// The most a withdrawal may bring back beyond the deposit, as a share.
    pub max_withdrawal_gain: rust_decimal::Decimal,
    /// The precision the bar must keep, at the lower end of its interval.
    pub min_precision_lower_bound: rust_decimal::Decimal,
}

#[derive(Clone, Debug, Deserialize)]
struct AiFile {
    prompt: PromptRule,
    booking: BookingRule,
    kind: Vec<KindRule>,
    map: Vec<MapRule>,
    answer: Vec<AnswerRule>,
}

#[derive(Clone, Debug, Deserialize)]
struct PolicyFile {
    measurement: Measurement,
    judgment: Vec<JudgmentRule>,
}

#[derive(Debug)]
pub struct Rules {
    pub protocols: Protocols,
    pub chainlink: Chainlink,
    tokens: HashMap<String, TokenRule>,
    pub measurement: Measurement,
    pub judgments: Vec<JudgmentRule>,
    /// What the AI may answer, in the order shown to people.
    pub answers: Vec<AnswerRule>,
    pub prompt: PromptRule,
    pub kinds: Vec<KindRule>,
    pub map: Vec<MapRule>,
    pub booking: BookingRule,
    /// The chart of accounts (rules/accounts.toml).
    pub accounts: Vec<AccountRule>,
    /// Receipt tokens whose emptying may leave the books short (listed only).
    pub emptied: Vec<EmptiedRule>,
    pub fingerprint: String,
}

/// One account in the chart: the engine's account kind, its code and name.
#[derive(Clone, Debug, Deserialize)]
pub struct AccountRule {
    pub key: String,
    pub code: String,
    pub name: String,
}

#[derive(Deserialize)]
struct AccountsFile {
    account: Vec<AccountRule>,
}

pub static RULES: LazyLock<Rules> = LazyLock::new(|| Rules::parse(ETHEREUM, POLICY, AI, ACCOUNTS));

impl Rules {
    /// Runs that must agree for the AI to book `answer` alone: above the
    /// runs, never.
    pub fn bar(&self, answer: &str) -> u8 {
        self.answers
            .iter()
            .find(|a| a.id == answer)
            .filter(|a| a.auto)
            .map_or(u8::MAX, |a| {
                a.min_agreement.unwrap_or(self.booking.min_agreement)
            })
    }

    /// The model `answer`'s bar was measured on.
    pub fn tested_model(&self, answer: &str) -> Option<&str> {
        self.answers
            .iter()
            .find(|a| a.id == answer)
            .and_then(|a| a.tested_model.as_deref())
    }

    /// The bar for an answer from `model`: never, unless it is the model
    /// the bar was measured on.
    pub fn bar_for(&self, answer: &str, model: &str) -> u8 {
        if self.tested_model(answer) == Some(model) {
            self.bar(answer)
        } else {
            u8::MAX
        }
    }

    fn parse(ethereum: &str, policy: &str, ai: &str, accounts: &str) -> Self {
        let file: EthereumFile = toml::from_str(ethereum).expect("rules/ethereum.toml must parse");
        let policy_file: PolicyFile = toml::from_str(policy).expect("rules/policy.toml must parse");
        let ai_file: AiFile = toml::from_str(ai).expect("rules/ai.toml must parse");
        let accounts_file: AccountsFile =
            toml::from_str(accounts).expect("rules/accounts.toml must parse");
        let tokens = file
            .token
            .into_iter()
            .map(|t| (t.address.to_ascii_lowercase(), t))
            .collect();
        let mut all = Vec::with_capacity(ethereum.len() + policy.len() + ai.len());
        all.extend_from_slice(ethereum.as_bytes());
        all.extend_from_slice(policy.as_bytes());
        all.extend_from_slice(ai.as_bytes());
        all.extend_from_slice(accounts.as_bytes());
        Self {
            protocols: file.protocols,
            chainlink: file.chainlink,
            tokens,
            measurement: policy_file.measurement,
            judgments: policy_file.judgment,
            answers: ai_file.answer,
            prompt: ai_file.prompt,
            kinds: ai_file.kind,
            map: ai_file.map,
            booking: ai_file.booking,
            accounts: accounts_file.account,
            emptied: file
                .emptied
                .into_iter()
                .map(|mut e| {
                    e.contract = e.contract.to_ascii_lowercase();
                    e.underlying = e.underlying.to_ascii_lowercase();
                    e
                })
                .collect(),
            fingerprint: dualbook_evidence::sha256_hex(&all),
        }
    }

    /// The trades needed to turn a pool's tokens into euros: one for a token
    /// with its own EUR pair, two for one priced through a second pair; a
    /// look-through token counts its underlying's.
    pub fn disposal_trades(&self, pool: &str) -> u32 {
        self.disposal_legs(pool).len().max(1) as u32
    }

    /// The trades that turn a pool's token into the books currency, in the
    /// books currency in force: its own market's legs.
    pub fn disposal_legs(&self, pool: &str) -> Vec<Leg> {
        let books = super::currency::books();
        let mut t = self.token(pool);
        for _ in 0..4 {
            match t {
                Some(r) if r.price == Price::LookThrough => {
                    t = r.underlying.as_deref().and_then(|u| self.token(u));
                }
                Some(r) => return r.legs(&books).map(|(l, _)| l).unwrap_or_default(),
                None => return Vec::new(),
            }
        }
        Vec::new()
    }

    /// The fee for one trade on `leg`'s market.
    pub fn trade_fee(&self, leg: &Leg) -> Decimal {
        match leg.exchange.as_str() {
            "coinbase" if leg.is_dollar_pair() => self.measurement.coinbase_dollar_pair_cost,
            "coinbase" => self.measurement.coinbase_disposal_cost,
            "bitstamp" if leg.is_dollar_pair() => self.measurement.bitstamp_stablecoin_cost,
            "bitstamp" => self.measurement.bitstamp_disposal_cost,
            _ => self.measurement.disposal_cost,
        }
    }

    /// The share of fair value left after the costs of disposal (IAS 36.6):
    /// one exchange fee per trade.
    pub fn disposal_share(&self, pool: &str) -> Decimal {
        let legs = self.disposal_legs(pool);
        if legs.is_empty() {
            return Decimal::ONE - self.measurement.disposal_cost;
        }
        legs.iter().fold(Decimal::ONE, |acc, l| {
            acc * (Decimal::ONE - self.trade_fee(l))
        })
    }

    /// The listed emptied receipt token at a contract, if it is listed.
    pub fn emptied(&self, contract: &str) -> Option<&EmptiedRule> {
        self.emptied.iter().find(|e| e.contract == contract)
    }

    /// The rule for a contract address (lower case), or for "native" (ETH).
    pub fn token(&self, address: &str) -> Option<&TokenRule> {
        self.tokens.get(address)
    }

    pub fn tokens(&self) -> impl Iterator<Item = &TokenRule> {
        self.tokens.values()
    }

    pub fn eth(&self) -> &TokenRule {
        self.token(NATIVE).expect("ETH is in the rules")
    }

    pub fn weth(&self) -> Option<&TokenRule> {
        self.tokens
            .values()
            .find(|t| t.behaviour == Behaviour::Weth)
    }

    /// Whether `a` → `b` wraps a token into a wrapper that keeps control, or
    /// unwraps it (call 2), so US GAAP carries the amount over.
    pub fn keeps_control(&self, a: &str, b: &str) -> bool {
        let wraps = |inner: &str, outer: &str| {
            self.token(outer).is_some_and(|t| {
                t.keeps_control
                    && t.underlying
                        .as_deref()
                        .and_then(|u| self.token(u))
                        .is_some_and(|u| u.pool_key() == inner)
            })
        };
        wraps(a, b) || wraps(b, a)
    }

    /// The Aave aToken and debt token whose reserve is `underlying`.
    pub fn aave_tokens_of(&self, underlying: &str) -> (Option<&TokenRule>, Option<&TokenRule>) {
        let find = |b: Behaviour| {
            self.tokens
                .values()
                .find(|t| t.behaviour == b && t.underlying.as_deref() == Some(underlying))
        };
        (find(Behaviour::AaveSupply), find(Behaviour::AaveDebt))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Swaps book alone when all 5 runs agree; every
    /// other answer is still asked.
    #[test]
    fn only_swaps_book_without_asking() {
        let r = &*RULES;
        assert_eq!(r.prompt.runs, 5);
        assert_eq!(r.bar("swap"), 5);
        for a in r.answers.iter().filter(|a| a.id != "swap") {
            assert!(r.bar(&a.id) > r.prompt.runs, "{} books alone", a.id);
        }
    }

    /// The bar holds only for the model build
    /// it was measured on.
    #[test]
    fn the_swap_bar_holds_only_for_the_model_it_was_measured_on() {
        let r = &*RULES;
        let tested = r
            .tested_model("swap")
            .expect("the swap bar names its model");
        assert!(tested.contains("Build 26B131"), "{tested}");
        assert_eq!(r.bar_for("swap", tested), 5);
        let updated = tested.replace("26B131", "26C5");
        assert_eq!(r.bar_for("swap", &updated), u8::MAX);
        assert_eq!(r.bar_for("deposit", tested), u8::MAX);
    }

    #[test]
    fn the_rules_load_and_every_entry_is_sound() {
        let r = &*RULES;
        assert_eq!(r.eth().symbol, "ETH");
        assert!(r.weth().is_some());
        for t in r.tokens.values() {
            if t.address != NATIVE {
                assert!(
                    dualbook_chain::abi::address(&t.address).as_deref() == Some(t.address.as_str()),
                    "{} must be a lower-case address",
                    t.symbol
                );
            }
            match t.price {
                Price::Okx => {
                    assert!(t.pair.is_some(), "{} needs an OKX pair", t.symbol);
                    assert!(t.liquidity.is_some(), "{} needs a liquidity rank", t.symbol);
                    let feed = t
                        .chainlink
                        .as_deref()
                        .expect("a Chainlink feed to cross-check");
                    assert_eq!(
                        dualbook_chain::abi::address(feed).as_deref(),
                        Some(feed),
                        "{}'s feed must be a lower-case address",
                        t.symbol
                    );
                    if let Some(via) = t.chainlink_via.as_deref() {
                        assert_eq!(
                            dualbook_chain::abi::address(via).as_deref(),
                            Some(via),
                            "{}'s second feed must be a lower-case address",
                            t.symbol
                        );
                    }
                }
                Price::LookThrough => {
                    let u = t
                        .underlying
                        .as_deref()
                        .expect("look-through needs an underlying");
                    assert!(
                        r.token(u).is_some(),
                        "{}'s underlying must be listed",
                        t.symbol
                    );
                }
            }
            if t.swap_rule || t.keeps_control {
                assert!(
                    t.price == Price::LookThrough && t.underlying.is_some(),
                    "{}: only a look-through wrapper can carry swap_rule or keeps_control",
                    t.symbol
                );
            }
            if let Some(p) = &t.pool {
                assert!(r.token(p).is_some(), "{}'s pool must be listed", t.symbol);
            }
            if matches!(t.behaviour, Behaviour::AaveSupply | Behaviour::AaveDebt) {
                assert!(t.underlying.is_some(), "{} needs its reserve", t.symbol);
            }
            assert_eq!(
                t.ifrs == IfrsClass::Borrowing,
                t.us_gaap == UsClass::Borrowing,
                "{} is a liability on both bases or neither",
                t.symbol
            );
        }
        // Every judgment with a computed effect names one the engine runs.
        for j in &r.judgments {
            assert!(
                [
                    "none",
                    "distribution_at_carrying",
                    "ifrs_conversion_at_fair_value",
                    "us_encumbered",
                    "us_impairment_at_period_end",
                    "expense_all_gas"
                ]
                .contains(&j.effect.as_str()),
                "unknown effect {}",
                j.effect
            );
            assert_eq!(j.effect == "none", j.effect_note.is_some(), "{}", j.id);
        }
        assert_eq!(r.measurement.disposal_cost, Decimal::new(1, 3));
        assert_eq!(r.measurement.cross_check_tolerance, Decimal::new(2, 2));
        // The AI's answers: unique ids, each booked by a rule or blocking.
        let ids: std::collections::HashSet<&str> =
            r.answers.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids.len(), r.answers.len());
        for a in &r.answers {
            assert!(["rule", "blocks"].contains(&a.books.as_str()), "{}", a.id);
            assert!(!(a.auto && a.books == "blocks"), "{} can't be booked", a.id);
        }
        // Every map row names a kind, a condition and an answer that exist.
        for m in &r.map {
            assert!(r.kinds.iter().any(|k| k.id == m.kind), "kind {}", m.kind);
            assert!(MAP_CONDITIONS.contains(&m.when.as_str()), "when {}", m.when);
            assert!(
                r.answers.iter().any(|a| a.id == m.answer),
                "answer {}",
                m.answer
            );
        }
        assert_eq!(
            dualbook_chain::abi::address(&r.chainlink.eur_usd).as_deref(),
            Some(r.chainlink.eur_usd.as_str())
        );
        // WETH is its own token; wrapping keeps control.
        let weth = r.weth().unwrap();
        assert_eq!(weth.pool_key(), weth.address);
        assert!(r.keeps_control(NATIVE, &weth.address));
        assert!(r.keeps_control(&weth.address, NATIVE));
    }
}
