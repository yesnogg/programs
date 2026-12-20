//! Host tests for the protocol rules. They drive the same `Round` methods the
//! instruction handlers call, with an explicit clock.

use crate::error::Error as ErrorCode;
use crate::mint::validate_mint_data;
use crate::state::*;
use solana_program::{program_error::ProgramError, pubkey::Pubkey};

type Result<T> = core::result::Result<T, ProgramError>;

const START: i64 = 1_800_000_000 - 1_800_000_000 % ROUND_SECONDS;
const DEADLINE: i64 = START + ROUND_SECONDS;
const CLOSE: i64 = DEADLINE - BETTING_CUTOFF_SECONDS;
/// A $2,000,000 market cap.
const OPEN: u64 = 2_000_000 * MARKET_CAP_SCALE;
/// OPEN + 5%.
const TARGET: u64 = 2_100_000 * MARKET_CAP_SCALE;
const SOL: u64 = 1_000_000_000;

fn terms() -> Config {
    Config {
        authority: Pubkey::new_unique(),
        resolver: Pubkey::new_unique(),
        treasury: Pubkey::new_unique(),
        bump: 255,
        fee_bps: 300,
        min_bet_lamports: SOL / 1_000,
        max_bet_lamports: 10 * SOL,
        settlement_grace_seconds: 600,
    }
}

fn pending_round() -> Round {
    Round::new(
        Pubkey::new_unique(),
        Pubkey::new_unique(),
        Pubkey::default(),
        PRICE_SOURCE_PUMP,
        Pubkey::new_unique(),
        START,
        255,
    )
}

fn open_round() -> Round {
    let mut round = pending_round();
    round.publish_open_cap(OPEN, START).unwrap();
    round
}

fn empty_position() -> Position {
    Position {
        round: Pubkey::default(),
        user: Pubkey::default(),
        yes: false,
        amount_lamports: 0,
        bump: 0,
    }
}

fn bet(round: &mut Round, yes: bool, amount: u64) -> Position {
    let mut position = empty_position();
    round
        .record_bet(&mut position, yes, amount, &terms(), START + 1)
        .unwrap();
    position
}

#[track_caller]
fn assert_err<T: std::fmt::Debug>(result: Result<T>, expected: ErrorCode) {
    assert_eq!(result.unwrap_err(), ProgramError::from(expected));
}

// --- Configuration ---------------------------------------------------------

#[test]
fn config_accepts_sane_settings_and_rejects_each_bad_one() {
    let valid = terms();
    valid.validate().unwrap();
    let edge = Config {
        fee_bps: MAX_FEE_BPS,
        min_bet_lamports: 1,
        max_bet_lamports: u64::MAX,
        settlement_grace_seconds: MAX_SETTLEMENT_GRACE_SECONDS,
        ..valid.clone()
    };
    edge.validate().unwrap();
    let free = Config {
        fee_bps: 0,
        settlement_grace_seconds: 1,
        ..valid.clone()
    };
    free.validate().unwrap();

    let mut invalid = vec![valid.clone(); 7];
    invalid[0].resolver = Pubkey::default();
    invalid[1].treasury = Pubkey::default();
    invalid[2].fee_bps = MAX_FEE_BPS + 1;
    invalid[3].min_bet_lamports = 0;
    invalid[4].max_bet_lamports = valid.min_bet_lamports - 1;
    invalid[5].settlement_grace_seconds = 0;
    invalid[6].settlement_grace_seconds = MAX_SETTLEMENT_GRACE_SECONDS + 1;
    for config in invalid {
        assert_err(config.validate(), ErrorCode::InvalidConfig);
    }
}

#[test]
fn price_source_and_pool_must_agree() {
    let pool = Pubkey::new_unique();
    let none = Pubkey::default();
    validate_price_source(PRICE_SOURCE_PUMP, &none).unwrap();
    validate_price_source(PRICE_SOURCE_GECKO_TERMINAL, &pool).unwrap();
    let invalid = ErrorCode::InvalidPriceSource;
    assert_err(validate_price_source(PRICE_SOURCE_PUMP, &pool), invalid);
    assert_err(
        validate_price_source(PRICE_SOURCE_GECKO_TERMINAL, &none),
        invalid,
    );
    assert_err(validate_price_source(2, &pool), invalid);
    assert_err(validate_price_source(2, &none), invalid);
}

