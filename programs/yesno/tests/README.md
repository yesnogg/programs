# Build and test YesNo

Run these commands from the repository root. The tests use temporary accounts and a controlled clock. They need no wallet credentials, RPC service or real SOL.

## Run the host tests

Install Rust and Cargo, then run the locked workspace.

```sh
cargo test --workspace --locked
```

- [Unit tests](../src/tests.rs) cover target calculation, time boundaries, fee rounding, mint validation and payout accounting. They also check the account layouts, tags and error codes documented in the [program interface](../ABI.md).
- [Lifecycle tests](lifecycle.rs) execute transactions in `solana-program-test`. They cover complete rounds, top-ups, refunds, expired rounds, account substitution, Token-2022 mints and prefunded addresses.

Leave `SBF_OUT_DIR` and `BPF_OUT_DIR` unset for the host tests. The pinned Rust test runtime predates support for the deployed SBPFv3 format.

## Build the YesNo program for SBPFv3

Use Node.js 24 and Solana platform-tools v1.57. Replace the platform tools path with the directory containing `rust/` and `llvm/`. Once Cargo has fetched the locked dependencies, the [build script](build-sbf-audit.mjs) runs offline.

```sh
cargo fetch --locked
YESNO_PLATFORM_TOOLS=/path/to/platform-tools \
YESNO_AUDIT_TARGET="$PWD/target" \
node programs/yesno/tests/build-sbf-audit.mjs
```

The script targets `sbpfv3-solana-solana`, strips the ELF and checks the format. It writes `target/deploy/yesno.so` and a manifest with source and binary checksums. Keep generated files and signing keys outside version control.

The compiler embeds source paths in the binary. Renaming the crate changed those paths and the binary checksum. The program ID and Rust source are unchanged.

| Build | Bytes | SHA-256 |
| --- | ---: | --- |
| Initial mainnet release | 65,488 | `8ae4a31aa52e8bd990dbc5acefb9f10c31f171de2666d9321ca2e09039418060` |
| Local `yesno.so` build with platform-tools v1.57 | 65,472 | `5ede9fecbb2a3305ec350539e50d6abdb3a15f18b5147f4aeae6f937b4c45977` |

Local checksums can vary with the Cargo dependency path. The test fixture verifies your binary against its own build manifest.

## Test the compiled program

Run the [LiteSVM fixture](sbpf/lifecycle.mjs) against the binary from the previous step.

```sh
npm ci --ignore-scripts --prefix programs/yesno/tests/sbpf
npm test --prefix programs/yesno/tests/sbpf
```

The fixture loads the SBPFv3 program, initializes a configuration and stakes on both sides of two rounds. It checks the resolver signature, timing, target, payouts, fee collection, expiry refunds and returned deposits. Successful transactions must use fewer than 100,000 compute units.
