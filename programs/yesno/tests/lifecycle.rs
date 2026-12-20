//! Runs the program's real instructions, with real account validation, CPIs
//! and lamport movement, inside an in-process Solana runtime. The clock is set
//! explicitly, so every time gate is exercised on both sides.

use yesno::error::Error as ErrorCode;
use yesno::processor::tag;
use yesno::state::*;
use solana_program_test::{processor, BanksClientError, ProgramTest, ProgramTestContext};
// solana-sdk still re-exports the system program helpers, just with a notice.
#[allow(deprecated)]
use solana_sdk::{
    account::Account as SolanaAccount,
    clock::Clock,
    instruction::{AccountMeta, Instruction, InstructionError},
    pubkey::Pubkey,
    signature::{Keypair, Signer},
    system_instruction, system_program,
    transaction::{Transaction, TransactionError},
};

const SOL: u64 = 1_000_000_000;
const START: i64 = 1_800_000_000 - 1_800_000_000 % ROUND_SECONDS;
const DEADLINE: i64 = START + ROUND_SECONDS;
const OPEN: u64 = 68_400_032_952; // a $68,400.032952 market cap
const TARGET: u64 = 71_820_034_599; // OPEN + 5%, rounded down
const FEE_BPS: u16 = 300;
const GRACE: i64 = 600;
const SPL_TOKEN: Pubkey = Pubkey::from_str_const("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA");
const TOKEN_2022: Pubkey = Pubkey::from_str_const("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb");
const NO_POOL: Pubkey = Pubkey::new_from_array([0; 32]);

/// One token and price source: what the app calls a market.
#[derive(Clone, Copy)]
struct Market {
    mint: Pubkey,
    pool: Pubkey,
    price_source: u8,
}

struct World {
    ctx: ProgramTestContext,
    resolver: Keypair,
    treasury: Pubkey,
    config: Pubkey,
    market: Market,
    /// Running the compiled SBF binary rather than the host build.
    sbf: bool,
}

/// Every instruction must stay far inside the default 200,000 compute units.
/// Metered only when the SBF binary runs (`SBF_OUT_DIR` points at it).
const COMPUTE_BUDGET: u64 = 100_000;

/// Set `SBF_OUT_DIR` to the directory holding `yesno.so` (e.g.
/// `target/deploy` after `cargo build-sbf`) to run these tests against the
/// deployable binary instead of the host build.
fn sbf_binary() -> bool {
    std::env::var_os("SBF_OUT_DIR").is_some() || std::env::var_os("BPF_OUT_DIR").is_some()
}

fn pda(seeds: &[&[u8]]) -> Pubkey {
    Pubkey::find_program_address(seeds, &yesno::ID).0
}

fn round_address(config: &Pubkey, market: &Market, start_ts: i64) -> Pubkey {
    pda(&[
        b"round",
        config.as_ref(),
        market.mint.as_ref(),
        market.pool.as_ref(),
        &[market.price_source],
        &start_ts.to_le_bytes(),
    ])
}

fn position_address(round: &Pubkey, user: &Pubkey) -> Pubkey {
    pda(&[b"position", round.as_ref(), user.as_ref()])
}

fn ix(tag: u8, args: &[u8], accounts: Vec<AccountMeta>) -> Instruction {
    let mut data = vec![tag];
    data.extend_from_slice(args);
    Instruction {
        program_id: yesno::ID,
        accounts,
        data,
    }
}

#[allow(clippy::too_many_arguments)]
fn bet_ix(
    config: Pubkey,
    market: &Market,
    round: Pubkey,
    user: Pubkey,
    position: Pubkey,
    start_ts: i64,
    yes: bool,
    amount: u64,
) -> Instruction {
    let mut args = market.pool.to_bytes().to_vec();
    args.push(market.price_source);
    args.extend_from_slice(&start_ts.to_le_bytes());
    args.push(u8::from(yes));
    args.extend_from_slice(&amount.to_le_bytes());
    ix(
        tag::PLACE_BET,
        &args,
        vec![
            AccountMeta::new(user, true),
            AccountMeta::new_readonly(config, false),
            AccountMeta::new_readonly(market.mint, false),
            AccountMeta::new(round, false),
            AccountMeta::new(position, false),
            AccountMeta::new_readonly(system_program::ID, false),
        ],
    )
}

fn cap_ix(
    tag: u8,
    resolver: Pubkey,
    config: Pubkey,
    round: Pubkey,
    market_cap: u64,
) -> Instruction {
    ix(
        tag,
        &market_cap.to_le_bytes(),
        vec![
            AccountMeta::new_readonly(resolver, true),
            AccountMeta::new_readonly(config, false),
            AccountMeta::new(round, false),
        ],
    )
}