// --- Mint validation -------------------------------------------------------

fn mint_bytes(len: usize) -> Vec<u8> {
    let mut data = vec![0u8; len];
    data[45] = 1; // is_initialized
    if len > 165 {
        data[165] = 1; // AccountType::Mint
    }
    data
}

#[test]
fn mint_validation_accepts_real_mints_only() {
    validate_mint_data(&mint_bytes(82), false).unwrap();
    validate_mint_data(&mint_bytes(82), true).unwrap();
    validate_mint_data(&mint_bytes(300), true).unwrap();
    let mut with_authorities = mint_bytes(82);
    with_authorities[0] = 1;
    with_authorities[46] = 1;
    validate_mint_data(&with_authorities, false).unwrap();

    let invalid = |data: Vec<u8>, token_2022| {
        assert_err(
            validate_mint_data(&data, token_2022),
            ErrorCode::InvalidMint,
        )
    };
    invalid(vec![], false);
    invalid(vec![0u8; 82], false); // not initialized
    invalid(mint_bytes(165), false); // token account size
    invalid(mint_bytes(165), true);
    invalid(mint_bytes(300), false); // extensions need Token-2022
    invalid(mint_bytes(355), true); // multisig size
    let mut token_account = mint_bytes(300);
    token_account[165] = 2; // AccountType::Account
    invalid(token_account, true);
    let mut dirty_padding = mint_bytes(300);
    dirty_padding[100] = 7;
    invalid(dirty_padding, true);
    let mut bad_tag = mint_bytes(82);
    bad_tag[0] = 2;
    invalid(bad_tag, false);
    let mut bad_freeze_tag = mint_bytes(82);
    bad_freeze_tag[47] = 1;
    invalid(bad_freeze_tag, false);
}

// --- Round creation --------------------------------------------------------

#[test]
fn a_round_can_only_start_in_the_current_interval() {
    validate_round_start(START, START).unwrap();
    validate_round_start(START, START + 120).unwrap();
    validate_round_start(START, CLOSE - 1).unwrap();

    assert_err(validate_round_start(START, CLOSE), ErrorCode::BettingClosed);
    let invalid = ErrorCode::InvalidRoundStart;
    // Not the next interval, not a past one, not an unaligned second.
    assert_err(validate_round_start(START + ROUND_SECONDS, START), invalid);
    assert_err(
        validate_round_start(START + ROUND_SECONDS, DEADLINE - 1),
        ErrorCode::InvalidRoundStart,
    );
    assert_err(
        validate_round_start(START - ROUND_SECONDS, START),
        ErrorCode::InvalidRoundStart,
    );
    assert_err(
        validate_round_start(START + 1, START + 1),
        ErrorCode::InvalidRoundStart,
    );
    assert_err(
        validate_round_start(START, DEADLINE),
        ErrorCode::InvalidRoundStart,
    );
    assert_err(validate_round_start(0, 10), ErrorCode::InvalidRoundStart);
    assert_err(
        validate_round_start(-ROUND_SECONDS, -1),
        ErrorCode::InvalidRoundStart,
    );
    assert_err(validate_round_start(START, 0), ErrorCode::InvalidRoundStart);
}

#[test]
fn new_round_is_pending_and_empty() {
    let round = pending_round();
    assert_eq!(round.status, RoundStatus::Pending);
    assert_eq!(round.deadline(), DEADLINE);
    assert_eq!(round.betting_close(), CLOSE);
    assert_eq!(
        (round.open_cap, round.target_cap, round.close_cap),
        (0, 0, 0)
    );
    assert_eq!(round.open_positions, 0);
}

// --- Opening market cap and target --------------------------------------------

