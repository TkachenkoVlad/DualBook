# DualBook · Liquid staking

Illustrative EUR journals for 2025. The owner contributes one ETH at €2,000. The company stakes it when ETH is worth €3,000 and receives stETH worth €2,990. Gas and rewards are zero in this example.

## IFRS

| Date | Event | Account | Debit | Credit |
|---|---|---|---:|---:|
| 2025-12-30 | 1 ETH from outside: owner's contribution | 1100-ETH · Crypto assets: ETH | 2000.00 | 0.00 |
| 2025-12-30 | 1 ETH from outside: owner's contribution | 3100 · Owner contributions | 0.00 | 2000.00 |
| 2025-12-31 | 1 ETH into 0.999999999999999999 stETH | 1100-stETH · Crypto assets: stETH | 2000.00 | 0.00 |
| 2025-12-31 | 1 ETH into 0.999999999999999999 stETH | 1100-ETH · Crypto assets: ETH | 0.00 | 2000.00 |

**Profit €0.00**

## US GAAP

| Date | Event | Account | Debit | Credit |
|---|---|---|---:|---:|
| 2025-12-30 | 1 ETH from outside: owner's contribution | 1100-ETH · Crypto assets: ETH | 2000.00 | 0.00 |
| 2025-12-30 | 1 ETH from outside: owner's contribution | 3100 · Owner contributions | 0.00 | 2000.00 |
| 2025-12-31 | 1 ETH into 0.999999999999999999 stETH | 1100-stETH · Crypto assets: stETH | 2990.00 | 0.00 |
| 2025-12-31 | 1 ETH into 0.999999999999999999 stETH | 1100-ETH · Crypto assets: ETH | 0.00 | 2000.00 |
| 2025-12-31 | 1 ETH into 0.999999999999999999 stETH | 4400 · Gain or loss on disposal | 0.00 | 990.00 |

**Profit €990.00**

## Alternative IFRS treatment

| Date | Event | Account | Debit | Credit |
|---|---|---|---:|---:|
| 2025-12-30 | 1 ETH from outside: owner's contribution | 1100-ETH · Crypto assets: ETH | 2000.00 | 0.00 |
| 2025-12-30 | 1 ETH from outside: owner's contribution | 3100 · Owner contributions | 0.00 | 2000.00 |
| 2025-12-31 | 1 ETH into 0.999999999999999999 stETH | 1100-stETH · Crypto assets: stETH | 3000.00 | 0.00 |
| 2025-12-31 | 1 ETH into 0.999999999999999999 stETH | 1100-ETH · Crypto assets: ETH | 0.00 | 2000.00 |
| 2025-12-31 | 1 ETH into 0.999999999999999999 stETH | 4400 · Gain or loss on disposal | 0.00 | 1000.00 |
| 2025-12-31 | stETH impaired to its recoverable amount 2984.02 (IAS 36) | 6100 · Impairment losses | 15.98 | 0.00 |
| 2025-12-31 | stETH impaired to its recoverable amount 2984.02 (IAS 36) | 1100-stETH · Crypto assets: stETH | 0.00 | 15.98 |

**Profit €984.02**

## Closing equity bridge

| Component | EUR |
|---|---:|
| IFRS equity | 2000.00 |
| Difference at 1 Jan 2025 | 0.00 |
| Staking and Aave deposits: carrying amount carried over under IFRS, derecognised at fair value under US GAAP | 990.00 |
| US GAAP equity | 2990.00 |