fn claim_ix(user: Pubkey, round: Pubkey, position: Pubkey) -> Instruction {
    ix(
        tag::CLAIM,
        &[],
        vec![
            AccountMeta::new(user, false),
            AccountMeta::new(round, false),
            AccountMeta::new(position, false),
        ],
    )
}

fn mint_account(owner: Pubkey) -> SolanaAccount {
    let mut data = vec![0u8; 82];
    data[45] = 1; // is_initialized
    SolanaAccount {
        lamports: SOL,
        data,
        owner,
        ..SolanaAccount::default()
    }
}

impl World {
    async fn new() -> Self {
        let mut test = ProgramTest::new(
            "yesno",
            yesno::ID,
            processor!(yesno::process_instruction),
        );
        let sbf = sbf_binary();
        test.prefer_bpf(sbf);
        let mint = Pubkey::new_unique();
        test.add_account(mint, mint_account(SPL_TOKEN));
        // Wrapped SOL is a real mint under both token programs, and is refused.
        test.add_account(yesno::mint::NATIVE_MINT, mint_account(SPL_TOKEN));
        test.add_account(
            yesno::mint::NATIVE_MINT_2022,
            mint_account(TOKEN_2022),
        );
        let treasury = Pubkey::new_unique();
        test.add_account(
            treasury,
            SolanaAccount {
                lamports: SOL,
                ..SolanaAccount::default()
            },
        );
        let ctx = test.start_with_context().await;
        let resolver = Keypair::new();
        let authority = ctx.payer.pubkey();
        let config = pda(&[b"config", authority.as_ref()]);
        let market = Market {
            mint,
            pool: NO_POOL,
            price_source: PRICE_SOURCE_PUMP,
        };
        let mut world = Self {
            ctx,
            resolver,
            treasury,
            config,
            market,
            sbf,
        };
        world.fund(&world.resolver.pubkey(), SOL).await;
        world.set_time(START - 10).await;
        let init = world.init_config_ix(authority, FEE_BPS);
        world.send(&[init], &[]).await.unwrap();
        world
    }

    fn init_config_ix(&self, authority: Pubkey, fee_bps: u16) -> Instruction {
        let mut args = self.resolver.pubkey().to_bytes().to_vec();
        args.extend_from_slice(self.treasury.as_ref());
        args.extend_from_slice(&fee_bps.to_le_bytes());
        args.extend_from_slice(&(SOL / 1_000).to_le_bytes());
        args.extend_from_slice(&(10 * SOL).to_le_bytes());
        args.extend_from_slice(&GRACE.to_le_bytes());
        ix(
            tag::INITIALIZE_CONFIG,
            &args,
            vec![
                AccountMeta::new(authority, true),
                AccountMeta::new(pda(&[b"config", authority.as_ref()]), false),
                AccountMeta::new_readonly(system_program::ID, false),
            ],
        )
    }

    fn round_of(&self, start_ts: i64) -> Pubkey {
        round_address(&self.config, &self.market, start_ts)
    }

    async fn set_time(&mut self, unix_timestamp: i64) {
        let mut clock: Clock = self.ctx.banks_client.get_sysvar().await.unwrap();
        clock.unix_timestamp = unix_timestamp;
        self.ctx.set_sysvar(&clock);
    }

    /// Sends one transaction paid by the test payer. Every transaction gets a
    /// fresh blockhash so identical instructions are never deduplicated.
    async fn send(
        &mut self,
        instructions: &[Instruction],
        signers: &[&Keypair],
    ) -> Result<(), BanksClientError> {
        let blockhash = self.ctx.get_new_latest_blockhash().await.unwrap();
        let payer = self.ctx.payer.insecure_clone();
        let mut all: Vec<&Keypair> = vec![&payer];
        all.extend_from_slice(signers);
        let tx = Transaction::new_signed_with_payer(
            instructions,
            Some(&payer.pubkey()),
            &all,
            blockhash,
        );
        let outcome = self
            .ctx
            .banks_client
            .process_transaction_with_metadata(tx)
            .await?;
        if let (true, Some(metadata)) = (self.sbf, &outcome.metadata) {
            assert!(
                metadata.compute_units_consumed <= COMPUTE_BUDGET,
                "{} compute units: {:?}",
                metadata.compute_units_consumed,
                metadata.log_messages
            );
        }
        outcome.result.map_err(BanksClientError::TransactionError)
    }

