# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Behavioural principles

These override convenience. When a section below conflicts with one of these, the principle wins.

1. **Don't assume. Don't hide confusion. Surface tradeoffs.** If a request is ambiguous or you're guessing at intent, say so before acting. If you're unsure why something works or whether a fix is correct, name the uncertainty out loud. When picking between approaches, state the tradeoff (cost, risk, scope) in one line rather than silently choosing.
2. **Minimum code that solves the problem. Nothing speculative.** No "while I'm here" refactors, no defensive scaffolding for cases that can't happen, no abstractions for a second caller that doesn't exist yet. If the bug is one line, the fix is one line.
3. **Touch only what you must. Clean up only your own mess.** Don't reformat unrelated code, rename unrelated variables, or "improve" files you weren't asked to change. Stage explicitly (`git add <paths>`) — never `-A` / `.`. If you created clutter (scratch files, debug prints, dead branches) while working, remove it before committing.
4. **Define success criteria. Loop until verified.** Before declaring a task done, state what "working" means concretely (a passing test, a specific TUI behaviour, a curl that returns X) and verify it. If you can't verify (e.g. UI-only behaviour, external service), say so explicitly — don't claim success on faith.

## Build & Run

```bash
cargo build --release
cargo run -- <command>          # dev build
./target/release/poly <command> # release build

# Example commands
poly search "Trump" --limit 10
poly market will-trump-win-the-2024-us-presidential-election
poly market 0x<condition-id> --book
poly book <token-id> --label Yes
poly buy <token-id> 10 0.65
poly sell <token-id> 10 0.90 --order-type FOK
poly orders
poly positions
poly rewards                    # live view; prints with --once, --json or when piped
poly rewards 2026-11-01 2026-11-30 --once
poly cancel <order-id>
poly cancel-all
poly balance
poly buy <token-id> 10 0.65 --dry-run
poly collect --once   # when developing, only with XDG_DATA_HOME set to a temp dir — never the real DB
```

## Architecture

Single binary (`poly`) with clap subcommands. All Polymarket API interaction goes through `PolyClient` in `client.rs`.