#[test]
fn target_is_the_opening_market_cap_plus_five_percent() {
    assert_eq!(target_for(OPEN).unwrap(), TARGET);
    assert_eq!(
        target_for(100 * MARKET_CAP_SCALE).unwrap(),
        105 * MARKET_CAP_SCALE
    );
    // $68,400.032952 -> $71,820.034599 (.6 rounds down).
    assert_eq!(target_for(68_400_032_952).unwrap(), 71_820_034_599);
    // Rounds down; below 20 micro-dollars the premium is under one unit.
    assert_eq!(target_for(20).unwrap(), 21);
    assert_eq!(target_for(39).unwrap(), 40);
    assert_eq!(target_for(19).unwrap(), 19);
    assert_eq!(target_for(1).unwrap(), 1);
    // Exact up to the largest cap whose target fits, an error beyond it.
    let largest = u64::MAX / 21 * 20;
    assert_eq!(target_for(largest).unwrap(), largest + largest / 20);
    assert_err(target_for(largest + 20), ErrorCode::InvalidMarketCap);
    assert_err(target_for(u64::MAX), ErrorCode::InvalidMarketCap);
}

#[test]
fn resolver_publishes_the_opening_cap_once_before_betting_locks() {
    let mut late = pending_round();
    assert_err(late.publish_open_cap(OPEN, CLOSE), ErrorCode::BettingClosed);
    assert_eq!((late.status, late.target_cap), (RoundStatus::Pending, 0));

    let mut zero = pending_round();
    assert_err(zero.publish_open_cap(0, START), ErrorCode::InvalidMarketCap);
    let mut overflow = pending_round();
    assert_err(
        overflow.publish_open_cap(u64::MAX, START),
        ErrorCode::InvalidMarketCap,
    );
    assert_eq!(overflow.status, RoundStatus::Pending);

    let mut round = pending_round();
    round.publish_open_cap(OPEN, CLOSE - 1).unwrap();
    assert_eq!(
        (round.status, round.open_cap, round.target_cap),
        (RoundStatus::Open, OPEN, TARGET)
    );
    // The target can never be replaced.
    assert_err(
        round.publish_open_cap(OPEN + 1, CLOSE - 1),
        ErrorCode::RoundNotPending,
    );
    assert_eq!((round.open_cap, round.target_cap), (OPEN, TARGET));
}

// --- Betting ---------------------------------------------------------------

#[test]
fn bets_are_taken_from_the_first_second_until_the_cutoff() {
    // Before the opening market cap is published...
    let mut round = pending_round();
    let mut early = empty_position();
    round
        .record_bet(&mut early, false, SOL, &terms(), START)
        .unwrap();
    assert_eq!((round.no_total_lamports, round.open_positions), (SOL, 1));

    // ...and after it, on the same terms.
    round.publish_open_cap(OPEN, START + 5).unwrap();
    let mut position = empty_position();
    assert_err(
        round.record_bet(&mut position, true, SOL, &terms(), CLOSE),
        ErrorCode::BettingClosed,
    );
    round
        .record_bet(&mut position, true, SOL, &terms(), CLOSE - 1)
        .unwrap();
    assert_eq!((round.yes_total_lamports, round.open_positions), (SOL, 2));
    assert_eq!((position.yes, position.amount_lamports), (true, SOL));

    round.resolve(TARGET + 1, &terms(), DEADLINE).unwrap();
    assert_err(
        round.record_bet(&mut position, true, SOL, &terms(), DEADLINE),
        ErrorCode::RoundNotOpen,
    );

    // An expired round takes no bets either.
    let mut expired = pending_round();
    expired.expire(&terms(), CLOSE).unwrap();
    assert_err(
        expired.record_bet(&mut early, false, SOL, &terms(), CLOSE),
        ErrorCode::RoundNotOpen,
    );
}

