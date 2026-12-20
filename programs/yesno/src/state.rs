//! Accounts and the round state machine.
//!
//! Every rule that decides who can do what, when, and for how much lives in
//! the methods of [`Round`]. They are plain functions over plain data: no
//! accounts, no clock syscalls, no lamport moves. `processor.rs` only loads
//! accounts, calls one of these methods and moves the lamports it authorises,
//! which keeps the whole protocol testable on the host.

use crate::error::Error;
use solana_program::{program_error::ProgramError, pubkey::Pubkey};

/// Market caps are USD amounts with 6 decimals: `1_000_000` is exactly one
/// dollar, so a u64 holds caps up to about $18.4 trillion. A token's market
/// cap is its USD price times its total supply at that moment, as attested by
/// the resolver. No floating point exists anywhere in the program.
pub const MARKET_CAP_SCALE: u64 = 1_000_000;
/// Every round covers one UTC-aligned five-minute interval.
pub const ROUND_SECONDS: i64 = 300;
/// Betting locks this many seconds before the round's deadline.
pub const BETTING_CUTOFF_SECONDS: i64 = 5;
/// Every round's target is its opening market cap plus this premium (5%). It is
/// applied by the program, so the resolver cannot choose a different target.
pub const TARGET_PREMIUM_BPS: u128 = 500;
/// The fee is charged on the losing pool only and can never exceed 10%.
pub const MAX_FEE_BPS: u16 = 1_000;
pub const BPS_DENOMINATOR: u128 = 10_000;
/// The resolver has at most this long after a deadline to publish the close.
pub const MAX_SETTLEMENT_GRACE_SECONDS: i64 = 24 * 60 * 60;

/// Pump candles are mint-wide: `pool` must be the default (all-zero) key.
pub const PRICE_SOURCE_PUMP: u8 = 0;
/// One specific GeckoTerminal pool: `pool` must be that pool's address.
pub const PRICE_SOURCE_GECKO_TERMINAL: u8 = 1;

type Result<T> = core::result::Result<T, ProgramError>;

fn ensure(condition: bool, error: Error) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(error.into())
    }
}

// --- Serialization -----------------------------------------------------------
// Accounts are fixed-size, little-endian and unpadded. The first byte names the
// account type. ABI.md lists every offset and `tests.rs` pins them.

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn bytes<const N: usize>(&mut self) -> [u8; N] {
        let (head, tail) = self.0.split_at(N);
        self.0 = tail;
        head.try_into().unwrap()
    }
    fn key(&mut self) -> Pubkey {
        Pubkey::new_from_array(self.bytes())
    }
    fn u8(&mut self) -> u8 {
        self.bytes::<1>()[0]
    }
}

struct Writer<'a>(&'a mut [u8]);

impl Writer<'_> {
    fn put(&mut self, bytes: &[u8]) {
        let (head, tail) = core::mem::take(&mut self.0).split_at_mut(bytes.len());
        head.copy_from_slice(bytes);
        self.0 = tail;
    }
}

/// A fixed-size program account.
pub trait Account: Sized {
    const TAG: u8;
    const LEN: usize;
    /// `data` is exactly `LEN` bytes and starts with `TAG`.
    fn unpack(data: &[u8]) -> Result<Self>;
    fn pack(&self, data: &mut [u8]);
}

/// Operator settings: who resolves rounds, where fees go, and the stake limits.
/// Written once by `initialize_config` and never changed, so the terms of a
/// round cannot move under its bettors.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub authority: Pubkey,
    /// Signs the opening and closing market cap of every round.
    pub resolver: Pubkey,
    /// Receives fees. Must be able to hold lamports (keep it rent-exempt).
    pub treasury: Pubkey,
    pub fee_bps: u16,
    /// Smallest single deposit.
    pub min_bet_lamports: u64,
    /// Largest total position one wallet may hold in one round.
    pub max_bet_lamports: u64,
    pub settlement_grace_seconds: i64,
    pub bump: u8,
}

impl Account for Config {
    const TAG: u8 = 1;
    const LEN: usize = 124;

