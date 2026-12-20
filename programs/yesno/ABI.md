# YesNo program interface

The native Rust program `yesno` declares the public program ID
`Bjyk9QCqNhZjAwEp5MZnAKnpY3Zsr6g1Nk8boXtgEjTT`.

This reference describes the binary layouts used by clients. The
[ABI tests](src/tests.rs) pin the account sizes, field offsets, instruction
tags, statuses and error codes. All integers are little-endian. Fields have
no padding. See the [round rules](../../README.md#how-a-round-works) for
an example of how the program determines the outcome.

## Constants

| Name | Value | Meaning |
| --- | --- | --- |
| `MARKET_CAP_SCALE` | 10^6 | Market caps are USD with 6 decimal places, as `u64` (up to about $18.4 trillion) |
| `ROUND_SECONDS` | 300 | Round length in seconds. The start timestamp must be a multiple of 300. |
| `BETTING_CUTOFF_SECONDS` | 5 | Betting stops this long before the deadline |
| `TARGET_PREMIUM_BPS` | 500 | Target = open + floor(open × 5%) |
| `MAX_FEE_BPS` | 1000 | Highest fee a config may set (10% of the losing pool) |
| `MAX_SETTLEMENT_GRACE_SECONDS` | 86400 | Longest window for publishing the close |
| `PRICE_SOURCE_PUMP` | 0 | Pump candles. Use the zero key for the pool. |
| `PRICE_SOURCE_GECKO_TERMINAL` | 1 | GeckoTerminal. Supply a nonzero pool key. |

## Addresses

| Account | Seeds |
| --- | --- |
| Config | `"config"`, authority |
| Round | `"round"`, config, mint, pool, `[price_source]`, `start_ts` (i64) |
| Position | `"position"`, round, user |

A round holds its own stakes. Clients can derive
a market id, `"series"`, config, mint, pool, `[price_source]`, to group the
rounds of one token and source. This identifier has no associated account.

## Accounts

The first byte of every account is its type tag.

### Config · tag 1 · 124 bytes

The program sets these fields once at initialization.

| Offset | Field | Type |
| --- | --- | --- |
| 0 | tag | u8 |
| 1 | authority | pubkey |
| 33 | resolver | pubkey |
| 65 | treasury | pubkey |
| 97 | fee_bps | u16 |
| 99 | min_bet_lamports | u64 |
| 107 | max_bet_lamports | u64 (per position, cumulative) |
| 115 | settlement_grace_seconds | i64 |
| 123 | bump | u8 |

### Round · tag 2 · 193 bytes

| Offset | Field | Type |
| --- | --- | --- |
| 0 | tag | u8 |
| 1 | config | pubkey |
| 33 | mint | pubkey |
| 65 | pool | pubkey |
| 97 | price_source | u8 |
| 98 | creator (first bettor, receives round rent on closure) | pubkey |
| 130 | start_ts | i64 |
| 138 | status | u8 |
| 139 | open_cap | u64 market cap, micro-USD (0 until published) |
| 147 | target_cap | u64 (0 until published) |
| 155 | close_cap | u64 |
| 163 | yes_total_lamports | u64 |
| 171 | no_total_lamports | u64 |
| 179 | fee_lamports | u64 (fixed at resolution) |
| 187 | fee_swept | u8 (0 or 1) |
| 188 | open_positions | u32 |
| 192 | bump | u8 |

| Status | Meaning |
| --- | --- |
| 0 · `Pending` | Accepting bets before the cutoff, awaiting an opening market cap |
| 1 · `Open` | Target published, bets allowed before the cutoff |
| 2 · `YesWon` | Closing market cap above target |
| 3 · `NoWon` | Closing market cap at or below target |
| 4 · `Voided` | Full stake refunds available |

The deadline is `start_ts + 300`. Betting stops at `deadline - 5`. The
resolver can submit the close through `deadline + settlement_grace_seconds`,
inclusive.

### Position · tag 3 · 75 bytes

| Offset | Field | Type |
| --- | --- | --- |
| 0 | tag | u8 |
| 1 | round | pubkey |
| 33 | user | pubkey |
| 65 | yes | u8 (1 = YES, 0 = NO) |
| 66 | amount_lamports | u64 |
| 74 | bump | u8 |

Claiming a position closes its account. To distinguish an already claimed
position from one that never existed, check the transaction history.

## Instructions

The first byte of instruction data is the tag. `s` = signer, `w` = writable.

| Tag | Instruction | Data after the tag | Accounts |
| --- | --- | --- | --- |
| 0 | InitializeConfig | resolver, treasury, fee_bps u16, min_bet u64, max_bet u64, grace i64 (90 bytes) | authority `s w`, config `w`, system program |
| 1 | PlaceBet | pool, price_source u8, start_ts i64, yes u8, amount u64 (50 bytes) | user `s w`, config, mint, round `w`, position `w`, system program |
| 2 | PublishOpenCap | market cap u64 | resolver `s`, config, round `w` |
| 3 | ResolveRound | market cap u64 | resolver `s`, config, round `w` |
| 4 | ExpireRound | none | config, round `w` |
| 5 | Claim | none | user `w`, round `w`, position `w` |
| 6 | SweepFees | none | config, round `w`, treasury `w` |
| 7 | CloseRound | none | round `w`, creator `w` |

**InitializeConfig.** Creates the authority's config. Resolver and treasury
must not be the zero key, `fee_bps ≤ 1000`, `0 < min_bet ≤ max_bet`,
`1 ≤ grace ≤ 86400`.

**PlaceBet.** Stakes `amount` lamports on YES or NO. If the round does not
exist yet, the instruction creates it. The start timestamp must identify the
current interval. The mint must be an initialized SPL Token or Token-2022
mint. Both wrapped SOL mints are excluded
(`So11111111111111111111111111111111111111112` and
`9pan9bMn5HatX4EJdBwg9VgCa7Uz5HL8N1m5D3NdXejP`). For a Pump round,
use the zero key as the pool. A GeckoTerminal round requires a pool key.
The caller becomes the round's creator and pays its rent, which comes back when
the round closes. Bets are accepted while the round is `Pending` or `Open`, up
to five seconds before the deadline. A wallet holds one side per round and may
add to it up to `max_bet_lamports` in total.

**PublishOpenCap.** The config's resolver publishes the market cap at
`start_ts`. Allowed once, while `Pending`, before betting closes. The program
stores `target_cap = open + floor(open × 500 / 10000)` and the round becomes
`Open`. A cap of zero, or one whose target does not fit a u64, is refused.

**ResolveRound.** The resolver publishes the market cap at the deadline. Allowed
from the deadline until the end of the grace period. `close > target` gives
`YesWon`, otherwise `NoWon`. If the winning pool is empty the round is `Voided`.
Otherwise `fee_lamports = floor(losing_pool × fee_bps / 10000)`.

**ExpireRound.** Anyone may void a `Pending` round once betting has closed,
or an `Open` round after the settlement grace period ends.

**Claim.** Settles one position on a final round and closes it. Anyone may
submit the instruction. Only the position owner receives the funds, including
the position's rent deposit.

| Outcome | Stake payout in lamports |
| --- | --- |
| Winner | `stake + floor(stake × (losing_pool − fee) / winning_pool)` |
| Loser | `0` |
| Voided round | `stake` |

**SweepFees.** Sends `fee_lamports` to the config's treasury, once. It is a
separate instruction so that a treasury that cannot receive lamports can never
block resolution or payouts.

**CloseRound.** Closes a final round with no open positions and no unswept
fee. The rent, and the few lamports of rounding dust left by floor division,
go to the creator. By the time the round closes, the betting window has ended
and the program prevents another round with the same address.

## Errors

Returned as `Custom(code)`.

| Code | Name | Code | Name |
| --- | --- | --- | --- |
| 0 | InvalidInstruction | 12 | BetTooLarge |
| 1 | InvalidAccount | 13 | CannotBetBothSides |
| 2 | Unauthorized | 14 | RoundNotEnded |
| 3 | InvalidConfig | 15 | SettlementWindowClosed |
| 4 | InvalidPriceSource | 16 | RoundStillActive |
| 5 | InvalidMint | 17 | RoundAlreadyFinal |
| 6 | InvalidRoundStart | 18 | RoundNotFinal |
| 7 | InvalidMarketCap | 19 | NothingToSweep |
| 8 | RoundNotPending | 20 | PositionsOutstanding |
| 9 | RoundNotOpen | 21 | FeesOutstanding |
| 10 | BettingClosed | 22 | InsufficientFunds |
| 11 | BetTooSmall | 23 | MathOverflow |

## Account deposits

The program reads the rent sysvar to determine the minimum balance for
each account. Use the account sizes below to query the current deposit.

| Account | Bytes | Funded by | Deposit recipient |
| --- | ---: | --- | --- |
| Config | 124 | Authority | No close instruction |
| Round | 193 | First bettor | First bettor on round closure |
| Position | 75 | Position owner | Position owner on claim |

## Resolver trust

The configured resolver signs both market caps. The program checks its
signature, the round state and the reporting window. It does not fetch or
verify off-chain prices or the supply used to calculate those market caps.
The resolver, treasury, fee, stake limits and grace period are fixed when
the configuration is created.
