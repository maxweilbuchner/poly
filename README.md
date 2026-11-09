# poly

A CLI and TUI for trading on [Polymarket](https://polymarket.com). Search markets, place orders, manage positions, and track prediction accuracy — all from your terminal.

## Screenshots

![poly TUI — Markets tab](docs/screenshot.png)

*Static mock of the Markets tab. Re-generate with
`python3 docs/gen_screenshot.py | freeze ...` (see the script header).
For a live recording, `docs/demo.tape` is a
[vhs](https://github.com/charmbracelet/vhs) script you can run locally:
`vhs docs/demo.tape` → `docs/demo.gif`.*

## Quick Start

```bash
# Install from crates.io (requires Rust toolchain)
cargo install poly-cli

# Or install the latest from git
cargo install --git https://gitlab.com/maxweilbuchner/poly-v2.git

# Or clone and build locally
git clone https://gitlab.com/maxweilbuchner/poly-v2.git
cd poly-v2 && cargo install --path .

# Interactive setup — walks you through credentials step by step
poly setup

# Or just launch the TUI (setup runs automatically on first launch)
poly
```

## Setup

`poly setup` prompts for each credential with instructions on how to obtain it:

| Credential | Required | How to get it |
|---|---|---|
| **Private Key** | Yes | Export from MetaMask: Account menu > Account details > Show private key |
| **API Key** | Yes | Run `poly derive-keys` or find in your Polymarket API settings |
| **API Secret** | Yes | Same as above |
| **API Passphrase** | Yes | Same as above |
| **Polygon RPC URL** | No | Free key from [Alchemy](https://alchemy.com) or [Infura](https://infura.io) — only needed for `poly balance` |
| **Funder Address** | No | Only if trading through a proxy wallet or Gnosis Safe |

Credentials are saved to `~/.poly/config.toml` (chmod 600). Environment variables and `.env` files take priority if present.

You can re-run setup at any time from the CLI (`poly setup`) or from within the TUI (press `q` then `s`).

## TUI

Running `poly` with no subcommand opens the interactive dashboard.

### Tabs

| Tab | Key | Description |
|---|---|---|
| Markets | `1` | Browse, search, filter, and star markets |
| Positions | `2` | View open positions and orders, close/cancel/redeem |
| Balance | `3` | Cash, allowance, positions, net worth summary + chart |
| Analytics | `4` | Calibration curves, resolution stats, calibration matrix, most-accurate recurring series |
| Observer | `5` | METAR-driven stop-loss monitor for held weather markets (read-only) |
| Viewer | `6` | Browse any wallet's portfolio by address |
| WeatherBot | `7` | METAR-driven entry bot: auto-discovers open °C/°F temperature markets and flags/buys the locked favorite |
| Engine | `8` | Strategy engine audit view: ledger performance, kill-switch state, trailing-EV sparkline, recent decisions (read-only) |

### Key Bindings

**Navigation**
- `1`–`8` switch tabs, `Tab` cycles tabs/panels
- `↑↓` / `jk` navigate lists, `Enter` opens detail
- `q` opens the menu, `?` opens help, `Esc` goes back, `Ctrl+C` force quits

**Markets**
- `/` search, `s` sort (volume/date/prob), `d` date filter, `p` probability filter, `v` volume filter
- `*` star/unstar, `w` watchlist-only, `e` export starred to JSON
- `r` refresh

**Market Detail**
- `←→` / `Tab` cycle outcomes, `t` sparkline interval (1d/1w)
- `b` buy, `s` sell, `c` copy condition ID
- `e` expand description, `v` select mode — releases the mouse to the terminal so text can be selected and copied natively. The screen stops updating while it is on so a selection isn't wiped by live prices, and scrolling doesn't change the outcome; press `v` again or navigate away to restore

**Order Entry**
- `Tab` next field, `Space` cycle order type (GTC → FOK → IOC → Market)
- `m` fill max size (cash balance for buy, held shares for sell)
- `d` toggle dry-run, `Enter` submit, `Esc` cancel

**Positions**
- `b`/`s` buy more / sell, `x` close at market
- `c` cancel order, `C` cancel all orders
- `R` redeem resolved position, `A` redeem all redeemable

**Balance**
- `r` refresh balance

**Analytics**
- `p` pull market snapshot, `r` recompute analytics
- `s` collapse/expand status panel
- `t` cycle calibration time window (3h/6h/9h/12h)
- `w` toggle WLS/OLS regression
- `c` copy DB path, `o` open data folder

**Viewer**
- `/` enter address, `Enter` submit, `Esc` cancel
- `↑↓` / `jk` navigate positions, `Enter` open market detail
- `r` refresh

**Observer**
- `↑↓` navigate the monitored-market list
- `o` arm/disarm — the single live/paper switch. Armed places real exit sells; disarmed paper-logs would-be exits. Starts DISARMED every launch

**WeatherBot**
- `↑↓` navigate the watched-market list, `Enter` buy the flagged bracket
- `o` arm/disarm — the single live/paper switch. Armed places real auto-buys; disarmed paper-trades only. Starts DISARMED every launch
- A leading `●` marks markets with a new METAR reading since you last viewed the tab

**Engine**
- `↑↓` / `jk` navigate the decisions table (newest first), `Home`/`End` jump to newest/oldest
- `r` reload the ledger + audit trail (also auto-refreshes every 5s while the tab is visible)
- Read-only: the tab never starts, stops, or arms the engine — run it with `poly engine run <strategy>`

## CLI Commands

```bash
# Search & browse
poly search "Trump" --limit 10
poly market will-trump-win-2024
poly market 0x<condition-id> --book
poly market <token-id>                     # also accepts a CLOB token ID
poly top --limit 20 --category politics
poly book <token-id>
poly price-history <token-id> --interval 1w --fidelity 60

# Trade
poly buy <token-id> 10 0.65                # 10 shares at $0.65
poly buy <token-id> 10 --market            # market order (FOK at best ask)
poly sell <token-id> 10 0.90
poly buy <token-id> 10 0.65 --dry-run      # validate (includes est. fee)

# Manage
poly orders
poly order <order-id>                      # fill status for one order
poly positions
poly cancel <order-id>
poly cancel-all
poly cancel-market <condition-id>
poly redeem <condition-id>                 # claim a resolved winning position
poly balance
poly history --limit 20

# Export
poly export positions --output positions.csv
poly export orders

# Strategy engine (headless systematic trading)
poly engine list                           # available strategies
poly engine run lock-harvest               # paper-trade a strategy (default)
poly engine run lock-harvest --live        # real orders (interactive confirm)
poly engine status                         # ledger report: PnL, win rate, drawdown
poly engine report                         # edge attribution by city and entry price

# Utilities
poly setup                                 # interactive credential wizard
poly doctor                                # diagnose config, credentials, on-chain state
poly doctor --json                         # machine-readable health check (for agents)
poly derive-keys                           # derive CLOB API keys from private key
poly watch <token-id> --interval 2         # live order book
poly migrate                               # import legacy CSV data to SQLite

# Shell completions
poly completions bash > ~/.local/share/bash-completion/completions/poly
poly completions zsh  > ~/.zfunc/_poly
poly completions fish > ~/.config/fish/completions/poly.fish

# Global flags
poly --json positions                      # JSON output
poly --dry-run buy <token-id> 10 0.65      # dry-run any trade
poly --log-file                            # enable structured logging
```

## Configuration

Config file: `~/.poly/config.toml` (or `$XDG_CONFIG_HOME/poly/config.toml`)

```toml
[auth]
private_key    = "0x..."
api_key        = "..."
api_secret     = "..."
api_passphrase = "..."
polygon_rpc_url = "https://polygon-mainnet.g.alchemy.com/v2/YOUR_KEY"
# funder_address = "0x..."

[tui]
# refresh_interval_secs = 30
# max_markets = 2500
# default_dry_run = false
```

Environment variables (`POLY_PRIVATE_KEY`, `POLY_API_KEY`, etc.) and `.env` files always take priority over the config file.

### Alert webhook

`POLY_ALERT_WEBHOOK` — optional URL the WeatherBot POSTs an alert to when a signal clears every live gate (a real order is about to be placed) or when the trailing-EV kill switch trips:

```json
{"event": "live_signal", "market": "Tokyo ≥29°C", "detail": "5.00 @ 0.980 (net edge 0.0102)"}
{"event": "kill_switch_tripped", "market": "", "detail": "trailing 40-trade net EV $-0.0120 < $0.0000 — real orders refused"}
```

Alerts fire on the transition into the state, not on every poll. The terminal bell and the status-bar flash always fire; the webhook is fire-and-forget with a 5s timeout, so an unreachable endpoint never affects trading or the UI. Leave it unset to keep alerting local.

## Building

```bash
cargo build --release
./target/release/poly --help
```

Requires Rust 1.91+. SQLite is bundled (no system dependency).

## Architecture

Single binary with clap subcommands. All Polymarket API interaction goes through `PolyClient`.

```
src/
├── main.rs       CLI dispatch, client construction, config loading
├── client.rs     PolyClient — Gamma API + CLOB API + EIP-712 order signing
├── auth.rs       HMAC-SHA256 signing for CLOB REST headers
├── config.rs     Env-var + XDG path resolution (single audit point for every env var read)
├── setup.rs      Interactive setup wizard (CLI + TUI shared logic)
├── types.rs      Shared data types (Market, Order, Position, etc.)
├── display.rs    CLI terminal output (tables, colors)
├── db.rs         SQLite persistence (snapshots, resolutions, calibration)
├── engine/       Strategy engine: pluggable strategies, central risk manager,
│                 paper/live execution, settlement, performance ledger
├── persist.rs    JSON state persistence (UI state, watchlist, snapshot meta)
├── error.rs      Typed error handling with actionable messages
├── tui/
│   ├── mod.rs        Event loop entry point, tests
│   ├── state.rs      App state, enums, AppEvent
│   ├── events.rs     Event dispatch (AppEvent → state mutations)
│   ├── keys/         Key bindings and input handling (mod.rs dispatch + per-screen modules)
│   ├── tasks.rs      Background task spawners (API, WS, analytics)
│   ├── ui.rs         Top-level layout, modal overlays
│   ├── theme.rs      Color constants
│   ├── screens/      Tab content (markets, positions, balance, analytics, setup, etc.)
│   └── widgets/      Reusable components (order book, status bar, tab bar)
└── lib.rs
```

## Security

`poly` stores your private key and CLOB API credentials in a local TOML file
(chmod 600) and signs orders on-device. See [SECURITY.md](SECURITY.md) for
the threat model, what's logged, best practices, and how to report a
vulnerability privately.

Run `poly doctor` after setup to verify config permissions, credential
validity, and on-chain allowance before placing real orders.

## License

[MIT](LICENSE)
