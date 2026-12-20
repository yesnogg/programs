<p align="center">
  <a href="https://yesno.gg"><img src="assets/yesno.svg" width="84" height="84" alt="YesNo"></a>
</p>

<h1 align="center">YesNo · Solana Contracts</h1>

<p align="center">
  <strong>Five minutes. One token. Will its market cap beat the target?</strong>
</p>

<p align="center">
  <a href="https://yesno.gg">Open YesNo</a> &nbsp;·&nbsp;
  <a href="#how-a-round-works">Round rules</a> &nbsp;·&nbsp;
  <a href="programs/yesno/ABI.md">Program interface</a> &nbsp;·&nbsp;
  <a href="programs/yesno/tests/README.md">Build and test</a>
</p>

---

YesNo runs five-minute prediction rounds on Solana. Pick a token, choose **YES** or **NO**, and stake SOL. The program holds the stakes, checks the closing market cap against the target, and calculates each payout.

The [mainnet configuration](https://explorer.solana.com/address/BFnhYA1sqsheFjwSuj26n7RBEHdsfKAgkHNysSTA3qTm) sets a **0.001 SOL** minimum stake, a **0.1 SOL** cap per position and a **3%** fee on the losing pool. The resolver has ten minutes after the round ends to report the closing market cap.

## How a round works

The target is **5% above the opening market cap**. Say a token opens at **$1,000,000**. Its target is **$1,050,000**.

| Closing market cap | Result |
| ---: | :--- |
| $1,050,001 | 🟢 **YES** wins |
| $1,050,000 | 🔴 **NO** wins |
| $1,049,999 | 🔴 **NO** wins |

**A tie goes to NO.** YES wins only when the closing market cap is strictly above the target.

1. **Enter the round.** Rounds follow five-minute UTC intervals. The first stake creates the round. You can stake before the resolver reports the opening market cap, so the target may still be pending.
2. **Choose one side.** You can add to the same position up to the configured limit. The app allows the first bet during the first 3 minutes and 45 seconds. Once the round exists, betting closes five seconds before it ends.
3. **Check the result.** Once the resolver reports the closing market cap, the program determines the outcome and records the fee.

## What happens to your SOL?

Winners get their stake back and share the losing pool in proportion to their stakes. The program deducts the protocol fee from the losing pool before splitting it. A losing position pays out zero.

For example, suppose you staked **0.01 SOL** out of the **0.04 SOL** on the winning side. If the losing pool has **0.02 SOL** left after fees, your quarter of that pool is **0.005 SOL**. Your total payout is **0.015 SOL**, excluding account rent and transaction costs.

- **Fees.** Each configuration sets a fee of up to 10% of the losing pool. The program rounds fees and payout shares down to whole lamports.
- **Refunds.** If nobody backed the winning side, the program voids the round. If the resolver misses a reporting window, anyone can submit `ExpireRound`. Every position in a voided round gets its full stake back with no protocol fee.
- **Claims.** Anyone can submit `Claim`. Only the position owner receives its payout and rent deposit. The first bettor gets the round deposit back when the round account closes.

## Where market caps come from

The configured resolver signs the opening and closing market caps. The program verifies the signer and the reporting windows, calculates the target, and enforces settlement. **It cannot independently verify the reported market caps.**

Each configuration fixes the resolver, treasury, fee, stake limits, and settlement grace period. The [interface reference](programs/yesno/ABI.md) explains how to read those values and inspect a round.

## For developers

This repository contains one native Solana program written in Rust, [`yesno`](programs/yesno/src/lib.rs). [View the deployed program on Solana Explorer](https://explorer.solana.com/address/Bjyk9QCqNhZjAwEp5MZnAKnpY3Zsr6g1Nk8boXtgEjTT). The [build guide](programs/yesno/tests/README.md) includes the SHA-256 digest of the initial mainnet release.

| To inspect | Start here |
| --- | --- |
| Account layouts, addresses, instruction tags and errors | [Program interface](programs/yesno/ABI.md) |
| Targets, time limits, fees and payouts | [Round rules](programs/yesno/src/state.rs) |
| Signers, account validation and SOL transfers | [Instruction handlers](programs/yesno/src/processor.rs) |
| Complete rounds, claims, refunds and invalid transactions | [Lifecycle tests](programs/yesno/tests/lifecycle.rs) |

With Rust and Cargo installed, run the tests from the repository root.

```sh
cargo test --workspace --locked
```

The tests run in a local Solana runtime. They need no funded wallet, RPC credentials, or market data service. See [Build and test](programs/yesno/tests/README.md) to run settlement and refund tests against the compiled Solana program.

[MIT License](LICENSE) · [YesNo](https://yesno.gg)