#[test]
fn stake_limits_apply_per_deposit_and_per_position() {
    let terms = terms();
    let mut round = open_round();
    let mut position = empty_position();
    let now = START + 10;
    assert_err(
        round.record_bet(&mut position, true, 0, &terms, now),
        ErrorCode::BetTooSmall,
    );
    assert_err(
        round.record_bet(&mut position, true, terms.min_bet_lamports - 1, &terms, now),
        ErrorCode::BetTooSmall,
    );
    assert_err(
        round.record_bet(&mut position, true, terms.max_bet_lamports + 1, &terms, now),
        ErrorCode::BetTooLarge,
    );
    assert_eq!((round.open_positions, position.amount_lamports), (0, 0));

    round
        .record_bet(
            &mut position,
            true,
            terms.max_bet_lamports - SOL,
            &terms,
            now,
        )
        .unwrap();
    // Top-ups are allowed on the same side, up to the cumulative maximum.
    round
        .record_bet(&mut position, true, SOL, &terms, now)
        .unwrap();
    assert_eq!(position.amount_lamports, terms.max_bet_lamports);
    assert_eq!(round.open_positions, 1);
    assert_err(
        round.record_bet(&mut position, true, terms.min_bet_lamports, &terms, now),
        ErrorCode::BetTooLarge,
    );
    assert_err(
        round.record_bet(&mut position, false, terms.min_bet_lamports, &terms, now),
        ErrorCode::CannotBetBothSides,
    );
    assert_eq!(round.yes_total_lamports, terms.max_bet_lamports);
    assert_eq!(round.no_total_lamports, 0);
}

#[test]
fn pools_cannot_overflow() {
    let unlimited = Config {
        min_bet_lamports: 1,
        max_bet_lamports: u64::MAX,
        ..terms()
    };
    let mut round = open_round();
    let mut whale = empty_position();
    round
        .record_bet(&mut whale, true, u64::MAX - 1, &unlimited, START)
        .unwrap();
    let mut other = empty_position();
    assert_err(
        round.record_bet(&mut other, false, 2, &unlimited, START),
        ErrorCode::MathOverflow,
    );
    assert_eq!((round.no_total_lamports, round.open_positions), (0, 1));
    assert_err(
        round.record_bet(&mut whale, true, 2, &unlimited, START),
        ErrorCode::MathOverflow,
    );
}

// --- Resolution ------------------------------------------------------------

#[test]
fn resolution_is_limited_to_the_settlement_window() {
    let terms = terms();
    let mut pending = pending_round();
    assert_err(
        pending.resolve(TARGET, &terms, DEADLINE),
        ErrorCode::RoundNotOpen,
    );

    let mut round = open_round();
    bet(&mut round, true, SOL);
    bet(&mut round, false, SOL);
    assert_err(
        round.resolve(TARGET + 1, &terms, DEADLINE - 1),
        ErrorCode::RoundNotEnded,
    );
    let last = DEADLINE + terms.settlement_grace_seconds;
    assert_err(
        round.resolve(TARGET + 1, &terms, last + 1),
        ErrorCode::SettlementWindowClosed,
    );
    assert_eq!((round.status, round.close_cap), (RoundStatus::Open, 0));
    round.resolve(TARGET + 1, &terms, last).unwrap();
    assert_eq!(round.status, RoundStatus::YesWon);
    // The outcome is immutable.
    assert_err(
        round.resolve(TARGET - 1, &terms, last),
        ErrorCode::RoundNotOpen,
    );
    assert_eq!(
        (round.status, round.close_cap),
        (RoundStatus::YesWon, TARGET + 1)
    );
}

#[test]
fn yes_needs_a_close_strictly_above_the_target() {
    let terms = terms();
    for (close, winner) in [
        (TARGET + 1, RoundStatus::YesWon),
        (u64::MAX, RoundStatus::YesWon),
        // Exactly on the target is not above it.
        (TARGET, RoundStatus::NoWon),
        (TARGET - 1, RoundStatus::NoWon),
        // Up, but by less than 5%.
        (OPEN + 1, RoundStatus::NoWon),
        // A quiet round closes where it opened.
        (OPEN, RoundStatus::NoWon),
        (0, RoundStatus::NoWon),
    ] {
        let mut round = open_round();
        let yes = bet(&mut round, true, 3 * SOL);
        let no = bet(&mut round, false, 2 * SOL);
        round.resolve(close, &terms, DEADLINE).unwrap();
        assert_eq!(round.status, winner, "close {close}");
        assert_eq!(round.close_cap, close);
        let (won, lost, losing_pool) = if winner == RoundStatus::YesWon {
            (&yes, &no, 2 * SOL)
        } else {
            (&no, &yes, 3 * SOL)
        };
        let fee = losing_pool * 3 / 100;
        assert_eq!(round.fee_lamports, fee);
        assert_eq!(
            round.payout(won).unwrap(),
            won.amount_lamports + losing_pool - fee
        );
        assert_eq!(round.payout(lost).unwrap(), 0);
    }
}