    async fn fund(&mut self, to: &Pubkey, lamports: u64) {
        let transfer = system_instruction::transfer(&self.ctx.payer.pubkey(), to, lamports);
        self.send(&[transfer], &[]).await.unwrap();
    }

    async fn user(&mut self, lamports: u64) -> Keypair {
        let user = Keypair::new();
        self.fund(&user.pubkey(), lamports).await;
        user
    }

    async fn balance(&mut self, address: &Pubkey) -> u64 {
        self.ctx.banks_client.get_balance(*address).await.unwrap()
    }

    async fn exists(&mut self, address: &Pubkey) -> bool {
        self.ctx
            .banks_client
            .get_account(*address)
            .await
            .unwrap()
            .is_some()
    }

    async fn round(&mut self, address: &Pubkey) -> Round {
        let account = self
            .ctx
            .banks_client
            .get_account(*address)
            .await
            .unwrap()
            .expect("round exists");
        assert_eq!(account.owner, yesno::ID);
        assert_eq!(
            (account.data.len(), account.data[0]),
            (Round::LEN, Round::TAG)
        );
        Round::unpack(&account.data).unwrap()
    }

    async fn rent(&mut self, len: usize) -> u64 {
        self.ctx
            .banks_client
            .get_rent()
            .await
            .unwrap()
            .minimum_balance(len)
    }

    async fn publish(&mut self, round: Pubkey, open_cap: u64) -> Result<(), BanksClientError> {
        let resolver = self.resolver.insecure_clone();
        let publish = cap_ix(
            tag::PUBLISH_OPEN_CAP,
            resolver.pubkey(),
            self.config,
            round,
            open_cap,
        );
        self.send(&[publish], &[&resolver]).await
    }

    async fn resolve(&mut self, round: Pubkey, close_cap: u64) -> Result<(), BanksClientError> {
        let resolver = self.resolver.insecure_clone();
        let resolve = cap_ix(
            tag::RESOLVE_ROUND,
            resolver.pubkey(),
            self.config,
            round,
            close_cap,
        );
        self.send(&[resolve], &[&resolver]).await
    }

    /// Bets on this world's market in the round that starts at `start_ts`;
    /// the first bet creates that round.
    async fn bet(
        &mut self,
        user: &Keypair,
        start_ts: i64,
        yes: bool,
        amount: u64,
    ) -> Result<(), BanksClientError> {
        let market = self.market;
        self.bet_in(&market, user, start_ts, yes, amount).await
    }

    async fn bet_in(
        &mut self,
        market: &Market,
        user: &Keypair,
        start_ts: i64,
        yes: bool,
        amount: u64,
    ) -> Result<(), BanksClientError> {
        let round = round_address(&self.config, market, start_ts);
        let position = position_address(&round, &user.pubkey());
        let bet = bet_ix(
            self.config,
            market,
            round,
            user.pubkey(),
            position,
            start_ts,
            yes,
            amount,
        );
        self.send(&[bet], &[user]).await
    }

    /// Settles `user`'s position. The user does not sign: the test payer
    /// submits it, exactly as a keeper would.
    async fn claim(&mut self, user: &Keypair, round: Pubkey) -> Result<(), BanksClientError> {
        let claim = claim_ix(
            user.pubkey(),
            round,
            position_address(&round, &user.pubkey()),
        );
        self.send(&[claim], &[]).await
    }

    async fn expire(&mut self, round: Pubkey) -> Result<(), BanksClientError> {
        let expire = ix(
            tag::EXPIRE_ROUND,
            &[],
            vec![
                AccountMeta::new_readonly(self.config, false),
                AccountMeta::new(round, false),
            ],
        );
        self.send(&[expire], &[]).await
    }

    async fn sweep(&mut self, round: Pubkey, treasury: Pubkey) -> Result<(), BanksClientError> {
        let sweep = ix(
            tag::SWEEP_FEES,
            &[],
            vec![
                AccountMeta::new_readonly(self.config, false),
                AccountMeta::new(round, false),
                AccountMeta::new(treasury, false),
            ],
        );
        self.send(&[sweep], &[]).await
    }

    async fn close(&mut self, round: Pubkey, creator: Pubkey) -> Result<(), BanksClientError> {
        let close = ix(
            tag::CLOSE_ROUND,
            &[],
            vec![
                AccountMeta::new(round, false),
                AccountMeta::new(creator, false),
            ],
        );
        self.send(&[close], &[]).await
    }
}

