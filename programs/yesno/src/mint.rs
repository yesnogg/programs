//! Proof that an account is a real, initialized token mint, so rounds exist
//! only for actual tokens. Works for every SPL Token and Token-2022 mint except
//! wrapped SOL: SOL itself is never a round's token.

use crate::error::Error;
use solana_program::{account_info::AccountInfo, program_error::ProgramError, pubkey::Pubkey};

const SPL_TOKEN_PROGRAM: Pubkey =
    Pubkey::from_str_const("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA");
const TOKEN_2022_PROGRAM: Pubkey =
    Pubkey::from_str_const("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb");
/// Wrapped SOL, under each token program. Its supply is only the SOL that is
/// wrapped at the moment, and stakes are already SOL, so it cannot be bet on.
pub const NATIVE_MINT: Pubkey =
    Pubkey::from_str_const("So11111111111111111111111111111111111111112");
pub const NATIVE_MINT_2022: Pubkey =
    Pubkey::from_str_const("9pan9bMn5HatX4EJdBwg9VgCa7Uz5HL8N1m5D3NdXejP");

/// Size of the base mint layout shared by both token programs.
const MINT_LEN: usize = 82;
/// Token accounts are 165 bytes; Token-2022 pads extended mints to this size
/// and then writes one account-type byte, so the two can be told apart.
const TOKEN_ACCOUNT_LEN: usize = 165;
/// Token-2022 multisig accounts are exactly this long and carry no type byte.
const MULTISIG_LEN: usize = 355;
const ACCOUNT_TYPE_MINT: u8 = 1;

pub fn validate_mint(mint: &AccountInfo) -> Result<(), ProgramError> {
    let token_2022 = *mint.owner == TOKEN_2022_PROGRAM;
    if *mint.key == NATIVE_MINT || *mint.key == NATIVE_MINT_2022 {
        return Err(Error::InvalidMint.into());
    }
    if !token_2022 && *mint.owner != SPL_TOKEN_PROGRAM {
        return Err(Error::InvalidMint.into());
    }
    validate_mint_data(&mint.try_borrow_data()?, token_2022)
}

pub(crate) fn validate_mint_data(data: &[u8], token_2022: bool) -> Result<(), ProgramError> {
    let plain = data.len() == MINT_LEN;
    let extended = token_2022
        && data.len() > TOKEN_ACCOUNT_LEN
        && data.len() != MULTISIG_LEN
        && data[TOKEN_ACCOUNT_LEN] == ACCOUNT_TYPE_MINT
        && data[MINT_LEN..TOKEN_ACCOUNT_LEN]
            .iter()
            .all(|byte| *byte == 0);
    // Base layout: mint_authority (4-byte tag + 32), supply (8), decimals (1),
    // is_initialized (1), freeze_authority (4-byte tag + 32).
    let is_option_tag = |tag: &[u8]| tag == [0, 0, 0, 0] || tag == [1, 0, 0, 0];
    if (plain || extended)
        && is_option_tag(&data[0..4])
        && data[45] == 1
        && is_option_tag(&data[46..50])
    {
        Ok(())
    } else {
        Err(Error::InvalidMint.into())
    }
}