```
src/
├── main.rs       Command dispatch, client construction, input validation
├── client.rs     PolyClient — Gamma API + CLOB API + EIP-712 order signing
├── auth.rs       HMAC-SHA256 signing for CLOB REST headers
├── config.rs     Env-var + XDG path resolution (single audit point for every env var read)
├── types.rs      Shared data types (Market, Outcome, Order, Position, etc.)
├── display.rs    CLI terminal output (tables, colors)
├── db.rs         SQLite persistence (snapshots, resolutions, calibration)
├── collect.rs    Market snapshot pass shared by the TUI's hourly task and `poly collect`
├── engine/       Strategy engine (`poly engine`, Strategies tab): paper by default, live per strategy
│   ├── mod.rs        Run loop, modes (`strategies_state.json`), single-runner lock, the one machine it runs on (`[engine] host`), the ping after each round (`[engine] ping_url`), quote reconciliation, reports
│   ├── strategy.rs   `Strategy` trait, `Intent`, `TickContext`, `Accrual` — strategies emit intents, the intents they skipped (recorded as rejected), and estimated non-trade income, nothing else
│   ├── registry.rs   `KINDS` (kind → constructor) and the `strategies.toml` loader
│   ├── risk.rs       Per-strategy limits + engine-wide exposure cap (cash in resting buys + cost of shares held, `ledger::portfolio_state`); every intent passes `approve`, and a tripped `loss_stop` (day's loss, kill switch) also takes resting buys off the book
│   ├── favourites.rs `favourites` kind: buy named teams' "win" markets at the ask shortly before kick-off, hold to resolution; no fair-value model; reports its coming games (`Strategy::upcoming`, `upcoming` table) for the Strategies tab
│   ├── follow.rs     `follow` kind: copy chosen wallets' large buys once, at the ask or (`rest_mins`) with a bid resting at the wallet's price, hold to resolution or (`copy_exits`) sell when the wallet sells
│   ├── rewards.rs    `rewards` kind: two-sided quotes in liquidity-reward markets (unquoted ones, or contested with `min_income_per_day`); `recycle_fills` offers filled shares back as one side, from their cost (`offer_price`: 12h at cost, then down 1¢/h, from 24h at the market); a quoted market under the entry bar is switched for one worth twice as much (`Rewards::switch`, a few candidates a tick); `min_age_hours` keeps it out of just-opened markets, but for one at a time on a day under $1; `day_target_usd` stops for the UTC day at a target, quotes only what can still reach the $1 payout floor (split across `max_markets`), and late in a day short of it drops under `min_income_per_day` to rescue the payout — live, both judged on the exchange's count of the day (`/rewards/user`, read each tick by `engine::run`); reward income is an estimate (`accruals`): live at the exchange's reported share (`/rewards/user/percentages`), which also decides whether a quoted market stays; on paper, and to enter, by the formula
│   ├── guard.rs      Quote guard: watches quoted markets on the market WebSocket and wakes the run loop to pull buys when the price runs at them (`Strategy::watches`)
│   ├── broker.rs     Paper fills against the live order book at the market's taker fee; resting (GTC) orders fill from the trade tape (`tape_fill`) on paper; live orders via `place_order`, live resting ones as GTD orders that expire after an hour, read back each tick (`engine::sync_live`)
│   ├── ledger.rs     `engine.db`: intents, fills, resting orders, accruals (and the rate a day they come to), the last note of each strategy, settlement (cashflow accounting)
│   ├── live_rewards.rs How a strategy quoting live for rewards stands, for the Strategies tab and the account strip: markets quoted at what rate, why it is idle, shares held, a row per UTC day (`StrategyReport::live_rewards`, drawn by `tui/screens/live_rewards.rs`)
│   └── stats.rs      Track record and verdict (too short / negative / promising / proven)
├── persist.rs    JSON state persistence (UI state, watchlist, snapshot meta)
├── setup.rs      Interactive setup wizard (CLI + TUI shared logic)
├── error.rs      Typed error handling with actionable messages
├── weather.rs    Weather-market metadata: resolving airport (weather/location.rs,
│                 weather/airports.rs) and the true local end-of-day that replaces
│                 Gamma's noon-UTC endDate placeholder
├── tui/
│   ├── mod.rs        Event loop entry point, tests
│   ├── state.rs      App state, enums, AppEvent
│   ├── alerts.rs     Price alerts: model, prompt parser, crossing check (`App::check_alerts`)
│   ├── events.rs     Event dispatch (AppEvent → state mutations)
│   ├── commands.rs   The one table of key bindings: command palette, help overlay, drift tests
│   ├── keys/         Key bindings and input handling (mod.rs dispatch + per-screen modules)
│   ├── tasks.rs      Background task spawners (API, WS, analytics)
│   ├── ui.rs         Top-level layout, modal overlays
│   ├── theme.rs      Color constants
│   ├── screens/      Tab content (markets, portfolio, strategies, viewer, analytics, setup, etc.); `favourites.rs` is the Strategies pane of a `favourites` strategy; `preview.rs` is the pane beside the Markets list (`App::preview_due` decides when it loads); `rewards.rs` is the standalone live view of `poly rewards`, with its own loop and keys
│   └── widgets/      Reusable components (order book, status bar, tab bar); `account_strip.rs` is the account line under the tabs, on every screen
└── lib.rs
```

## API Layers

