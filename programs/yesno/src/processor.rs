//! Instruction decoding, account validation and lamport movement. The rules
//! themselves are in `state.rs`; a handler here loads accounts, applies one
//! state transition and moves exactly the lamports that transition allows.

use crate::error::Error;
use crate::mint::validate_mint;
use crate::state::*;
use crate::sys as system_instruction;
use solana_program::{
    account_info::AccountInfo,
    clock::Clock,
    entrypoint::ProgramResult,
    program::{invoke, invoke_signed},
    program_error::ProgramError,
    pubkey::Pubkey,
    rent::Rent,
    sysvar::Sysvar,
};
use solana_system_interface::program as system_program;

pub const CONFIG_SEED: &[u8] = b"config";
pub const ROUND_SEED: &[u8] = b"round";
pub const POSITION_SEED: &[u8] = b"position";

/// The first byte of instruction data selects the instruction.
pub mod tag {
    pub const INITIALIZE_CONFIG: u8 = 0;
    pub const PLACE_BET: u8 = 1;
    pub const PUBLISH_OPEN_CAP: u8 = 2;
    pub const RESOLVE_ROUND: u8 = 3;
    pub const EXPIRE_ROUND: u8 = 4;
    pub const CLAIM: u8 = 5;
    pub const SWEEP_FEES: u8 = 6;
    pub const CLOSE_ROUND: u8 = 7;
}

pub fn process(program_id: &Pubkey, accounts: &[AccountInfo], data: &[u8]) -> ProgramResult {
    let (tag, args) = data.split_first().ok_or(Error::InvalidInstruction)?;
    match *tag {
        tag::INITIALIZE_CONFIG => initialize_config(program_id, accounts, args),
        tag::PLACE_BET => place_bet(program_id, accounts, args),
        tag::PUBLISH_OPEN_CAP => resolver_action(program_id, accounts, args, false),
        tag::RESOLVE_ROUND => resolver_action(program_id, accounts, args, true),
        tag::EXPIRE_ROUND => expire_round(program_id, accounts),
        tag::CLAIM => claim(program_id, accounts),
        tag::SWEEP_FEES => sweep_fees(program_id, accounts),
        tag::CLOSE_ROUND => close_round(program_id, accounts),
        _ => Err(Error::InvalidInstruction.into()),
    }
}

// --- Helpers -----------------------------------------------------------------

/// Instruction arguments are fixed-size; anything else is rejected.
fn args<const N: usize>(data: &[u8]) -> Result<&[u8; N], ProgramError> {
    data.try_into()
        .map_err(|_| Error::InvalidInstruction.into())
}

fn accounts<'a, 'info, const N: usize>(
    accounts: &'a [AccountInfo<'info>],
) -> Result<&'a [AccountInfo<'info>; N], ProgramError> {
    accounts
        .get(..N)
        .and_then(|slice| slice.try_into().ok())
        .ok_or(ProgramError::NotEnoughAccountKeys)
}

fn ensure(condition: bool, error: Error) -> ProgramResult {
    if condition {
        Ok(())
    } else {
        Err(error.into())
    }
}

fn now() -> Result<i64, ProgramError> {
    Ok(Clock::get()?.unix_timestamp)
}

/// Only this program can create an account it owns, and it only ever creates
/// them at their derived addresses, so owner + type + size identify an account.
fn load<T: Account>(program_id: &Pubkey, info: &AccountInfo) -> Result<T, ProgramError> {
    let data = info.try_borrow_data()?;
    ensure(
        info.owner == program_id && data.len() == T::LEN && data[0] == T::TAG,
        Error::InvalidAccount,
    )?;
    T::unpack(&data)
}

fn store<T: Account>(info: &AccountInfo, account: &T) -> ProgramResult {
    account.pack(&mut info.try_borrow_mut_data()?);
    Ok(())
}

/// Creates the program account at the address derived from `seeds`, which the
/// caller must have passed as `account`. Returns the address's bump.
///
/// An address that somebody pre-funded cannot be created with one system
/// instruction, so that case is topped up, allocated and assigned instead:
/// sending lamports to a future round can never block it.
fn create_account<'info>(
    program_id: &Pubkey,
    payer: &AccountInfo<'info>,
    account: &AccountInfo<'info>,
    seeds: &[&[u8]],
    space: usize,
) -> Result<u8, ProgramError> {
    let (address, bump) = Pubkey::find_program_address(seeds, program_id);
    ensure(address == *account.key, Error::InvalidAccount)?;
    let bump_seed = [bump];
    let mut signer = [&[][..]; 8];
    signer[..seeds.len()].copy_from_slice(seeds);
    signer[seeds.len()] = &bump_seed;
    let signer = &[&signer[..=seeds.len()]];

    let rent = Rent::get()?.minimum_balance(space);
    let both = [payer.clone(), account.clone()];
    if account.lamports() == 0 {
        let create = system_instruction::create_account(
            payer.key,
            account.key,
            rent,
            space as u64,
            program_id,
        );
        invoke_signed(&create, &both, signer)?;
    } else {
        let missing = rent.saturating_sub(account.lamports());
        if missing > 0 {
            invoke(
                &system_instruction::transfer(payer.key, account.key, missing),
                &both,
            )?;
        }
        let one = [account.clone()];
        invoke_signed(
            &system_instruction::allocate(account.key, space as u64),
            &one,
            signer,
        )?;
        invoke_signed(
            &system_instruction::assign(account.key, program_id),
            &one,
            signer,
        )?;
    }
    Ok(bump)
}

