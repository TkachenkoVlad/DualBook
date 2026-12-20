# On-device classification and evaluation

## Decision boundary

The [Apple helper](../helpers/classifier/main.swift) receives names of contracts and functions for eligible exceptions. It classifies protocol type. [Rust](../crates/engine/src/real/ai.rs) reads the token movements and maps the type to an answer. The model has no authority to set amounts, prices or accounts.

The [configured threshold](../rules/ai.toml) allows an automatic swap only when all five runs agree, the model identifier matches the tested build and [settlement checks](../crates/engine/src/real/decide.rs) pass. Among other checks, both tokens must be priced. A different build requires review. A review-only receipt bypasses the model and cannot be resolved by accepting a swap.

## Historical swap experiment · 30 November 2026

The experiment selected 400 public-wallet cases where tokens moved both ways. A separate AI model supplied labels before the Apple model ran. No human verified those labels. The evaluation measures **agreement with another model**.

The original split used 200 cases to select the threshold and 200 to report results. Of 77 wallets, 63 appeared in both halves. The table covers the reporting half only.

| Question | Count | Share |
|---|---:|---:|
| How many cases produced a unanimous swap prediction? | 125 / 200 | 62.5% |
| How often did those predictions match the reference? | 121 / 125 | 96.8% |
| How many cases also passed the original booking checks? | 15 / 200 | 7.5% |
| How many eligible cases matched the reference? | 15 / 15 | 100% in this small subset |

Across both halves, 27 of 400 cases passed the original checks. The 15 reporting cases provide little evidence about rare errors, value at risk or performance on new wallets. These numbers predate the revised classifier. No updated benchmark is claimed. The historical books, labels and model outputs are outside this repository.

## Repeating an evaluation with fresh data

Use scratch books for public wallet research. The CLI provides `harvest`, `labelling-sheet` and `classify`. Keep case IDs consistent across labels, selected cases and verdicts. The scorer accepts a Cases workbook or TSV rows containing ID, answer ID and optional note.

```sh
cargo run --locked -p dualbook-cli -- holdout-score labels.tsv verdicts.jsonl --selected selected.jsonl --seed 20261130
```

Use current case exports with the wallet and `review_only` fields. The [scorer](../crates/cli/src/score.rs) keeps wallets together and uses separate groups to fit candidate thresholds and report results. It tests production eligibility independently of the fitted threshold. Omitting `--selected` allows historical agreement analysis with a case split and disables booking eligibility estimates.

For a publishable benchmark, verify the evidence, obtain independent human labels, inspect all automatic postings and disagreements, and report errors by transaction count and value. Sample the deterministic rules separately. The [mainnet receipt tests](../crates/engine/tests/classification.rs) cover errors discovered in that earlier stage.
