# Contingency Plan

Actionable remediation plan from the 2026-07-02 full repo check. Written so a
future agent session can execute each phase independently. Re-verify each
finding before acting — file/line references reflect the state at v0.5.0.

Baseline at time of writing: `cargo fmt --check`, `cargo clippy --all-targets
-- -D warnings -A clippy::uninlined_format_args`, and `cargo test
--all-targets` (250+ tests) all pass. `cargo audit` passes with 4 ignored
advisories and 6 warning-level advisories, all documented in
`.cargo/audit.toml`.

## Phase 0 — Quick hardening — DONE 2026-07-02

1. **Redact `Debug` on `EnvCredentials`** — DONE. Replaced the derive with a
   manual `impl Debug` (`src/config.rs`) that reports only presence
   (`Some(<redacted>)`/`None`) per field. Guarded by two new unit tests:
   `debug_never_leaks_secret_values` and `debug_reports_absence_as_none`.
2. **Repo-root scratch files** — DONE (contained, not deleted). Added
   root-anchored `/*.json` and `/*.py` rules to `.gitignore` so a stray
   `git add .` can no longer commit position data or the stale trading
   scripts. Removed the one file that had already been committed,
   `will_search.json` (156 KB of *public* market-search data — no secrets).
   The untracked dumps and scripts were left on disk (deleting untracked,
   un-versioned files is irreversible; that call is the user's).
   **Still open — deletion candidate:** `scout.py` builds a `shell=True`
   command via f-string from API-supplied `token_id` (`scout.py:77-80`,
   command-injection pattern) and its CLI arg order no longer matches
   `poly buy <token> <price> <size>`. It is now gitignored but still on disk;
   recommend the user delete it rather than repair.

## Phase 1 — `ethers` → `alloy` migration (the main security debt)

`ethers` 2.0 is unmaintained and transitively pins `reqwest 0.11` +
`tokio-tungstenite 0.20`, dragging in an old rustls stack. This is the root
cause of **all four** ignored RUSTSEC advisories (ring 0.16 panic,
rustls-webpki CRL panic + two name-constraint bypasses) and most of the
warning-level ones (ring, rustls-pemfile, fxhash, instant, paste). See the
rationale block in `.cargo/audit.toml`.

### Concrete `ethers` inventory (v0.5.0, gathered 2026-07-02)

Single dependency line: `Cargo.toml:31` —
`ethers = { version = "2.0", features = ["abigen", "rustls"] }`.

Only two source files touch it (`src/client.rs`, 22 refs; `src/setup.rs`,
1 ref). Grouped by concern, with `alloy` targets:

- **Wallet / signing** — `LocalWallet::from_str` (`client.rs:366,419`),
  `wallet.sign_hash(digest)` (`client.rs:1467,1982`), `Signer` trait,
  `with_chain_id` (`client.rs:1648`). Also `setup.rs:172`
  (`LocalWallet::from_str` for key validation in the wizard).
  → `alloy-signer-local` (`PrivateKeySigner`) + `alloy-signer` (`sign_hash`).
- **Primitive types** — `H160`, `U256` used throughout for addresses,
  amounts, salt, token id (`client.rs:95-98,126,132,164-188,860-886,
  1407-1481,1644-1653,1935-1970`). → `alloy-primitives` (`Address`, `U256`).
  Note `U256::to_big_endian(&mut [u8;32])` and `U256::from_dec_str` have
  direct alloy equivalents but slightly different signatures — check each.
- **Keccak / manual EIP-712** — `ethers::utils::keccak256` (many sites in the
  two hand-rolled digest fns: `order_eip712_digest` around `client.rs:114-188`
  and the CLOB-auth digest around `client.rs:1935-1979`).
  → `alloy_primitives::keccak256`. These are pure functions; migrating them is
  low-risk and directly covered by `tests/signing_tests.rs`.
- **On-chain reads / redemption** — `Provider::<Http>::try_from`
  (`client.rs:368`), `abigen!` for the two contracts (`client.rs:196,204`),
  `SignerMiddleware` (`client.rs:1647-1648`), contract calls for USDC balance
  / allowance (`client.rs:860-886`) and CTF redeem (`client.rs:1644-1653`).
  → `alloy-provider` + `alloy-sol-types` (`sol!` macro replaces `abigen!`).
  This is the largest surface; do it last (see step 3).

Suggested `alloy` deps to add: `alloy-primitives`, `alloy-signer`,
`alloy-signer-local`, `alloy-sol-types`, `alloy-provider`, `alloy-network`
(or the `alloy` umbrella crate with matching features). Pin one workspace
version to avoid primitive-type mismatches.

Steps:

1. Start with types + keccak + the two manual digest functions, which are
   self-contained and fully guarded by `tests/signing_tests.rs`.
2. Migrate signing first. **The regression guard is
   `tests/signing_tests.rs`** — golden EIP-712 digest values must produce
   byte-identical signatures after the migration. Do not touch the golden
   values; if they fail, the migration is wrong, not the tests.
3. Migrate the RPC balance check, then remove `ethers` from `Cargo.toml`
   and verify it is gone from `Cargo.lock` (`cargo tree -i ethers-core`
   should error).
4. Bump `reqwest`/`tokio-tungstenite` to current, run the full CI gate plus
   `cargo audit`, then **re-triage `.cargo/audit.toml`**: every ignore entry
   rooted in ethers should now be deletable. An ignore list that no longer
   matches reality silently masks new advisories.
5. Verify live behaviour where possible: `poly book <token>` (public read)
   and a `--dry-run` order build; note in the commit what could not be
   verified without credentials.

## Phase 2 — `ratatui` 0.27 → current

Clears the `lru` unsoundness warning (RUSTSEC-2026-0002, reachable only via
ratatui's internal cache). Major-version bump with API churn across
`src/tui/`. Do it as its own commit series, screen by screen if needed.
Success criteria: CI gate passes and a manual TUI smoke pass — each tab in
the `Tab` enum renders, resize works, order-entry modal opens/closes.
Remove the `lru` note from `.cargo/audit.toml` afterwards.

## Phase 3 — Optional, lower priority

- **Zeroization:** `ClobAuth` (`src/auth.rs:13`) and the private key are held
  in plain `String`s for the process lifetime. If threat model warrants,
  wrap in `zeroize`/`secrecy` types. Low value while the key also sits in
  `.env` on disk; do not do this before Phase 1 (alloy has native
  `secrecy` integration points).
- **`poly derive-keys` output** (`src/main.rs:1141`) prints the API secret
  and passphrase to stdout by design (the user must copy them). Acceptable;
  optionally add a "clear your scrollback" hint.

## Standing verification gate (every phase)

```bash
cargo fmt -- --check
cargo clippy --all-targets -- -D warnings -A clippy::uninlined_format_args
cargo test --all-targets
cargo audit
```

CI (`.gitlab-ci.yml`) runs all four; a phase is not done until they pass
locally.