#[track_caller]
fn assert_custom(result: Result<(), BanksClientError>, expected: u32) {
    match result.unwrap_err().unwrap() {
        TransactionError::InstructionError(_, InstructionError::Custom(code)) => {
            assert_eq!(code, expected, "unexpected program error")
        }
        other => panic!("expected custom error {expected}, got {other:?}"),
    }
}

#[track_caller]
fn assert_program_error(result: Result<(), BanksClientError>, expected: ErrorCode) {
    assert_custom(result, expected as u32);
}

#[tokio::test]
async fn full_round_pays_winners_fee_and_every_rent_deposit() {
    let mut world = World::new().await;
    let round = world.round_of(START);
    let round_rent = world.rent(Round::LEN).await;
    let position_rent = world.rent(Position::LEN).await;
    let alice = world.user(10 * SOL).await;
    let bob = world.user(10 * SOL).await;
    let carol = world.user(10 * SOL).await;

    // A round cannot be started ahead of time, and a failed first bet leaves
    // no account behind.
    assert_program_error(
        world.bet(&alice, START, true, SOL).await,
        ErrorCode::InvalidRoundStart,
    );
    world.set_time(START).await;
    assert_program_error(
        world.bet(&alice, START, true, 1).await,
        ErrorCode::BetTooSmall,
    );
    assert!(!world.exists(&round).await);
    assert_eq!(world.balance(&alice.pubkey()).await, 10 * SOL);

    // The first bet creates the round and stakes in one instruction, before
    // any opening market cap is on-chain. Alice pays the round's rent.
    world.bet(&alice, START, true, 2 * SOL).await.unwrap();
    let state = world.round(&round).await;
    assert_eq!(
        (
            state.status,
            state.creator,
            state.target_cap,
            state.open_positions
        ),
        (RoundStatus::Pending, alice.pubkey(), 0, 1)
    );
    assert_eq!(world.balance(&round).await, round_rent + 2 * SOL);
    assert_eq!(
        world.balance(&alice.pubkey()).await,
        8 * SOL - round_rent - position_rent
    );
    // Others join the same round; nobody can start a second one.
    world.bet(&bob, START, false, 2 * SOL).await.unwrap();
    assert_eq!(world.round(&round).await.creator, alice.pubkey());

    // Only the series' resolver may publish the opening market cap, exactly once.
    // The program derives the target: opening market cap + 5%.
    world.set_time(START + 4).await;
    let impostor = world.user(SOL).await;
    let forged = cap_ix(
        tag::PUBLISH_OPEN_CAP,
        impostor.pubkey(),
        world.config,
        round,
        1,
    );
    assert_program_error(
        world.send(&[forged], &[&impostor]).await,
        ErrorCode::Unauthorized,
    );
    world.publish(round, OPEN).await.unwrap();
    assert_program_error(
        world.publish(round, OPEN + 1).await,
        ErrorCode::RoundNotPending,
    );
    let state = world.round(&round).await;
    assert_eq!(
        (state.status, state.open_cap, state.target_cap),
        (RoundStatus::Open, OPEN, TARGET)
    );

    // More bets: a top-up, a third wallet, and every limit.
    world.bet(&alice, START, true, SOL).await.unwrap();
    world.bet(&carol, START, true, SOL).await.unwrap();
    assert_program_error(
        world.bet(&bob, START, true, SOL).await,
        ErrorCode::CannotBetBothSides,
    );
    assert_program_error(
        world.bet(&bob, START, false, 1).await,
        ErrorCode::BetTooSmall,
    );
    assert_program_error(
        world.bet(&bob, START, false, 9 * SOL).await,
        ErrorCode::BetTooLarge,
    );
    let state = world.round(&round).await;
    assert_eq!(
        (
            state.yes_total_lamports,
            state.no_total_lamports,
            state.open_positions
        ),
        (4 * SOL, 2 * SOL, 3)
    );
    assert_eq!(world.balance(&round).await, round_rent + 6 * SOL);

    // Betting locks five seconds before the deadline.
    world.set_time(DEADLINE - BETTING_CUTOFF_SECONDS).await;
    assert_program_error(
        world.bet(&carol, START, true, SOL).await,
        ErrorCode::BettingClosed,
    );

    // Nothing can be settled, claimed or expired before the deadline.
    world.set_time(DEADLINE - 1).await;
    assert_program_error(
        world.resolve(round, TARGET + 1).await,
        ErrorCode::RoundNotEnded,
    );
    assert_program_error(world.claim(&alice, round).await, ErrorCode::RoundNotFinal);
    assert_program_error(world.expire(round).await, ErrorCode::RoundStillActive);

    // The close is above the target: YES wins.
    world.set_time(DEADLINE).await;
    world.resolve(round, TARGET + 1).await.unwrap();
    assert_program_error(world.resolve(round, TARGET).await, ErrorCode::RoundNotOpen);
    assert_program_error(world.expire(round).await, ErrorCode::RoundAlreadyFinal);
    let fee = 2 * SOL * u64::from(FEE_BPS) / 10_000;
    let state = world.round(&round).await;
    assert_eq!(
        (state.status, state.close_cap, state.fee_lamports),
        (RoundStatus::YesWon, TARGET + 1, fee)
    );

    // Anyone may submit a claim, but it only ever pays the position's owner.
    let stolen = claim_ix(
        bob.pubkey(),
        round,
        position_address(&round, &alice.pubkey()),
    );
    assert_program_error(world.send(&[stolen], &[]).await, ErrorCode::InvalidAccount);

    // The round cannot be closed while anyone is still owed anything.
    assert_program_error(
        world.close(round, alice.pubkey()).await,
        ErrorCode::PositionsOutstanding,
    );

    // Winners: stake + pro-rata share of the losing pool after the fee, plus
    // their position's rent. Alice holds 3/4 of the winning pool; her round
    // rent is still locked in the round.
    let distributable = 2 * SOL - fee;
    world.claim(&alice, round).await.unwrap();
    assert_eq!(
        world.balance(&alice.pubkey()).await,
        10 * SOL + distributable * 3 / 4 - round_rent
    );
    assert!(
        !world
            .exists(&position_address(&round, &alice.pubkey()))
            .await
    );
    // A position is settled exactly once.
    assert!(world.claim(&alice, round).await.is_err());
    world.claim(&carol, round).await.unwrap();
    assert_eq!(
        world.balance(&carol.pubkey()).await,
        10 * SOL + distributable / 4
    );
    // The loser is owed nothing but still recovers the position's rent.
    world.claim(&bob, round).await.unwrap();
    assert_eq!(world.balance(&bob.pubkey()).await, 8 * SOL);
    assert_eq!(world.round(&round).await.open_positions, 0);

    // Fee: only to the recorded treasury, exactly once, and before closing.
    assert_program_error(
        world.close(round, alice.pubkey()).await,
        ErrorCode::FeesOutstanding,
    );
    assert_program_error(
        world.sweep(round, bob.pubkey()).await,
        ErrorCode::InvalidAccount,
    );
    let treasury = world.treasury;
    let treasury_before = world.balance(&treasury).await;
    world.sweep(round, treasury).await.unwrap();
    assert_eq!(world.balance(&treasury).await, treasury_before + fee);
    assert_program_error(
        world.sweep(round, treasury).await,
        ErrorCode::NothingToSweep,
    );
    assert_eq!(world.balance(&round).await, round_rent);

    // Closing is permissionless but pays the rent to the first bettor only.
    assert_program_error(
        world.close(round, bob.pubkey()).await,
        ErrorCode::InvalidAccount,
    );
    world.close(round, alice.pubkey()).await.unwrap();
    assert!(!world.exists(&round).await);
    assert_eq!(
        world.balance(&alice.pubkey()).await,
        10 * SOL + distributable * 3 / 4
    );
    // Every lamport is accounted for: stakes in = payouts + fee out.
    let paid = world.balance(&alice.pubkey()).await
        + world.balance(&bob.pubkey()).await
        + world.balance(&carol.pubkey()).await;
    assert_eq!(paid + fee, 30 * SOL);
}

