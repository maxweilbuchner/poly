# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- **Live prices in the Markets list.** Bid, ask and price on the rows around the selection, on starred markets and on held positions now follow Polymarket's live feed and change within a second, without waiting for the next list reload; Positions shows current price and unrealized P&L from the same feed. The tab bar shows `● list live` on the Markets and Positions tabs. If the feed drops it shows `● list stale` and the list is marked "prices from last reload" until it reconnects.
- **Bid/ask, 24h change and 24h volume in the Markets list.** Each row now shows the leading outcome's best bid and ask and its price move over the last 24 hours, in points. `s` gains two sort orders: 24h volume and 24h change (biggest move first, in either direction). The volume column shows 24h volume unless the list is sorted by lifetime volume. Narrow windows drop the probability bar, Ends, Category and the 24h change, in that order, before the bid/ask.
- **`poly collect` takes the hourly market snapshots without the TUI**, so the dataset no longer has gaps while the TUI is closed. It prints one line per run (time, markets, new resolutions, duration); `--once` takes a single snapshot and exits non-zero on failure, for cron or launchd (the README has a launchd example), and `--interval-mins` changes the schedule. The TUI and the collector can run side by side: whichever starts an hour's snapshot second skips it, and the Analytics tab's "Last pull" shows the collector's run after the next refresh.
- **Typed filter values on the Markets tab.** `D`, `P` and `V` open a one-line prompt for an exact value: ends within `36h` / `2d` / `1w`, a probability range such as `20-60`, or a minimum volume such as `50k`, `2m` or `1500`. The value shows in the filter line and is kept across restarts; `Enter` on an empty prompt clears the filter, and `d` / `p` / `v` still cycle the presets.
- **Search finds markets outside the loaded list.** `/` still filters the loaded markets as you type; pressing `Enter` now also searches all of Polymarket and adds matching markets to the list. The search bar shows the search running, how many markets it added, or that nothing more was found. Search also matches outcome names, such as a team or candidate.
- **Trade history and realized P&L on the Positions tab.** `h` switches the bottom panel between open orders and your latest 200 fills, with time, market, outcome, side, price, size and value; `Tab` focuses it and `↑↓` scroll. The summary shows Realized P&L next to Unrealized P&L: what Polymarket has booked on your sells and redemptions, across positions you still hold and ones you have closed. Fees are not listed, because the public trades feed does not report them.
- **Value and Return % per position.** Wide windows add a Value column (shares × current price) and a Return column (current price against your average entry) to the Positions table. Narrower windows drop Value first, then Avg, then Return, and always keep Cur and P&L.
- **Settled losses are hidden on the Positions tab.** Positions that resolved against you and have nothing to redeem no longer sit in the list; the panel title says how many are hidden ("3 settled hidden") and `l` shows them again. The choice is remembered across restarts, and the summary totals still include them.
- **Exposure by expiry.** The Positions summary has a line with your current position value grouped by time to market end: under 24 hours, under 7 days, later, and "ended" for money waiting on resolution or redemption.
- **Net-worth chart ranges.** `t` on the Balance tab switches the chart between 1d, 1w, 1m and all; the panel title shows the range.
- **Recent trades on market detail.** A tape beside the order book lists the selected outcome's latest public trades — time, taker side, price and size — loaded when the market opens and extended live as fills happen. Windows too narrow to fit it beside more than two order books leave it out.
- **Your position and resting orders on market detail.** When you hold shares or have open orders in the market, the header shows the outcome, size, average and current price and P&L, and the number and size of resting orders per side.
- **`o` on market detail opens the market on polymarket.com** in the default browser.
- **Bid/ask, 24h change and 24h volume in the Markets list.** Each row now shows the leading outcome's best bid and ask and its price move over the last 24 hours, in points. `s` gains two sort orders: 24h volume and 24h change (biggest move first, in either direction). The volume column shows 24h volume unless the list is sorted by lifetime volume. Narrow windows drop the probability bar, Ends, Category and the 24h change, in that order, before the bid/ask. These figures come from Gamma with each list refresh, so they are as fresh as the list itself.
- **Select mode on the market detail screen** (`v`) — releases terminal mouse reporting so the terminal's own text selection and copy work over the whole screen; mouse reporting is what made text unselectable in the TUI. The screen stops updating while select mode is on so live prices and countdowns don't wipe a selection, and scrolling (which terminals send as arrow keys) doesn't change the selected outcome. A yellow indicator line at the bottom of the header shows while it is active, on every market, and any navigation away — back, a tab switch, a modal — ends the mode and re-arms the mouse automatically.

### Changed
- **The probability presets on `p` are now 5–95% (contested), 80–98% and 2–20%**, replacing 90–98% and 85–98%. The probability filter now looks at the Yes price (the first outcome) instead of whichever outcome is leading, so 80–98% lists likely-Yes markets and 2–20% lists long shots.
- **The Balance tab shows net-worth change over 1 day, 7 days and 30 days, in dollars and percent, in place of Return p.d./p.m./p.a.** The figures include deposits and withdrawals and are labelled so: Polymarket's API does not report those reliably enough to subtract, and the old annualized returns counted a deposit as profit. A window shows "—" when no net worth was logged at its start.
- **P&L on the Positions tab is in dollars and cents** (`-$11.00`), where it showed four raw decimals (`-10.9999`).
- **Market rules open in a scrollable overlay.** `e` on market detail used to expand the description in place and push the order book off the screen; it now opens the full text on top, scrolled with `↑↓`/`jk` and `PgUp`/`PgDn` and closed with `Esc`.
- **Market detail has a real price chart.** The two-row sparkline is replaced by a chart of the selected outcome with a price axis and a time axis, drawn across the full panel width. `t` steps through six ranges (1h, 6h, 1d, 1w, 1m, all), and the title shows the last price, the change over the range and its high and low. Terminals too short for the chart and the order book together show the same figures on one line. Loading, a failed load (`r` retries) and a range with no history each say so. The detail key hints in the status bar now fit an 80-column terminal.
- **The order book on market detail is a price ladder.** Each outcome shows asks stacked above bids with a spread and mid row between them, and every level carries its size, the cumulative size from the touch and a depth bar. Levels where you have a resting order are marked `●` with the unfilled size. The ladder fills the panel height instead of stopping at 10 levels; narrow panels drop the cumulative column, then the bar, and keep whole prices. The order form's book uses the same ladder.
- **The order form keeps the tab bar and status bar on screen.** It used to cover the whole terminal, hiding the "book live" and "user live" indicators while an order was being entered. The form's key hints now sit in the status bar like every other screen's.
- **The Positions summary shows the number of positions** in place of a share total added up across different markets.
- **The Analytics tab is one simple screen.** It shows what the hourly snapshots have collected (rows, markets, date span, resolutions, database size, last and next pull) and a calibration table: how often markets priced in each 10% band 3 hours before close resolved YES. All collected data is kept and collection continues.
- **The TUI starts without waiting on the database.** A legacy CSV-import check counted every snapshot row on each launch, which took about 20 seconds on a large database.
- **Polymarket Protocol V2 markets are skipped.** These markets (Gamma `version: "v2"`, settled on ExchangeV3; some NYC temperature markets already run on it) need a different order signature, approvals and redemption. They no longer appear in market lists or search. `poly buy`/`poly sell` on one of their tokens stops with an explanation instead of sending an order the exchange would reject.
- **Protocol V2 holdings are marked `[V2]` on the Positions tab**, and buy, sell and close on them stop with a message pointing to polymarket.com. `poly market` on a V2 condition or token ID now says the market runs on Protocol V2, where it used to say not found.

### Removed
- **All automated trading: the WeatherBot, Observer and Engine tabs, `poly engine`, the Open-Meteo forecast on weather market detail, and the `POLY_ALERT_WEBHOOK` setting.** poly is now a manual trading client while trading strategies are rebuilt. The bots' ledgers and audit logs in the data folder are left on disk, and the market history database keeps collecting. Tabs are renumbered `1`–`5`: Markets, Positions, Balance, Analytics, Viewer.
- **`poly migrate`** and the automatic import of pre-SQLite CSV files.
- **Analytics charts beyond calibration**: the probability distribution, resolution bias, high-confidence accuracy, calibration matrix and recurring-series ranking, along with the calibration-window (`t`), regression (`w`) and collapse (`s`) keys. Also removed: the background `group_slug` backfill, which re-requested the same 1,000 resolutions from Gamma on every launch.
- **The airport station and local time on weather markets**, shown in the market list and on market detail, along with the "local time" sort. Weather markets still count down to the real end of the local day.