#[test]
fn a_round_without_winning_stake_refunds_everyone() {
    // Only NO bettors, YES would have won.
    let mut round = open_round();
    let no = bet(&mut round, false, SOL);
    round.resolve(TARGET + 1, &terms(), DEADLINE).unwrap();
    assert_eq!((round.status, round.fee_lamports), (RoundStatus::Voided, 0));
    assert_eq!(round.payout(&no).unwrap(), SOL);

    // Only YES bettors, NO would have won.
    let mut round = open_round();
    let yes = bet(&mut round, true, SOL);
    round.resolve(TARGET, &terms(), DEADLINE).unwrap();
    assert_eq!(round.status, RoundStatus::Voided);
    assert_eq!(round.payout(&yes).unwrap(), SOL);

    // Nobody bet at all.
    let mut empty = open_round();
    empty.resolve(TARGET - 1, &terms(), DEADLINE).unwrap();
    assert_eq!(empty.status, RoundStatus::Voided);
}

#[test]
fn unopposed_winners_get_their_stake_back_without_a_fee() {
    let mut round = open_round();
    let yes = bet(&mut round, true, SOL);
    round.resolve(TARGET + 1, &terms(), DEADLINE).unwrap();
    assert_eq!((round.status, round.fee_lamports), (RoundStatus::YesWon, 0));
    assert_eq!(round.payout(&yes).unwrap(), SOL);
    assert_err(round.take_fee(), ErrorCode::NothingToSweep);
}

#[test]
fn payouts_are_unavailable_until_the_round_is_final() {
    let mut round = pending_round();
    let position = bet(&mut round, true, SOL);
    assert_err(round.payout(&position), ErrorCode::RoundNotFinal);
    round.publish_open_cap(OPEN, START).unwrap();
    assert_err(round.payout(&position), ErrorCode::RoundNotFinal);
}

// --- Expiry ----------------------------------------------------------------

#[test]
fn a_round_without_an_opening_cap_expires_at_the_cutoff_and_refunds() {
    let mut round = pending_round();
    let yes = bet(&mut round, true, 3 * SOL);
    let no = bet(&mut round, false, 2 * SOL);
    assert_err(
        round.expire(&terms(), CLOSE - 1),
        ErrorCode::RoundStillActive,
    );
    // Without a target there is nothing to resolve against.
    assert_err(
        round.resolve(TARGET + 1, &terms(), DEADLINE),
        ErrorCode::RoundNotOpen,
    );
    round.expire(&terms(), CLOSE).unwrap();
    assert_eq!((round.status, round.fee_lamports), (RoundStatus::Voided, 0));
    assert_eq!(round.payout(&yes).unwrap(), 3 * SOL);
    assert_eq!(round.payout(&no).unwrap(), 2 * SOL);
    assert_err(
        round.publish_open_cap(OPEN, CLOSE),
        ErrorCode::RoundNotPending,
    );
    assert_err(round.expire(&terms(), CLOSE), ErrorCode::RoundAlreadyFinal);
}

#[test]
fn an_unresolved_round_expires_after_the_grace_period_and_refunds() {
    let terms = terms();
    let mut round = open_round();
    let yes = bet(&mut round, true, 3 * SOL);
    let no = bet(&mut round, false, 2 * SOL);
    let last = DEADLINE + terms.settlement_grace_seconds;
    // Resolution and expiry never overlap: `last` belongs to the resolver.
    assert_err(round.expire(&terms, last), ErrorCode::RoundStillActive);
    round.expire(&terms, last + 1).unwrap();
    assert_eq!((round.status, round.fee_lamports), (RoundStatus::Voided, 0));
    assert_eq!(round.payout(&yes).unwrap(), 3 * SOL);
    assert_eq!(round.payout(&no).unwrap(), 2 * SOL);
    assert_err(
        round.resolve(TARGET + 1, &terms, last + 1),
        ErrorCode::RoundNotOpen,
    );
}