#[tokio::test]
async fn no_wins_at_or_below_the_target_and_abandoned_rounds_refund() {
    let mut world = World::new().await;
    let treasury = world.treasury;
    let alice = world.user(10 * SOL).await;
    let bob = world.user(10 * SOL).await;

    // The market cap rose, but not by more than 5%: exactly on target is still NO.
    world.set_time(START + 30).await;
    let round = world.round_of(START);
    world.bet(&bob, START, false, 2 * SOL).await.unwrap();
    world.bet(&alice, START, true, 3 * SOL).await.unwrap();
    world.publish(round, OPEN).await.unwrap();
    world.set_time(DEADLINE).await;
    world.resolve(round, TARGET).await.unwrap();
    let fee = 3 * SOL * u64::from(FEE_BPS) / 10_000;
    let state = world.round(&round).await;
    assert_eq!(
        (state.status, state.fee_lamports),
        (RoundStatus::NoWon, fee)
    );
    world.claim(&bob, round).await.unwrap();
    world.claim(&alice, round).await.unwrap();
    // Bob made the first bet, so the round's rent is his and returns at close.
    let round_rent = world.rent(Round::LEN).await;
    assert_eq!(
        world.balance(&bob.pubkey()).await,
        13 * SOL - fee - round_rent
    );
    world.sweep(round, treasury).await.unwrap();
    world.close(round, bob.pubkey()).await.unwrap();
    assert_eq!(world.balance(&bob.pubkey()).await, 13 * SOL - fee);
    assert_eq!(world.balance(&alice.pubkey()).await, 7 * SOL);

    // Round two: the resolver never publishes an opening market cap. Betting locks,
    // the round expires and everyone is refunded in full.
    let second = DEADLINE;
    let round = world.round_of(second);
    world.set_time(second + 1).await;
    world.bet(&alice, second, true, SOL).await.unwrap();
    world.bet(&bob, second, false, 2 * SOL).await.unwrap();
    let before = (
        world.balance(&alice.pubkey()).await,
        world.balance(&bob.pubkey()).await,
    );
    world
        .set_time(second + ROUND_SECONDS - BETTING_CUTOFF_SECONDS - 1)
        .await;
    assert_program_error(world.expire(round).await, ErrorCode::RoundStillActive);
    world
        .set_time(second + ROUND_SECONDS - BETTING_CUTOFF_SECONDS)
        .await;
    assert_program_error(world.publish(round, OPEN).await, ErrorCode::BettingClosed);
    world.expire(round).await.unwrap();
    assert_program_error(
        world.sweep(round, treasury).await,
        ErrorCode::NothingToSweep,
    );
    world.claim(&alice, round).await.unwrap();
    world.claim(&bob, round).await.unwrap();
    world.close(round, alice.pubkey()).await.unwrap();
    assert_eq!(
        world.balance(&alice.pubkey()).await,
        before.0 + SOL + world.rent(Round::LEN).await + world.rent(Position::LEN).await
    );
    assert_eq!(
        world.balance(&bob.pubkey()).await,
        before.1 + 2 * SOL + world.rent(Position::LEN).await
    );
    // A closed round cannot be recreated to replay its interval.
    assert_program_error(
        world.bet(&alice, second, true, SOL).await,
        ErrorCode::BettingClosed,
    );
    assert!(!world.exists(&round).await);

    // Round three: opened, but the close is never published. After the grace
    // period, which belongs to the resolver to the last second, it expires.
    let third = second + ROUND_SECONDS;
    let third_deadline = third + ROUND_SECONDS;
    let round = world.round_of(third);
    world.set_time(third).await;
    world.bet(&alice, third, true, SOL).await.unwrap();
    world.bet(&bob, third, false, SOL).await.unwrap();
    world.publish(round, OPEN).await.unwrap();
    world.set_time(third_deadline + GRACE).await;
    assert_program_error(world.expire(round).await, ErrorCode::RoundStillActive);
    world.set_time(third_deadline + GRACE + 1).await;
    assert_program_error(
        world.resolve(round, TARGET + 1).await,
        ErrorCode::SettlementWindowClosed,
    );
    world.expire(round).await.unwrap();
    assert_eq!(world.round(&round).await.status, RoundStatus::Voided);
    world.claim(&alice, round).await.unwrap();
    world.claim(&bob, round).await.unwrap();
    world.close(round, alice.pubkey()).await.unwrap();
    let total = world.balance(&alice.pubkey()).await + world.balance(&bob.pubkey()).await;
    assert_eq!(total + fee, 20 * SOL);
}

