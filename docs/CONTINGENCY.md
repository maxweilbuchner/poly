# Contingency Plan

Actionable remediation plan from the 2026-07-02 full repo check. Written so a
future agent session can execute each phase independently. Re-verify each
finding before acting — file/line references reflect the state at v0.5.0.

Baseline: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings -A
clippy::uninlined_format_args`, and `cargo test --all-targets` (250+ tests)
all pass. After Phase 1, `cargo audit` passes with an **empty** ignore list
(all four previously-ignored advisories eliminated); only warning-level
(non-failing) advisories remain, documented in `.cargo/audit.toml`.

Progress: Phase 0 DONE, Phase 1 DONE, Phase 2 (ratatui) is next.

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

## Phase 1 — `ethers` → `alloy` migration + old-TLS-stack removal — DONE 2026-07-02

Replaced the unmaintained `ethers` 2.0 with `alloy` 2.1 and bumped the two
direct deps (`reqwest` 0.11→0.13, `tokio-tungstenite` 0.20→0.29) that also
pulled the old `rustls` 0.21 / `rustls-webpki` 0.101 / `ring` 0.16 stack.

Outcome:

- `ethers` fully gone (`cargo tree -i ethers-core` errors). All EIP-712
  signing, key handling, `Address`/`U256` primitives, and the
  `sol!`-generated ERC20/ConditionalTokens contract calls now use alloy.
- **All four** previously-ignored RUSTSEC advisories (RUSTSEC-2025-0009 `ring`,
  RUSTSEC-2026-0104/0098/0099 `rustls-webpki`) no longer fire. `.cargo/audit.toml`
  now has an **empty** ignore list and `cargo audit` passes clean. Dependency
  count 565 → 536.
- EIP-712 order digests are byte-identical: the unchanged golden vectors in
  `tests/signing_tests.rs` all pass. The order signature is encoded explicitly
  as `r || s || v` with the legacy `v ∈ {27,28}` convention (see
  `client.rs::eip712_sig_hex`) so signed orders stay wire-compatible with the
  CLOB — this is the one behaviour that could NOT be verified end-to-end
  without live credentials + funds, so treat the first real order after this
  change as the final confirmation.

Landed in commits `f954d0b` (alloy) and `b784adb` (reqwest/tungstenite + audit).

## Phase 2 — `ratatui` 0.27 → 0.30 (NEXT)

Clears the last standing advisory note: `lru` unsoundness (RUSTSEC-2026-0002),
warning-level, reachable only inside ratatui's internal cache.

### Concrete inventory (gathered 2026-07-02)

- Deps (`Cargo.toml`): `ratatui = { version = "0.27", features = ["crossterm"] }`
  and `crossterm = "0.27"`. Targets: `ratatui` **0.30.2**, `crossterm` **0.29**.
  These must move together — ratatui re-exports crossterm, so a version skew
  between our direct `crossterm` and ratatui's causes two incompatible
  `crossterm::event` types. Bump both in one step.
- Footprint: ~20 files under `src/tui/` reference ratatui/crossterm.
- **Known breaking change — `Frame::size()` → `Frame::area()`** (deprecated in
  0.28, removed by 0.30). 5 call sites: `src/tui/ui.rs:23,26,62` and
  `src/tui/screens/weatherbot.rs:587,607`. Mechanical rename.
- Render signatures already use the bare `Frame` (no lifetime/backend generic),
  so the 0.28 `Frame<'a>` → `Frame` change needs no work here — confirmed no
  `Frame<` occurrences in `src/tui/`.
- crossterm surface is standard and low-risk: event types in
  `src/tui/state.rs:4`, `src/tui/keys/mod.rs:3`; terminal/backend setup in
  `src/tui/mod.rs:44,51,103,128` (`CrosstermBackend`, raw-mode enter/leave).
  Watch for crossterm 0.28/0.29 `Event`/`KeyEvent` field or import moves.

Steps:

1. Bump both deps together, `cargo update -p ratatui -p crossterm`, then
   `cargo build` and let the compiler enumerate the remaining breakages
   (expect the 5 `size()` sites first, then any widget/style API drift).
2. Do it as its own commit; if the widget API churn is wide, split by screen.
3. **Success criteria:** full CI gate green (`fmt` / `clippy -D warnings` /
   `test --all-targets`) AND a manual TUI smoke pass — launch `poly` with no
   args, tab through every `Tab` variant (Markets, Positions, Balance,
   Analytics, Observer, WeatherBot, Viewer), resize the terminal, open and
   close the order-entry modal. Rendering is not test-covered, so this manual
   pass is required, not optional.
4. Run `cargo audit`; RUSTSEC-2026-0002 (`lru`) should drop out. Update the
   remaining-advisory note in `.cargo/audit.toml` accordingly.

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
