# DualBook

[![Version 0.1.0 Beta 2](https://img.shields.io/badge/v0.1.0-Beta%202-yellow)](https://github.com/TkachenkoVlad/DualBook/releases)
[![DualBook CI](https://github.com/TkachenkoVlad/DualBook/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/TkachenkoVlad/DualBook/actions/workflows/ci.yml)
[![License MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

DualBook turns Ethereum wallet activity into parallel IFRS and US GAAP journals, with **local AI on your Mac** to help classify transactions. It reconciles token balances on-chain and shows how accounting judgments change profit and closing equity.

> **v0.1.0-beta.2** is for education and demonstration. The accounting policies are illustrative. Have a qualified accountant review the classifications and journal entries before using them in financial reporting.

For eligible transactions the rules can’t classify, Apple’s on-device model identifies the protocol type from contract and function names. The [classifier](helpers/classifier/main.swift) runs entirely on your Mac without a cloud AI service or an AI API key. The Rust engine checks the token movements, calculates amounts and decides which entries require human review. Wallet sync and market data still use external providers.

![DualBook equity bridge showing €121,510 under IFRS and €139,560 under US GAAP](docs/screenshots/bridge.jpg)

In the 2026 demo, the same holdings produce **€18,050 more equity under US GAAP**. The bridge attributes €16,900 to ETH and €1,150 to USDC and USDT. [Explore the other screens](#screen-tour) or [run the accounting example](#try-it-with-rust).

## One staking transaction, three outcomes

An owner contributes one ETH worth €2,000. The company later stakes it when ETH trades at €3,000 and receives stETH worth €2,990. With no gas or rewards, the [worked journals and equity bridge](docs/staking.md) show how the choice of policy changes the result.

| Illustrative policy | Profit | What drives it |
|---|---:|---|
| IFRS, carrying amount retained | €0.00 | The €2,000 carrying amount transfers to stETH. |
| US GAAP, control passes | €990.00 | The company recognises stETH at €2,990 and removes ETH at €2,000. |
| IFRS, exchange at fair value | €984.02 | A €1,000 gain is reduced by €15.98 of impairment. |

These are **prototype policies for an illustrative entity**. Real treatment depends on the holder’s rights, business model, contracts and markets. See the [accounting assumptions and limitations](docs/accounting.md).

## Try it with Rust

From the repository root, use current stable Rust and Cargo. After dependencies are downloaded, the example and tests work offline without a wallet, API key or Apple model.

```sh
cargo run --locked -p dualbook-engine --example staking
cargo test --locked -p dualbook-engine --test classification
cargo test --locked
```

The [example](crates/engine/examples/staking.rs) uses synthetic 2025 events and prices with the real measurement engine. The [regression suite](crates/engine/tests/classification.rs) replays four trimmed Ethereum receipts. It demonstrates a genuine router swap and three exceptions that block the close. [CI](.github/workflows/ci.yml) also checks that the example reproduces the published journals.

## How a transaction reaches the books

1. **Collect evidence.** The [chain adapters](crates/chain) fetch wallet histories from Etherscan, receipts and historical balances from an archive node, and market and FX data. The [SQLite evidence store](crates/evidence) records inputs and decisions in a hash chain for replay.
2. **Classify the receipt.** The [rules engine](crates/engine/src/real/events.rs) groups movements by transaction and checks contracts, event participants and units. For example, a Morpho repayment that releases collateral can look like a swap from transfers alone. DualBook flags it for review.
3. **Resolve exceptions.** A [Swift helper](helpers/classifier) uses Apple’s on-device model to identify protocol types from names. Rust applies [booking checks](crates/engine/src/real/decide.rs) and computes amounts. Only qualifying swaps can post automatically through this path. [Evaluation and limitations](docs/evaluation.md) explains the evidence behind that decision.
4. **Measure twice.** The [engine](crates/engine/src/real/measure.rs) posts each basis, reruns alternative policies and produces a trial balance, statements, notes and an equity bridge.
5. **Close and export.** [Close checks](crates/engine/src/real/close.rs) cover evidence, balances, open items, journals and exports. A lock freezes numbered journals and records the reviewer or sole-owner sign-off. Later corrections use adjustment journals. See the [ERP file specification](docs/erp-journal-file.md).

## Screen tour

These screenshots use the built-in sample company. Figures and AI decisions are simulated. Select an image to inspect the full screen.

| Setup | AI decisions |
|---|---|
| [![Company settings, EUR books, USD presentation and two sample wallets](docs/screenshots/setup.jpg)](docs/screenshots/setup.jpg) | [![A 0.42 ETH deposit awaiting review and three earlier decisions](docs/screenshots/ai-decisions.jpg)](docs/screenshots/ai-decisions.jpg) |
| Specify the reporting basis, currencies, cut-off and wallets. | Review what moved, the suggested classification and who approved prior entries. |

| Statements | Token roll-forward |
|---|---|
| [![IFRS balance sheet and profit or loss for the sample company](docs/screenshots/statements.jpg)](docs/screenshots/statements.jpg) | [![Seven token balances reconciled to the sample on-chain quantities](docs/screenshots/roll-forward.jpg)](docs/screenshots/roll-forward.jpg) |
| Trace assets, liabilities and the year's result. | Reconcile opening units, transfers and accrued interest to closing balances. |

<details>
<summary>Close · See how an unanswered question blocks the period lock</summary>

![Nine passing close checks and one unresolved question with a disabled Lock button](docs/screenshots/close.jpg)

The failed check links directly to AI decisions. Resolving the question refreshes both the open items report and the close checks.

</details>

## Build the macOS app

Use macOS 26 or later and Xcode with a macOS 26 or newer SDK. Running the classifier requires an available on-device Apple Intelligence model. The [Leptos UI](app/ui) compiles to WebAssembly and [Tauri](app/src-tauri) bundles it with the Swift helper.

This beta ships as source code. Local builds use an ad hoc signature for integrity checks. They are intended for the Mac that built them and have no Developer ID signature or Apple notarization.

```sh
rustup target add wasm32-unknown-unknown
cargo install tauri-cli --version 2.13.0 --locked
cargo install trunk --version 0.22.2 --locked
cargo install wasm-bindgen-cli --version 0.2.130 --locked
cargo fetch --locked
(cd app/src-tauri && cargo tauri build -- --locked)
sh scripts/verify-macos.sh
open target/release/bundle/macos/DualBook.app
```

To explore the same sample screens offline after building, launch a separate demo session from the repository root. It needs no API key. Notes, trial balance and report export require synced books.

```sh
DUALBOOK_STAND_IN=1 ./target/release/bundle/macos/DualBook.app/Contents/MacOS/dualbook-app
```

For development run `(cd app/src-tauri && cargo tauri dev)`. Both hooks build the helper. Trunk runs offline, so keep the installed wasm-bindgen CLI version aligned with Cargo.lock.

A fresh installation starts without wallets. In Setup, enter a public Ethereum address and an Etherscan API key to sync. Sync sends public wallet details to data providers. The desktop key is stored in a user-readable local file outside the repository. Never provide a seed phrase or signing key.

The release uses calendar 2026. The period can be locked once it has ended and the checks pass. Debug builds accept `DUALBOOK_PERIOD_YEAR` for completed periods. [CLI examples](docs/cli.md) cover sample data, isolated books, sync and verification.

## License

[MIT](LICENSE)