### Fixed
- **Nomination and election markets are categorised as Politics.** Markets such as "Will … win the 2028 Democratic presidential nomination?" were labelled Sports, so the category filter put them in the wrong group. Season and match winners ("win the 2026-27 UEFA Champions League", "win on 2026-11-10") stay Sports.
- **A market no longer appears twice in the Markets list.** Polymarket sometimes returns the same market on two pages of its volume-ordered list, and repeats within the first batch of pages were not removed, so a market such as "Will China invade Taiwan by end of 2026?" could show on two adjacent rows.
- **The net-worth chart no longer prints a stray `$` at the start of its top grid line.**
- **The live order book stays on the WebSocket.** The feed's messages were not recognised, so market detail dropped to polling the book every 10 seconds right after connecting. Books now update as orders are placed and cancelled.
- **The Positions tab fits an 80-column terminal.** Current price and P&L were cut off the right edge; narrow windows now drop Avg first, then tighten the Outcome and Status columns, and keep Cur and P&L visible. The summary boxes on Positions and Balance drop their least important columns instead of running the headings together, and the Positions summary labels are now "Unrealized P&L" and "Return".
- **The help screen lists the real sort and filter steps.** It described the date filter as "all → today → 7d → 30d" and the probability filter as a single 80–98% toggle; both now show the steps the `d` and `p` keys actually cycle through. The category filter (`c`) is listed too.
- **Opening the Viewer tab no longer captures the keyboard.** With no address loaded it went straight into address entry, so `?`, `q` and the tab keys `1`–`4` were typed into the address field. Press `/` to enter an address, as on the Markets tab.
- **The market detail header no longer leaves blank rows under the description.** It reserved up to five rows for the description but drew only one, which took that space away from the order books.
- **`poly prune --keep-days` cuts off at the exact time.** It kept up to a day more than asked, because rows from the cutoff's calendar day never counted as older. The Balance tab's net-worth history window had the same off-by-a-day start.
- **Resolved markets with no price history are no longer requested again on every Analytics refresh.** Each launch, hourly snapshot and `r` re-asked the price-history API about every market it had no price for (several thousand requests on a large database). Those markets are now remembered and asked about again after 30 days.
- **The Analytics row count stays right after `poly prune`.** It was derived from the highest row id, which deleting rows never lowers. `poly prune` and `poly compact` now store an exact count that later snapshots keep up to date.
- **A failed database read no longer shows as an empty dataset on the Analytics tab.** While the database was locked (for example during `poly compact`) the tab showed 0 rows, 0 markets and 0 resolutions. It now keeps the previous figures and shows "Database read failed" with the reason.
- **The Analytics calibration table fits an 80x24 terminal.** The last two price bands and the pricing progress were cut off; short terminals now drop the spacer lines, and pricing progress shows in the panel title.
- **The Analytics tab no longer scans the whole snapshot index on each refresh**, which took over two seconds on a 48M-row database.
- **A failed market snapshot waits five minutes before the next automatic attempt.** It was retried on every 50 ms tick, which flooded Gamma with requests while offline or rate-limited and kept the "Snapshot error" message on screen. `p` on the Analytics tab still retries at once.
- **Calibration uses the right snapshot when no stored price exists.** The fallback was meant to take the last snapshot before "3 hours before close", but it compared timestamps in two formats and skipped every snapshot from that calendar day, so it used an older price.
- **Positions load again** after Polymarket retired Data API v1 on 2026-11-02, which made every positions view fail with `HTTP 410: Data API v1 has been retired`. This covers the Positions and Balance tabs, `poly positions` and the wallet viewer. Positions now come from Data API v2. Up to 5,000 positions are listed, largest first, instead of v1's 500, and positions in archived markets are still listed.
- **Won/lost, Redeem and neg-risk handling on positions work again.** They now come from on-chain settlement (`/v2/tokens`) instead of a per-market Gamma lookup that had been failing silently because Gamma stopped accepting condition IDs. Before this fix, resolved winners never showed as won or redeemable, and neg-risk positions were sold from the Positions tab as if they were standard markets.
- **Looking up a market by condition ID works again.** `poly market 0x<condition-id>` finds open and closed markets, and resolved markets get their resolutions recorded for calibration again. Gamma had started rejecting condition IDs on `/markets/{id}`, so these lookups were silently coming back empty.
- **The market-detail price chart shows data again**, and price history and calibration prices now come from Data API v2 `/v2/prices-history`, which replaced the CLOB route. The chart had been asking the CLOB route by condition ID, which it answers with an empty history. Calibration now reads the exact last price before the cutoff instead of the nearest hourly candle. `poly price-history 0x<condition-id>` charts the market's first outcome.
- **Token-ID lookups find the right market.** `poly market <token-id>` showed an unrelated market, and `poly buy`/`poly sell` took the neg-risk setting from that market, so orders on neg-risk tokens could be signed for the wrong exchange and rejected. Gamma ignores the `clobTokenIds` filter these lookups used; they now use `clob_token_ids`.
- **Sub-cent prices are signed exactly.** Most markets now quote on a 0.001 tick and some on 0.0025, and an order like 10.37 shares at 0.9975 had its cost rounded to 4 decimals, which put the implied price off the tick. The cost now keeps every decimal the price needs. Manual orders (CLI and the TUI order form) accept any price above 0 and below 1 with up to 4 decimals instead of advertising 0.01–0.99.

## [0.9.0] - 2026-09-04

### Added
- **Engine `execution = "auto"`** — chooses maker or taker per intent from the live book instead of committing to one mode in config: rest one tick inside the spread when the spread is 2+ ticks (front of the queue, ≥1 tick of price improvement plus maker treatment) or when the far side sits beyond the limit (resting is the only route to a fill); cross immediately when the spread is 1 tick and the far side is within the limit, where joining the queue saves one adversely-selected tick at the cost of possibly missing the fill. An expired resting attempt needs no special fallback: the strategy re-emits the intent and the choice re-runs against the book as it stands then. Maker timing settings (`maker_timeout_secs`, `maker_reprice_secs`) apply and are validated; `taker` remains the default.
- **`poly engine report` — edge attribution** — slices the engine ledger *and* the WeatherBot paper ledger by city, entry-price band, and source, reporting each slice's realized win rate against the win rate its entry prices implied. The spread between the two — not green PnL, which 0.98 favorites produce even at fair prices — is what says a slice was mispriced, and it is the evidence the `cities` allowlist should be pointed at. First run over the 390 resolved historical trades already separates strong positive-edge stations (Seoul +5.3%, Hong Kong +7.0%, Moscow, Tokyo) from systematically negative ones (Miami −13.2%, Wuhan −6.4%, Wellington, Helsinki, Amsterdam).
- **Report-aligned METAR polling** — the WeatherBot and Observer pollers learn each station's routine report minutes from its own recent observations and poll every 15 s from 2 minutes before an expected report until 9 minutes after it, dropping to 120 s in the dead stretch of the hour (60 s flat when no schedule can be read). Latency converts to edge exactly when a fresh report lands, so the request budget concentrates there — typical time-to-see-a-new-METAR falls from ≤60 s to ≤15 s at roughly the same request rate. Half-hourly stations get two hot windows; a station too chatty to have a schedule keeps the flat cadence.
- **`lock-harvest` physical-lock shadow gate** — pre-window shadow entries are now admitted by *physics* instead of the clock: the observed extreme must already beat every remaining forecast hour (Open-Meteo best_match hourly, compared in whole-degree METAR terms), however early the local hour is. This un-blocks the shadow window, which was structurally dead: for a market closing at local midnight, "T > 7h to resolution" and "before 17:00 local" are the same condition, so the clock gates refused nearly every hour the shadow window covered. Comes with a paper-only `shadow_floor_price` (default off) so shadow entries can record the pre-convergence 0.70–0.95 asks the earlier-entry thesis is actually about — the live floor, band, window and gates are untouched, and every shadow intent's audit context now records `physical_lock`, `forecast_remaining_c` and `local_hour` so flip rates can be scored per gate.

## [0.8.0] - 2026-09-02

