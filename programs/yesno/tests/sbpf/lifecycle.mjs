// Offline LiteSVM fixture using generated signers. No RPC or external wallets.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import {
  appendTransactionMessageInstructions,
  createTransactionMessage,
  generateKeyPairSigner,
  getAddressEncoder,
  getProgramDerivedAddress,
  setTransactionMessageFeePayerSigner,
  signTransactionMessageWithSigners,
} from '@solana/kit';
import { FailedTransactionMetadata, LiteSVM } from 'litesvm';

const programAddress = 'Bjyk9QCqNhZjAwEp5MZnAKnpY3Zsr6g1Nk8boXtgEjTT';
const system = '11111111111111111111111111111111';
const spl = 'TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA';
const loader = 'BPFLoaderUpgradeab1e11111111111111111111111';

const bytes = readFileSync(
  process.argv[2] || new URL('../../../../target/deploy/yesno.so', import.meta.url),
);
assert.equal(bytes.readUInt32LE(48), 3);
console.log('SBPFv3', bytes.length, 'bytes SHA256', createHash('sha256').update(bytes).digest('hex'));

const svm = new LiteSVM();
svm.addProgramWithLoader(programAddress, bytes, loader);
assert.equal(svm.getAccount(programAddress).executable, true);

const key = address => Buffer.from(getAddressEncoder().encode(address));
const pda = (...seeds) => getProgramDerivedAddress({ programAddress, seeds });
const wallet = () => generateKeyPairSigner();
const [authority, keeper, treasury, yes, no, mint] = await Promise.all(Array.from({ length: 6 }, wallet));
const funded = 1_000_000_000n;
for (const user of [authority, keeper, treasury, yes, no]) {
  const result = svm.airdrop(user.address, funded);
  assert(!(result instanceof FailedTransactionMetadata));
}

const mintData = Buffer.alloc(82);
mintData.writeBigUInt64LE(1_000_000_000_000n, 36);
mintData[44] = 6;
mintData[45] = 1;
const rent = size => svm.minimumBalanceForRentExemption(BigInt(size));
svm.setAccount({
  address: mint.address,
  programAddress: spl,
  executable: false,
  data: mintData,
  lamports: rent(82),
});

const balance = user => svm.getBalance(user.address);
const data = (address, size) => {
  const account = svm.getAccount(address);
  assert.equal(account.programAddress, programAddress);
  assert.equal(account.data.length, size);
  return Buffer.from(account.data);
};

function time(unixTimestamp) {
  const clock = svm.getClock();
  clock.unixTimestamp = unixTimestamp;
  svm.setClock(clock);
  svm.expireBlockhash();
}

function u64(x) {
  const b = Buffer.alloc(8);
  b.writeBigUInt64LE(BigInt(x));
  return b;
}

const ro = address => ({ address, role: 0 });
const rw = address => ({ address, role: 1 });
const sign = (s, role = 3) => ({ address: s.address, signer: s, role });
const ix = (tag, accounts, ...args) => ({
  programAddress,
  accounts,
  data: Buffer.concat([Buffer.from([tag]), ...args]),
});

async function run(label, payer, instructions, failCode) {
  let msg = setTransactionMessageFeePayerSigner(payer, createTransactionMessage({ version: 0 }));
  msg = svm.setTransactionMessageLifetimeUsingLatestBlockhash(msg);
  msg = appendTransactionMessageInstructions(instructions, msg);
  const res = svm.sendTransaction(await signTransactionMessageWithSigners(msg));
  if (res instanceof FailedTransactionMetadata) {
    const logs = res.meta().logs().join('\n');
    if (failCode !== undefined && logs.includes('custom program error: 0x' + failCode.toString(16))) {
      console.log(label, 'expected rejection', failCode);
      return;
    }
    throw Error(label + ': ' + res.toString() + '\n' + logs);
  }
  assert.equal(failCode, undefined, 'expected rejection of ' + label);
  assert(res.computeUnitsConsumed() < 100_000n);
  console.log(label, res.computeUnitsConsumed().toString(), 'CU');
}

