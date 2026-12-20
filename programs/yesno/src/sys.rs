//! The four System Program instructions this program sends, encoded by hand: a
//! little-endian u32 variant index followed by the fields, exactly as the
//! System Program reads them. A general-purpose serializer would add tens of
//! kilobytes to the deployed binary, and every kilobyte is paid for in rent.

use solana_program::{
    instruction::{AccountMeta, Instruction},
    pubkey::Pubkey,
};
use solana_system_interface::program::ID;

fn system(accounts: Vec<AccountMeta>, variant: u32, fields: &[&[u8]]) -> Instruction {
    let mut data = variant.to_le_bytes().to_vec();
    for field in fields {
        data.extend_from_slice(field);
    }
    Instruction {
        program_id: ID,
        accounts,
        data,
    }
}

/// `SystemInstruction::CreateAccount` (variant 0).
pub fn create_account(
    from: &Pubkey,
    to: &Pubkey,
    lamports: u64,
    space: u64,
    owner: &Pubkey,
) -> Instruction {
    system(
        vec![AccountMeta::new(*from, true), AccountMeta::new(*to, true)],
        0,
        &[
            &lamports.to_le_bytes(),
            &space.to_le_bytes(),
            owner.as_ref(),
        ],
    )
}

/// `SystemInstruction::Assign` (variant 1).
pub fn assign(account: &Pubkey, owner: &Pubkey) -> Instruction {
    system(vec![AccountMeta::new(*account, true)], 1, &[owner.as_ref()])
}

/// `SystemInstruction::Transfer` (variant 2).
pub fn transfer(from: &Pubkey, to: &Pubkey, lamports: u64) -> Instruction {
    system(
        vec![AccountMeta::new(*from, true), AccountMeta::new(*to, false)],
        2,
        &[&lamports.to_le_bytes()],
    )
}

/// `SystemInstruction::Allocate` (variant 8).
pub fn allocate(account: &Pubkey, space: u64) -> Instruction {
    system(
        vec![AccountMeta::new(*account, true)],
        8,
        &[&space.to_le_bytes()],
    )
}