#[tokio::test]
async fn rounds_only_start_in_the_current_interval() {
    let mut world = World::new().await;
    let alice = world.user(10 * SOL).await;
    world.set_time(START + 1).await;
    for start in [
        START - ROUND_SECONDS,
        START + ROUND_SECONDS,
        START + 2 * ROUND_SECONDS,
    ] {
        assert_program_error(
            world.bet(&alice, start, true, SOL).await,
            ErrorCode::InvalidRoundStart,
        );
        let round = world.round_of(start);
        assert!(!world.exists(&round).await);
    }
    // Too late to start the current one once betting has locked.
    world.set_time(DEADLINE - BETTING_CUTOFF_SECONDS).await;
    assert_program_error(
        world.bet(&alice, START, true, SOL).await,
        ErrorCode::BettingClosed,
    );
    assert_eq!(world.balance(&alice.pubkey()).await, 10 * SOL);
}

#[tokio::test]
async fn substituted_accounts_and_bad_inputs_are_rejected() {
    let mut world = World::new().await;
    let alice = world.user(10 * SOL).await;
    world.set_time(START + 1).await;
    world.bet(&alice, START, true, SOL).await.unwrap();
    let round = world.round_of(START);
    let position = position_address(&round, &alice.pubkey());
    let market = world.market;

    // The same token priced by a GeckoTerminal pool is a different market with
    // its own round for the same interval.
    let gecko = Market {
        pool: Pubkey::new_unique(),
        price_source: PRICE_SOURCE_GECKO_TERMINAL,
        ..market
    };
    world
        .bet_in(&gecko, &alice, START, false, SOL)
        .await
        .unwrap();
    let gecko_round = round_address(&world.config, &gecko, START);
    assert_ne!(gecko_round, round);
    assert_eq!(world.round(&gecko_round).await.no_total_lamports, SOL);
    assert_eq!(world.round(&round).await.no_total_lamports, 0);

    // Describing one market while passing another market's round fails, for
    // an existing round and for a round that would have to be created.
    let config = world.config;
    let mismatched = bet_ix(
        config,
        &gecko,
        round,
        alice.pubkey(),
        position,
        START,
        true,
        SOL,
    );
    assert_program_error(
        world.send(&[mismatched], &[&alice]).await,
        ErrorCode::InvalidAccount,
    );
    let bob = world.user(10 * SOL).await;
    let wrong_address = bet_ix(
        config,
        &market,
        Pubkey::new_unique(),
        bob.pubkey(),
        position_address(&round, &bob.pubkey()),
        START,
        true,
        SOL,
    );
    assert_program_error(
        world.send(&[wrong_address], &[&bob]).await,
        ErrorCode::InvalidAccount,
    );
    // A position address that is not the bettor's own.
    let wrong_position = bet_ix(
        config,
        &market,
        round,
        bob.pubkey(),
        position,
        START,
        true,
        SOL,
    );
    assert_program_error(
        world.send(&[wrong_position], &[&bob]).await,
        ErrorCode::InvalidAccount,
    );

    // A second operator's config cannot resolve or expire this config's rounds.
    let other = world.user(10 * SOL).await;
    let other_config = pda(&[b"config", other.pubkey().as_ref()]);
    let mut init = world.init_config_ix(other.pubkey(), 0);
    // Make the impostor the resolver of their own config.
    init.data[1..33].copy_from_slice(other.pubkey().as_ref());
    world.send(&[init.clone()], &[&other]).await.unwrap();
    let foreign = cap_ix(
        tag::PUBLISH_OPEN_CAP,
        other.pubkey(),
        other_config,
        round,
        OPEN,
    );
    assert_program_error(
        world.send(&[foreign], &[&other]).await,
        ErrorCode::InvalidAccount,
    );
    // A config exists once per authority and can never be overwritten.
    assert!(world.send(&[init], &[&other]).await.is_err());
    // The real resolver must actually sign.
    let mut unsigned = cap_ix(
        tag::PUBLISH_OPEN_CAP,
        world.resolver.pubkey(),
        config,
        round,
        OPEN,
    );
    unsigned.accounts[0].is_signer = false;
    assert_program_error(world.send(&[unsigned], &[]).await, ErrorCode::Unauthorized);

    // Only real mints, a pool that matches the price source, and well-formed data.
    let not_a_mint = Market {
        mint: alice.pubkey(),
        ..market
    };
    assert_program_error(
        world.bet_in(&not_a_mint, &bob, START, true, SOL).await,
        ErrorCode::InvalidMint,
    );
    // SOL itself cannot be traded, under either token program.
    for native in [
        yesno::mint::NATIVE_MINT,
        yesno::mint::NATIVE_MINT_2022,
    ] {
        let sol = Market {
            mint: native,
            ..market
        };
        assert_program_error(
            world.bet_in(&sol, &bob, START, true, SOL).await,
            ErrorCode::InvalidMint,
        );
    }
    let pump_with_pool = Market {
        pool: Pubkey::new_unique(),
        ..market
    };
    assert_program_error(
        world.bet_in(&pump_with_pool, &bob, START, true, SOL).await,
        ErrorCode::InvalidPriceSource,
    );
    let mut bad_side = bet_ix(
        config,
        &market,
        round,
        bob.pubkey(),
        position_address(&round, &bob.pubkey()),
        START,
        true,
        SOL,
    );
    bad_side.data[42] = 2;
    assert_program_error(
        world.send(&[bad_side.clone()], &[&bob]).await,
        ErrorCode::InvalidInstruction,
    );
    bad_side.data.push(0);
    assert_program_error(
        world.send(&[bad_side], &[&bob]).await,
        ErrorCode::InvalidInstruction,
    );
    let unknown = ix(200, &[], vec![]);
    assert_program_error(
        world.send(&[unknown], &[]).await,
        ErrorCode::InvalidInstruction,
    );
    assert_eq!(world.balance(&bob.pubkey()).await, 10 * SOL);
}

