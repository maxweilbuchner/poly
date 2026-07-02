# Contingency Plan

Actionable remediation plan from the 2026-07-02 full repo check. Written so a
future agent session can execute each phase independently. Re-verify each
finding before acting — file/line references reflect the state at v0.5.0.

Baseline at time of writing: `cargo fmt --check`, `cargo clippy --all-targets
-- -D warnings -A clippy::uninlined_format_args`, and `cargo test
--all-targets` (250+ tests) all pass. `cargo audit` passes with 4 ignored
advisories and 6 warning-level advisories, all documented in
`.cargo/audit.toml`.

## Phase 0 — Quick hardening (one short session, no behaviour change)

1. **Redact `Debug` on `EnvCredentials`** (`src/config.rs:99`). The struct
   derives `Debug` with `private_key`, `api_secret`, `api_passphrase` as plain
   `Option<String>`. No call site debug-prints it today, but any future
   `{:?}` (error context, tracing) would leak the wallet private key.
   Fix: replace the derive with a manual `impl Debug` that prints
   `Some(<redacted>)`/`None` per field. Add a unit test asserting the debug
   output does not contain a seeded secret value.
2. **Clean the repo root scratch files.** ~20 untracked JSON dumps (some
   4 MB+) and 5 one-off Python scripts (`scout.py`, `find_markets.py`,
   `filter_markets.py`, `list_dates.py`) sit in the repo root. They are not
   gitignored, so one careless `git add .` commits real position data and a
   stale autonomous-trading script. Confirm with the user, then delete them
   (or move to a gitignored `scratch/`) and add `/*.json` root-level ignores
   (keep `package`-style exceptions as needed).
   Note: `scout.py` also builds a `shell=True` command via f-string from
   API-supplied `token_id` (`scout.py:77-80`) — command injection if the API
   response is ever attacker-influenced — and its CLI arg order no longer
   matches `poly buy <token> <price> <size>`. Prefer deletion over repair.

## Phase 1 — `ethers` → `alloy` migration (the main security debt)

`ethers` 2.0 is unmaintained and transitively pins `reqwest 0.11` +
`tokio-tungstenite 0.20`, dragging in an old rustls stack. This is the root
cause of **all four** ignored RUSTSEC advisories (ring 0.16 panic,
rustls-webpki CRL panic + two name-constraint bypasses) and most of the
warning-level ones (ring, rustls-pemfile, fxhash, instant, paste). See the
rationale block in `.cargo/audit.toml`.

Steps:

1. Inventory `ethers` usage: wallet/key management, EIP-712 typed-data
   signing in `client.rs::place_order`, address derivation, and on-chain
   balance reads via `POLYGON_RPC_URL`. Expect `alloy` equivalents:
   `alloy-signer-local` (wallet), `alloy-sol-types` / `alloy-dyn-abi`
   (EIP-712), `alloy-provider` (RPC).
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