#[test]
fn a_final_round_cannot_be_expired() {
    let mut round = open_round();
    bet(&mut round, true, SOL);
    bet(&mut round, false, SOL);
    round.resolve(TARGET + 1, &terms(), DEADLINE).unwrap();
    assert_err(
        round.expire(&terms(), DEADLINE + 10_000_000),
        ErrorCode::RoundAlreadyFinal,
    );
    assert_eq!(round.status, RoundStatus::YesWon);
}

// --- Fees and closing ------------------------------------------------------

#[test]
fn fee_is_swept_exactly_once() {
    let mut round = open_round();
    bet(&mut round, true, SOL);
    bet(&mut round, false, SOL);
    assert_err(round.take_fee(), ErrorCode::RoundNotFinal);
    round.resolve(TARGET + 1, &terms(), DEADLINE).unwrap();
    assert_eq!(round.take_fee().unwrap(), SOL * 3 / 100);
    assert!(round.fee_swept);
    assert_err(round.take_fee(), ErrorCode::NothingToSweep);
}

#[test]
fn fee_rounds_down_and_never_exceeds_the_pool() {
    assert_eq!(fee_on(0, MAX_FEE_BPS), 0);
    assert_eq!(fee_on(33, 300), 0);
    assert_eq!(fee_on(34, 300), 1);
    assert_eq!(fee_on(10_000, 1), 1);
    assert_eq!(fee_on(u64::MAX, MAX_FEE_BPS), u64::MAX / 10);
    assert_eq!(fee_on(u64::MAX, 10_000), u64::MAX);
}

#[test]
fn a_round_closes_only_when_nothing_is_owed() {
    let mut round = open_round();
    assert_err(round.assert_closable(), ErrorCode::RoundNotFinal);
    let yes = bet(&mut round, true, SOL);
    let no = bet(&mut round, false, SOL);
    round.resolve(TARGET + 1, &terms(), DEADLINE).unwrap();
    assert_err(round.assert_closable(), ErrorCode::PositionsOutstanding);

    // Losers claim too: they are owed nothing but get their rent back.
    assert_eq!(round.payout(&no).unwrap(), 0);
    round.record_claim().unwrap();
    assert!(round.payout(&yes).unwrap() > SOL);
    round.record_claim().unwrap();
    assert_err(round.assert_closable(), ErrorCode::FeesOutstanding);
    round.take_fee().unwrap();
    round.assert_closable().unwrap();
    assert_err(round.record_claim(), ErrorCode::MathOverflow);
}

// --- Solvency --------------------------------------------------------------

/// Small deterministic generator; enough to exercise odd pool shapes.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self, bound: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % bound
    }
}

#[test]
fn a_round_never_owes_more_than_it_holds() {
    let mut rng = Lcg(42);
    for case in 0..2_000u64 {
        let terms = Config {
            fee_bps: rng.next(u64::from(MAX_FEE_BPS) + 1) as u16,
            min_bet_lamports: 1,
            max_bet_lamports: u64::MAX,
            settlement_grace_seconds: 600,
            ..terms()
        };
        let mut round = open_round();
        let mut positions = Vec::new();
        for _ in 0..1 + rng.next(12) {
            // Mix dust-sized and whale-sized stakes.
            let bound = if rng.next(2) == 0 { 1_000 } else { 50 * SOL };
            let amount = 1 + rng.next(bound);
            let mut position = empty_position();
            round
                .record_bet(&mut position, rng.next(2) == 0, amount, &terms, START)
                .unwrap();
            positions.push(position);
        }
        let deposited: u64 = positions.iter().map(|p| p.amount_lamports).sum();
        assert_eq!(
            deposited,
            round.yes_total_lamports + round.no_total_lamports
        );

        let close = match case % 4 {
            0 => TARGET + 1,
            1 => TARGET - 1,
            2 => TARGET,
            _ => 0, // left unresolved below
        };
        if case % 4 == 3 {
            round
                .expire(&terms, DEADLINE + terms.settlement_grace_seconds + 1)
                .unwrap();
        } else {
            round.resolve(close, &terms, DEADLINE).unwrap();
        }

        let paid: u64 = positions.iter().map(|p| round.payout(p).unwrap()).sum();
        let owed = paid + round.fee_lamports;
        assert!(owed <= deposited, "case {case}: owes {owed} of {deposited}");
        match round.status {
            RoundStatus::Voided => {
                assert_eq!(paid, deposited);
                assert_eq!(round.fee_lamports, 0);
            }
            RoundStatus::YesWon | RoundStatus::NoWon => {
                // Only floor-division dust is left behind: under one lamport
                // per winning position.
                let winners = positions
                    .iter()
                    .filter(|p| p.yes == (round.status == RoundStatus::YesWon))
                    .count() as u64;
                assert!(winners > 0);
                assert!(deposited - owed < winners, "case {case}: too much dust");
            }
            status => panic!("case {case}: round left {status:?}"),
        }
    }
}

