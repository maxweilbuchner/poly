# poly

A CLI and TUI for trading on [Polymarket](https://polymarket.com). Search markets, place orders, manage positions, and track prediction accuracy — all from your terminal.

## Screenshots

![poly TUI — Markets tab](docs/screenshot.png)

| Market detail | Order form |
|---|---|
| ![Market detail with live order books](docs/screenshot-detail.png) | ![Order form with fill and fee estimate](docs/screenshot-order.png) |

*Captured from the running TUI with `python3 docs/capture_screenshots.py`
(see the script header for its two dependencies). For a live recording,
`docs/demo.tape` is a [vhs](https://github.com/charmbracelet/vhs) script you
can run locally: `vhs docs/demo.tape` → `docs/demo.gif`.*

## Quick Start

```bash
# Install from crates.io (requires Rust toolchain)
cargo install poly-cli

# Or install the latest from git
cargo install --git https://github.com/maxweilbuchner/poly.git

# Or clone and build locally
git clone https://github.com/maxweilbuchner/poly.git
cd poly && cargo install --path . --locked --target-dir target
# (--target-dir reuses target/, so later reinstalls recompile only poly itself)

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
| **Polygon RPC URL** | No | Free key from [Alchemy](https://alchemy.com) or [Infura](https://infura.io) — needed for `poly balance`, and for a live `rewards` strategy to check its cash before it quotes |
| **Funder Address** | No | Only if trading through a proxy wallet or Gnosis Safe |

Credentials are saved to `~/.poly/config.toml` (chmod 600). Environment variables and `.env` files take priority if present.

You can re-run setup at any time from the CLI (`poly setup`) or from within the TUI (press `q` then `s`).

## TUI

Running `poly` with no subcommand opens the interactive dashboard.

### Tabs

| Tab | Key | Description |
|---|---|---|
| Markets | `1` | Browse, search, filter, and star markets; from 130 columns the selected one shows beside the list, with its chart, order book and what you have in it |
| Portfolio | `2` | Net worth with its change over 1d/7d/30d and a chart, positions, open orders and trade history; close, cancel, amend, redeem |
| Strategies | `3` | The strategy engine's strategies: mode (off / paper / live), paper track record and verdict, live P&L, latest orders; for a live `rewards` strategy, what it quotes now and how each day went |
| Research | `4` | Any wallet's portfolio by address, and what the hourly market snapshots have collected (`Tab` switches) |

Prices on the Markets rows around the selection, on starred markets and on held positions update live from Polymarket's market feed; a list sorted by probability re-orders every couple of seconds as they move (not while you are moving the selection), keeping the cursor on its market. The tab bar shows `● prices` while it is connected and `● prices stale` when it is down — the list then shows prices from its last reload (about once a minute) until the feed reconnects.

The line under the tabs shows your account on every tab: net worth, cash, the cash in the engine's live quotes, what the shares held would sell for, and, while a live `rewards` strategy earns, today's rewards against the $1 Polymarket pays from and when they pass it. A narrow window keeps cash and today. Beside the tabs, `● engine` says whether the strategy engine runs.

### Key Bindings

**Command palette**
- `:` or `Ctrl+K` lists what the current screen can do, each command with its key: type to filter (by name or key), `↑↓` or `Ctrl+N`/`Ctrl+P` to move, `Enter` to run, `Esc` to close. Running a command is the same as pressing its key, so closing a position, cancelling all orders, redeeming and orders that fill at once still ask for confirmation. It opens from every screen except while you are typing (search, filter, alert and address prompts, the order form's size and price fields) and over confirmations
- `?` shows every key of every screen, from the same list; it scrolls with `↑↓` / `PgUp`/`PgDn`

**Navigation**
- `1`–`4` switch tabs (from market detail, the open tab's digit goes back to its list), `Tab` moves on within a tab, or to the next one
- `/` jumps to Markets search from every tab but Research's wallets, where it enters an address, and from market detail
- `↑↓` / `jk` navigate lists, `Enter` opens detail
- `q` opens the menu (`q` or `y` again quits, `Esc` cancels), `?` opens help, `Esc` goes back, `Ctrl+C` force quits
- While an error shows in the status bar, `c` copies it — except while you are typing, where `c` is the letter

**Markets**
- From 130 columns a preview sits beside the list: the row's leading outcome with its price chart and order book, and your position, open orders and alerts in the market. It loads once the selection rests on a row, and an event row lists its markets instead. In a narrower window the rows show bid and ask
- `b` buy the row's leading outcome, `S` sell the shares you hold in the market (`s` sorts); both open the order form
- The line over the list shows the sort and the filters that are on; `Esc` clears the search and all filters
- `/` search (filters the loaded markets as you type; `Enter` also searches all of Polymarket and adds what it finds), `s` sort (volume/24h volume/24h change/end date/price), `d` date filter, `p` probability filter (5–95% / 80–98% / 2–20%, on the Yes price), `v` volume filter, `c` category filter
- `D` / `P` / `V` type a value instead of cycling the presets: ends within `36h` / `2d` / `1w`, probability range `20-60`, minimum volume `50k` / `2m` / `1500`; `Enter` on an empty prompt clears the filter
- `*` star/unstar, `w` watchlist-only, `e` export starred to JSON
- `g` group by event: markets of one event (a price ladder, a city's temperature buckets, the candidates for one nomination) share a row showing the market count (`3›`), combined volume, soonest end and the leading market; `Enter` or `→` opens the event to its markets, `←` or `Enter` on the event row closes it. An opened neg-risk event also shows the sum of its Yes prices (`Σ 103%`). Under the volume sorts an event sits by its combined volume, and search matches event titles
- `a` set a price alert on the selected row's leading outcome (a market under an opened event: its Yes outcome), same prompt as on market detail; on an event row, open the event first
- `A` price alerts — active and triggered ones (`↑↓` select, `d` / `Delete` remove, `Enter` opens the market, `Esc` closes); rows with an alert waiting are marked `◆`
- `r` refresh

**Market Detail**
- `←→` / `Tab` cycle outcomes, `t` chart range (1h/6h/1d/1w/1m/all)
- `b` buy, `s` sell, `c` copy the market link, `o` open the market on polymarket.com
- `a` set a price alert on the selected outcome: `>0.65`, `<0.40`, or a bare `0.65` (above or below, whichever side of the current price it is on). It fires once, when the price reaches the level — status-bar message plus terminal bell — and is then kept as triggered; a level the price is already past is refused. Alerts survive restarts and their markets stay priced live while off screen. `A` lists them
- `e` rules — the full description in a scrollable overlay (`↑↓` / `jk`, `PgUp`/`PgDn`, `Esc` closes)
- `E` amend one of your resting orders in this market, as `e` does on Portfolio's open orders. With one order the order form opens on it; with several a picker lists them (side, outcome, unfilled size @ price — `↑↓` / `jk` select, `Enter` amends, `Esc` closes). Leaving the form, or placing the amendment, returns to market detail
- `v` select mode — releases the mouse to the terminal so text can be selected and copied natively. The screen stops updating while it is on so a selection isn't wiped by live prices, and scrolling doesn't change the outcome; press `v` again or navigate away to restore

**Order Entry**
- Opens as a limit order (GTC) priced at the touch on your own side — the best bid for a buy, the best ask for a sell — so it joins the queue instead of crossing
- `Tab` next field, `Space` cycle order type from any field (Limit GTC → Market → FOK → IOC)
- With the price focused: `↑`/`↓` or `+`/`-` move it one tick of the market, `]`/`[` jump to the next book level up / down. The ladder marks the level at your price, and the form says where the order would sit (joins bid, improves bid by 1 tick, crosses)
- The form shows your cash (or held shares when selling), cost and fee, and for a buy the payout if the outcome wins, profit, return and break-even chance; for a sell, proceeds and P&L against your average price. A cost above your cash turns red. Without credentials the cash line reads `—  (not connected)`
- A limit price that is not on the market's tick is refused before it is sent, with the nearest valid prices below and above
- `m` fill max size (cash balance for buy, held shares for sell)
- `d` toggle dry-run, `r` refresh the book, `Enter` submit, `Esc` cancel
- Market orders, and limit orders priced at or through the other side of the book, fill at once: `Enter` first shows a confirmation with the estimated average and worst fill price, the number of book levels and the total cost. `y`/`Enter` sends, `Esc` goes back to the form
- A market order is sent fill-or-kill at the deepest book level needed to fill its whole size, so it can take more than the best level. It is refused, with the reason, when the book cannot fill the size or when that level is more than `[tui] market_max_slippage` (default 0.02 = 2¢) from the best price. The price is taken from the book again when you confirm; if it got worse in the meantime the confirmation shows the new price and asks once more

**Portfolio**
- `Tab` moves the keys between the positions and the orders. While they are on the positions, the two buys of a two-sided quote share a row (`Yes+No`, `.85 / .09`); on the orders each has its own. What a live strategy holds or quotes carries its name
- `t` chart range (1d → 1w → 1m → all). The changes beside net worth include deposits and withdrawals. The line under it has the P&L of open positions, everything realized so far, and when the money held comes back
- `b`/`s` buy more / sell, `x` close at market — priced like a market order: the whole position, fill-or-kill, down to the deepest bid it needs and within `market_max_slippage`
- `c` cancel the highlighted order, `C` cancel all orders — both ask for confirmation
- `e` amend the highlighted open order: the order form opens with its side, price and unfilled size, and `Enter` cancels the order and places the edited one. If the cancel fails nothing is placed; if the new order fails after the cancel, the status bar keeps saying that the order is cancelled and nothing replaced it. An amendment that would fill at once asks for confirmation like any other order, unchanged price and size do nothing, and a dry run only says what it would do
- `R` redeem a position marked `WON`, `A` redeem all (won Protocol V2 holdings show `won, auto`: Polymarket redeems them itself)
- `h` switch between open orders and the whole trade history (latest 200 fills); a tall window shows the latest fills under the orders too
- `l` show or hide settled losses (resolved against you, nothing to redeem) and leftovers (under 5 shares worth less than 1¢); hidden by default, a line under the positions counts them, and the choice is remembered
- `r` refresh

**Research**
- `Tab` switches between wallets and market snapshots
- Wallets: `/` enter address, `Enter` submit, `Esc` cancel; `↑↓` / `jk` navigate positions, `Enter` open market detail, `r` refresh
- Snapshots: `p` pull market snapshot, `r` recompute, `c` copy DB path, `o` open data folder

**Strategies**
- `↑↓` / `jk` select a strategy. The list sets those trading real money apart from those on paper, each with its P&L; under 100 columns it shrinks to one line (`‹ 1 of 3 ›`). The pane shows the selected one's paper and live record, its limits and what became of its latest orders in local time, with the reason for each one that was refused; an order that only moved to another price is one row ("was 0.430"). A live `rewards` strategy has a pane of its own (see [Trading strategies](#trading-strategies))
- `m` changes the selected strategy's mode: off → paper → live → off. Off and paper apply at once. Live — real orders — asks first, showing the paper trail and the limits; when the trail is shorter than 30 closed positions or 14 days, or has not made money, the dialog says so in red, and only `y` confirms it (`Enter` does nothing). Live needs credentials
- `K` stops live trading: every live strategy goes back to paper, without asking
- `o` shows or hides strategies that are off. They are hidden by default, and the list counts them ("3 off hidden"); a strategy switched off with `m` leaves the list
- `r` refresh (the tab also refreshes every 5 seconds), reading the rewards paid and what held shares would sell for again too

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
poly rewards                              # live view of your liquidity rewards: today, the last 14 days, each day's markets
poly rewards 2026-11-11                   # the same, for the 14 days up to that one
poly rewards 2026-11-01 2026-11-30        # the same, for a range
poly rewards 2026-11-11 --once            # print the day's markets and exit (a range prints a line per day)
poly cancel <order-id>
poly cancel-all
poly cancel-market <condition-id>
poly redeem <condition-id>                 # claim a resolved winning position
poly balance
poly history --limit 20

# Export
poly export positions --output positions.csv
poly export orders

# Utilities
poly setup                                 # interactive credential wizard
poly doctor                                # diagnose config, credentials, on-chain state
poly doctor --json                         # machine-readable health check (for agents)
poly derive-keys                           # derive CLOB API keys from private key
poly watch <token-id> --interval 2         # live order book
poly collect                               # hourly market snapshots without the TUI
poly collect --once                        # one snapshot, then exit (cron/launchd)

# Strategy engine
poly engine run                            # run every configured strategy in its mode
poly engine run --once                     # one evaluation and settlement pass, then exit
poly engine status                         # is it running, what does each strategy hold
poly engine report                         # each strategy's paper track record and verdict
poly engine report <id>                    # one strategy's estimated rewards against its fills, by market
poly engine mode <id> off                  # stop a strategy (or `paper` to resume it)

# Shell completions
poly completions bash > ~/.local/share/bash-completion/completions/poly
poly completions zsh  > ~/.zfunc/_poly
poly completions fish > ~/.config/fish/completions/poly.fish

# Global flags
poly --json positions                      # JSON output
poly --dry-run buy <token-id> 10 0.65      # dry-run any trade
poly --log-file                            # enable structured logging
```

### Collecting snapshots in the background

The hourly market snapshots behind the Research tab are normally taken while the TUI is open. Each one records every open market that traded in the last 24 hours. `poly collect` takes them without it, into the same database, and prints one line per run:

```
2026-11-10 14:00:41  snapshot: 9812 markets, 14 new resolutions, 38.2s
```

`poly collect` keeps running and snapshots every hour (`--interval-mins` changes that). `poly collect --once` takes one snapshot and exits, non-zero if it failed. The TUI and the collector can run at the same time: whichever starts an hour's snapshot second skips it, and the Research tab shows the collector's run as its last pull.

To run it hourly under launchd on macOS, save this as `~/Library/LaunchAgents/com.poly.collect.plist` (with your own home directory in the paths) and load it with `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.poly.collect.plist`:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>com.poly.collect</string>
  <key>ProgramArguments</key>
  <array>
    <string>/Users/you/.cargo/bin/poly</string>
    <string>collect</string>
    <string>--once</string>
  </array>
  <key>StartInterval</key>
  <integer>3600</integer>
  <key>RunAtLoad</key>
  <true/>
  <key>StandardOutPath</key>
  <string>/Users/you/Library/Logs/poly-collect.log</string>
  <key>StandardErrorPath</key>
  <string>/Users/you/Library/Logs/poly-collect.log</string>
</dict>
</plist>
```

The engine can run the same way, so live strategies keep trading while the TUI is closed and come back on their own after a restart or a crash. Save this as `~/Library/LaunchAgents/com.poly.engine.plist` and load it the same way. A TUI opened meanwhile leaves the engine to it. After installing a new `poly`, restart it with `launchctl kickstart -k gui/$(id -u)/com.poly.engine`. Its log is `~/Library/Logs/poly-engine.log`:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>com.poly.engine</string>
  <key>ProgramArguments</key>
  <array>
    <string>/Users/you/.cargo/bin/poly</string>
    <string>engine</string>
    <string>run</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ThrottleInterval</key>
  <integer>60</integer>
  <key>StandardOutPath</key>
  <string>/Users/you/Library/Logs/poly-engine.log</string>
  <key>StandardErrorPath</key>
  <string>/Users/you/Library/Logs/poly-engine.log</string>
</dict>
</plist>
```

### Trading strategies

The strategy engine runs trading strategies: each one proposes orders, a risk check approves or rejects them, and approved orders fill on paper against the live order book at the market's real taker fee. Nothing reaches the exchange unless a strategy has been set live on the Strategies tab. A position closes when its market resolves or when its shares are all sold, and `poly engine report` shows each strategy's paper record:

```
STRATEGY              VERDICT       CLOSED   WIN%   DAYS    NET PNL    RET/$      T  FILLED  REJECTED
rabbit                promising         41     93     62      +9.40    +4.6%   +1.4      47        12
```

The verdict is `too short` below 30 closed positions or 14 days, `negative` when the record lost money or broke even, `proven` when it is profitable with a t-statistic of at least 2 (positions in one event count as one piece of evidence), and `promising` in between. On the Strategies tab a trail too short to judge says what it still needs ("too short: 23 more closed, 5 more days"), and its t-statistic is left out until then.

A record waits for markets to resolve, so the engine also notes the price an hour and a day after each fill. The report lists the result below the table, and the Strategies tab as "Markout": the mean move per share since the fill, in the fill's favour when positive, and its sum in dollars. It is a reading of positions that are mostly still open, and is never part of the P&L or the verdict.

For a strategy that estimates income outside its trades, such as `rewards`, the report also sets that estimate against its settled fills: the net of the two, how many fills there were per 100 market-days, and the fill rate at which the estimate would just pay for them at the mean loss of a fill so far. `poly engine report <id>` lists the same market by market, and the Strategies tab shows it as "Net". Fills that have not settled are counted but not valued. It is as unverified as the estimate in it.

Strategies are configured in `strategies.toml` in the config folder (`~/.config/poly/`). Each entry is one book: a strategy kind with its own parameters and limits, so the same kind can run several times side by side.

```toml
[engine]
tick_secs = 60                  # seconds between evaluations
settle_secs = 300               # seconds between settlement checks
max_total_exposure_usd = 200    # open exposure over all strategies
# host = "poly"                 # run only on the machine with this hostname
# ping_url = "https://hc-ping.com/..."  # fetched after each round, so a service can tell you when the engine stops

[[strategy]]
id = "my-book"
kind = "<kind>"
[strategy.params]               # read by the strategy kind
[strategy.risk]                 # all optional; these are the defaults
per_order_usd = 5
max_orders_per_day = 20
max_daily_loss_usd = 10         # stop buying for the UTC day at this loss
max_total_exposure_usd = 50
max_market_exposure_usd = 10
max_event_exposure_usd = 10
kill_trailing_n = 40            # stop buying while the mean PnL of the
kill_min_ev = 0.0               # last 40 closed positions is below $0
```

The two loss stops, `max_daily_loss_usd` and the `kill_…` pair, count a loss when it is taken: on the day shares are sold, or when their market resolves with shares still held. A lower price on shares still held does not count yet. The kill switch also counts the rewards estimated since the first of those positions closed, on the days that reached the $1 payout. A stop that trips cancels the strategy's resting buys and leaves its sells. The daily one lifts at midnight UTC; the kill switch holds until the average recovers, which without buys mostly means until you change its limits.

The engine runs inside the TUI while it is open, and `poly engine run` runs it without the TUI; only one runs at a time, and whichever starts second leaves it to the first. With `host` set, it runs only on the machine of that name (what comes before the first dot, in any case): anywhere else `poly engine run` refuses to start it, the TUI starts none, and the Strategies tab and `poly engine status` say where it runs. A strategy's mode is kept across restarts, so a strategy left live is live again when the engine next starts.

A live strategy places fill-or-kill or immediate-or-cancel orders under the same limits, and its fills are booked at the order's limit price (the worst it could have paid), apart from the paper record. Its orders come from the same wallet as your manual trades, and its limits count only what the engine itself holds. If the exchange does not say whether an order was placed, the order is not retried and the strategy goes back to paper until you set it live again.

A strategy can also quote: a GTC order rests on a paper book. It takes whatever the real book offers inside its limit when it is placed (at the taker fee) and the rest waits. Each tick the engine reads the market's real trades, and a resting buy fills when a trade prints below its price, a resting sell when one prints above — at the order's own price and without a fee, as a maker's. A trade at exactly the order's price does not fill it, since its place in the queue is unknown — unless the strategy asks for the pessimistic reading, as `rewards` does. A quote rests for as long as its strategy keeps asking for it; it is cancelled when the strategy stops, changes mode or is switched off, when its market resolves and, if it is a buy, when a loss stop trips. Cash promised to resting buys counts against the limits.

A live strategy's quotes rest on the exchange instead. Each one is placed to expire an hour later, so quotes left behind when the engine stops leave the book within the hour. While it runs, the engine renews a quote once it expires. Each tick it reads every live order's status, books what matched at the order's price without a fee, and closes the orders the exchange has closed. A cancel goes to the exchange first. If the exchange refuses it, the order stays on the books and the next tick tries again. Leaving live trading (`m`, or `K` for all) cancels the strategy's quotes on the exchange. For each live quote the engine also counts how much the trade tape would have filled it, by the paper rule. That count is never booked: it is there to compare with the exchange's real fills on the same quote over the same time. Both count only while the quote rests: once the exchange closes it (filled, cancelled or expired), the tape count stops too. The tape includes the quote's own fills.

The ledger is `engine.db` in the data folder, and every proposed order is kept there with its outcome and, when it was refused, the reason. Strategy kinds are added in `src/engine/registry.rs`; three ship:

**`follow`** copies the large buys of wallets you choose. When a followed wallet buys one outcome for at least `min_usd` within `window_mins`, at an average price inside the price band, the strategy buys that outcome once at the ask — if the ask is no more than `max_chase` above what the wallet paid and still inside the band — and holds it to resolution. It enters each outcome once, also across restarts, and never sells unless `copy_exits` is set: then, when a wallet sells at least `min_usd` of an outcome the book holds within the window, the book sells its whole position at the bid, withdraws a bid still resting there, and stays out of an outcome the wallet is already selling. With `rest_mins` set it bids instead of taking the ask: an order at the wallet's own price that buys whatever is offered at or below it and rests the remainder for that many minutes, then withdraws it. `max_chase` does not apply to such a book.

```toml
[[strategy]]
id = "my-book"
kind = "follow"
[strategy.params]
wallets = ["0x…"]               # proxy-wallet addresses (the Research tab takes the same)
min_usd = 200                   # smallest buy, summed over the window, that counts
window_mins = 30
min_price = 0.70                # band for the wallet's average price and for the ask
max_price = 0.97
max_chase = 0.03                # furthest the ask may be above the wallet's price
min_days_to_end = 0             # skip markets that end sooner than this
wallets_per_tick = 20           # wallets polled per tick, in rotation
rest_mins = 0                   # above 0: bid the wallet's price and rest that long (at least window_mins)
copy_exits = false              # sell a held outcome when a wallet sells min_usd of it
```

Only `wallets` is required; the other values shown are the defaults. Each order is sized to the book's `per_order_usd`.

**`favourites`** buys teams you name to win, shortly before their games. It reads the open games of the leagues in `tags` and, inside `lead_mins` of a game's start, buys the Yes of "Will <team> win on <date>?" once at the ask, if the ask is inside the price band, and holds it to resolution. A game between two of the named teams is left alone, and an ask outside the band is recorded as a skipped order. It has no fair-value model: it does not judge whether the price is a good one. Its pane on the Strategies tab shows:

- **Next**: when it buys next, whom, and at what ask;
- **Is it working?**: its wins against the number the prices paid need (a team bought at 0.83 has to win 83 times in 100, the fee included), how often a run like that happens at fair prices, what a win brings and a loss costs, and how the price had moved by kick-off. Only prices read within five minutes of kick-off count;
- **Coming up**: its teams' coming games in local time with Gamma's ask as of the last league reading, and what a win or a loss would come to; `skips` marks an ask outside the band;
- **Results**: a row per game, the latest first, with the price paid, the price at kick-off, how it ended and the running total. Bets made with the other kind of money (`LIVE` or `paper`) are marked and left out of the total. Orders that bought nothing are listed for a week.

```toml
[[strategy]]
id = "my-favourites"
kind = "favourites"
[strategy.params]
tags = ["1494", "780"]          # Gamma tag ids of the leagues (Bundesliga 1494, La Liga 780)
teams = ["Bayern München", "Real Madrid", "FC Barcelona"]   # as Polymarket's questions name them; matched anywhere in the name, ignoring case
min_price = 0.50                # band for the ask
max_price = 0.95
lead_mins = 60                  # how long before the start a game is bought
scan_mins = 30                  # how often the leagues' games are read
```

`tags` and `teams` are required; the other values shown are the defaults. A league's tag id is in the `tags` of any of its events at `gamma-api.polymarket.com/events?slug=<event-slug>`. Name a team precisely: "Barcelona" also matches "RCD Espanyol de Barcelona".

**`rewards`** rests two-sided quotes in [liquidity-reward](https://docs.polymarket.com/programs/liquidity-rewards) markets — by default only those nobody else is quoting. A reward market pays a daily pool to resting orders near its midpoint, and where no other order scores, a quote anywhere inside the market's maximum spread has the whole score — so the strategy quotes as far out as still counts, to be filled as rarely as possible. By default it uses cash only: a buy of the first outcome below the market's price, and a buy of the second below one minus it, each of the market's minimum scoring size, or of `quote_shares` where that is more: a larger quote takes a larger share of the pool, and a fill costs as much more. The price is the midpoint the pool scores from (between the best bid and ask of at least the minimum size): where others' orders sit inside the quotes, that is their midpoint, so both sides score alike; in a book nobody quotes near the price, the quotes make the midpoint and sit around the last trade. Quotes follow it once it has moved half the quoting distance. Both sides go on together or not at all: when its limits, or live the wallet's cash, have room for only one, neither is placed and it is tried again at the next tick (the exchange holds each market's buys to the whole wallet, so several markets can quote on the same cash), and when the exchange refuses one, the other is cancelled and the market left alone for 30 minutes. By default, when a quote fills, the market is dropped and the position held to resolution; it is also dropped when someone else starts quoting, when its last trade becomes older than `max_anchor_age_days`, and when the price leaves 0.10–0.90. The engine log says why each market was left.

With `recycle_fills`, a fill doesn't end the market: the filled shares are offered back as that side of the quote (holding Yes, the ask is a sell of the Yes shares rather than a buy of No), so the market keeps scoring. The sell needs no cash and goes on even when the limits have no room for the other side's buy. While shares are offered back, that other side's buy stays off, so a falling price can't add to the position one fill at a time; the market then scores as a one-sided quote, at a third of the two-sided score, until the shares are sold. Held shares are offered from what they cost, not at whatever the price has fallen to: a sweep that fills a quote usually overshoots and the price tends to come back, so an offer that follows the price down sells at the dip (a replay of 116 fills on 2026-12-16 put this at about 30¢ a fill). For 12 hours the offer stays at their average cost, then comes down a cent an hour, so the cash isn't locked for good; it is never under the market's own offer (in a quoted market, its fair price plus 0.2 of the max spread; elsewhere, the best ask) nor on the best bid. The best bid is taken at once when it is within 3¢ of the midpoint and, after the market's taker fee, clears that floor; after 24 hours what the shares cost no longer counts: the bid is taken whenever it is that close, and in a wider book the offer goes to the market's own. A replay of 1,089 fills on 2026-12-29 put a day about 1¢ a share ahead of two. There is no stop-loss before that: in both replays, selling within minutes or an hour lost more than it saved. After a restart the strategy picks its held shares up again first, and shares in a market it no longer quotes (dropped, left, or no longer eligible) are offered by the same rule. Holdings under the exchange's minimum order (5 shares or $1) stay held. Leftovers above it but under the market's minimum scoring size earn nothing, so their market gives up its place to another while they are offered. With `min_income_per_day`, it enters a market others quote too when its formula share of the pool is worth at least that much a day, and stays while it is worth half that; live, once the exchange reports a share for the resting quotes, that share decides whether it stays. A pass takes the quotable markets whose share pays the most, not the first in pool order, keeps the markets it already quotes (after a restart, those its live quotes still rest in), and a market left between passes is replaced at the next tick. Between passes, a market that has been quoted for 10 minutes and pays less than it takes to enter is switched for one worth at least twice as much, looked for a few candidates a tick so the guard is never kept waiting long; one whose shares are being offered back is not, and a market left for paying too little is not switched back to for `reselect_hours`. A market left while it holds shares is not chosen again for `reselect_hours` either, as long as it holds them: they are offered back without taking a place. Polymarket pays a day's rewards only once they reach $1; with `day_target_usd`, the strategy stops for the rest of the UTC day once the day has earned that much, and enters (or stays in) only markets whose share can still bring the day to $1, counting on each of `max_markets` for an equal part. A day of $1 or more is paid in full, so the target only limits fill risk: to quote all day and keep the rest, set it out of reach (`100`) rather than leaving it out. Late in a day that is short of $1, once quoting every market until midnight would cost less than the payout at `min_income_per_day` a day each, it enters markets paying less than `min_income_per_day` too, since otherwise what the day already earned is never paid. Live, what the day has earned is what the exchange counts for the wallet, read every tick (the payout is judged on it, and the estimate below can run a fifth under it); on paper, or when the exchange has not been readable for 10 minutes, it is the estimate.

With `guard`, the engine watches the quoted markets on Polymarket's live market feed between ticks. When a trade, or the midpoint, lands more than halfway from the price the quotes sit around to the quote on its side, it takes that market's buys off within seconds and places none there for two minutes; held shares are still offered. The log line says what tripped it (`guard: a trade at 0.420, quoted around 0.500`). Paper books are guarded the same way, so a paper trial shows what the guard costs in quoting time.

The guard can only act on a move it sees. A price that jumps straight through the quotes fills them first, so `max_move_frac` leaves out markets that have jumped lately: one whose hourly price moved more than that fraction of its max spread in any hour of the last three days is not chosen. With `min_queue_ahead`, each quote sits behind at least that many times its size of others' orders at its price or better (orders at one price fill in the order they came), moved further out where it has to be: a sweep through the book fills them first. With `queue_burst_hours` as well, each side also sits behind the largest burst of trades that hit it in that many hours (trades seconds apart added up, one sweep or several too quick to pull a quote between), so a sweep that size again stops short of it. Neither applies while a fill's shares are offered back: the market then has no buy, and the sell is meant to fill, so it rests where the exit rule puts it. A market where that leaves a quote outside the max spread, or whose book holds less, is left. With `max_markout_loss`, a fill whose price an hour later (the 1h markout) stood more than that many USD a share against it ends the strategy's time in that market and every market of its event for good: the fill was someone who knew better. With `min_age_hours`, a market that opened for orders less than that many hours ago is left alone: nobody knows its price yet, so it pays the most and fills the worst. While the UTC day is under the $1 payout one such market at a time is quoted, since it is often what gets the day there; once the day has reached $1 it is left too, after any shares held there are sold (no buy is on while they are offered back). A new market whose shares are being sold counts as the one.

```toml
[[strategy]]
id = "my-quotes"
kind = "rewards"
[strategy.params]               # all optional; these are the defaults
max_markets = 25                # markets quoted at once, one per event
min_rate_per_day = 1.0          # smallest pool worth quoting, USD per day
max_min_size = 50               # skip markets whose minimum scoring size is larger (shares)
# quote_shares = 30             # shares a side, or the market's minimum where that is more; unset: the minimum. Raise the [strategy.risk] limits with it
min_days_to_end = 3              # by the market's own end date, not its event's
# min_age_hours = 6             # skip markets that opened less than this ago, but for one at a time while the day is under $1
spread_frac = 0.8               # where to quote, as a fraction of the maximum spread
max_anchor_age_days = 7         # skip markets whose last trade is older
reselect_hours = 6              # how often new markets are looked for; every 10 minutes while fewer than max_markets are quoted
fill_at_touch = true            # a trade at a quote's own price fills it, not only one through it
skip_tags = []                  # skip markets with any of these Gamma tags, e.g. ["Finance", "Economy"]
recycle_fills = false           # offer filled shares back instead of holding them to resolution
# min_income_per_day = 0.5      # enter at this share a day, stay to half; unset: only markets nobody else quotes
guard = false                   # pull the buys when the live feed shows the price running at them
# max_move_frac = 1.0           # skip markets whose price moved more than this × the max spread in one hour of the last three days
# min_queue_ahead = 50          # sit each quote behind this many times its size of others' orders
# queue_burst_hours = 24        # with min_queue_ahead: also behind the largest burst that hit its side in this many hours
# max_markout_loss = 0.10       # never quote a market (or its event) again after a fill stood this much a share against us an hour later
# day_target_usd = 100          # stop for the UTC day once it earned this (100: never); set at all, quote only what can still reach the $1 payout floor
[strategy.risk]                 # each market ties up about its minimum size in USD
per_order_usd = 50
max_market_exposure_usd = 60
max_event_exposure_usd = 60
max_total_exposure_usd = 2000
```

Its fills — the cost of quoting — make up its track record like any other strategy's. What the quotes would earn is only an estimate: live, the share of each pool the exchange reports for the wallet's orders, read every tick; on paper, or when the exchange can't be read, the share by the published scoring formula. It is shown as `EST REWARDS` in `poly engine report` and as "Rewards" on the Strategies tab, marked unverified, and is never part of the P&L or the verdict. A pass looks at up to 200 candidates, largest pool first, or at all of them while it quotes nothing. Each candidate's pool is read on its own before it is quoted, since the list can lag a cut, and the quoted markets' pools are read again every 5 minutes: a market whose pool has ended is dropped, and nothing is estimated while they have not been readable for half an hour. Set live, it quotes on the exchange. `poly engine report` then lists LIVE QUOTES, the shares the exchange filled next to the shares the tape would have filled on paper. In the list on the Strategies tab it then says what it is doing (`quoting 2`, `holding 1`, `idle`, `done for today` or `stopped`) and what its quotes earn a day; its P&L is rewards paid plus closed fills. The pane answers whether it quotes and whether today will pay the $1 a day Polymarket pays from, then compares the days. Clock times are local, days are UTC days:
- **Quoting**: each market it quotes, with what that earns a day and the share of which pool it is — or since when it quotes nothing, why, and when it looks or quotes again. Shares offered back count as a quote while their market still earns on them. While it quotes, an order refused in the last hour is named too, until that market takes one;
- **Holding**: shares it has not sold, what they cost, the price they are offered at, and what selling them into the book would come to now, after the fee (read every 30 seconds). Leftovers under the exchange's 5-share minimum can't be sold and are only counted;
- **Today**: what the exchange has counted so far, which is what gets paid, and when it passes $1 at the current rate, or what it would have to earn a day to still get there;
- **A row per UTC day**: the part of it a buy was on the book (UP), what it earned, a bar against the $1 line, what was paid, the fills, and the net of the payout and the shares sold or settled that day. EARNED is the exchange's count, read every minute; `~` marks the engine's own estimate, shown for a day the count could not be read. Today's bar turns green only once the count has passed $1. PAID is the wallet's `REWARD` activity (read every five minutes). A day that earned $1 or more is `due` until an hour after it ends, then `not paid` if nothing came; one `under $1` is forfeited and counts as $0;
- **Fills**: what a fill comes to on average, next to what a paid day brings, and the worst one;
- **Limit**: how much of `max_total_exposure_usd` is taken by the cash in its buys on the book and what the shares it holds cost. What a sale lost is gone and takes none of it.

`poly --json engine report` has what the ledger knows of this under a strategy's `live_rewards`.

`poly rewards` opens a live view of the wallet's rewards, engine or not, and refreshes it every 30 seconds:
- **Today**: what the exchange has counted so far against the $1 payout, what your orders earn a day right now, and when that passes $1;
- **The days**: a bar per UTC day against the $1 line, green when it was paid. The exchange forgets a day's earnings after about a week; older days show the payout, or the engine's estimate marked `~`, which the total leaves out;
- **The selected day's markets**: what each earned, what it earns a day now, and the engine's estimate if this machine has one.

`←→` picks the day, `↑↓` / `PgUp` `PgDn` scroll its markets, `r` refreshes, `q` quits. With `--once` or `--json`, or when piped, it prints instead: a day (yesterday when omitted) with an ESTIMATED column next to what each market earned, including markets that were estimated but earned nothing, or one line per day of a range. The JSON also gives each day's payout as `paid`, `null` when there was none (yet).

A pilot is an ordinary book with tight limits. This one quotes one market at a time at the 20-share minimum. A two-sided quote ties up about $18; a fill adds about $9 of shares, which are offered back as one side of the quote:

```toml
[[strategy]]
id = "rewards-pilot"
kind = "rewards"

[strategy.params]
max_markets = 1
max_min_size = 20
min_rate_per_day = 20           # pools under $20/day rarely pay a small share worth having
min_days_to_end = 30
# Topics settled by a scheduled release fill a quote the moment it lands.
skip_tags = ["Finance", "Business", "Economy", "Earnings", "KPIs", "Fed Rates", "Weather", "Crypto Prices"]
# A fill is offered back rather than frozen. Quote at 0.4 of the max
# spread, and enter a contested market at $1 a day (stay to 50¢). A day
# under $1 is never paid, so day_target_usd is set to quote what can still
# reach it; past $1 a day is paid in full, so the target is out of reach.
recycle_fills = true
spread_frac = 0.4
min_income_per_day = 1.0
day_target_usd = 100
guard = true
# Stay out of markets that jumped more than twice the max spread in an
# hour, sit behind 100 shares of others' orders, and never go back where a
# fill stood 10¢ against us an hour later.
max_move_frac = 2.0
min_queue_ahead = 5
max_markout_loss = 0.10

[strategy.risk]
per_order_usd = 20
max_orders_per_day = 100
max_daily_loss_usd = 10
max_total_exposure_usd = 40     # a quote plus one recycled fill, with room to spare
max_market_exposure_usd = 30
max_event_exposure_usd = 30
```

Running a pilot:
- **Go live** with `m` on the Strategies tab; the CLI only sets `off` or `paper` (`poly engine mode rewards-pilot paper` stops it and cancels its quotes on the exchange).
- **Watch it** on the Strategies tab, or with `poly engine status` (its LIVE column: open positions and the cash in them), `poly engine report` (LIVE QUOTES, the record of its real orders) and `poly orders`. The engine log says what it placed, cancelled, left and why, and what tripped the guard.
- **Check the money** the day after: `poly rewards` shows whether yesterday was paid, and what each market earned next to the engine's estimate (payouts land between 00:00 and 00:16 UTC for the previous UTC day).
- **Don't trade its positions by hand** while it runs. The engine's ledger only knows its own orders: shares you sell yourself still count as held, and a recycling book keeps offering them (the exchange refuses, and the market is paused for 30 minutes). Set the strategy to paper first, and expect the ledger to show the position as still open.

### Running the engine on a server

A laptop that sleeps or loses its connection leaves the engine's quotes unwatched. The engine can run on a small Linux server instead, as a systemd service. 1 GB of memory is plenty: the program is built on your own machine, in Docker, and sent over. Polymarket refuses orders from some countries, among them Germany, France, the UK and the US ([list](https://docs.polymarket.com/api-reference/geoblock)): on the server, `curl https://polymarket.com/api/geoblock` must say `"blocked":false` before anything else.

1. Create an Ubuntu 24.04 or 26.04 server (x86-64) with your SSH key, and add two aliases to `~/.ssh/config`: `poly-root` (user `root`) and `poly` (user `poly`).
2. Set it up once with `scp scripts/server-setup.sh poly-root: && ssh poly-root bash server-setup.sh`: the time zone Europe/Vienna (edit the script for yours), a synchronized clock, automatic security updates, key-only SSH behind a firewall, a `poly` user, and the engine's user service `poly-engine`, installed but not started.
3. Install the program with `scripts/deploy.sh`. It builds `HEAD` once it is on `origin/main` (so it has passed CI), sends it over and restarts the engine if its service is enabled. Docker must be running; the first build takes a few minutes. Run it again after every engine change. `ssh poly poly --version` then names the commit it runs.
4. Copy your `config.toml` (the keys) and `strategies.toml` to `~/.config/poly/` on the server, mode 600. In that `config.toml`, set `snapshots = false` under `[tui]`: a TUI left open there would fill a small disk with market snapshots within weeks. Set `host` under `[engine]` to the server's hostname in both copies of `strategies.toml`, so no other machine starts the engine.
5. Stop the engine where it ran. Copy its ledger with `sqlite3 engine.db ".backup engine-copy.db"`, and send that copy (as `engine.db`) and `strategies_state.json` to `~/.local/share/poly/` on the server. Then start it: `ssh poly 'systemctl --user enable --now poly-engine'`. Live orders resting on the exchange carry over: the engine finds them in its ledger.
6. Keep copies with `scripts/backup-engine.sh`. It saves the server's ledger, modes and `strategies.toml` to `~/.local/share/poly/server-backups/` on your machine, one file a day, the latest 30. Run it every hour from launchd or cron: once the day's copy is there it does nothing.
7. Get an email when it stops. Create a check at [Healthchecks.io](https://healthchecks.io) (free) with a period of 5 minutes and a grace time of 10, set its ping URL as `ping_url` under `[engine]` in the server's `strategies.toml`, and restart the engine with `ssh poly 'systemctl --user restart poly-engine'`. The engine fetches that URL after each round, so the email comes about 15 minutes after the server goes down or the engine stops or hangs.

The engine logs to `~/poly-engine.log` on the server, rotated weekly. `ssh -t poly poly` opens the TUI there, and `ssh poly poly engine status` answers without it.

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
# refresh_interval_secs = 30  # positions; the market list reloads at twice this, while the Markets tab is open or a price alert waits
# max_markets = 2500
# default_dry_run = false
# market_max_slippage = 0.02  # how far past the best price a market order may reach (0.02 = 2¢)
# alert_bell = true        # ring the terminal bell when a price alert fires
# snapshots = true         # take the hourly market snapshot (about 13 MB) while the TUI is open
```

Environment variables (`POLY_PRIVATE_KEY`, `POLY_API_KEY`, etc.) and `.env` files always take priority over the config file.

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
├── collect.rs    Market snapshot pass shared by the TUI and `poly collect`
├── engine/       Strategy engine: strategy contract, registry, risk, paper broker, ledger, stats
├── weather.rs    Weather-market metadata: resolving airport, true local end-of-day
├── persist.rs    JSON state persistence (UI state, watchlist, snapshot meta)
├── error.rs      Typed error handling with actionable messages
├── tui/
│   ├── mod.rs        Event loop entry point, tests
│   ├── state.rs      App state, enums, AppEvent
│   ├── events.rs     Event dispatch (AppEvent → state mutations)
│   ├── commands.rs   The one table of key bindings: command palette, help overlay, drift tests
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
validity, and the on-chain allowances and approvals (CTF and Protocol V2)
before placing real orders.

## License

[MIT](LICENSE)