### Added
- **Entry-window timeline strip** — the WeatherBot tab now shows, above the table, each watched ladder's next actionable transition sorted soonest-first (`Guangzhou highest closes 0h48m · Tokyo highest opens 2h00m`), counting down to the live entry window the executor gates on (`min_hours_to_resolution`…`max_hours_to_resolution`, default T−7h…T−4h). Ladders past their window or without a parseable end date drop out, and when nothing is upcoming the strip says so instead of rendering blank.
- **Alerting on live-eligible signals and kill-switch trips** — when a signal clears every live gate (a real order is about to be placed) or the trailing-EV kill switch goes armed → tripped, the bot rings the terminal bell and raises a status-bar flash, and POSTs `{"event": "live_signal"|"kill_switch_tripped", "market": ..., "detail": ...}` to `POLY_ALERT_WEBHOOK` when that is set. Alerts fire on the *transition* into the state, not on every poll, so a bracket that re-triggers each cycle rings once. The webhook is fire-and-forget with a 5s timeout — a failed or missing endpoint is a debug note and never touches trading or the UI.
- **Bucket-ladder histogram** — the WeatherBot tab now draws the selected market's full bracket ladder beneath the table: one bar per bracket scaled by its price, the bracket containing the observed METAR extreme marked `◄ obs` with its degrees of headroom to the adjacent bracket's flip point, and the market's favored (priciest) bracket marked `◄ fav`. When the two disagree, the lock thesis is visibly not in yet. The widget (`tui::widgets::ladder`) takes plain data — no `App` — so other screens can reuse it; the per-bracket prices come from the runtime's markets snapshot, with the locked winner's live book ask preferred so the panel and the table agree.
- **Engine tab** (`8`) — a read-only TUI window on the strategy engine, which until now was only visible through `poly engine status`. Shows the ledger performance summary (win rate, realized PnL, profit factor, max drawdown, open exposure), the trailing-EV kill switch's live armed/tripped state against the configured threshold, a sparkline of the rolling mean net PnL over resolved trades, and a scrollable table of the recent audit trail — including the intents the risk manager **refused** and the exact control that fired. Reads only the tail of `engine_audit.jsonl`, off the render thread, and refreshes every 5s (`r` forces a reload).
- **Engine `maker` execution mode** — approved intents rest one tick inside the spread instead of crossing it, repricing when outbid and expiring unfilled, with paper fills booked pessimistically at the posted price (only when the ask trades through it) and charged the maker fee, whose provenance is recorded in every audit line. Configured via `execution`, `maker_timeout_secs`, `maker_reprice_secs`, `assumed_maker_fee_rate_bps` in `engine.toml`; defaults keep the existing taker behaviour. The win is mostly price improvement (a one-tick-better fill is ~$0.01/share, versus a ~$0.0015/share weather taker fee at 0.97 under the published bell-curve schedule), plus maker treatment: makers are never charged fees and the Maker Rebates Program pays them a share of collected taker fees.
- **`lock-harvest` `cities` allowlist** — an optional `cities` list in the strategy's `engine.toml` table (default absent = unchanged) restricts which discovered ladders the strategy trades, matching a ladder's city display name or station ICAO case-insensitively, so the per-day risk budget can be concentrated on trusted METAR stations without a code change. (Chinese-city stations — ZBAA, ZGGG, ZSPD and friends — were already in the generated airport table, so they are tradeable today; the filter narrows, it does not extend.)

- **Engine `[sizing]` table with fractional-Kelly position sizing** — with `mode = "kelly"`, stake scales with bankroll and the ledger-measured win rate for comparable entries (same strategy, same side, entry price within ±0.05, trailing `kill_trailing_n` resolved trades), applied as `kelly_fraction` (default 0.25) of full Kelly, falling back to fixed sizing below `kelly_min_trades` (default 30) resolved comparables. The existing risk caps still bind after scaling, and a stake under the CLOB minimum is skipped with an audited reason, never rounded up. Bankroll comes from the live balance (refreshed on the settlement cadence, never per intent) or `paper_bankroll`; the full derivation — win-prob estimate, sample size, full Kelly, applied fraction, bankroll source — is recorded in each intent's audit line. Defaults keep fixed sizing.
- **`lock-harvest` paper-only shadow entry window** (`shadow_max_hours_to_resolution`, default `None`) — in paper mode the strategy also records entries in `(max_hours_to_resolution, shadow]` that clear every other gate, tagging each intent's audit context `"window": "shadow"` vs `"live"` so the earlier-entry thesis (leaders at T−8h+ flipped 13–33% in the June study) builds a separately scoreable track record. A live run ignores the setting entirely — the window classifier refuses past-the-live-edge entries before consulting the config — and configs that don't extend beyond the live window are rejected at load.
- **`lock-harvest` adjacent-bucket NO legs** (`adjacent_no`, default off; `adjacent_no_max_legs`, default 1) — once a ladder is locked, the strategy can also buy the NO of the bracket(s) the lock renders dead, preferring the arithmetically certain side (below the winner for Highest, above for Lowest) over the side held only by the headroom guard, under the same price-band, entry-window, staleness and sizing gates as the YES leg. A strictly safer read than the winner's YES (it also pays when a third bracket steals the win), with a per-ladder-per-day leg cap in strategy state because the risk manager's per-market cap keys on `condition_id` and cannot see adjacent brackets as one bet. Paper-first until the shadow ledger earns it.
- **`ladder-sum` strategy** (`poly engine run ladder-sum`) — a consistency arbitrage that buys every bracket of a complete temperature ladder when the YES asks sum below $1 net of estimated taker fees on all legs. Guarded by a structural completeness check that rejects truncated ladders (the classic false arb), a free Gamma-mid screen confirmed against live books before any decision, an epsilon-tolerant boundary, a whole-set-or-nothing CLOB-minimum veto, and one shot per ladder per day. Configured via `[ladder_sum]` (`min_discount`, `max_shares`, `scan_every_ticks`, shared `cities` allowlist). Paper-first on purpose: execution is not atomic across legs, so a partial fill is an outright position — the shadow ledger measures how often the full set would have filled before any live use.
- **Opt-in `auto_redeem`** — when enabled, the engine redeems settled live winners on-chain after settlement bookkeeping is saved, one `redeemPositions` transaction per market, best-effort: failures (including the current proxy-wallet limitation) are audited with the actionable reason and never disturb the ledger.
- **WeatherBot `Local` column** — the watched-ladder table now shows each station's current local clock (`3:42 pm`) right after City, always visible at any terminal width. Weather markets resolve over the station's local calendar day, so the airport clock — not the UTC close — is the operative time when judging whether a daily extreme is in.

### Changed
- `scripts/gen_airports.py` understands the NOAA timeseries URL format and now **unions** freshly discovered stations with the existing table instead of replacing it — a re-run can no longer silently drop out-of-season cities (a snapshot-time re-run today would have shrunk the table from 51 stations to 28).
- Default `assumed_fee_rate_bps` fallback lowered 1000 → 500 in both the engine and the WeatherBot, matching the published weather-category taker rate (0.05 per docs.polymarket.com/trading/fees, 2026-09). The fee formula was already the correct bell curve (`rate × p × (1−p)`); only the assumed rate was double the documented one, overstating fees in paper PnL and net-edge gates whenever the live per-token rate fetch failed.

### Fixed
- Zhengzhou (ZHCC) and Jinan (ZSJN) added to the generated airport table — both have live temperature ladders today whose local time, end-date override, and bot discovery silently failed as unknown stations. Seoul's display name follows Polymarket's current market naming ("Seoul (Incheon)").
- A weather station whose ICAO prefix maps to no known country no longer renders a dangling `·` separator in the Markets list Loc column and the detail-view stats line.
- Plain `cargo install --path .` no longer fails on rustc 1.91–1.93: the manifest now declares `rust-version = "1.91"` (matching the CI image pin) and opts into the MSRV-aware resolver (`resolver = "3"`), so a fresh, lockfile-ignoring resolution skips dependency versions that need a newer toolchain (alloy ≥ 2.4.1 wants 1.94) instead of picking them and refusing to build.
- Weather station detection recognizes the new NOAA resolution-source URL (`weather.gov/wrh/timeseries?site=<icao>`) that Polymarket switched to from the Wunderground link (~Aug 2026). The Wunderground URL's disappearance had silently broken every ICAO-derived feature on current weather markets: airport-local time in the Markets list and detail view, the local-time sort, the true local end-of-day `end_date` override (countdowns fell back to the placeholder noon-UTC close), and ladder discovery in the WeatherBot/Observer. The country tag shown next to the ICAO is now derived from the ICAO prefix, since NOAA URLs carry no country segment. (`outcome: yes|no`, defaulting to `yes` so existing ledgers load unchanged), and settlement pays the correct side — a NO-leg entry previously would have settled sign-inverted, poisoning realized PnL, the daily-loss control, and the trailing-EV kill switch.
- Release pages no longer advertise macOS download links that 404: the CI release job now probes the package registry and links only the binaries that were actually uploaded. macOS build jobs are opt-in (run the pipeline with `MACOS_BUILDS=true`) instead of always-queued-and-allowed-to-fail, so pipelines no longer sit stuck on unavailable SaaS runners and a real darwin build break fails visibly. The release rule's tag regex is now end-anchored, so pre-release tags like `v0.7.1-rc1` no longer trigger a full release.

## [0.7.0] - 2026-07-03

