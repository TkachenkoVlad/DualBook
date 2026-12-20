# The ERP-ready journal file

DualBook writes these files when the user locks a period, and when an
adjustment is posted after the lock, and at no other time. It never posts
anything into an ERP: the ERP's own import reads the files. They go in the books folder's `close/<year>/` folder (in the app, next
to the evidence file in the app's data folder).

| File | What it holds |
|---|---|
| `journals-ifrs-<year>.csv` | Every journal the lock posts on the IFRS basis, one row per line |
| `journals-us-gaap-<year>.csv` | The same for US GAAP |
| `gas-ifrs-<year>.csv`, `gas-us-gaap-<year>.csv` | The gas sub-ledger: each transaction behind each daily network-fee journal (number, journal ID, date, transaction hash, failed or not, ETH, fair value, carrying amount), so a gas line in the ERP traces back to the chain |
| `control-<year>.json` | The control record: per journal file, the counts, totals, first and last numbers and the file's SHA-256; the SHA-256 of the close pack, the gas sub-ledgers and the report pack; and the manifest's fingerprint |
| `manifest-<year>.json` | What the lock fixes (see below) |
| `close-pack-<year>.csv` | Every transaction the rules couldn't book, how it was booked, and who decided: the AI (with how many of its runs agreed) or the person who answered, by name (with the reason written); any owner's journal by hand, in the last column (who, when, why, and its lines on each basis); and any listed receipt token the books are short of the chain on, valued in money |
| `report-<year>.html` | The report pack as locked |
| `adjustments-ifrs-<year>.csv`, `adjustments-us-gaap-<year>.csv` | Adjustment journals posted after the lock, in the journal files' columns, numbered on from the last locked number |
| `adjustments-control-<year>.json` | Their control record, with the locked manifest's fingerprint |

## The journal files

CSV with a header row, UTF-8, comma-separated. A field holding a comma, a
quote or a line break is quoted, with quotes doubled.

| Column | Meaning |
|---|---|
| `basis` | `IFRS` or `US GAAP` |
| `number` | The gap-free number, prefixed by basis so the two files never share one, such as `IFRS-2026/000042` or `USGAAP-2026/000042`: per basis, in the order the engine booked the journals (time, then position in the block) |
| `line` | The line's number within its journal, from 1 |
| `journal_id` | The permanent ID, such as `ifrs-1a2b3c4d5e6f7a8b`: the same on every recompute of the same evidence |
| `date` | The journal date, `YYYY-MM-DD`, in the company's cut-off time zone |
| `period` | The posting period: the journal date's month, `YYYY-MM` |
| `entity` | The company's name, as on the Setup screen |
| `account_code` | The code in DualBook's chart of accounts (`rules/accounts.toml`), such as `1100-ETH`; accounts held per token carry the token's symbol |
| `account_name` | The account's name, such as `Crypto assets: ETH` |
| `debit`, `credit` | Cents in the functional currency; one of them is `0.00`. Each journal balances in cents: if rounding a line ever left one a cent out, the cent goes on its largest line |
| `currency` | The functional currency, such as `EUR` |
| `description` | What the journal records, in words |
| `transaction` | The Ethereum transaction hash, or empty for a computed entry (a daily rebase or interest) |
| `rule` | A fixed code for the policy that booked it, such as `row 1` or `call 4`. A transaction the rules left to the AI says who decided it: `AI alone, 5 of 5: swap (row 1)` when the AI booked it without asking, `answered by <name>: deposit` when a person answered (`answered, no name recorded` for answers given before names were kept). A transaction answered with no Lite rule and booked by the owner's journal by hand before the lock says `journal by hand by <name> (answered by <name>: liquidity)` |
| `rules_version` | SHA-256 of the rules files the books were drawn up with |

Each journal's debits equal its credits. An import should check, before
posting, that the file's SHA-256, its number of journals and lines, and its
total debits and credits match the control record. Before the lock, the close
checks that these lines, summed by account code, give the trial balance's
movement in the period and the statements' result on both bases.

## The chart of accounts

| Code | Account |
|---|---|
| 1100-<token> | Crypto assets |
| 1150-<aToken> | Aave deposits (aTokens) |
| 1200-<token> | Deposits with protocols DualBook doesn't map |
| 1250-<token> | Crypto assets with no price, at cost: a token on no price list got in an answered swap, at the fair value of the priced token given for it, until it is given up |
| 1900 | Not booked yet (suspense) |
| 2100-<token> | Crypto borrowings |
| 2150-<token> | Embedded derivative in crypto borrowings (US GAAP) |
| 3100 | Owner contributions |
| 3200 | Distributions to the owner |
| 3300 | Retained earnings: results before the period, less the distributions charged to them (trial balance only; earlier distributions beyond what retained earnings held, positive, when paid are a return of contributions, closed into 3100) |
| 4100 | Staking rewards |
| 4200 | Lending income |
| 4300 | Income from protocols DualBook doesn't map |
| 4400 | Gain or loss on disposal (US GAAP: crypto assets at fair value, ASC 350-60) |
| 4410 | Gain or loss on derecognising stETH and wstETH (US GAAP, ASC 350-30) |
| 4500 | Gain or loss on distribution |
| 4600 | Other income: scam-list tokens sold |
| 4700 | Fair value remeasurement (US GAAP) |
| 4710 | Remeasurement of crypto receivables (US GAAP) |
| 4720 | Remeasurement of crypto borrowings |
| 6100 | Impairment losses |
| 6110 | Impairment reversals |
| 6200 | Units lost (rounding and slashing) |
| 6300 | Network fees |
| 6310 | Network fees on failed transactions |
| 6400 | Finance cost |

An ERP maps these codes to its own chart in its import.

## The manifest

The manifest fixes what the lock rests on, so anyone can check that DualBook
gives the same journals again: the period; when it was locked; the moment and
block the books are drawn up to; the engine's build (the commit it was built
from, with `+` if built with uncommitted changes); the rules' SHA-256; the
evidence file's chain head before the lock (its last record's number and
fingerprint); the functional currency and why it is the books currency; the
presentation currency; the cut-off time zone; each journal file's control
record; the close pack's counts and SHA-256; and who locked (the name on
Setup) and who reviewed the close pack first: someone else, with when they
recorded their review of this pack (a `user` decision record,
`close pack reviewed <year>`, holding the pack's SHA-256), or the owner alone
in a one-person company. Its SHA-256 is the manifest fingerprint the close
screen shows.

The evidence file keeps the lock itself as a decision record (`user`,
`lock <year>`): the manifest, its fingerprint, the frozen journals on both
bases, the close pack and the other files' fingerprints. The close screen
gives that record's number and fingerprint; with the manifest fingerprint,
it is what to send the auditor or the ERP, because
`dualbook verify --expect <number>:<fingerprint>` then shows that the
evidence file still holds the lock unchanged (a file rebuilt from scratch or
cut short fails).

After the lock nothing that feeds the books can change: syncs, wallets,
answers and company settings are refused, and a lock record this version
can't read still counts as a lock. The close screen and the report pack say
whether the books drawn up again still give the locked journals; when they
don't, the pack prints the locked figures by account.

An error found after the lock, such as an audit adjustment or an adjusting
event (IAS 10.9, ASC 855-10-25-1), is posted as an adjustment journal on the
close screen: on one basis or both, dated in the period, with its reason and
the name of who posted it, numbered on from the last locked number on each
basis (the first after `IFRS-2026/000250` is `IFRS-2026/000251`). It goes to
the adjustment files above, and the statements and trial balance include it;
the locked journal files stay as they were. The bridge between the bases shows the
adjustments as their own line, by basis; the bridge leaves at most 0.10 to
rounding, and a larger gap fails the close's totals check. The notes show an
"Adjustment after the lock" row, by account, in each reconciliation it
touches, and the adjustments note lists each adjustment's lines. An
adjustment record this version can't read stops the books, as an unreadable
lock does.