// --- ABI -------------------------------------------------------------------
// Keep ABI.md and client codecs in sync with these account layouts and tags.

fn key(fill: u8) -> Pubkey {
    Pubkey::new_from_array([fill; 32])
}

fn round_trip<T: Account + PartialEq + std::fmt::Debug>(account: &T) -> Vec<u8> {
    let mut data = vec![0u8; T::LEN];
    account.pack(&mut data);
    assert_eq!(data[0], T::TAG);
    assert_eq!(&T::unpack(&data).unwrap(), account);
    data
}

#[test]
fn abi_account_layouts_are_pinned() {
    assert_eq!((Config::TAG, Config::LEN), (1, 124));
    assert_eq!((Round::TAG, Round::LEN), (2, 193));
    assert_eq!((Position::TAG, Position::LEN), (3, 75));

    let config = round_trip(&Config {
        authority: key(1),
        resolver: key(2),
        treasury: key(3),
        fee_bps: 0x0102,
        min_bet_lamports: 0x1111_1111_1111_1111,
        max_bet_lamports: 0x2222_2222_2222_2222,
        settlement_grace_seconds: 0x3333_3333_3333_3333,
        bump: 0xEE,
    });
    assert_eq!(config[1..33], [1; 32]);
    assert_eq!(config[33..65], [2; 32]);
    assert_eq!(config[65..97], [3; 32]);
    assert_eq!(config[97..99], [0x02, 0x01]);
    assert_eq!(config[99..107], [0x11; 8]);
    assert_eq!(config[107..115], [0x22; 8]);
    assert_eq!(config[115..123], [0x33; 8]);
    assert_eq!(config[123], 0xEE);

    let round = round_trip(&Round {
        config: key(1),
        mint: key(2),
        pool: key(3),
        price_source: PRICE_SOURCE_GECKO_TERMINAL,
        creator: key(4),
        start_ts: 0x4444_4444_4444_4444,
        status: RoundStatus::Voided,
        open_cap: 0x5555_5555_5555_5555,
        target_cap: 0x5A5A_5A5A_5A5A_5A5A,
        close_cap: 0x6666_6666_6666_6666,
        yes_total_lamports: 0x7777_7777_7777_7777,
        no_total_lamports: 0x8888_8888_8888_8888,
        fee_lamports: 0x9999_9999_9999_9999,
        fee_swept: true,
        open_positions: 0xAAAA_AAAA,
        bump: 0xEE,
    });
    assert_eq!(round[1..33], [1; 32]);
    assert_eq!(round[33..65], [2; 32]);
    assert_eq!(round[65..97], [3; 32]);
    assert_eq!(round[97], 1);
    assert_eq!(round[98..130], [4; 32]);
    assert_eq!(round[130..138], [0x44; 8]);
    assert_eq!(round[138], 4);
    assert_eq!(round[139..147], [0x55; 8]);
    assert_eq!(round[147..155], [0x5A; 8]);
    assert_eq!(round[155..163], [0x66; 8]);
    assert_eq!(round[163..171], [0x77; 8]);
    assert_eq!(round[171..179], [0x88; 8]);
    assert_eq!(round[179..187], [0x99; 8]);
    assert_eq!(round[187], 1);
    assert_eq!(round[188..192], [0xAA; 4]);
    assert_eq!(round[192], 0xEE);
    let mut unknown_status = round.clone();
    unknown_status[138] = 5;
    assert!(Round::unpack(&unknown_status).is_err());

    let position = round_trip(&Position {
        round: key(1),
        user: key(2),
        yes: true,
        amount_lamports: 0x1111_1111_1111_1111,
        bump: 0xEE,
    });
    assert_eq!(position[1..33], [1; 32]);
    assert_eq!(position[33..65], [2; 32]);
    assert_eq!(position[65], 1);
    assert_eq!(position[66..74], [0x11; 8]);
    assert_eq!(position[74], 0xEE);
}