### Added
- **Strategy engine** (`poly engine`) — a headless systematic-trading runtime that runs any pluggable strategy with central risk management: `poly engine run <name>` (paper mode by default; `--live` places real orders and requires typing `live` at an interactive confirmation), `poly engine status` (ledger performance report: win rate, realized PnL, profit factor, max drawdown, open exposure), `poly engine list`. Every strategy intent passes one `RiskManager` chokepoint (per-order USD cap, daily order count, daily loss limit, total and per-market exposure caps, trailing-EV kill switch) and every decision — including rejections — is appended to `engine_audit.jsonl`. Paper fills charge the estimated taker fee; settlement reads the on-chain market resolution, never the strategy's own opinion. Config: `~/.config/poly/engine.toml` (`[risk]` + one table per strategy).
- **`lock-harvest` strategy** — the June 2026 evidence study as code: buys the locked weather bracket only in the 0.97–0.99 ask band inside the T−7h…T−4h window, with METAR plausibility guards, staleness refusal, and per-signal gate context (observed extreme, headroom, hours-to-resolution) recorded in the audit trail. Reuses the WeatherBot's ladder discovery and METAR replay; execution, risk, and accounting belong to the engine.

### Changed
- WeatherBot live-order gates re-calibrated from the June 2026 evidence study (263 resolved paper trades + a CLOB price-history backfill of all 1,713 resolved weather brackets). Real orders now require **all** of: ask ≥ `floor_price` (default raised 0.85 → **0.97** — every one of the 15 June paper losses entered below 0.97, while ≥0.97 entries went 141/141), time-to-resolution inside `[min_hours_to_resolution, max_hours_to_resolution]` (default **T−7h…T−4h**, the only region of the flip curve where the leader's no-flip rate beats the price net of fees; leaders at T−8h+ flipped 13–33% of the time), and per-share edge net of the estimated taker fee ≥ `min_net_edge` (live per-token fee rate, falling back to `assumed_fee_rate_bps` = 1000). Paper trading keeps the wider band (new `paper_floor_price`, default 0.85) so the sub-floor range keeps building a shadow track record without risking capital.
- WeatherBot now has an automatic **kill switch**: when the mean fee-adjusted PnL of the last `kill_switch_trailing_n` (default 40) resolved live-eligible paper trades drops below `kill_switch_min_ev` (default $0), real orders are refused until the trailing expectancy recovers. Paper trades mirror every live-eligible signal 1:1, so the shadow ledger tracks the live edge even while disarmed.
- WeatherBot audit records (`would_order`, `order_submitted`) now capture the gate context that June's loss forensics had to infer: observed extreme, headroom to the adjacent bracket's flip point, hours-to-resolution, and (on submit) the live fee rate and net edge.

## [0.6.0] - 2026-07-02

### Changed
- Replaced the unmaintained `ethers` 2.0 dependency with `alloy` for all EIP-712 order signing, key handling, address types, and on-chain reads/redemption. EIP-712 order digests are byte-identical (verified against the unchanged `tests/signing_tests.rs` golden vectors) and signed orders stay wire-compatible (`r || s || v` with the legacy `v ∈ {27,28}` convention preserved explicitly).
- Bumped `reqwest` 0.11 → 0.13 and `tokio-tungstenite` 0.20 → 0.29, removing the last consumers of the old `rustls` 0.21 / `rustls-webpki` 0.101 / `ring` 0.16 stack.
- Bumped `ratatui` 0.27 → 0.30 and `crossterm` 0.27 → 0.29 (migrated `Frame::size()` → `area()`, `Frame::set_cursor()` → `set_cursor_position()`, and the removed `widgets::block::Title` → right-aligned `Line`).

### Security
- Eliminated all four RUSTSEC advisories that were previously ignored in `.cargo/audit.toml` (RUSTSEC-2025-0009 `ring`, and RUSTSEC-2026-0104/0098/0099 `rustls-webpki`). They were rooted in `ethers`' and the old `reqwest`/`tokio-tungstenite`'s transitive TLS stack; with those removed, `cargo audit` now passes with an **empty** ignore list.
- Cleared the `lru` unsoundness advisory (RUSTSEC-2026-0002) via the `ratatui` 0.30 bump — it entered through ratatui's internal cache. `cargo audit` now reports no `lru` finding.
- `ClobAuth` now zeroizes its key/secret/passphrase heap buffers on drop (`ZeroizeOnDrop`), so CLOB credentials don't linger in freed memory. The EOA private key is already zeroized by alloy's signer. `poly derive-keys` now reminds the user to clear their terminal scrollback after copying the printed secrets.

## [0.5.0] - 2026-06-17

### Added
- WeatherBot tab (`7`) — a METAR-driven *entry* bot that auto-discovers every open °C **and °F** "highest/lowest temperature" market, detects when the day's extreme has locked the winning bracket (three independent gates: time-window, bracket-margin, price-band), and flags it for a near-riskless buy at 0.85–0.99. The bracket-margin gate measures headroom to the *next* bracket's flip point (`upper + 1` for highs, `lower - 1` for lows), so an interior single-degree winner clears the default 1° margin instead of being permanently blocked; ladders carry each bracket's true inclusive bounds parsed from the question wording (exact / `between A-B` / `or below` / `or higher`), so US °F ranges map odd-degree readings correctly. METAR readings (always °C) are converted into each market's native unit before the ladder comparison, so US °F cities are covered too. Flagging reads the **live CLOB best ask** for locked candidates — the gamma midpoint bifurcates to 0.00/1.00 and rarely lands in the actionable band, so it produced no flags. Arm/disarm (`o`) is the single live/paper switch and starts **DISARMED** on every launch so it never spends money unprompted. Disarmed: `Enter` on a flagged row opens the pre-filled buy screen for manual submission, and the bot paper-trades. Armed: auto-executes FOK buys under a per-trade USD cap (default `$5`), per-day count cap (default `3`), idempotency, and live-book re-check guards. Always-on paper-trading ledger records every signal's would-be fill and resolves it to a running PnL/win-rate, so the lock heuristic builds a measurable track record before arming. Responsive table reflows columns to terminal width; a leading `●` marks markets with a new METAR reading since the tab was last viewed.
- `poly order <id>` — fetch fill status (status, size matched / original) for a single order. Closes the monitor-fills gap for scripted/agent use: after `poly buy` returns an order ID, the fill can now be polled directly instead of diffing `orders`/`positions`. Supports `--json`.
- `poly redeem <condition-id>` — redeem a resolved winning position on-chain via `ConditionalTokens.redeemPositions` (requires `POLY_PRIVATE_KEY` + `POLYGON_RPC_URL`). Surfaces the existing proxy/funder limitation as an error. Supports `--json` (`{ "tx_hash": … }`).
- `poly price-history <id>` — print a market outcome's price history with `--interval` / `--fidelity`. Supports `--json`.
- `poly market <id>` now also accepts a CLOB token ID (auto-detected as a long all-digit identifier), not just a slug or condition ID — agents typically hold a token ID from `positions`/`orders`.
- `poly buy`/`poly sell --dry-run` now include an estimated taker fee (`fee` / `fee_rate_bps` in JSON, `est. fee` in text) so the cost can be previewed before submitting.
- `poly doctor --json` — machine-readable health check (`{ ok, failures, checks: [{ name, status, ok, detail }] }`) for agent preflight; preserves the non-zero exit on failure.

### Changed
- The two trading bots (Observer, WeatherBot) now have a **single live/paper gate**: arm/disarm (`o`). Armed places real orders; disarmed paper-trades only. Previously a real order required *both* arming *and* a separate `mode = "auto"` in the bot's TOML — but no TUI control set that mode, so the bots silently stayed in paper mode even when the status read "armed", and the Observer's `arm_and_confirm` mode was stubbed to never trade at all. The per-bot `mode` config field and its enum (`ExecutionMode`/`WeatherBotMode`) are removed; a stale `mode` key in an existing config is harmlessly ignored. Both now start **DISARMED** so going live is always an explicit opt-in, and the Observer now paper-logs would-be exits while disarmed (it previously skipped them entirely).

### Fixed
- Order placement no longer returns an empty order ID when the CLOB accepts an order but the 200 response carries no `orderID`. It now fails with an explicit "fate unknown" error (not an API rejection, so bot executors won't retry and risk a double order) instead of handing callers an untrackable empty string.
- The HTTP rate limiter no longer panics (taking the whole TUI down, potentially with live orders open) if semaphore acquisition ever fails — it degrades to an unthrottled send instead.
- Balance summary no longer shows the Positions value as `$-0.00` when the account holds nothing — the dollar amounts are now rounded to cents and IEEE negative zero is collapsed to a plain `$0.00`.
- Analytics calibration now collects weather (and other fast-daily) market resolutions, which were silently never captured — the Weather row of the calibration matrix was permanently empty despite a month of snapshots. Two compounding causes: (1) the resolved-markets fetch ordered by `endDate` descending, but many closed markets carry placeholder *future* end dates (e.g. "FDV one day after launch" → 2028-01-01), so genuinely-recent resolutions were buried beyond Gamma's ~10k offset cap — now ordered by `closedTime` (actual resolution time); (2) the cross-reference fallback only probed markets recorded as `Closed` in snapshots, but daily markets are only ever snapshotted while `Active` (they vanish from the active feed the moment they resolve) — it now also probes any snapshotted market whose `end_date` has passed and that lacks a resolution, which backfills the existing weather history over subsequent snapshot runs.
- Balance net-worth chart now shows the full logged history instead of only the most recent ~1000 points (~7 days). The query is now a 365-day window rather than a fixed row cap.
- Observer tab list now scrolls. The table rendered every watched market in one un-windowed pass, so on a list taller than the pane the `↑↓`/mouse-wheel selection walked off-screen and the viewport never moved. It now windows to the visible height, follows the selection (marked with a `▸`), and shows a scrollbar when the list overflows — matching the WeatherBot tab.
- Price-history requests now hit the CLOB host (`clob.polymarket.com/prices-history`) instead of `data-api.polymarket.com`, which 404s for this endpoint. This also repairs the TUI market-detail price chart, which silently rendered empty because the request always failed.

### Removed
- Weather tab (formerly `5`) and its forecast-grid view. Weather *markets* are still fully supported — they show up in the Markets list, the detail view still renders the forecast block, and the Observer tab monitors held weather positions. Only the standalone matrix screen and its tab-local state/filters were removed.

### Security
- CI now runs `cargo audit` (new `audit` job in the `check` stage) against a documented ignore-list in `.cargo/audit.toml`. The list pins only known advisories that cannot be fixed without the deferred `ethers` → `alloy` / `ratatui` major-bump migration (the old rustls/ring stack pulled transitively, plus the `lru` unsoundness inside ratatui's cache), with the root-cause and reachability rationale recorded inline. The gate passes today but fails CI on any *new* advisory, so supply-chain regressions surface at merge time instead of going unnoticed.
- `.gitignore` now also excludes the app-written `config.toml` (private key + CLOB API credentials), `.env.*`, and any `*.key`/`*.pem` so a credentials file created in-repo for testing can never be committed. `/.cargo/*` is ignored (CI cache home) with a carve-out for the committed `audit.toml`.

### Fixed
- Config file is now written with each value TOML-escaped via `toml::Value` instead of raw `format!`-interpolation. A private key, passphrase, or RPC URL containing a `"` or `\` previously produced a malformed file that failed to parse on the next load (or, worse, changed the parsed value); the credentials now round-trip exactly regardless of special characters.
- METAR plausibility guard now enforces an absolute physical sanity band (`-90..60 °C`) in addition to the relative jump/forecast checks. The relative guards only fire once there's a prior banked max or a forecast to compare against, but the *first* reading of the day has neither (the forecast task populates on a 15 min cadence and can still be empty at a fresh start) — so a garbled spike as that first reading would set the daily max unguarded and persist (every later reading reads as "below" it), driving a spurious HardKill auto-sell. The absolute band rejects such a reading with no context required.
- Config file (private key + API credentials) is now written atomically with `0600` from creation. The previous `fs::write`-then-`set_permissions` sequence created the file under the process umask (typically `0644`) and only narrowed it afterward, leaving a brief window where the private key was world-readable — and a `0644` file if the write failed mid-way. The new path writes to a `0600` temp file in the same directory, fsyncs, then renames over the destination, so a reader always sees either the old file or the fully-written `0600` one. The TUI setup form now delegates to the same `setup::write_config` as the CLI wizard instead of duplicating the write logic, so the hardening can't drift between the two.
- `PolyClient::place_order` now validates price/size at the point of signing, not just at the call sites. The non-finite/range guards were added to `cmd_trade` (CLI) and `submit_order` (TUI), but the autonomous stop-loss executor is a third caller that bypassed both — and it only checked CLOB minimums, which `NaN` slips past (`NaN < 5.0` is false). The single chokepoint every order funnels through now rejects non-finite values, prices outside `(0, 1)`, and non-positive sizes before anything is signed.
- Observer audit log now records the stop-loss order type as `ioc`, matching what is actually submitted, instead of a hardcoded `fok`. The audit log is the post-incident source of truth, so it must not misreport the order type for either the `would_order` or `order_submitted` records.
- Order entry now rejects non-finite price/size and over-sized sells before signing. Every comparison with `NaN` is false, so a `nan`/`inf` parsed from the CLI args or typed into the TUI order field slipped past the `price`/`size`/`min-value` range checks and reached EIP-712 signing (where `as u64` then silently saturated to a junk order). Both the CLI (`cmd_trade`) and TUI (`submit_order`) now reject non-finite values first. The TUI additionally caps a sell at the shares actually held (`max_size`, set when the form is opened from a position) so a fat-finger size can't submit an oversized sell.
- Observer circuit breaker can no longer be drained by a single stuck position. The breaker budget (`max_autosells_per_session`) was decremented at the *would-order* point — before the dry-run/block gates — so a position that kept re-triggering every 10s and landing in `Blocked` (thin book below floor, IOC zero-fill, sub-minimum size) burned the entire day's budget in seconds, after which the breaker tripped and disabled auto-exit for *every* market until the next UTC day. The budget is now decremented only when an order actually lands server-side (`OrderSubmitted`), which also matches the audit-log seed used to restore the budget across restarts. Blocks and dry-runs no longer consume the cap.
- Observer classifier no longer re-emits a `RiskEvent` for a position that has already exited or is mid-exit. The classification loop ticks every 10s, so an unfiltered `HardKill` enqueued thousands of events a day per held-and-exited position — each one costing the executor a `Skip` audit record and growing the unbounded risk channel. The classifier now checks the shared exit-state map and suppresses the emit when the position is terminal/pending; `Blocked` stays retryable and is intentionally still re-emitted.
- Observer stop-loss no longer risks a double-sell when order placement fails on the network. The executor previously transitioned to `Blocked` (a retryable state) on *any* `place_order` error, so the next 10s `HardKill` tick re-submitted with a fresh salt. On a transport timeout or connection drop — where the order may already have rested or matched server-side — that re-submit sells the position a second time. The executor now distinguishes a *definite exchange rejection* (`Api`/`Auth`: the server responded, the order never landed → `Blocked`, safe to retry) from an *indeterminate transport failure* (`Network`/`Other`: fate unknown → stay `Submitting`, which the idempotency guard treats as pending and never re-fires, leaving the position for manual reconciliation against the audit log).
- Observer stop-loss now submits the auto-exit as **IOC** (immediate-or-cancel / fill-and-kill) instead of FOK (fill-or-kill). A stop-loss must not be all-or-nothing: on a thin or falling book — exactly when the exit is needed — a FOK is rejected wholesale, leaving the losing position fully exposed, and each rejected attempt burned circuit-breaker budget until the bot gave up. IOC takes whatever the book offers at or above the slippage-capped limit and cancels the rest. `confirm_fill` now treats a cancelled order with `size_matched > 0` (a partial IOC fill) as a real exit recorded with the matched size, rather than mis-recording it as a non-fill and risking a re-sell.
- Observer exit-state file (`observer_exits.json`) is now written atomically (temp file + fsync + rename). A crash mid-write previously left a truncated file; since the loader treats an unparseable file as an empty map, that would forget an in-flight `Submitting` exit and let the executor re-fire it on restart — a double-sell. The atomic rename guarantees a reader always sees either the old file or the fully-written new one.
- Observer now monitors every held bucket in a location, not just the first. A single (icao, date) market group spans the full temperature-bucket ladder, so holding two buckets for the same city (e.g. 27°C *and* 28°C) is normal — but the classifier's position-join returned only the first match, so the second bucket was never classified, never shown as its own row, and never able to trip a stop-loss. The join now collects all held buckets and emits one Observer row per held position, classifying and escalating each independently. The executor's idempotency map is now keyed by `token_id` instead of the group's synthetic `condition_id`, so two held buckets in the same group can exit independently rather than one firing blocking the other.
- Positions tab now derives won/lost (and on-chain redeemability) from the actual market resolution instead of a `> 0.95` last-trade-price heuristic. A position that genuinely won but last traded below the cutoff (e.g. 0.93) was shown red/"lost" and treated as non-redeemable — user-facing financial truth derived from a guess. `get_positions` now reads the winning outcome from the market's settlement `outcomePrices` (the winner settles to 1.0) and sets `Position::won`; a position is `redeemable` only when the market is resolved, this outcome won, and it isn't neg-risk. A closed-but-unresolved market reads "pending" rather than guessing.
- Observer circuit breaker now survives a restart. `max_autosells_per_session` was a process-local counter, so a crash-loop reset the auto-sell budget on every relaunch and bypassed the cap entirely. The executor now seeds the remaining budget from the count of real `OrderSubmitted` audit records on the current UTC day, so the per-session cap holds across restarts and self-resets daily. Dry-run never submits, so it still starts each day with a full budget.
- Observer stop-loss now blocks orders that fall below the CLOB minimums (5 shares / $1.00 notional) instead of submitting a doomed order. `round_size` floors the held size, which can drop a small position under the threshold; the executor now transitions to `Blocked` with a clear reason before pricing/logging the would-be order.
- Observer pre-trade size-drift check now compares on integer hundredths (2-dp scaled) instead of raw f64 subtraction. The guard refuses to sell when the live position size has drifted >1% from the snapshot, but `(live - snapshot).abs()` accumulated float-representation noise; comparing rounded hundredths makes the threshold exact. (Full fixed-point migration of all money quantities remains a larger, separate change.)
- Observer stop-loss now confirms the FOK sell actually filled before recording a position as `Exited`. Previously `place_order` returned only an order-ID and the executor optimistically transitioned to `Exited`, so a killed (zero-fill) FOK or a partial fill was silently treated as a clean exit. The executor now polls `/data/order/<id>` (falling back to order history) after submission: a confirmed fill → `Exited`, a confirmed no-fill → `Blocked` (retryable on the next tick), and an indeterminate result stays `Submitting` so the position is never double-sold.
- Order placement (`POST /order`) no longer auto-retries on transient failure. The shared `send_with_retry` path retried every request, but order submission is non-idempotent — a retry after a timeout that the server actually processed would double-submit. `place_order` now uses a single-shot send; the salt stays stable so a genuine network failure surfaces as one error rather than a possible duplicate order.
- METAR data-quality guards are now enforced instead of being dead code. The stop-loss executor blocks any `HardKill` whose triggering observation is missing or older than `metar_staleness_secs` (default 2400s) rather than trading on a stale feed. The poller now runs each incoming reading through the plausibility guard (`is_implausible`) before banking it into the running daily max, so a garbled spike (>4 °C jump above the banked max or forecast) can never inflate the max and trip a spurious HardKill; rejected readings are written to the audit log as `guard_rejected` records.
- Net-worth sampler now resumes after the laptop wakes from sleep. If `spawn_log_net_worth` failed mid-fetch (typical when the network is unreachable during suspend), the in-progress flag was never cleared, blocking every future Tick from logging. The task now emits a `NetWorthLogSkipped` event on API failure so the flag clears and the next 5-minute Tick can retry.
- Reverted the `/markets/keyset` migration: Polymarket's keyset endpoint is currently broken — it returns HTTP 500 after 3–5 pages across every order I tested (`volume24hr`, `liquidity_num`, `endDate`), so we'd load ~300–500 markets and lose most weather/sports rows. Reverted to offset-based `/markets` (still working past the announced 2026-05-01 deprecation, up to the ~10 000-offset cap) and kept the 422 graceful-end-of-data handling for when the cap is hit cleanly.
- Market list pagination now uses `PAGE=100` to match Gamma's server-side limit cap (it silently truncates `limit=500` to 100). Previously the first 100-item response read as a "short page" and pagination terminated after one round, so only ~100 markets loaded instead of the configured `max_markets` (default 5000). Concurrency bumped to 8 to keep total wall-time similar.
- Pressing Enter on the Markets tab now opens the highlighted market instead of a row below it. `rebuild_filter` previously kept markets whose close time had already passed, but the screen rendering filtered them out — so the visible list and the index used by Enter disagreed. Ended markets are now excluded at the filter level.
- Market list now uses Gamma's `order=volume24hr` instead of `order=volume`. Gamma's `order=volume` is broken — it sorts the volume field as a string, so `$93` lexicographically out-ranks `$43,000` and high-volume newly-created markets (e.g. fresh weather markets) get buried past offset 3000 while $93 noise lands on page 1. `volume24hr` sorts numerically and is a better signal anyway (recent activity > lifetime cumulative for trader discovery).
- Market list pagination no longer hangs in the "More markets…" state when the `max_markets` cap is reached cleanly (without a short page terminating pagination). `spawn_load_markets` now always emits a terminal event so `markets_loading_more` clears. Pressing `r` also resets the flag defensively so a stuck previous load doesn't block the next one. This also unblocks the Tick auto-refresh of `app.markets`, which was silently gated by the orphaned flag.

### Changed
- Tab order: Observer moved to `5` and Viewer to `6` (Observer is now the second-from-last tab, Viewer the last). Tab-bar click hit-testing, number-key bindings, and `Tab`-key cycling updated to match.
- Observer tab table now adapts to the terminal width. The Location column flexes (up to a cap) to absorb slack so long city names aren't over-truncated, and the METAR sub-line truncates to the available width rather than a hardcoded 180 chars. The table is left-packed so the Age column stays adjacent to Status — on a wide terminal the slack becomes right margin instead of a large void inside each row (previously Age was pinned to the far-right edge, leaving Status floating alone in the middle). Fixed the column-header collision where "Side" and "Bucket" ran together as "SideBucket".
- Observer tab status badges now lead with a severity-coloured dot and use a calm/escalating colour gradient: `safe` is dim (low attention), `winning` green, `soft adverse` yellow, and `HARD KILL` a filled red block — so the eye is drawn to positions that need action rather than to the quiet majority.
- Positions tab Status column now formats time-to-expiry as `Xd Yh left` / `Xh Ym left` / `Ym left` instead of the single-unit `exp Xh` / `exp Xm`. Same colour coding (dim/yellow/red as deadline approaches).
- Net-worth sampler now logs every 5 minutes (was 10), and the Balance-tab chart panel shows a right-aligned `last tick Ns/Nm/Nh ago` chip in its title so you can tell at a glance whether the series is fresh.
- Snapshot storage normalised: `question`, `slug`, `category`, and `end_date` moved out of the `snapshots` table into a new `markets` dim table keyed by `condition_id`. Cuts per-row size by ~60–70% on databases with long history. Existing databases keep working; run `poly compact` to backfill the dim table and physically drop the legacy columns.

### Added
- Observer now auto-discovers held weather markets from `poly positions` — no `observer.toml` required. On the first Tick after both `app.markets` and `app.positions` have loaded, the TUI walks all "highest temperature … °C" markets in the cache, groups by (city, date), and keeps only the events where at least one bucket matches a held position (either side). Each surviving group becomes a `MarketConfig` with the full ladder + both YES and NO token IDs per bucket, then the existing runtime spins up against it. `~/.config/poly/observer.toml` is still honoured as an override (manual entries replace discovered ones with the same `condition_id`, otherwise append). Buckets gained a `no_token_id: Option<String>` field; `Bucket::token_id` was renamed to `yes_token_id` with a serde alias so existing manual TOML files keep parsing.
- Observer stop-loss executor (PR 3 of 3): the classifier now joins live `poly positions` against configured markets every 10s, and any `HardKill` for a YES-on-overshot-bucket position fires a `RiskEvent` into a new `StopLossExecutor` task. The executor enforces every spec §9 safety rail in one place — kill switch (`o`), per-condition idempotency persisted to `~/.local/share/poly/observer_exits.json`, circuit breaker (`max_autosells_per_session`), pre-trade live-size recheck with 1% drift refusal, slippage cap (`max_slippage_bps`), book-below-floor guard — then prices a marketable FAK sell against the live book and (when `execution.mode = "auto"`) submits it via the existing `PolyClient::place_order` plumbing. Default mode stays `dry_run`: every "would-be" order is logged to the audit JSONL but no CLOB call is made. `arm_and_confirm` currently behaves like dry_run pending the TUI confirm prompt (deferred to PR 3.x).
- Observer tab (`5`) and runtime (PR 2 of 3): opt-in by dropping a valid `~/.config/poly/observer.toml` into place. The runtime spawns one METAR poller per configured ICAO (60 s cadence against NOAA's public Aviation Weather API), one classification loop, and one snapshot publisher — all `tokio::spawn`'d so a stalled NOAA request for one station never delays another. Each tick writes a structured JSONL record to `$XDG_DATA_HOME/poly/observer_audit.jsonl` (the file the spec §13.2 shadow-run gate reads). Press `o` on the Observer tab to toggle the kill-switch. No orders are placed yet — that's PR 3.
- New `observer` module (PR 1 of 3): pure logic foundation for the upcoming METAR-triggered stop-loss. Contains the §2 truth-table `SignalEngine` (the named `27 YES → HardKill` vs `27 NO → SoftAdverse` invariant has its own test), a METAR/SPECI parser handling negative temps and garbled groups, a `Bucket` ladder validator, the per-position `ExitState` machine, JSON persistence with versioned forward-compat, a `replay_observed_max` helper for cold-start max recovery over a local-day window, and a TOML config schema (`observer.toml`). No network, no orders, no TUI yet — those land in PR 2 and PR 3.
- `poly compact` now also backfills the `markets` dim table from snapshot/resolution history and drops the legacy text columns from `snapshots` in addition to the previous index drop + VACUUM. Reports each step performed.
- New `poly prune` command: deletes pre-resolution snapshot history for resolved markets that already have a stored `calibration_price` (analytics no longer reads them). Defaults to keeping the last 30 days as a safety buffer; tune with `--keep-days`. Reports rows deleted and markets affected.
- New `poly compact` command: drops the redundant `idx_snap_cid` index (subsumed by `idx_snap_cid_out`) and runs `VACUUM` to rewrite the database file at minimum size. Reports byte savings. Run after `poly prune` to actually reclaim disk space.

## [0.4.5] - 2026-05-08

### Changed
- Markets list `Loc` column header renamed to `Location`.

### Fixed
- Weather tab data is now live: `app.markets` auto-refreshes on Tick (every `refresh_interval_secs * 2`, default 60s) so prices no longer go stale across long-lived sessions; entering the Weather tab also forces a refresh when the cache is older than 30s. Empty rows whose every bucket rounded to <1% (Mexico City, Wellington, …) are now hidden — those cities have markets but every Yes-price is long-tail, leaving the row visually blank. Header gained an `updated Ns ago` chip that turns red when staleness exceeds 3× the refresh interval.
- Weather markets now report their *true* expiry — the end of the local calendar day at the resolving airport — instead of Polymarket's static noon-UTC placeholder. The placeholder was up to 19h off for US-West markets (early-morning UTC for a market that can't resolve until next-day local midnight). The override applies at market construction so countdowns, end-date sort, and DB snapshot rows all use the corrected time.

### Added
- New **Weather** tab (`5`): a forecast matrix over Polymarket weather markets. Rows = cities (sorted by local time-of-day, with current local time displayed); columns = integer temperatures; cells = implied probability. Cycle dates with `d`/`D`, toggle high vs low temperature markets with `m`, toggle °C vs °F markets with `t`, navigate cells with arrow keys, and press Enter on any cell to drill into that market.

## [0.4.4] - 2026-05-03

### Performance
- Analytics tab loads faster: consolidated three correlated-subquery scans (calibration curve, recurring-series accuracy, calibration matrix) into a single raw scan derived in Rust; added a covering `(condition_id, outcome, snapshot_at)` index on `snapshots` so the per-resolution YES-price lookup is fully index-served; precomputed the calibration matrix's row/column/grand aggregates in the worker so panel D's first render is just drawing.

### Changed
- Markets list redesigned: single-line columned rows (Question · Prices · Vol · Ends · Cat) with a header row, mirroring the Positions tab. Watchlist `★` and held-position `●` (colored by P&L direction) now live in a 2-char left-side gutter; trailing `↑ Outcome @P¢` badge dropped. Question column tightens to the longest visible question so the Prices column slides left when no row needs the extra width; orphan `·` between Market and Prices replaced with plain spacing. Prices column splits into two aligned (label, %) sub-cells; label width auto-fits the longest visible outcome name (capped at 10 chars), so `Yes`/`No` lists tighten to 3 chars while Over/Under or team-spread rows widen to fit. Prices column collapsed to the leading outcome only — `<label>  <12-cell █▉▊▋▌▍▎▏ probability bar>  <pct>` — eliminates the redundant complementary-price column on binary markets and makes magnitude scannable at a glance (matches Polymarket / Manifold / Kalshi list UIs). Bar shows a dim `░` track for the empty portion so every row reads as a complete progress widget. Question column now caps at 60 chars so very long titles truncate instead of stretching every row. `market_category` broadened to tag LoL/esports match-prop markets ("Game 1:", "slay a dragon", "any player quadra kill", …), boxing fight cards, and additional politics keywords (Bernie Sanders, Maduro, NYT front-page, etc.). Already-closed markets are dropped from the list (awaiting resolution, not actionable). Empty Cat/Ends cells render `—` instead of leaving an orphan separator. Volume column tiered by magnitude (`≥$10K` text-bright, `≥$100` dim, lower very-dim) so big markets jump out. `Cat` header renamed to `Category`. Weather ICAO/local-time moved out of the question into a dedicated `Loc` column (only shown when any visible row has location data) so questions are no longer truncated to make room for the suffix; question cap raised to 70 chars. Markets list now responsive to window width: question column is left-bound and the right-cluster (Loc/Prices/Vol/Ends/Category) is right-bound with a dynamic spacer between; as width shrinks the question truncates first, then the `Loc` column hides, then `Ends`, then the probability bar (leaving label + percentage only) — best fit at any terminal size.
- Market detail header redesigned: question moves into the panel title; `Status`, absolute `Ends` timestamp, `Category` (when empty/weather), and the long `ID:` row are dropped; one stats line shows `<icao> · <country> · <local time> local · Ends <countdown> · Vol · Liq`. Frees ~3 rows for the order books / sparklines.
- Forecast anchor temperature now coloured cyan to distinguish it from the ensemble percentiles.
- Removed the duplicate market-question breadcrumb from the top tab bar (it's already the detail panel title).

## [0.4.3] - 2026-05-02

### Added
- Weather-market intelligence: extractor for location (`display`, `country`, ICAO) from question + Wunderground/NOAA description prose; lookup table covering all 51 ICAO stations currently referenced by active Polymarket temperature markets (lat/lon/elevation/IANA tz); generator script `scripts/gen_airports.py` to refresh the table from gamma + the OurAirports public-domain CSV.
- Open-Meteo ECMWF-IFS025 ensemble forecast (51 members) plus best_match deterministic anchor for weather markets resolving in D+0..D+2; rendered inline below the question on the market detail screen as `mean / p10 / p90 / 7-cell histogram / anchor` for both Tmax and Tmin. 30-min in-memory + on-disk cache (`forecast.json`, versioned).
- ICAO + airport-local time (`h:mm am/pm`) shown next to the question on the Markets list and the market detail header for every weather market.
- New `local time` sort mode for the Markets tab (cycled with `s`): weather markets ordered ascending by current minute-of-day at their resolution station; non-weather markets fall to the bottom by volume desc.
- One-shot warning flash + `tracing::warn!` when a weather market is opened with an ICAO not in the airport lookup table (prompts re-running the generator).
- `9h` option in the markets date filter cycle (between `6h` and `12h`).

### Changed
- Migrated to Polymarket CLOB V2 (cutover 2026-04-28). EIP-712 domain bumps to version `"2"` with new exchange addresses (`0xE111...996B` standard, `0xe222...0F59` neg-risk); the signed Order struct drops `nonce`/`feeRateBps`/`taker`/`expiration` and gains `timestamp`/`metadata`/`builder`. Collateral switches from USDC.e to pUSD (`0xC011a7E12a19f7B1f670d46F03B03f3342E82DFB`, 6 decimals, 1:1 USDC-backed). Fees are now protocol-set at match time; `/fee-rate` is no longer fetched before signing. `cancel-all` moves from `DELETE /orders` to `POST /cancel-all`. `POLY_CLOB_URL` env var added to override the CLOB base URL (e.g., for staging tests).
- Removed ambiguous colored status dots from market lists.
- Moved market filters into a dedicated sub-header row for improved scannability.

### Fixed
- Balance chart now ignores $0 data points to prevent misleading massive drops in net worth.
- Added an example address hint to the Viewer tab empty state.

## [0.4.2] - 2026-04-27

### Changed
- `setup::validate_private_key` now verifies the key is a valid secp256k1 scalar (rejects all-zeros and values ≥ curve order), not just 64 hex chars. Closes #111.

## [0.4.1] - 2026-04-27

### Added
- Analytics tab gains a "Most Accurate Recurring Series" panel: ranks Polymarket recurring series (by `group_slug`) by directional prediction accuracy at the configured calibration horizon (3 / 6 / 9 / 12 h, cycled with `t`). Series need ≥5 resolved binary markets to qualify; the top 10 are shown.
- One-shot `group_slug` backfill on TUI startup re-fetches the series identifier from Gamma for resolutions stored before the column existed (idempotent, capped at 1000 rows per run).
- `db::query_recurring_accuracy` plus 3 integration tests covering ordering by accuracy, the empty-group_slug filter, and the snapshot-fallback path.

### Changed
- Analytics layout switches from 2×2 to a 3-row grid (40 / 40 / 20%) to make room for the new panel; the existing four panels keep their positions.
- `resolutions` table grows a `group_slug TEXT NOT NULL DEFAULT ''` column; `MarketResolution` and `ResolutionRow` carry it through. Migration is automatic on next launch.

## [0.4.0] - 2026-04-26

### Added
- Integration tests for the WebSocket order-book and user channels (5 tests): protocol framing, event emission, HTTP fallback on connect failure, disconnect handling. Tests run against a local in-process WS server.
- End-to-end tests for the `poly setup` wizard core logic (20 tests): input validators (private key, Ethereum address, URL), config-file write/read round-trip, Unix file permissions (0600), `[tui]` section preservation, env-var precedence in `has_config`.
- `setup::validate_private_key`, `setup::validate_eth_address`, `setup::validate_url` — pure validators extracted from the wizard's input loops.
- `tasks::spawn_ws_order_book_at_url` and `tasks::spawn_ws_user_channel_at_url` — URL-parameterised variants of the WS spawners (the existing public functions still work; new variants exist for tests and future flexibility).

### Changed
- Crate renamed to `poly-cli` for crates.io publication (the binary remains `poly`). Install with `cargo install poly-cli`.
- Analytics tab loads markedly faster: preliminary stats render from cached DB state before any network round-trips, the six SQLite queries in `compute_analytics_stats` now run in parallel, and a new `market_peak_vol` table makes peak-volume lookups O(1) per row instead of O(snapshots).

## [0.3.3] - 2026-04-22

### Added
- `poly doctor` command — runs a configuration health check (config file + permissions, wallet key, CLOB credentials, API auth probe, USDC balance, CTF allowance) and exits non-zero if anything is broken
- Order entry `m` key fills the size field with the maximum placeable size (cash balance / effective price for buys, held shares for sells)
- `SECURITY.md` documenting threat model, what's stored/logged, best practices, and private vulnerability reporting
- ASCII screenshot in `README.md` and a `docs/demo.tape` [vhs](https://github.com/charmbracelet/vhs) script for recording real demo GIFs

## [0.3.2] - 2026-04-21

### Added
- Viewer tab (`5`): browse any Polymarket wallet's portfolio by address — no auth required
- Positions tab UI overhaul: two-line list items with question title, outcome, shares, price, value, and P&L columns

### Changed
- Balance tab "Summary" panel redesigned: compact 6-column layout (Cash, Allowance, Positions, Shares, Net Worth, Max Payout) with annotations row, replaces the tall 3-section text layout
- Summary panel title now shows position count, share count, and low-allowance warning inline

## [0.3.0] - 2026-04-19

### Added
- Shell completion generation for bash, zsh, fish (`poly completions <shell>`)
- Aggregate portfolio P&L summary on the Positions tab (value, cost, return %)
- Market description display in TUI detail view (collapsible, 20% cap)
- Net worth time-series chart on the Balance tab (logs to SQLite every 10 min, Braille line chart)
- Complete help screen (`?`) — now covers all tabs including Balance and Analytics keybindings
- TUI unit tests: 38 tests covering state transitions, filters, order form validation, fill detection
- Order fill notifications: flash message + terminal bell when orders are filled
- crates.io metadata in Cargo.toml (license, repository, keywords, categories)
- User WebSocket channel for live order/trade events — instant fill notifications without REST polling
- "WS" indicator in status bar when the user WebSocket channel is connected
- All tabs preload data at startup (positions, orders, balance, analytics run in parallel)
- MIT license
- Integration test suites: HMAC auth (5 tests), persist round-trip (10 tests)
- CI smoke test (`--version` check after build)

### Changed
- Improved `--help` text with logical command grouping and quick-start guide
- buy/sell `--help` now shows formatted examples for limit and market orders
- REST position polling interval extended to 4× when user WS is connected (safety net only)
- Analytics tab caches results — no longer recomputes on every tab switch
- TUI internals split into focused modules (state, events, keys, tasks)
- Resolution Bias chart bars dynamically fill panel width
- README updated with full architecture diagram, shell completions docs
- Balance tab redesigned with wallet/portfolio/totals sections

### Fixed
- Clipboard copy now works cross-platform (Linux: xclip/xsel/wl-copy, Windows: clip.exe)
- Neg-risk (weather) market detail from Positions tab no longer shows wrong market data
- Description panel capped at 20% height when collapsed (was 25%)
- Replaced bare `.unwrap()` calls in client with `.expect()` for clearer panic messages

## [0.2.0] - 2026-04-16

### Added
- Interactive TUI dashboard with tabs for Markets, Positions, Balance, Analytics
- Analytics dashboard: probability distribution, calibration, resolution stats
- SQLite persistence layer for market snapshots and resolution tracking
- Interactive setup wizard (`poly setup`) for credential configuration
- EIP-712 order signing with proxy wallet support
- Price history sparklines in market detail view
- WebSocket order book streaming with HTTP fallback
- Watchlist with per-market starring (persisted across sessions)
- Market sort modes (volume, end date, probability) and filters (date, prob, volume, category)
- Order management: place, cancel, cancel-all, cancel-by-market
- Position close/redeem workflows with confirmation screens
- Export to CSV (`poly export positions|orders`)
- `poly top` command with category filtering
- `poly watch` for live order book monitoring
- `poly history` for filled order history
- `poly derive-keys` for CLOB credential derivation
- `--json` flag for machine-readable output on all commands
- `--dry-run` flag for order validation without submission
- `--log-file` structured logging via tracing
- Config file support (`~/.config/poly/config.toml`)
- Security warning for overly permissive config file permissions
- API request concurrency limiting via semaphore
- Client retry logic with exponential backoff

### Changed
- Enhanced error messages with auth, network, and API error categories

## [0.1.0] - 2026-04-15

### Added
- Initial release
- `poly search` — keyword market search via Gamma API
- `poly market` — market detail with outcomes and order book
- `poly book` — standalone order book viewer
- `poly buy` / `poly sell` — limit order placement with EIP-712 signing
- `poly orders` — list open orders
- `poly positions` — list current positions
- `poly cancel` / `poly cancel-all` — order cancellation
- `poly balance` — on-chain USDC balance and CTF allowance check
- HMAC-SHA256 authentication for CLOB API
- Colored terminal output

[Unreleased]: https://gitlab.com/maxweilbuchner/poly-v2/-/compare/v0.9.0...HEAD
[0.9.0]: https://gitlab.com/maxweilbuchner/poly-v2/-/compare/v0.8.0...v0.9.0
[0.8.0]: https://gitlab.com/maxweilbuchner/poly-v2/-/compare/v0.7.0...v0.8.0
[0.7.0]: https://gitlab.com/maxweilbuchner/poly-v2/-/compare/v0.6.0...v0.7.0
[0.6.0]: https://gitlab.com/maxweilbuchner/poly-v2/-/compare/v0.5.0...v0.6.0
[0.5.0]: https://gitlab.com/maxweilbuchner/poly-v2/-/compare/v0.4.5...v0.5.0
[0.4.5]: https://gitlab.com/maxweilbuchner/poly-v2/-/compare/v0.4.4...v0.4.5
[0.4.4]: https://gitlab.com/maxweilbuchner/poly-v2/-/compare/v0.4.3...v0.4.4
[0.4.3]: https://gitlab.com/maxweilbuchner/poly-v2/-/compare/v0.4.2...v0.4.3
[0.4.2]: https://gitlab.com/maxweilbuchner/poly-v2/-/compare/v0.4.1...v0.4.2
[0.4.1]: https://gitlab.com/maxweilbuchner/poly-v2/-/compare/v0.4.0...v0.4.1
[0.4.0]: https://gitlab.com/maxweilbuchner/poly-v2/-/compare/v0.3.3...v0.4.0
[0.3.3]: https://gitlab.com/maxweilbuchner/poly-v2/-/compare/v0.3.2...v0.3.3
[0.3.2]: https://gitlab.com/maxweilbuchner/poly-v2/-/compare/v0.3.0...v0.3.2
[0.3.0]: https://gitlab.com/maxweilbuchner/poly-v2/-/compare/v0.2.0...v0.3.0
[0.2.0]: https://gitlab.com/maxweilbuchner/poly-v2/-/compare/v0.1.0...v0.2.0
[0.1.0]: https://gitlab.com/maxweilbuchner/poly-v2/-/releases/tag/v0.1.0