fn move_lamports(from: &AccountInfo, to: &AccountInfo, amount: u64) -> ProgramResult {
    let remaining = from
        .lamports()
        .checked_sub(amount)
        .ok_or(Error::InsufficientFunds)?;
    **from.try_borrow_mut_lamports()? = remaining;
    let received = to
        .lamports()
        .checked_add(amount)
        .ok_or(Error::MathOverflow)?;
    **to.try_borrow_mut_lamports()? = received;
    Ok(())
}

/// Pays `amount` out of a round. The round must stay rent-exempt, which also
/// proves the payment came out of stakes and never out of the account's rent.
fn pay_from_round(round: &AccountInfo, recipient: &AccountInfo, amount: u64) -> ProgramResult {
    let rent = Rent::get()?.minimum_balance(round.data_len());
    ensure(
        round.lamports().saturating_sub(amount) >= rent,
        Error::InsufficientFunds,
    )?;
    move_lamports(round, recipient, amount)
}

/// Closes a program account: its whole balance goes to `recipient`, its data
/// is discarded and the address returns to the System Program.
fn close(account: &AccountInfo, recipient: &AccountInfo) -> ProgramResult {
    move_lamports(account, recipient, account.lamports())?;
    account.assign(&system_program::ID);
    account.resize(0)
}

// --- Operator setup ----------------------------------------------------------

/// Accounts: authority (signer, writable), config (writable), system program.
/// Data: resolver, treasury, fee_bps u16, min_bet u64, max_bet u64, grace i64.
fn initialize_config(program_id: &Pubkey, infos: &[AccountInfo], data: &[u8]) -> ProgramResult {
    let [authority, config_info, _system] = accounts(infos)?;
    let data: &[u8; 90] = args(data)?;
    ensure(authority.is_signer, Error::Unauthorized)?;
    let mut config = Config {
        authority: *authority.key,
        resolver: Pubkey::new_from_array(data[0..32].try_into().unwrap()),
        treasury: Pubkey::new_from_array(data[32..64].try_into().unwrap()),
        fee_bps: u16::from_le_bytes(data[64..66].try_into().unwrap()),
        min_bet_lamports: u64::from_le_bytes(data[66..74].try_into().unwrap()),
        max_bet_lamports: u64::from_le_bytes(data[74..82].try_into().unwrap()),
        settlement_grace_seconds: i64::from_le_bytes(data[82..90].try_into().unwrap()),
        bump: 0,
    };
    config.validate()?;
    // Creation fails if the config already exists, so it can never be replaced.
    config.bump = create_account(
        program_id,
        authority,
        config_info,
        &[CONFIG_SEED, authority.key.as_ref()],
        Config::LEN,
    )?;
    store(config_info, &config)
}

// --- Bettors -----------------------------------------------------------------

/// Stakes lamports on YES or NO. The first bet of an interval also creates
/// that interval's round, in the same instruction: there is never an empty
/// round, and a failed bet leaves nothing behind.
///
/// Accounts: user (signer, writable), config, mint, round (writable),
/// position (writable), system program.
/// Data: pool, price_source u8, start_ts i64, yes u8, amount_lamports u64.
fn place_bet(program_id: &Pubkey, infos: &[AccountInfo], data: &[u8]) -> ProgramResult {
    let [user, config_info, mint, round_info, position_info, _system] = accounts(infos)?;
    let data: &[u8; 50] = args(data)?;
    let pool = Pubkey::new_from_array(data[0..32].try_into().unwrap());
    let price_source = data[32];
    let start_ts = i64::from_le_bytes(data[33..41].try_into().unwrap());
    let yes = match data[41] {
        0 => false,
        1 => true,
        _ => return Err(Error::InvalidInstruction.into()),
    };
    let amount = u64::from_le_bytes(data[42..50].try_into().unwrap());

    ensure(user.is_signer, Error::Unauthorized)?;
    let config: Config = load(program_id, config_info)?;
    let now = now()?;

    let mut round = if round_info.owner == program_id {
        let round: Round = load(program_id, round_info)?;
        // An existing round was created at its derived address, so matching
        // every seed proves this is the round the caller described.
        ensure(
            round.config == *config_info.key
                && round.mint == *mint.key
                && round.pool == pool
                && round.price_source == price_source
                && round.start_ts == start_ts,
            Error::InvalidAccount,
        )?;
        round
    } else {
        // A closed round cannot be recreated: closing needs a final round, and
        // by then the only window in which a round can start has passed.
        validate_price_source(price_source, &pool)?;
        validate_mint(mint)?;
        validate_round_start(start_ts, now)?;
        let bump = create_account(
            program_id,
            user,
            round_info,
            &[
                ROUND_SEED,
                config_info.key.as_ref(),
                mint.key.as_ref(),
                pool.as_ref(),
                &[price_source],
                &start_ts.to_le_bytes(),
            ],
            Round::LEN,
        )?;
        Round::new(
            *config_info.key,
            *mint.key,
            pool,
            price_source,
            *user.key,
            start_ts,
            bump,
        )
    };

    let mut position = if position_info.owner == program_id {
        let position: Position = load(program_id, position_info)?;
        ensure(
            position.round == *round_info.key && position.user == *user.key,
            Error::InvalidAccount,
        )?;
        position
    } else {
        let bump = create_account(
            program_id,
            user,
            position_info,
            &[POSITION_SEED, round_info.key.as_ref(), user.key.as_ref()],
            Position::LEN,
        )?;
        Position {
            round: *round_info.key,
            user: *user.key,
            yes,
            amount_lamports: 0,
            bump,
        }
    };

    round.record_bet(&mut position, yes, amount, &config, now)?;
    invoke(
        &system_instruction::transfer(user.key, round_info.key, amount),
        &[user.clone(), round_info.clone()],
    )?;
    store(round_info, &round)?;
    store(position_info, &position)
}