**Gamma API** (`https://gamma-api.polymarket.com`) — public, no auth:
- `GET /markets/keyset?closed=<bool>&order=<field>&ascending=<bool>&limit=N&after_cursor=<c>` — market lists (TUI list and snapshots by `volume24hr`, resolutions by `closedTime`; `order=volume` sorts as a string, `volumeNum` numerically). Returns `{markets, next_cursor}`; pass `next_cursor` back as `after_cursor`, and the last page has no `next_cursor`. `limit` is capped at 100, pages are sequential, `offset` is rejected and `active` is ignored. Paging `/markets` by `offset` fails with 422 past 2000.
- `GET /markets?search=<q>&active=true&limit=N` — keyword search
- `GET /markets?condition_ids=<cid>&closed=<bool>` — market by condition ID (`acceptingOrdersTimestamp` is when it opened for orders; `/markets/<id>` only takes Gamma's numeric id; `closed` defaults to `false`, so closed markets need `closed=true`)
- `GET /events?slug=<slug>` — event by slug (contains nested markets)
- `GET /events/keyset?closed=false&tag_id=<id>&limit=N&after_cursor=<c>` — events under a tag (a league: Bundesliga 1494), each with its markets; a game's result markets have `sportsMarketType: "moneyline"` and `gameStartTime` (`2026-11-28 14:30:00+00`). Pages above 50 events are served only with `Accept-Encoding: gzip`
- `GET /markets?market_slug=<slug>` — market by slug directly

**CLOB API** (`https://clob.polymarket.com`, V2 since 2026-04-28; override with `POLY_CLOB_URL`) — public reads, auth for writes:
- `GET /book?token_id=<id>` — order book (public)
- `GET /clob-markets/<condition_id>` — market parameters incl. fee details `fd: {r, e, to}`, tick size, min order size (public)
- `POST /order` — place order (EIP-712 signed + HMAC auth headers)
- `DELETE /order` — cancel order (HMAC auth headers)
- `POST /cancel-all` — cancel all (HMAC auth headers)
- `GET /data/orders?status=live` — open orders (HMAC auth headers)
- `GET /data/order/<id>` — single order status (HMAC auth headers)
- `GET /rewards/markets/multi?order_by=rate_per_day&position=DESC&page_size=500` — markets with a liquidity-reward pool (public; `next_cursor` paging, two dozen pages); `GET /rewards/markets/<condition_id>` — one market's pool (public)
- `GET /rewards/user?date=<YYYY-MM-DD>&signature_type=<0|1>` — the wallet's earnings that day, one row per market and asset it earned in (`condition_id`, `earnings`; no question; 100 a page, `next_cursor`) (HMAC auth headers; `signature_type` is required on all `/rewards/user…` endpoints)
- `GET /rewards/user/percentages?signature_type=<0|1>` — the wallet's share of each reward market's pool right now, in percent, by condition id (`{"0x…": 5.42}`); only markets it has scoring orders in (HMAC auth headers)
- `GET /rewards/user/markets?date=<YYYY-MM-DD>&signature_type=<0|1>` — every current reward market (~9,000, 100 a page) with the wallet's `earnings[]` and `earning_percentage`; markets whose pool has ended are missing, so their earnings are too — use `/rewards/user` for what was paid

**Data API v2** (`https://data-api.polymarket.com/v2`, v1 retired 2026-11-02) — public, no auth. Every response is `{data, pagination}` with snake_case fields; follow `pagination.next_cursor` (`offset` is rejected):
- `GET /v2/positions?user=<address>` — held positions (`current_size` is the holding; `total_size` is lifetime buys; `status=CLOSED` lists positions no longer held, each with its cumulative `realized_pnl`)
- `GET /v2/tokens?token_id=<ids>` — per-token resolution (`resolved`, `final_price`, `module`; ≤50 ids)
- `GET /v2/activity?user=<address>&type=REWARD` — liquidity rewards paid to the wallet, one row per payout (`usdc_size`, `timestamp`); days under $1 have none
- `GET /v2/trades?user=<address>&taker_only=false` — the wallet's fills, newest first (`taker_only` defaults to `true`, which hides fills of its resting orders)
- `GET /v2/prices-history?token_id=<id>&interval=<i>&bucket_seconds=<s>` — price history (token ids only; `as_of=<unix>` returns the last price at or before that time; `interval` is one of `1h`, `6h`, `1d`, `1w`, `1m`, `all`/`max`, `bucket_seconds` 60–86400)
- `GET /v2/trades?condition=<cid>&limit=<n>` — recent public trades, newest first, one row per fill on its taker side (no token filter: rows cover every outcome of the market; unknown query params are ignored, not rejected)

**Market WebSocket** (`wss://ws-subscriptions-clob.polymarket.com/ws/market`) — public. Messages carry `event_type`: `book` (full snapshot, also sent after each trade), `price_change` (`price_changes[]`: new resting `size` at a level, `side` BUY = bid / SELL = ask, `0` removes it) and `last_trade_price` (one fill; `timestamp` in milliseconds).

## Authentication

Two independent auth mechanisms:

**HMAC-SHA256** (for CLOB REST, `auth.rs`):
- message = `timestamp + METHOD + /path + body`
- signature = `url_safe_base64(hmac_sha256(url_safe_base64_decode(secret), message))`
- headers: `POLY_ADDRESS`, `POLY_API_KEY`, `POLY_PASSPHRASE`, `POLY_TIMESTAMP`, `POLY_SIGNATURE`

**EIP-712** (for order signing, `client.rs::place_order`, **CLOB V2**):
- Domain: name="Polymarket CTF Exchange", version="2", chainId=137, verifyingContract=`0xE111...996B` (standard) / `0xe222...0F59` (neg-risk).
- Type: `Order(uint256 salt, address maker, address signer, uint256 tokenId, uint256 makerAmount, uint256 takerAmount, uint8 side, uint8 signatureType, uint256 timestamp, bytes32 metadata, bytes32 builder)` — 11 fields, no `taker`/`expiration`/`nonce`/`feeRateBps`. `taker` and `expiration` are unsigned server-side fields included in the JSON body but excluded from the signed digest.
- `maker` = funder/proxy address (or signer if no proxy), `signer` = EOA private key address.
- `signatureType` = 0 (EOA) or 1 (proxy wallet); fees applied by protocol at match time, not embedded in the order.
- `owner` in POST body = CLOB API key UUID (not wallet address).
- Amounts are in pUSD micro-units (6 decimals): `size_scaled = size * 1_000_000`.
- **Protocol V2 markets** (Gamma `version: "v2"`, outcome ids in `positionIds`) sign the same struct with domain version `"3"` against ExchangeV3 `0xe333...c00Aa`, neg-risk or not. `Exchange` (`types.rs`) picks the domain; every order path resolves it with `PolyClient::get_exchange(token_id)` right before signing. V2 redemption (Router) is not implemented.

## Key Constraints

- Minimum order: 5 shares, $1.00 pUSD total cost
- Price range: above 0, below 1, on the market's tick (0.01, 0.001 or 0.0025 — most markets are 0.001)
- Size precision: 2 decimal places; cost precision: size × price exactly (4dp on the cent grid, up to 6dp on finer ticks; FOK buys 2dp)
- Token IDs are large decimal integers (from `clobTokenIds` in Gamma API response)
- pUSD on Polygon has 6 decimals (1:1 USDC-backed via the Collateral Onramp)

## Environment Variables

Copy `.env.example` to `.env`. Required for trading:
- `POLY_PRIVATE_KEY` — EOA private key (signs EIP-712 orders)
- `POLY_API_KEY`, `POLY_API_SECRET`, `POLY_API_PASSPHRASE` — CLOB credentials
- `POLYGON_RPC_URL` — Alchemy/Infura endpoint for on-chain balance checks
- `POLY_FUNDER_ADDRESS` — optional proxy/funder wallet address

Search and order book commands work without credentials.

## Workflow

- **From change to server** (Max, 2026-12-28), for every change to the program:
  1. Make the change, with its docs, and verify it. Don't push yet.
  2. Say what changed and what was verified, and ask for approval to land.
  3. That one approval covers the rest, without further questions: commit, push, then run `scripts/deploy.sh`. No release.
  4. Check the server: `ssh poly poly --version` names the deployed commit, the service is active, and the engine log shows it working without errors. Report that, not only that the script succeeded.
  - Cut a release (see "Releasing") only at a milestone or when Max wants one. Suggest it when enough has gathered under `[Unreleased]`, with the increment and a one-line reason. While on 0.x: patch for fixes and internal changes, minor for new features, settings or changed behaviour.
  - A new setting in the server's `strategies.toml` goes in after the deploy, because an older program refuses a file with settings it doesn't know. Back the file up, then restart the engine.
  - Start Docker Desktop for the builds and quit it afterwards if it wasn't running.
  - Changes that don't touch the program (docs, notes, scripts) need no approval, release or deploy: commit and push them right away.
- Write the commit message yourself (no "draft this for approval" round-trip). Best practices to follow:
  - **Subject line**: imperative mood, ≤72 chars, lowercase Conventional-Commit prefix (`feat:`, `fix:`, `refactor:`, `docs:`, `chore:`, `test:`, `perf:`). Match the prefix to the change — only `feat:` for user-visible new behavior.
  - **Body** (when non-trivial): blank line after subject, then 1–3 short sentences focused on *why*, not *what*. Skip the body entirely for one-line cosmetic changes.
  - **Match repo style**: scan recent `git log --oneline` and mirror tone/format.
  - **No `Co-Authored-By: Claude` trailer** in this repo.
  - **Stage explicitly** (`git add <paths>`) — never `git add -A` / `git add .`. Don't stage files you didn't touch in this task.
- Run `cargo fmt` before committing. Run the CI (`scripts/ci.sh`) when the change is non-trivial; the pre-push hook runs it anyway.
- Once a change is approved, push right after the commit succeeds (`git push origin main`). Don't batch multiple unrelated tasks into one commit — one logical change per commit.
- If a pre-commit hook fails, fix the underlying issue and create a **new** commit. Never `--amend` or `--no-verify` without an explicit user request.
- `scripts/deploy.sh` builds the pushed `HEAD` for Linux in Docker (`scripts/build-linux.sh`), sends it to the engine server (`ssh poly`) and restarts the engine; `scripts/server-setup.sh` sets up a fresh one, and `scripts/backup-engine.sh` keeps daily copies of its ledger here (README, "Running the engine on a server").
- CI is local — there is no hosted pipeline. `scripts/ci.sh` runs `cargo fmt -- --check`, `cargo clippy --all-targets -- -D warnings -A clippy::uninlined_format_args`, `cargo audit` (ignore list in `.cargo/audit.toml`) and `cargo test --all-targets`. The pre-push hook (`.githooks/pre-push`, enabled per checkout with `git config core.hooksPath .githooks`) runs it on each pushed commit in a scratch checkout, so uncommitted work doesn't affect it; tag pushes aren't re-checked, and a push that changes only `.md` files isn't checked.

## Releasing

When bumping the version for a release:

1. Bump `version` in `Cargo.toml`, run `cargo update -p poly-cli` to sync `Cargo.lock`
2. Move `[Unreleased]` entries in `CHANGELOG.md` into a dated `[x.y.z]` section, add the compare link at the bottom
3. Commit, push, then **create and push the git tag**:
   ```bash
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```
4. Run `scripts/release.sh vX.Y.Z`: it builds the tag's macOS (Apple silicon) binary natively and its Linux x86_64 binary in Docker (`scripts/build-linux.sh`, emulated — the first build is slow), then creates the GitHub release with the tag's CHANGELOG section as notes and both binaries attached (`gh`). Docker must be running.

**Never skip the git tag.** The release script builds from the tag; without it there is no release and no downloadable binary.

## Keeping Docs in Sync

When adding or changing user-visible features, update these files **in the same commit**:

- **`README.md`** — tabs table, key bindings section, CLI commands list. If you add a tab, add it to the tabs table AND add a keybindings subsection. If you change a tab's name or purpose, update its description.
- **`CHANGELOG.md`** — add entries under `[Unreleased]`. Use Added/Changed/Fixed/Removed sections per [Keep a Changelog](https://keepachangelog.com). When bumping the version, move `[Unreleased]` entries into a dated `[x.y.z]` section and add the compare link at the bottom.
- **`CLAUDE.md`** — update the `Tab` enum line, architecture tree, or conventions if the change affects project structure or patterns.
- **`Cargo.toml`** — bump version when releasing. Keep `Cargo.lock` in sync (`cargo update -p poly-cli`).

## TUI Architecture

The TUI uses a message-passing event loop. No subcommand → launches TUI (`tui::run()`).

**Event flow:** Background tasks → `AppEvent` via `mpsc::UnboundedSender` → `handle_event()` in `events.rs` → state mutation on `App` → re-render.

**Key types in `state.rs`:**
- `App` — all TUI state (markets, positions, balance, filters, UI state)
- `Tab` — `Markets | Portfolio | Strategies | Research`; `Tab::ALL` is the tab bar's order and each tab's digit. `ResearchView` — `Wallets | Snapshots`, Research's two views (`screens/viewer.rs`, `screens/analytics.rs`)
- `Screen` — `MarketList | MarketDetail | OrderEntry | Help | QuitConfirm | Setup | ...`
- `AppEvent` — all events (data loads, user actions, errors, WebSocket updates)

**Screen stack:** `app.screen_stack: Vec<Screen>` allows pushing modal/detail screens on top. Tab switches clear the stack. `app.current_screen()` returns the topmost.

**Input handling in `keys/`:** `handle_key()` in `keys/mod.rs` dispatches on screen first (modals checked before tabs), returns `bool` (true = quit). Per-screen handlers live in `keys/<screen>.rs` submodules.

### Adding a TUI Screen/Tab

1. Create `src/tui/screens/my_screen.rs` with `pub fn render(f: &mut Frame, area: Rect, app: &mut App)`
2. Add `mod my_screen;` in `src/tui/screens/mod.rs`
3. Add variant to `Screen` enum in `state.rs`
4. Wire rendering in `ui.rs` (match on screen/tab → call render)
5. Add key handling in `keys/` (new submodule or the matching existing one; wire dispatch in `keys/mod.rs`)
6. If tab: add variant to `Tab` enum and a row to `Tab::ALL` (its place is its digit)

### Adding a Background Task

1. Add `AppEvent` variant(s) in `state.rs` for the result
2. Add `spawn_*()` function in `tasks.rs`: takes `Arc<PolyClient>`, `UnboundedSender<AppEvent>`, spawns `tokio::spawn`, sends result as `AppEvent`, errors as `AppEvent::Error()`
3. Add match arm in `handle_event()` in `events.rs` to apply the result to `App` state
4. Trigger the spawn from a key handler or the `Tick` event (for periodic tasks)

## Error Handling

`AppError` in `error.rs` has four variants:

| Variant | Use |
|---------|-----|
| `Auth(String)` | Missing/invalid credentials — shown persistently in status bar |
| `Network(String)` | Timeout, DNS, connection errors |
| `Api { status, message }` | Non-2xx HTTP responses — message parsed from JSON |
| `Other(Box<dyn Error>)` | Catch-all via `AppError::other(e)` |

Auth errors display actionable hints (e.g., "run `poly setup`"). In the TUI, auth errors persist in the status bar; other errors flash for a few seconds.

## Database (`db.rs`)

SQLite at `$XDG_DATA_HOME/poly/poly.db`. Tables: `snapshots`, `resolutions`, `net_worth_log`.

**Adding a table:**
1. Add `CREATE TABLE IF NOT EXISTS ...` to the `SCHEMA` constant
2. Write `insert_*()` using batch transaction pattern: `conn.transaction()` → `prepare_cached()` → loop `execute()` → `commit()`
3. Write `query_*()` returning `Vec<T>`
4. Use `INSERT OR IGNORE` for idempotent inserts

## Persistence (`persist.rs`)

JSON files in `$XDG_DATA_HOME/poly/`:
- `ui_state.json` — sort/filter/category preferences and the Portfolio settled-loss toggle (survives restarts)
- `snapshot_meta.json` — last snapshot timestamp + count
- `snapshot.lock` — `flock`ed while a snapshot pass runs, so the TUI and `poly collect` never snapshot the same hour twice (`claim_snapshot`; the kernel releases it when the pass is dropped or the process dies)
- `watchlist.json` — starred condition IDs (versioned format)
- `alerts.json` — price alerts, active and triggered (`tui/alerts.rs`)
- `strategies_state.json` — mode of each engine strategy (`engine/mod.rs`); the runner re-reads it every tick
- `engine.lock` — `flock`ed by the one running engine (`engine::claim`)

Uses versioned save/load: a `"version"` field is injected into the JSON. Unknown newer versions fall back to defaults (forward-compatible).

## Testing

**Unit tests:** In-source `#[cfg(test)] mod tests` blocks. Use `test_app()` helper (in `tui/mod.rs`) for `App` with defaults. Use `test_market(id, question, volume)` builder for test data.

**Integration tests** (`tests/`):
- `client_tests.rs` — WireMock HTTP mocking with JSON fixtures from `tests/fixtures/`
- `auth_tests.rs` — HMAC-SHA256 signature golden values
- `signing_tests.rs` — EIP-712 digest computation
- `db_tests.rs` — SQLite round-trips with `tempfile`
- `persist_tests.rs` — JSON serialization + version migration
- `cli_integration_tests.rs` — command parsing (no network)

**Test client:** `PolyClient::new_test(gamma_url, clob_url, data_url)` accepts custom base URLs for WireMock.

## Adding CLI Commands

1. Add a variant to the `Command` enum in `main.rs`
2. Add a `cmd_*` async handler function in `main.rs`
3. Add the match arm in the `match cli.command` block
4. Add API methods to `PolyClient` in `client.rs` as needed
5. Add display helpers to `display.rs`

## Conventions

- **Key bindings:** every key a handler in `tui/keys/` acts on has a row in `COMMANDS` (`tui/commands.rs`) — id, label, key text, the key itself, the contexts it works in, help group. The palette and the help overlay are built from it, and tests fail when a row's key does nothing in its context or the status bar advertises a key the table lacks. Add, change or remove the row in the same commit as the handler
- **Naming:** `spawn_*` for background tasks, `render` for screen drawing, `handle_*` for input/event processing
- **Screen render signature:** `pub fn render(f: &mut Frame, area: Rect, app: &mut App)`
- **Filter/sort enums:** implement `.next()` (cycling) and `.label()` (display string)
- **Theme:** color constants in `tui/theme.rs` — use these, don't hardcode colors
- **Imports:** `use super::*` for pulling parent module types; `crate::` paths for cross-module
- **Flash messages:** `(String, Instant, bool)` tuple — (text, shown_at, is_error); expiry checked on Tick