const [config, bump] = await pda('config', key(authority.address));
const args = Buffer.concat([
  key(keeper.address),
  key(treasury.address),
  Buffer.from([44, 1]),
  u64(1_000_000),
  u64(100_000_000),
  u64(600),
]);
const t0 = 1_800_000_000n;
time(t0);
await run('init', authority, [ix(0, [sign(authority), rw(config), ro(system)], args)]);
assert.deepEqual(
  data(config, 124),
  Buffer.concat([Buffer.from([1]), key(authority.address), args, Buffer.from([bump])]),
);

const stakeY = 2_000_000n;
const stakeN = 3_000_000n;
const fee = 90_000n;
const source = Buffer.alloc(33);

async function roundTest(start, expire) {
  const [round] = await pda(
    'round',
    key(config),
    key(mint.address),
    source.subarray(0, 32),
    source.subarray(32),
    u64(start),
  );
  const position = async user => (await pda('position', key(round), key(user.address)))[0];
  const posY = await position(yes);
  const posN = await position(no);
  const bet = (user, pos, side, amount) =>
    ix(
      1,
      [sign(user), ro(config), ro(mint.address), rw(round), rw(pos), ro(system)],
      source,
      u64(start),
      Buffer.from([side]),
      u64(amount),
    );
  const cap = (tag, user, amount) => ix(tag, [sign(user, 2), ro(config), rw(round)], u64(amount));
  const claim = (user, pos) => ix(5, [rw(user.address), rw(round), rw(pos)]);
  const close = ix(7, [rw(round), rw(yes.address)]);

  time(start + 5n);
  await run('bet YES creates round', yes, [bet(yes, posY, 1, stakeY)]);
  assert.equal(data(round, 193)[138], 0);
  assert.equal(data(posY, 75).readBigUInt64LE(66), stakeY);

  if (!expire) {
    time(start + 20n);
    await run('wrong resolver', no, [cap(2, no, 100_000_000n)], 2);
    await run('publish open', keeper, [cap(2, keeper, 100_000_000n)]);
    assert.equal(data(round, 193)[138], 1);
    assert.equal(data(round, 193).readBigUInt64LE(147), 105_000_000n);
  }

  time(start + 90n);
  await run('bet NO', no, [bet(no, posN, 0, stakeN)]);
  assert.equal(data(posN, 75).readBigUInt64LE(66), stakeN);
  assert.equal(svm.getBalance(round), rent(193) + stakeY + stakeN);

  time(start + 295n);
  await run('lock', yes, [bet(yes, posY, 1, stakeY)], 10);

  const yBal = balance(yes);
  const nBal = balance(no);
  const tBal = balance(treasury);
  time(start + 320n);
  if (expire) {
    await run('expire missing cap', keeper, [ix(4, [ro(config), rw(round)])]);
    assert.equal(data(round, 193)[138], 4);
  } else {
    await run('resolve', keeper, [cap(3, keeper, 105_000_001n)]);
    assert.equal(data(round, 193)[138], 2);
  }
  assert.equal(data(round, 193).readBigUInt64LE(179), expire ? 0n : fee);

  const payout = [claim(yes, posY), claim(no, posN)];
  if (!expire) payout.push(ix(6, [ro(config), rw(round), rw(treasury.address)]));
  await run(expire ? 'refund + close' : 'pay out + sweep fees + close', keeper, [...payout, close]);
  for (const a of [round, posY, posN]) assert.equal(svm.getAccount(a).exists, false);
  assert.equal(balance(yes) - yBal, rent(193) + rent(75) + stakeY + (expire ? 0n : stakeN - fee));
  assert.equal(balance(no) - nBal, rent(75) + (expire ? stakeN : 0n));
  assert.equal(balance(treasury) - tBal, expire ? 0n : fee);
}

await roundTest(t0, false);
await roundTest(t0 + 600n, true);
console.log('PASS: exact payout, fee, refunds, rent returns, both positions and round closed');
