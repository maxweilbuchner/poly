# TUI redesign

Approved 2026-12-23 from rendered mockups. One document: design, then plan.

## Why

The TUI is mostly opened to check whether the engine earns and whether today
passes the $1 payout floor. That answer was one line among about 35 on the
Strategies tab and invisible on the other five. Names that differ only at the
end were cut at the end, red meant both LIVE and a loss, and tab labels and key
hints had about 2:1 contrast.

## Design

- **Header on every screen:** row 1 tabs, engine and price-feed state, clock;
  row 2 net worth, cash, cash in quotes, shares held, and today's rewards
  against $1. Narrow windows keep cash and today.
- **Four tabs:** 1 Markets, 2 Portfolio (Positions + Balance), 3 Strategies,
  4 Research (Viewer + Analytics, `Tab` switches between them).
- **Strategies:** real money and paper listed apart in a sidebar, the selected
  one beside it. Under 100 columns the sidebar becomes "‹ 1 of 3 ›".
  A rewards strategy shows a bar per UTC day against the $1 line.
- **Markets:** from 130 columns, a preview of the selected market beside the
  list. It loads once the selection has rested, never while scrolling.
- **Colour:** green/red for gains and losses, buy and sell, and healthy or
  failed state; amber for real money or needs attention; cyan for selection and
  progress. A day under $1 is never green.
- **Text:** long names are cut in the middle; times are local.

Not included: new trading features, engine behaviour, `poly rewards`.

## Approaches

- **Sidebar and detail (chosen):** most room for names, collapses to 80x24.
- **Tiles:** rejected; boxes waste space, cut names and do not fit 80x24.
- **Restyle in place:** rejected; keeps the answer off five of six tabs.

## Plan

Each step ends with tests, a rendered look at 147x41 and 80x24, and a commit
with README, CHANGELOG and CLAUDE.md updated.

1. **Header and Strategies:** `widgets/account_strip.rs` (new), `tab_bar.rs`,
   `theme.rs`, `screens/strategies.rs`, `screens/live_rewards.rs`, refresh
   timers in `events.rs`.
2. **Tabs:** `Tab` in `state.rs`, `keys/`, `commands.rs`, `screens/positions.rs`
   with the net-worth chart from `screens/balance.rs`.
3. **Markets preview:** `screens/markets.rs`, `screens/preview.rs` (new), a
   debounced load in `events.rs` and `tasks.rs`.

Watch for: a balance that could not be read must show as "—", not $0; a slow
preview reply must not land on another market; background refreshes must not
clear an error or the loading spinner of the open tab; 80x24 must keep every
answer; nothing may start a second engine.
