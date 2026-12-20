//! Five-minute prediction rounds on any Solana token, staked in SOL.
//!
//! Every round asks one question: will the token's market cap close more than
//! 5% above the market cap it had when the round started? A market cap is the
//! token's USD price times its total supply at that moment.
//!
//! * A **config** holds the operator's settings (resolver, treasury, fee and
//!   stake limits). It is written once and never changes.
//! * A **round** is one UTC-aligned five-minute interval for one token and one
//!   price source. Its first bet creates it, and it holds the stakes.
//! * A **position** is one wallet's stake on one side of one round.
//!
//! Round lifecycle:
//!
//! 1. `PlaceBet` - the first bet of an interval creates the round (`Pending`)
//!    and stakes in one instruction. Bets continue until five seconds before
//!    the deadline. YES: closes above the target. NO: at or below it.
//! 2. `PublishOpenCap` - the resolver publishes the market cap at the round's
//!    start. The program sets the target to that cap + 5% (`Open`). This must
//!    happen before betting locks.
//! 3. `ResolveRound` - the resolver publishes the market cap at the deadline.
//!    Above the target: `YesWon`. Otherwise: `NoWon`. If nobody backed the
//!    winning side: `Voided` (full refunds, no fee).
//! 4. `Claim` - pays a winner their stake plus a pro-rata share of the losing
//!    pool after the fee. Every claim closes the position and refunds its rent.
//!    Anyone may submit it; the money only ever goes to the position's owner,
//!    so a keeper pays everyone out automatically.
//! 5. `SweepFees`, then `CloseRound` once every position is claimed; the
//!    round's rent returns to the first bettor.
//!
//! If the resolver does not publish the opening cap before betting locks,
//! or the close within the grace period, anyone can `ExpireRound` and every
//! stake is refundable.
//!
//! Trust model: market caps are attested by the config's resolver key. The
//! program enforces who may publish, when, the +5% rule and exactly how funds
//! move; it cannot verify the market caps themselves.
//!
//! The program is written against `solana-program` directly, without a
//! framework, to keep the deployed binary (and its rent) small. ABI.md is the
//! interface reference for clients.

pub mod error;
pub mod mint;
pub mod processor;
pub mod state;
pub mod sys;

solana_program::declare_id!("Bjyk9QCqNhZjAwEp5MZnAKnpY3Zsr6g1Nk8boXtgEjTT");

#[cfg(not(feature = "no-entrypoint"))]
solana_program::entrypoint!(process_instruction);

/// Logs where a panic happened, without the formatting machinery the default
/// handler pulls in (several kilobytes of deployed binary). Panics only come
/// from overflow checks, which the program's own checks should make unreachable.
#[cfg(all(
    target_os = "solana",
    feature = "custom-panic",
    not(feature = "no-entrypoint")
))]
#[no_mangle]
fn custom_panic(info: &core::panic::PanicInfo<'_>) {
    solana_program::log::sol_log("panicked");
    if let Some(location) = info.location() {
        solana_program::log::sol_log(location.file());
        solana_program::log::sol_log_64(u64::from(location.line()), 0, 0, 0, 0);
    }
}

/// Program entrypoint.
pub fn process_instruction(
    program_id: &solana_program::pubkey::Pubkey,
    accounts: &[solana_program::account_info::AccountInfo],
    data: &[u8],
) -> solana_program::entrypoint::ProgramResult {
    processor::process(program_id, accounts, data)
}

#[cfg(test)]
mod tests;