    fn unpack(data: &[u8]) -> Result<Self> {
        let mut r = Reader(&data[1..]);
        Ok(Self {
            authority: r.key(),
            resolver: r.key(),
            treasury: r.key(),
            fee_bps: u16::from_le_bytes(r.bytes()),
            min_bet_lamports: u64::from_le_bytes(r.bytes()),
            max_bet_lamports: u64::from_le_bytes(r.bytes()),
            settlement_grace_seconds: i64::from_le_bytes(r.bytes()),
            bump: r.u8(),
        })
    }

    fn pack(&self, data: &mut [u8]) {
        let mut w = Writer(data);
        w.put(&[Self::TAG]);
        w.put(self.authority.as_ref());
        w.put(self.resolver.as_ref());
        w.put(self.treasury.as_ref());
        w.put(&self.fee_bps.to_le_bytes());
        w.put(&self.min_bet_lamports.to_le_bytes());
        w.put(&self.max_bet_lamports.to_le_bytes());
        w.put(&self.settlement_grace_seconds.to_le_bytes());
        w.put(&[self.bump]);
    }
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        ensure(
            self.resolver != Pubkey::default()
                && self.treasury != Pubkey::default()
                && self.fee_bps <= MAX_FEE_BPS
                && self.min_bet_lamports > 0
                && self.min_bet_lamports <= self.max_bet_lamports
                && (1..=MAX_SETTLEMENT_GRACE_SECONDS).contains(&self.settlement_grace_seconds),
            Error::InvalidConfig,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RoundStatus {
    /// Taking bets; the resolver has not published the opening market cap yet.
    Pending = 0,
    /// Opening market cap and target are on-chain; bets continue until the cutoff.
    Open = 1,
    /// Closed above the target. YES positions are paid.
    YesWon = 2,
    /// Closed at or below the target. NO positions are paid.
    NoWon = 3,
    /// Every stake is refunded in full and no fee is charged.
    Voided = 4,
}

impl RoundStatus {
    pub fn is_final(self) -> bool {
        matches!(self, Self::YesWon | Self::NoWon | Self::Voided)
    }

    fn from_u8(value: u8) -> Result<Self> {
        Ok(match value {
            0 => Self::Pending,
            1 => Self::Open,
            2 => Self::YesWon,
            3 => Self::NoWon,
            4 => Self::Voided,
            _ => return Err(ProgramError::InvalidAccountData),
        })
    }
}

/// One five-minute round for one token and price source. The account also
/// holds the stakes: its balance is always rent + unpaid stakes and winnings +
/// unswept fee.
#[derive(Clone, Debug, PartialEq)]
pub struct Round {
    pub config: Pubkey,
    pub mint: Pubkey,
    pub pool: Pubkey,
    pub price_source: u8,
    /// The first bettor: paid the rent and gets it back when the round closes.
    pub creator: Pubkey,
    /// Aligned to `ROUND_SECONDS`. The deadline is `start_ts + ROUND_SECONDS`.
    pub start_ts: i64,
    pub status: RoundStatus,
    /// Market cap at `start_ts`, in `MARKET_CAP_SCALE` units. Zero while `Pending`.
    pub open_cap: u64,
    /// The market cap to beat: `open_cap` plus `TARGET_PREMIUM_BPS`, computed by
    /// the program when the opening cap is published. Zero while `Pending`.
    pub target_cap: u64,
    /// Market cap at the deadline. Zero until the resolver publishes it.
    pub close_cap: u64,
    pub yes_total_lamports: u64,
    pub no_total_lamports: u64,
    /// Fee assessed at resolution. Fixed from then on so every claim agrees.
    pub fee_lamports: u64,
    pub fee_swept: bool,
    /// Position accounts that still exist. The round can close at zero.
    pub open_positions: u32,
    pub bump: u8,
}

impl Account for Round {
    const TAG: u8 = 2;
    const LEN: usize = 193;

    fn unpack(data: &[u8]) -> Result<Self> {
        let mut r = Reader(&data[1..]);
        Ok(Self {
            config: r.key(),
            mint: r.key(),
            pool: r.key(),
            price_source: r.u8(),
            creator: r.key(),
            start_ts: i64::from_le_bytes(r.bytes()),
            status: RoundStatus::from_u8(r.u8())?,
            open_cap: u64::from_le_bytes(r.bytes()),
            target_cap: u64::from_le_bytes(r.bytes()),
            close_cap: u64::from_le_bytes(r.bytes()),
            yes_total_lamports: u64::from_le_bytes(r.bytes()),
            no_total_lamports: u64::from_le_bytes(r.bytes()),
            fee_lamports: u64::from_le_bytes(r.bytes()),
            fee_swept: r.u8() != 0,
            open_positions: u32::from_le_bytes(r.bytes()),
            bump: r.u8(),
        })
    }

    fn pack(&self, data: &mut [u8]) {
        let mut w = Writer(data);
        w.put(&[Self::TAG]);
        w.put(self.config.as_ref());
        w.put(self.mint.as_ref());
        w.put(self.pool.as_ref());
        w.put(&[self.price_source]);
        w.put(self.creator.as_ref());
        w.put(&self.start_ts.to_le_bytes());
        w.put(&[self.status as u8]);
        w.put(&self.open_cap.to_le_bytes());
        w.put(&self.target_cap.to_le_bytes());
        w.put(&self.close_cap.to_le_bytes());
        w.put(&self.yes_total_lamports.to_le_bytes());
        w.put(&self.no_total_lamports.to_le_bytes());
        w.put(&self.fee_lamports.to_le_bytes());
        w.put(&[u8::from(self.fee_swept)]);
        w.put(&self.open_positions.to_le_bytes());
        w.put(&[self.bump]);
    }
}

/// One wallet's stake on one side of one round. Closed by `claim`.
#[derive(Clone, Debug, PartialEq)]
pub struct Position {
    pub round: Pubkey,
    pub user: Pubkey,
    pub yes: bool,
    pub amount_lamports: u64,
    pub bump: u8,
}

impl Account for Position {
    const TAG: u8 = 3;
    const LEN: usize = 75;

    fn unpack(data: &[u8]) -> Result<Self> {
        let mut r = Reader(&data[1..]);
        Ok(Self {
            round: r.key(),
            user: r.key(),
            yes: r.u8() != 0,
            amount_lamports: u64::from_le_bytes(r.bytes()),
            bump: r.u8(),
        })
    }

    fn pack(&self, data: &mut [u8]) {
        let mut w = Writer(data);
        w.put(&[Self::TAG]);
        w.put(self.round.as_ref());
        w.put(self.user.as_ref());
        w.put(&[u8::from(self.yes)]);
        w.put(&self.amount_lamports.to_le_bytes());
        w.put(&[self.bump]);
    }
}

// --- Rules -------------------------------------------------------------------

/// Pump prices are mint-wide and carry no pool; GeckoTerminal prices belong to
/// exactly one pool. Anything else would make a round's address ambiguous.
pub fn validate_price_source(price_source: u8, pool: &Pubkey) -> Result<()> {
    let has_pool = *pool != Pubkey::default();
    ensure(
        (price_source == PRICE_SOURCE_PUMP && !has_pool)
            || (price_source == PRICE_SOURCE_GECKO_TERMINAL && has_pool),
        Error::InvalidPriceSource,
    )
}

/// A round comes into existence with its first bet, and only for the UTC
/// interval in progress, before that interval's betting cutoff.
pub fn validate_round_start(start_ts: i64, now: i64) -> Result<()> {
    ensure(
        now > 0 && start_ts > 0 && start_ts == now - now % ROUND_SECONDS,
        Error::InvalidRoundStart,
    )?;
    ensure(
        now < start_ts + ROUND_SECONDS - BETTING_CUTOFF_SECONDS,
        Error::BettingClosed,
    )
}

/// `open_cap` plus `TARGET_PREMIUM_BPS`, rounded down. Computed in u128, so
/// it is exact; an opening cap too large for its target to fit a u64 is refused.
pub fn target_for(open_cap: u64) -> Result<u64> {
    let open = u128::from(open_cap);
    u64::try_from(open + open * TARGET_PREMIUM_BPS / BPS_DENOMINATOR)
        .map_err(|_| Error::InvalidMarketCap.into())
}

/// `floor(pool * fee_bps / 10_000)`. A u64 times a u16 cannot overflow u128,
/// and with `fee_bps <= 10_000` the result never exceeds `pool`.
pub fn fee_on(pool: u64, fee_bps: u16) -> u64 {
    (u128::from(pool) * u128::from(fee_bps) / BPS_DENOMINATOR) as u64
}

impl Round {
    pub fn new(
        config: Pubkey,
        mint: Pubkey,
        pool: Pubkey,
        price_source: u8,
        creator: Pubkey,
        start_ts: i64,
        bump: u8,
    ) -> Self {
        Self {
            config,
            mint,
            pool,
            price_source,
            creator,
            start_ts,
            status: RoundStatus::Pending,
            open_cap: 0,
            target_cap: 0,
            close_cap: 0,
            yes_total_lamports: 0,
            no_total_lamports: 0,
            fee_lamports: 0,
            fee_swept: false,
            open_positions: 0,
            bump,
        }
    }

    /// The instant the closing market cap is taken.
    pub fn deadline(&self) -> i64 {
        self.start_ts + ROUND_SECONDS
    }

    /// The first instant at which bets, and a late opening market cap, are refused.
    pub fn betting_close(&self) -> i64 {
        self.deadline() - BETTING_CUTOFF_SECONDS
    }

    /// The last instant at which the resolver may publish the close.
    fn settlement_deadline(&self, config: &Config) -> i64 {
        self.deadline() + config.settlement_grace_seconds
    }

    /// Resolver publishes the market cap at `start_ts`; the program derives
    /// the target from it. It must arrive before betting locks, so the target
    /// is always committed on-chain before the outcome can be known.
    pub fn publish_open_cap(&mut self, open_cap: u64, now: i64) -> Result<()> {
        ensure(self.status == RoundStatus::Pending, Error::RoundNotPending)?;
        ensure(now < self.betting_close(), Error::BettingClosed)?;
        ensure(open_cap > 0, Error::InvalidMarketCap)?;
        self.target_cap = target_for(open_cap)?;
        self.open_cap = open_cap;
        self.status = RoundStatus::Open;
        Ok(())
    }

    /// Adds `amount` to `position` on side `yes`.
    ///
    /// Betting does not wait for the opening market cap: the target is fixed
    /// by rule (opening market cap + 5%) from the moment the round starts.
    pub fn record_bet(
        &mut self,
        position: &mut Position,
        yes: bool,
        amount: u64,
        config: &Config,
        now: i64,
    ) -> Result<()> {
        ensure(
            matches!(self.status, RoundStatus::Pending | RoundStatus::Open),
            Error::RoundNotOpen,
        )?;
        ensure(now < self.betting_close(), Error::BettingClosed)?;
        ensure(amount >= config.min_bet_lamports, Error::BetTooSmall)?;
        let first_deposit = position.amount_lamports == 0;
        ensure(
            first_deposit || position.yes == yes,
            Error::CannotBetBothSides,
        )?;
        let stake = position
            .amount_lamports
            .checked_add(amount)
            .ok_or(Error::MathOverflow)?;
        ensure(stake <= config.max_bet_lamports, Error::BetTooLarge)?;
        // Both pools together must fit in u64 so later sums cannot overflow.
        (self.yes_total_lamports + self.no_total_lamports)
            .checked_add(amount)
            .ok_or(Error::MathOverflow)?;

        if first_deposit {
            self.open_positions = self
                .open_positions
                .checked_add(1)
                .ok_or(Error::MathOverflow)?;
        }
        position.yes = yes;
        position.amount_lamports = stake;
        if yes {
            self.yes_total_lamports += amount;
        } else {
            self.no_total_lamports += amount;
        }
        Ok(())
    }

    /// Resolver publishes the market cap at the deadline. YES wins when it is
    /// strictly above the target; otherwise NO wins. If nobody backed the
    /// winning side the round is voided and every stake is refunded.
    ///
    /// The fee is a share of the losing pool, fixed here once and for all.
    pub fn resolve(&mut self, close_cap: u64, config: &Config, now: i64) -> Result<()> {
        ensure(self.status == RoundStatus::Open, Error::RoundNotOpen)?;
        ensure(now >= self.deadline(), Error::RoundNotEnded)?;
        ensure(
            now <= self.settlement_deadline(config),
            Error::SettlementWindowClosed,
        )?;
        self.close_cap = close_cap;
        let (outcome, winning_pool, losing_pool) = if close_cap > self.target_cap {
            (
                RoundStatus::YesWon,
                self.yes_total_lamports,
                self.no_total_lamports,
            )
        } else {
            (
                RoundStatus::NoWon,
                self.no_total_lamports,
                self.yes_total_lamports,
            )
        };
        if winning_pool == 0 {
            self.status = RoundStatus::Voided;
        } else {
            self.status = outcome;
            self.fee_lamports = fee_on(losing_pool, config.fee_bps);
        }
        Ok(())
    }

    /// Anyone may void a round the resolver abandoned: one whose opening cap
    /// was not published before betting locked, or whose close was not
    /// published within the grace period. Every stake becomes refundable.
    pub fn expire(&mut self, config: &Config, now: i64) -> Result<()> {
        let abandoned = match self.status {
            RoundStatus::Pending => now >= self.betting_close(),
            RoundStatus::Open => now > self.settlement_deadline(config),
            _ => return Err(Error::RoundAlreadyFinal.into()),
        };
        ensure(abandoned, Error::RoundStillActive)?;
        self.status = RoundStatus::Voided;
        Ok(())
    }

    /// What `position` is owed once the round is final. Winners get their
    /// stake back plus their share of the losing pool after the fee; losers
    /// get nothing; a voided round refunds the stake.
    ///
    /// Shares round down, so the sum of all payouts never exceeds the pools.
    pub fn payout(&self, position: &Position) -> Result<u64> {
        let (winning_pool, losing_pool) = match self.status {
            RoundStatus::Pending | RoundStatus::Open => return Err(Error::RoundNotFinal.into()),
            RoundStatus::Voided => return Ok(position.amount_lamports),
            RoundStatus::YesWon => (self.yes_total_lamports, self.no_total_lamports),
            RoundStatus::NoWon => (self.no_total_lamports, self.yes_total_lamports),
        };
        if position.yes != (self.status == RoundStatus::YesWon) {
            return Ok(0);
        }
        // `resolve` guarantees winning_pool > 0 and fee <= losing_pool.
        let distributable = u128::from(losing_pool - self.fee_lamports);
        let winnings =
            u128::from(position.amount_lamports) * distributable / u128::from(winning_pool);
        // winnings <= distributable <= u64::MAX, and stake + winnings <= total.
        Ok(position.amount_lamports + winnings as u64)
    }

    /// Books a claimed position: its account is about to be closed.
    pub fn record_claim(&mut self) -> Result<()> {
        self.open_positions = self
            .open_positions
            .checked_sub(1)
            .ok_or(Error::MathOverflow)?;
        Ok(())
    }

    /// Marks the fee as paid out and returns the amount owed to the treasury.
    pub fn take_fee(&mut self) -> Result<u64> {
        ensure(self.status.is_final(), Error::RoundNotFinal)?;
        ensure(
            self.fee_lamports > 0 && !self.fee_swept,
            Error::NothingToSweep,
        )?;
        self.fee_swept = true;
        Ok(self.fee_lamports)
    }

    /// A round may be closed, returning its rent to the creator, once it is
    /// final, every position has been claimed and the fee has been paid out.
    pub fn assert_closable(&self) -> Result<()> {
        ensure(self.status.is_final(), Error::RoundNotFinal)?;
        ensure(self.open_positions == 0, Error::PositionsOutstanding)?;
        ensure(
            self.fee_lamports == 0 || self.fee_swept,
            Error::FeesOutstanding,
        )
    }
}
