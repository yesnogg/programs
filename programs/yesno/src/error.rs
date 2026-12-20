use solana_program::program_error::ProgramError;

/// Program errors. The numeric value is the custom error code clients see.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Error {
    /// Instruction data is malformed.
    InvalidInstruction = 0,
    /// An account is not the one this instruction requires.
    InvalidAccount = 1,
    /// A required signature is missing or from the wrong key.
    Unauthorized = 2,
    InvalidConfig = 3,
    /// Pump rounds take no pool; GeckoTerminal rounds need one.
    InvalidPriceSource = 4,
    /// Not an initialized SPL Token or Token-2022 mint.
    InvalidMint = 5,
    /// A round can only be started for the current five-minute UTC interval.
    InvalidRoundStart = 6,
    /// A market cap must be greater than zero and leave room for the target.
    InvalidMarketCap = 7,
    /// The opening market cap was already published.
    RoundNotPending = 8,
    /// The round is not in the state this instruction needs.
    RoundNotOpen = 9,
    BettingClosed = 10,
    BetTooSmall = 11,
    BetTooLarge = 12,
    CannotBetBothSides = 13,
    RoundNotEnded = 14,
    /// Too late to resolve; expire the round for refunds.
    SettlementWindowClosed = 15,
    RoundStillActive = 16,
    RoundAlreadyFinal = 17,
    RoundNotFinal = 18,
    NothingToSweep = 19,
    PositionsOutstanding = 20,
    FeesOutstanding = 21,
    InsufficientFunds = 22,
    MathOverflow = 23,
}

impl From<Error> for ProgramError {
    fn from(error: Error) -> Self {
        ProgramError::Custom(error as u32)
    }
}