#[tokio::test]
async fn any_token_program_and_a_prefunded_round_address_work() {
    let mut world = World::new().await;
    let alice = world.user(10 * SOL).await;
    world.set_time(START + 1).await;

    // Somebody sends lamports to the round's future address to block it.
    let round = world.round_of(START);
    world.fund(&round, 1_000_000).await;
    world.bet(&alice, START, true, SOL).await.unwrap();
    let state = world.round(&round).await;
    assert_eq!(
        (state.status, state.yes_total_lamports),
        (RoundStatus::Pending, SOL)
    );
    // The donation counts towards the rent; the stake is held on top of it.
    assert_eq!(
        world.balance(&round).await,
        world.rent(Round::LEN).await + SOL
    );

    // A Token-2022 mint with extensions is a valid token too.
    let token_2022 = TOKEN_2022;
    let mut extended = mint_account(token_2022);
    extended.data.resize(300, 0);
    extended.data[165] = 1; // AccountType::Mint
    let mint = Pubkey::new_unique();
    world.ctx.set_account(&mint, &extended.into());
    let market = Market {
        mint,
        ..world.market
    };
    world
        .bet_in(&market, &alice, START, false, SOL)
        .await
        .unwrap();
    let other = round_address(&world.config, &market, START);
    assert_eq!(world.round(&other).await.mint, mint);
}

