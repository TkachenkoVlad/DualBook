# Accounting assumptions and controls

DualBook models one illustrative holder of crypto assets on Ethereum mainnet, using EUR or USD functional currency. It produces single-period reports and assumes the configured policies throughout the supported history. This prototype cannot establish the legal rights of a holder, infer commercial purpose from public addresses or provide assurance of IFRS or US GAAP compliance.

## What the engine assumes

| Event or holding | IFRS policy in this example | US GAAP policy in this example |
|---|---|---|
| ETH and similar in-scope holdings | IAS 38 cost model with impairment and capped reversals | ASC 350-60 fair value through earnings |
| ETH staked for stETH | Carry cost into the new holding on the assumption that cash flows do not change significantly | Assume control passes. Derecognise ETH and recognise stETH under ASC 350-30. Daily price testing and no upward reversal |
| Supported Aave supply | Carry cost into the receipt token | Assume control passes and recognise a crypto receivable measured at the fair value of units owed |
| Supported Aave borrowing | Liability at fair value of units owed | Same illustrative measurement |
| USDC, USDT, WBTC and cbBTC | Assume no enforceable claim on underlying property. Apply the IAS 38 cost model | Under the same assumption, apply ASC 350-60 if all other scope criteria are met |
| Ordinary external transfers | Default to contributions or distributions at fair value | Same owner assumption |

An address can belong to a customer, supplier or lender. Applying the owner assumption to those flows can misstate income, expenses or liabilities. Resolve the business purpose before relying on the entries.

The [token register](../rules/ethereum.toml) maps contracts, markets and pools. The [judgment register](../rules/policy.toml) lists alternative policies and their sources. The engine uses weighted-average cost, capitalises gas on swaps and expenses it on other transactions. It treats the ETH paid for gas as a disposal. The [staking example](staking.md) isolates the policy choice by setting gas and rewards to zero.

## Rights and scope

The IFRS Interpretations Committee considered a limited subset of cryptocurrencies. Its analysis distinguishes holdings for sale in the ordinary course of business under IAS 2 from other holdings within IAS 38. The example assumes a holder outside the inventory business. [IFRIC agenda decision, June 2019](https://www.ifrs.org/content/dam/ifrs/supporting-implementation/agenda-decisions/2019/holdings-of-cryptocurrencies-june-2019.pdf)

US GAAP scope includes a test for enforceable rights to underlying goods, services or other assets. DualBook assumes early adoption where relevant to historical activity. [FASB ASU 2023-08, scope and BC19–21](https://storage.fasb.org/ASU%202023-08.pdf)

Lack of direct redemption access alone cannot establish absence of rights. For example, Coinbase describes ownership of the backing asset for cbBTC. Inspect issuer terms, beneficial ownership, custody and redemption rights for each holder and date. A contractual cash claim could require a financial asset analysis. An ownership interest in underlying Bitcoin could require accounting for that interest. The app cannot resolve these alternatives from on-chain data. [Coinbase cbBTC](https://www.coinbase.com/en-gb/cbbtc)

The alternative US encumbrance scenario illustrates sensitivity to a different control assessment. The engine does not apply proposed guidance as an effective requirement. [FASB proposal on transfers and lending](https://fasb.org/news-and-meetings/in-the-news/fasb-seeks-public-comment-on-proposal-to-address-the-scope-and-accounting-for-transfers-and-lending-of-digital-assets-426818)

## When the close waits

- **Protocol activity.** The classifier checks the configured Morpho Blue emitter, event signature and position owner for borrowing, repayment and collateral movements. Aave supply or debt movements that cannot reconcile to the underlying units require review. See [Morpho events](https://github.com/morpho-org/morpho-blue/blob/main/src/libraries/EventsLib.sol#L56-L92) and [receipt tests](../crates/engine/tests/classification.rs).
- **Unmapped deposits.** The called contract, principal transfer counterparty and token identify a deposit pool. A different route can prevent a match. Two positions using all three of the same identifiers can still be pooled. Open principal blocks close.
- **Unresolved items.** Review-only transactions bypass model classification. Record a reason using the “Something else” choice. A manual journal can allocate suspense to supported profit, loss or equity accounts on both bases. This cannot create a missing loan subledger. Leave the case open if the proper entry requires unsupported accounts. Full Morpho lending accounting is outside scope.
- **Balances and dates.** Activity earlier than an applicable policy date and remaining carrying value in an empty pool raise open items. Historical activity is still processed to build opening balances.
- **Valuation.** Prices use OKX, Coinbase or Bitstamp according to market and currency. WBTC and cbBTC use Bitcoin as a Level 2 proxy. The reporting-date cross-check compares the unrounded gap to 2%. Each Chainlink input must be valid at the cutoff. Illustrative maximum ages are 26 hours for crypto and 96 hours for FX to allow a long weekend. Review these settings against each feed’s update schedule before use. ECB rates support presentation currency translation.

The [chart of accounts](../rules/accounts.toml) and [ERP format](erp-journal-file.md) describe the export. A balanced journal or reconciled token count cannot independently validate the accounting judgment.
