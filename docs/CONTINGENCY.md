# Contingency Plan

Actionable remediation plan from the 2026-07-02 full repo check. Written so a
future agent session can execute each phase independently. Re-verify each
finding before acting — file/line references reflect the state at v0.5.0.

Baseline: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings -A
clippy::uninlined_format_args`, and `cargo test --all-targets` (250+ tests)
all pass. After Phase 1, `cargo audit` passes with an **empty** ignore list
(all four previously-ignored advisories eliminated); only warning-level
(non-failing) advisories remain, documented in `.cargo/audit.toml`.

Progress: Phases 0–3 all DONE — the security remediation plan is complete.
`cargo audit` passes with an empty ignore list. The release step at the end
of this doc is also DONE — shipped as **v0.6.0 (2026-07-02)**, followed by
**v0.7.0 (2026-07-03)**. Do not re-execute it.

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

## Phase 2 — `ratatui` 0.27 → 0.30 — DONE 2026-07-02

Bumped `ratatui` 0.27 → 0.30.2 and `crossterm` 0.27 → 0.29 together. API
migration for the jump:

- `Frame::size()` → `Frame::area()` (`ui.rs` ×3, weatherbot test draws ×2).
- `Frame::set_cursor(x, y)` → `set_cursor_position((x, y))` (`order.rs` ×2).
- `widgets::block::Title` was removed → right-aligned `Line` via
  `Line::right_aligned()` (`balance.rs` net-worth panel border label).

Cleared the `lru` unsoundness advisory (RUSTSEC-2026-0002) — `cargo audit`
reports no `lru` finding. Added `src/tui/ui.rs` render smoke tests
(`every_tab_renders_without_panic`, `order_entry_overlay_renders_without_panic`)
covering the changed paths, since rendering otherwise had almost no automated
coverage. **Still worth a human eye:** the render tests only assert "no
panic" — visually confirm the Balance net-worth panel's right-aligned
"last tick" label still sits correctly on the border. Landed in `2552cbc`
(bump) and `5c7d4ad` (tests).

## Phase 3 — Optional hardening — DONE 2026-07-02

Nothing here was load-bearing; the security-relevant debt (unmaintained
`ethers`, old TLS stack, `lru`) was already fully cleared by Phases 1–2.

- **Zeroize CLOB secrets** — DONE. `ClobAuth` (`src/auth.rs`) now derives
  `ZeroizeOnDrop` (added the `zeroize` crate), wiping the key/secret/passphrase
  heap buffers when the struct or any clone drops. The EOA key is already
  zeroized by alloy's `PrivateKeySigner`. The Phase 0 redacting `Debug` is
  intact.
- **`poly derive-keys` scrollback hint** — DONE. `cmd_derive_keys`
  (`src/main.rs`) now prints a reminder to clear terminal scrollback after
  copying the secrets.
- **Remaining `cargo audit` warnings are upstream, not actionable here.** Four
  warning-level (non-failing) advisories persist — `derivative`, `paste`,
  `proc-macro-error2` (unmaintained) and `anyhow` RUSTSEC-2026-0190 (downcast
  unsoundness) — all pulled transitively by `alloy`. They clear when alloy
  updates its deps; do not patch or ignore them, just re-check on each `alloy`
  bump.

Landed in `8dc8b68`.

## Plan complete — the security remediation is done

Phases 0–3 are all landed. `cargo audit` passes with an **empty** ignore list,
`ethers`/old-TLS/`lru` are gone, secrets are redacted in `Debug` and zeroized
on drop. There is no Phase 4 of *this* plan.

## Release — DONE (shipped as v0.6.0 on 2026-07-02; v0.7.0 followed on 2026-07-03)

**DONE — kept for historical context only; do not execute.** The steps below
were carried out for v0.6.0, and v0.7.0 has since shipped as well. For any
future release, follow the "Releasing" checklist in `CLAUDE.md`.

1. Bump `version` in `Cargo.toml` `0.5.0` → **`0.6.0`** (minor: no breaking
   CLI/API change, but a substantial dependency swap and a new user-visible
   `derive-keys` hint), then `cargo update -p poly-cli` to sync `Cargo.lock`.
2. Move the `[Unreleased]` entries into a dated `## [0.6.0] - <date>` section
   and add the compare link at the bottom of `CHANGELOG.md`.
3. Commit, push, then **create and push the git tag** (`git tag v0.6.0 &&
   git push origin v0.6.0`) — the tag push is what triggers the CI release
   pipeline. Never skip the tag.

**Before tagging, do the two user-only verifications that Phases 1–2 could not
automate** — they gate confidence in this release:

- **Real signed order** (Phase 1 residual): place one small live order (or a
  `--dry-run` plus a genuine buy with funded credentials). The EIP-712 digests
  are proven byte-identical, and the signature is encoded to match ethers'
  `r||s||v` (v∈{27,28}), but only a live CLOB accept/reject confirms
  wire-compatibility end-to-end.
- **TUI visual pass** (Phase 2 residual): launch `poly`, open the Balance tab,
  and confirm the net-worth panel's right-aligned "last tick" label sits
  correctly on the border after the `block::Title` → `Line` swap. The render
  smoke tests only assert "no panic," not layout.

## Other open items (not phased)

- **`scout.py`** is gitignored (Phase 0) but still on disk. It builds a
  `shell=True` command from an API-supplied `token_id` and its CLI arg order
  is stale. Recommend the user delete it; left in place because deleting an
  untracked file they authored is their call.

## Standing verification gate (every phase)

```bash
cargo fmt -- --check
cargo clippy --all-targets -- -D warnings -A clippy::uninlined_format_args
cargo test --all-targets
cargo audit
```

CI (`.gitlab-ci.yml`) runs all four; a phase is not done until they pass
locally.