#[tokio::test]
async fn one_transaction_cannot_replay_or_alias_accounts() {
    let mut world = World::new().await;
    let round = world.round_of(START);
    let alice = world.user(10 * SOL).await;
    let bob = world.user(10 * SOL).await;
    world.set_time(START).await;

    // The round's own address cannot double as the bettor's position, whether
    // the round is being created or already exists.
    let market = world.market;
    let aliased = bet_ix(
        world.config,
        &market,
        round,
        alice.pubkey(),
        round,
        START,
        true,
        SOL,
    );
    assert!(world
        .send(std::slice::from_ref(&aliased), &[&alice])
        .await
        .is_err());
    assert!(!world.exists(&round).await);
    world.bet(&alice, START, true, SOL).await.unwrap();
    assert_program_error(
        world.send(&[aliased], &[&alice]).await,
        ErrorCode::InvalidAccount,
    );
    world.bet(&bob, START, false, SOL).await.unwrap();

    world.set_time(START + 30).await;
    world.publish(round, OPEN).await.unwrap();
    world.set_time(START + ROUND_SECONDS).await;
    world.resolve(round, TARGET + 1).await.unwrap();

    // Two claims of one position in one transaction: the second finds no
    // position, and the whole transaction is rolled back.
    let alice_position = position_address(&round, &alice.pubkey());
    let claim = claim_ix(alice.pubkey(), round, alice_position);
    let before = world.balance(&alice.pubkey()).await;
    assert!(world
        .send(&[claim.clone(), claim.clone()], &[])
        .await
        .is_err());
    assert_eq!(world.balance(&alice.pubkey()).await, before);

    // Reviving a settled position in the same transaction does not make it
    // claimable again: it is no longer the program's account.
    let payer = world.ctx.payer.pubkey();
    let refund = system_instruction::transfer(&payer, &alice_position, SOL);
    assert!(world
        .send(&[claim.clone(), refund, claim.clone()], &[])
        .await
        .is_err());
    assert_eq!(world.balance(&alice.pubkey()).await, before);

    // Settled properly, a position is gone for good.
    world.send(std::slice::from_ref(&claim), &[]).await.unwrap();
    assert!(!world.exists(&alice_position).await);
    assert!(world.send(&[claim], &[]).await.is_err());

    // A finished round takes no more bets, from a new or an existing bettor.
    assert_program_error(
        world.bet(&bob, START, false, SOL).await,
        ErrorCode::RoundNotOpen,
    );
    let carol = world.user(10 * SOL).await;
    assert_program_error(
        world.bet(&carol, START, true, SOL).await,
        ErrorCode::RoundNotOpen,
    );
}