#[test]
fn abi_tags_statuses_and_error_codes_are_pinned() {
    use crate::processor::tag;
    let tags = [
        tag::INITIALIZE_CONFIG,
        tag::PLACE_BET,
        tag::PUBLISH_OPEN_CAP,
        tag::RESOLVE_ROUND,
        tag::EXPIRE_ROUND,
        tag::CLAIM,
        tag::SWEEP_FEES,
        tag::CLOSE_ROUND,
    ];
    assert_eq!(tags, [0, 1, 2, 3, 4, 5, 6, 7]);
    let statuses = [
        RoundStatus::Pending,
        RoundStatus::Open,
        RoundStatus::YesWon,
        RoundStatus::NoWon,
        RoundStatus::Voided,
    ];
    for (index, status) in statuses.into_iter().enumerate() {
        assert_eq!(status as usize, index);
    }
    assert_eq!((PRICE_SOURCE_PUMP, PRICE_SOURCE_GECKO_TERMINAL), (0, 1));
    let errors = [
        ErrorCode::InvalidInstruction,
        ErrorCode::InvalidAccount,
        ErrorCode::Unauthorized,
        ErrorCode::InvalidConfig,
        ErrorCode::InvalidPriceSource,
        ErrorCode::InvalidMint,
        ErrorCode::InvalidRoundStart,
        ErrorCode::InvalidMarketCap,
        ErrorCode::RoundNotPending,
        ErrorCode::RoundNotOpen,
        ErrorCode::BettingClosed,
        ErrorCode::BetTooSmall,
        ErrorCode::BetTooLarge,
        ErrorCode::CannotBetBothSides,
        ErrorCode::RoundNotEnded,
        ErrorCode::SettlementWindowClosed,
        ErrorCode::RoundStillActive,
        ErrorCode::RoundAlreadyFinal,
        ErrorCode::RoundNotFinal,
        ErrorCode::NothingToSweep,
        ErrorCode::PositionsOutstanding,
        ErrorCode::FeesOutstanding,
        ErrorCode::InsufficientFunds,
        ErrorCode::MathOverflow,
    ];
    for (index, error) in errors.into_iter().enumerate() {
        assert_eq!(error as usize, index);
    }
}

#[test]
#[allow(deprecated)]
fn hand_encoded_system_instructions_match_the_system_program() {
    use solana_sdk::system_instruction as reference;
    let (from, to, owner) = (key(1), key(2), key(3));
    let pairs = [
        (
            crate::sys::create_account(&from, &to, 1_234_567, 193, &owner),
            reference::create_account(&from, &to, 1_234_567, 193, &owner),
        ),
        (
            crate::sys::assign(&to, &owner),
            reference::assign(&to, &owner),
        ),
        (
            crate::sys::transfer(&from, &to, u64::MAX),
            reference::transfer(&from, &to, u64::MAX),
        ),
        (crate::sys::allocate(&to, 75), reference::allocate(&to, 75)),
    ];
    for (ours, theirs) in pairs {
        assert_eq!(ours.program_id, theirs.program_id);
        assert_eq!(ours.accounts, theirs.accounts);
        assert_eq!(ours.data, theirs.data);
    }
}