/// Settles a position on a final round: pays its owner what it is owed
/// (nothing for a losing side) and closes the account, returning its rent.
///
/// Anyone may submit this. The money can only go to the position's owner, so
/// a keeper pays every bettor out without them having to come back.
///
/// Accounts: user (writable), round (writable), position (writable).
fn claim(program_id: &Pubkey, infos: &[AccountInfo]) -> ProgramResult {
    let [user, round_info, position_info] = accounts(infos)?;
    let mut round: Round = load(program_id, round_info)?;
    let position: Position = load(program_id, position_info)?;
    ensure(
        position.round == *round_info.key && position.user == *user.key,
        Error::InvalidAccount,
    )?;
    let payout = round.payout(&position)?;
    round.record_claim()?;
    pay_from_round(round_info, user, payout)?;
    close(position_info, user)?;
    store(round_info, &round)
}

// --- Resolver ----------------------------------------------------------------

/// `PublishOpenCap` and `ResolveRound`: the config's resolver publishes one
/// market cap for one of that config's rounds.
///
/// Accounts: resolver (signer), config, round (writable). Data: market cap u64.
fn resolver_action(
    program_id: &Pubkey,
    infos: &[AccountInfo],
    data: &[u8],
    closing: bool,
) -> ProgramResult {
    let [resolver, config_info, round_info] = accounts(infos)?;
    let market_cap = u64::from_le_bytes(*args(data)?);
    let config: Config = load(program_id, config_info)?;
    ensure(
        resolver.is_signer && config.resolver == *resolver.key,
        Error::Unauthorized,
    )?;
    let mut round: Round = load(program_id, round_info)?;
    ensure(round.config == *config_info.key, Error::InvalidAccount)?;
    if closing {
        round.resolve(market_cap, &config, now()?)?;
    } else {
        round.publish_open_cap(market_cap, now()?)?;
    }
    store(round_info, &round)
}

// --- Permissionless upkeep ---------------------------------------------------

/// Accounts: config, round (writable).
fn expire_round(program_id: &Pubkey, infos: &[AccountInfo]) -> ProgramResult {
    let [config_info, round_info] = accounts(infos)?;
    let config: Config = load(program_id, config_info)?;
    let mut round: Round = load(program_id, round_info)?;
    ensure(round.config == *config_info.key, Error::InvalidAccount)?;
    round.expire(&config, now()?)?;
    store(round_info, &round)
}

/// Sends a resolved round's fee to the treasury. Deliberately separate from
/// `ResolveRound`: a treasury that cannot receive lamports must never be able
/// to block settlement or claims.
///
/// Accounts: config, round (writable), treasury (writable).
fn sweep_fees(program_id: &Pubkey, infos: &[AccountInfo]) -> ProgramResult {
    let [config_info, round_info, treasury] = accounts(infos)?;
    let config: Config = load(program_id, config_info)?;
    let mut round: Round = load(program_id, round_info)?;
    ensure(
        round.config == *config_info.key && config.treasury == *treasury.key,
        Error::InvalidAccount,
    )?;
    let amount = round.take_fee()?;
    pay_from_round(round_info, treasury, amount)?;
    store(round_info, &round)
}

/// Closes a finished round and returns its rent to its first bettor. Any
/// rounding dust left by floor division (a few lamports) goes with it.
///
/// Accounts: round (writable), creator (writable).
fn close_round(program_id: &Pubkey, infos: &[AccountInfo]) -> ProgramResult {
    let [round_info, creator] = accounts(infos)?;
    let round: Round = load(program_id, round_info)?;
    ensure(round.creator == *creator.key, Error::InvalidAccount)?;
    round.assert_closable()?;
    close(round_info, creator)
}
