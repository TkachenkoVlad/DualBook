# Command-line walkthrough

From the repository root, preview a report with fixed sample figures. To inspect the actual accounting calculations, run the [staking example](staking.md).

```sh
cargo run --locked -p dualbook-cli -- --stand-in view reports ifrs
cargo run --locked -p dualbook-engine --example staking
```

The CLI requires computed books for `view reports`, `view ai`, `view close` and `answer`. If no activity has been booked, these commands exit with an error and leave standard output empty. Use `view setup` to inspect the wallets and sync status. Explicit `--stand-in` previews include `"demo": true` in the JSON. Commands that require real evidence, such as `sync` and `verify`, reject `--stand-in`.

## Live data

For a separate demonstration, set `ETHERSCAN_KEY_FILE` to a file containing only your Etherscan API key outside this repository. The commands use an empty temporary books directory. The public example wallet was selected for its transaction mix. Sync requires network access and can make many provider requests.

```sh
cargo build --locked -p dualbook-cli
books=$(mktemp -d)
target/debug/dualbook --books "$books" wallet add 0xded92e75209114234125406f17b54a8a6c4cd98e "Example"
target/debug/dualbook --books "$books" --etherscan-key-file "$ETHERSCAN_KEY_FILE" sync
target/debug/dualbook --books "$books" events
target/debug/dualbook --books "$books" journals us-gaap
target/debug/dualbook --books "$books" checks
target/debug/dualbook --books "$books" view reports ifrs
target/debug/dualbook --books "$books" view ai
target/debug/dualbook --books "$books" view close
target/debug/dualbook --books "$books" verify
```

Additional public examples are `0x605fc2bea73b909e6590d450c5ae7c6f6a057145`, `0xe321deac7a247673242a0b9ee1dcabadc29c1b56`, `0x7242fe3e311b9347bdff4c8cbe5fe6c15da29fdd` and `0xaf553ed047f53eb85cbb4fa42d4c67e66383cda3`. Use separate books for unrelated wallets. Every wallet added to the same books is treated as part of one entity.

## Review and lock

Use the desktop Close screen to inspect the pack before locking. The CLI also provides `review --by "REVIEWER"` followed by `lock --by "OWNER" --reviewed-by "REVIEWER"`. For sole-owner review use `--reviewed-alone` in place of the reviewer option. Locking freezes the period, so use a disposable copy for demonstrations.

Keep the lock’s sequence and fingerprint independently. Run `verify --expect SEQ:FINGERPRINT` against those retained values when checking a locked file. A valid record chain alone cannot establish the completeness of a wallet history or accuracy of the underlying entries.
