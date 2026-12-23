//! The one table of key bindings. The command palette lists it, the help
//! overlay is generated from it, and tests hold the status-bar hints and the
//! key handlers to it — so a binding is described in one place.
//!
//! The table describes keys; it never acts. The palette runs a command by
//! sending its key through `keys::handle_key`, the same path a keypress takes.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::state::{App, ResearchView, Screen, Tab};

/// A state of the TUI with its own set of keys: what `keys::handle_key`
/// dispatches on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ctx {
    Markets,
    /// Typing a search on the Markets tab.
    Search,
    /// Typing a `D` / `P` / `V` filter value.
    FilterPrompt,
    Detail,
    /// Typing a price alert on market detail.
    AlertPrompt,
    Rules,
    Alerts,
    /// Choosing which resting order `E` amends, over market detail.
    AmendPicker,
    /// The order form, on any field.
    Order,
    /// The order form with a limit price focused.
    OrderPrice,
    /// Order, cancel-order, cancel-all, redeem and go-live confirmations.
    Confirm,
    CloseConfirm,
    /// Portfolio tab, positions focused.
    Positions,
    /// Portfolio tab, open orders focused.
    Orders,
    /// Portfolio tab, trade history focused.
    History,
    Analytics,
    Viewer,
    /// Typing a wallet address on the Research tab.
    ViewerAddress,
    Strategies,
    QuitMenu,
    Setup,
    Help,
}

impl Ctx {
    /// The context `app` is in. Mirrors the order `keys::handle_key` checks
    /// screens in; an open palette is ignored (it acts on what is under it).
    pub fn of(app: &App) -> Ctx {
        match app.current_screen() {
            Some(Screen::Setup) => return Ctx::Setup,
            Some(Screen::QuitConfirm) => return Ctx::QuitMenu,
            Some(Screen::Help) => return Ctx::Help,
            Some(Screen::MarketRules) => return Ctx::Rules,
            Some(Screen::AmendPicker) => return Ctx::AmendPicker,
            Some(Screen::OrderEntry) => {
                let form = &app.order_form;
                return if form.focused_field == 1 && !form.market_order {
                    Ctx::OrderPrice
                } else {
                    Ctx::Order
                };
            }
            Some(Screen::CloseConfirm) => return Ctx::CloseConfirm,
            Some(
                Screen::OrderConfirm
                | Screen::CancelOrderConfirm
                | Screen::CancelAllConfirm
                | Screen::RedeemConfirm
                | Screen::RedeemAllConfirm
                | Screen::StrategyLiveConfirm,
            ) => return Ctx::Confirm,
            Some(Screen::Alerts) => return Ctx::Alerts,
            Some(Screen::MarketDetail) => {
                return if app.alerts.prompt.is_some() {
                    Ctx::AlertPrompt
                } else {
                    Ctx::Detail
                };
            }
            _ => {}
        }
        match app.active_tab {
            Tab::Markets if app.alert_prompt_shown() => Ctx::AlertPrompt,
            Tab::Markets if app.filter_prompt.is_some() => Ctx::FilterPrompt,
            Tab::Markets if app.search_mode => Ctx::Search,
            Tab::Markets => Ctx::Markets,
            Tab::Portfolio if !app.positions_focus_orders => Ctx::Positions,
            Tab::Portfolio if app.positions_show_history => Ctx::History,
            Tab::Portfolio => Ctx::Orders,
            Tab::Research if app.research_view == ResearchView::Snapshots => Ctx::Analytics,
            Tab::Research if app.viewer_address_editing => Ctx::ViewerAddress,
            Tab::Research => Ctx::Viewer,
            Tab::Strategies => Ctx::Strategies,
        }
    }
}

/// Section of the help overlay a command is listed under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Navigation,
    Markets,
    Detail,
    Order,
    Positions,
    Analytics,
    Viewer,
    Strategies,
    Alerts,
    Dialogs,
    Menu,
    Setup,
}

impl Group {
    /// Every group, in the order help shows them.
    pub const ALL: [Group; 12] = [
        Group::Navigation,
        Group::Markets,
        Group::Detail,
        Group::Order,
        Group::Positions,
        Group::Analytics,
        Group::Viewer,
        Group::Strategies,
        Group::Alerts,
        Group::Dialogs,
        Group::Menu,
        Group::Setup,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Group::Navigation => "Navigation",
            Group::Markets => "Markets",
            Group::Detail => "Market Detail",
            Group::Order => "Order Entry",
            Group::Positions => "Portfolio",
            Group::Analytics => "Research: Snapshots",
            Group::Viewer => "Research: Wallets",
            Group::Strategies => "Strategies",
            Group::Alerts => "Price Alerts",
            Group::Dialogs => "Confirmations",
            Group::Menu => "Menu",
            Group::Setup => "Setup",
        }
    }
}

pub struct Command {
    pub id: &'static str,
    /// What it does; the palette row and the help description.
    pub label: &'static str,
    /// The key(s) as shown to the user, alternatives separated by ` / `.
    pub keys: &'static str,
    /// The key the palette sends to run it.
    pub key: KeyCode,
    pub mods: KeyModifiers,
    /// Where the key does this.
    pub ctx: &'static [Ctx],
    pub group: Group,
}

use Ctx::*;

/// Screens with the tab keys, help and the menu.
const MAIN: &[Ctx] = &[
    Markets, Detail, Positions, Orders, History, Analytics, Viewer, Strategies,
];
/// The three focus states of the Portfolio tab.
const POS: &[Ctx] = &[Positions, Orders, History];
const ORDER: &[Ctx] = &[Order, OrderPrice];
const ANY: &[Ctx] = &[
    Markets,
    Search,
    FilterPrompt,
    Detail,
    AlertPrompt,
    Rules,
    Alerts,
    AmendPicker,
    Order,
    OrderPrice,
    Confirm,
    CloseConfirm,
    Positions,
    Orders,
    History,
    Analytics,
    Viewer,
    ViewerAddress,
    Strategies,
    QuitMenu,
    Setup,
    Help,
];

const fn cmd(
    id: &'static str,
    label: &'static str,
    keys: &'static str,
    key: KeyCode,
    ctx: &'static [Ctx],
    group: Group,
) -> Command {
    Command {
        id,
        label,
        keys,
        key,
        mods: KeyModifiers::NONE,
        ctx,
        group,
    }
}

const fn ch(c: char) -> KeyCode {
    KeyCode::Char(c)
}

/// Id of the command that opens the palette; it is not listed in itself.
const PALETTE_ID: &str = "palette";
/// Id of the one `c` that works while an error is shown.
const COPY_ERROR_ID: &str = "error.copy";

/// Every key binding of the TUI. Within a group the order is the help order;
/// the palette lists a context's own commands first, in this order, so the
/// first row of a group should be safe to run by accident.
pub static COMMANDS: &[Command] = &[
    // ── Navigation ────────────────────────────────────────────────────────
    cmd(
        "tab.markets",
        "Go to Markets",
        "1",
        ch('1'),
        MAIN,
        Group::Navigation,
    ),
    cmd(
        "tab.portfolio",
        "Go to Portfolio",
        "2",
        ch('2'),
        MAIN,
        Group::Navigation,
    ),
    cmd(
        "tab.strategies",
        "Go to Strategies",
        "3",
        ch('3'),
        MAIN,
        Group::Navigation,
    ),
    cmd(
        "tab.research",
        "Go to Research",
        "4",
        ch('4'),
        MAIN,
        Group::Navigation,
    ),
    cmd(
        "tab.next",
        "Next tab",
        "Tab",
        KeyCode::Tab,
        &[Markets, Strategies],
        Group::Navigation,
    ),
    cmd(
        "research.view",
        "Wallets ↔ market snapshots",
        "Tab",
        KeyCode::Tab,
        &[Viewer, Analytics],
        Group::Navigation,
    ),
    cmd(
        "nav.down",
        "Move down",
        "↓ / j",
        KeyCode::Down,
        &[
            Markets,
            Positions,
            Orders,
            History,
            Viewer,
            Strategies,
            Alerts,
            Rules,
            AmendPicker,
            QuitMenu,
            Help,
        ],
        Group::Navigation,
    ),
    cmd(
        "nav.up",
        "Move up",
        "↑ / k",
        KeyCode::Up,
        &[
            Markets,
            Positions,
            Orders,
            History,
            Viewer,
            Strategies,
            Alerts,
            Rules,
            AmendPicker,
            QuitMenu,
            Help,
        ],
        Group::Navigation,
    ),
    cmd(
        "nav.pgdn",
        "Page down",
        "PgDn",
        KeyCode::PageDown,
        &[Rules, Help],
        Group::Navigation,
    ),
    cmd(
        "nav.pgup",
        "Page up",
        "PgUp",
        KeyCode::PageUp,
        &[Rules, Help],
        Group::Navigation,
    ),
    cmd(
        "search",
        "Search markets",
        "/",
        ch('/'),
        &[
            Markets, Detail, Positions, Orders, History, Analytics, Strategies,
        ],
        Group::Navigation,
    ),
    cmd(
        PALETTE_ID,
        "Command palette: type, Enter runs",
        ": / Ctrl+K",
        ch(':'),
        ANY,
        Group::Navigation,
    ),
    cmd("help", "Help", "?", ch('?'), MAIN, Group::Navigation),
    cmd(
        "help.close",
        "Close help",
        "Esc / ? / q",
        KeyCode::Esc,
        &[Help],
        Group::Navigation,
    ),
    cmd("menu", "Quit menu", "q", ch('q'), MAIN, Group::Navigation),
    cmd(
        COPY_ERROR_ID,
        "Copy the error shown",
        "c",
        ch('c'),
        ANY,
        Group::Navigation,
    ),
    Command {
        id: "quit.force",
        label: "Quit immediately",
        keys: "Ctrl+C",
        key: ch('c'),
        mods: KeyModifiers::CONTROL,
        ctx: ANY,
        group: Group::Navigation,
    },
    // ── Markets ───────────────────────────────────────────────────────────
    cmd(
        "markets.open",
        "Open market or event",
        "Enter",
        KeyCode::Enter,
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.expand",
        "Expand event",
        "→",
        KeyCode::Right,
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.collapse",
        "Collapse event",
        "←",
        KeyCode::Left,
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.buy",
        "Buy the leading outcome",
        "b",
        ch('b'),
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.sell",
        "Sell shares held here",
        "S",
        ch('S'),
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.clear",
        "Clear search and filters",
        "Esc",
        KeyCode::Esc,
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.sort",
        "Sort markets",
        "s",
        ch('s'),
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.date",
        "Filter by end date",
        "d",
        ch('d'),
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.prob",
        "Filter by probability",
        "p",
        ch('p'),
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.volume",
        "Filter by volume",
        "v",
        ch('v'),
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.date_typed",
        "Type an end window",
        "D",
        ch('D'),
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.prob_typed",
        "Type a probability range",
        "P",
        ch('P'),
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.volume_typed",
        "Type a minimum volume",
        "V",
        ch('V'),
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "filter.apply",
        "Apply typed filter",
        "Enter",
        KeyCode::Enter,
        &[FilterPrompt],
        Group::Markets,
    ),
    cmd(
        "filter.cancel",
        "Cancel typed filter",
        "Esc",
        KeyCode::Esc,
        &[FilterPrompt],
        Group::Markets,
    ),
    cmd(
        "markets.category",
        "Filter by category",
        "c",
        ch('c'),
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.star",
        "Star market",
        "*",
        ch('*'),
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.watchlist",
        "Show starred only",
        "w",
        ch('w'),
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.group",
        "Group by event",
        "g",
        ch('g'),
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.export",
        "Export starred to JSON",
        "e",
        ch('e'),
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "markets.refresh",
        "Refresh markets",
        "r",
        ch('r'),
        &[Markets],
        Group::Markets,
    ),
    cmd(
        "search.submit",
        "Search all of Polymarket",
        "Enter",
        KeyCode::Enter,
        &[Search],
        Group::Markets,
    ),
    cmd(
        "search.close",
        "Leave search, keep the filter",
        "Esc",
        KeyCode::Esc,
        &[Search],
        Group::Markets,
    ),
    // ── Market detail ─────────────────────────────────────────────────────
    cmd(
        "detail.back",
        "Back",
        "Esc / h",
        KeyCode::Esc,
        &[Detail],
        Group::Detail,
    ),
    cmd(
        "detail.next",
        "Next outcome",
        "→ / Tab",
        KeyCode::Tab,
        &[Detail],
        Group::Detail,
    ),
    cmd(
        "detail.prev",
        "Previous outcome",
        "←",
        KeyCode::Left,
        &[Detail],
        Group::Detail,
    ),
    cmd(
        "detail.range",
        "Chart range (1h … all)",
        "t",
        ch('t'),
        &[Detail],
        Group::Detail,
    ),
    cmd(
        "detail.buy",
        "Buy selected outcome",
        "b",
        ch('b'),
        &[Detail],
        Group::Detail,
    ),
    cmd(
        "detail.sell",
        "Sell selected outcome",
        "s",
        ch('s'),
        &[Detail],
        Group::Detail,
    ),
    cmd(
        "detail.rules",
        "Read rules",
        "e",
        ch('e'),
        &[Detail],
        Group::Detail,
    ),
    cmd(
        "detail.amend",
        "Amend a resting order here",
        "E",
        ch('E'),
        &[Detail],
        Group::Detail,
    ),
    cmd(
        "amend.pick",
        "Amend the highlighted order",
        "Enter",
        KeyCode::Enter,
        &[AmendPicker],
        Group::Detail,
    ),
    cmd(
        "amend.close",
        "Close the order picker",
        "Esc / E / q",
        KeyCode::Esc,
        &[AmendPicker],
        Group::Detail,
    ),
    cmd(
        "rules.close",
        "Close rules",
        "Esc / e / q",
        KeyCode::Esc,
        &[Rules],
        Group::Detail,
    ),
    cmd(
        "detail.copy",
        "Copy market link",
        "c",
        ch('c'),
        &[Detail],
        Group::Detail,
    ),
    cmd(
        "detail.open",
        "Open on polymarket.com",
        "o",
        ch('o'),
        &[Detail],
        Group::Detail,
    ),
    cmd(
        "detail.select",
        "Select mode (native text selection)",
        "v",
        ch('v'),
        &[Detail],
        Group::Detail,
    ),
    cmd(
        "detail.refresh",
        "Refresh market",
        "r",
        ch('r'),
        &[Detail],
        Group::Detail,
    ),
    // ── Order entry ───────────────────────────────────────────────────────
    cmd(
        "order.next",
        "Next field",
        "Tab",
        KeyCode::Tab,
        ORDER,
        Group::Order,
    ),
    cmd(
        "order.prev",
        "Previous field",
        "Shift+Tab",
        KeyCode::BackTab,
        ORDER,
        Group::Order,
    ),
    cmd(
        "order.type",
        "Order type: limit / market / FOK / IOC",
        "Space",
        ch(' '),
        ORDER,
        Group::Order,
    ),
    cmd(
        "order.tick_up",
        "Price up one tick",
        "↑ / +",
        KeyCode::Up,
        &[OrderPrice],
        Group::Order,
    ),
    cmd(
        "order.tick_down",
        "Price down one tick",
        "↓ / -",
        KeyCode::Down,
        &[OrderPrice],
        Group::Order,
    ),
    cmd(
        "order.level_up",
        "Price to the next book level up",
        "]",
        ch(']'),
        &[OrderPrice],
        Group::Order,
    ),
    cmd(
        "order.level_down",
        "Price to the next book level down",
        "[",
        ch('['),
        &[OrderPrice],
        Group::Order,
    ),
    cmd(
        "order.max",
        "Fill max size (balance / held)",
        "m",
        ch('m'),
        ORDER,
        Group::Order,
    ),
    cmd(
        "order.dry",
        "Toggle dry-run",
        "d",
        ch('d'),
        ORDER,
        Group::Order,
    ),
    cmd(
        "order.refresh",
        "Refresh book and market price",
        "r",
        ch('r'),
        ORDER,
        Group::Order,
    ),
    cmd(
        "order.submit",
        "Submit (confirms immediate fills)",
        "Enter",
        KeyCode::Enter,
        ORDER,
        Group::Order,
    ),
    cmd(
        "order.cancel",
        "Close the order form",
        "Esc",
        KeyCode::Esc,
        ORDER,
        Group::Order,
    ),
    // ── Positions ─────────────────────────────────────────────────────────
    cmd(
        "pos.panel",
        "Switch panel: positions ↔ orders",
        "Tab",
        KeyCode::Tab,
        POS,
        Group::Positions,
    ),
    cmd(
        "pos.open",
        "Open the position's market",
        "Enter",
        KeyCode::Enter,
        &[Positions],
        Group::Positions,
    ),
    cmd(
        "pos.buy",
        "Buy more",
        "b",
        ch('b'),
        &[Positions],
        Group::Positions,
    ),
    cmd(
        "pos.sell",
        "Sell position",
        "s",
        ch('s'),
        &[Positions],
        Group::Positions,
    ),
    cmd(
        "pos.close",
        "Close position at market",
        "x",
        ch('x'),
        &[Positions],
        Group::Positions,
    ),
    cmd(
        "pos.redeem",
        "Redeem won position on-chain",
        "R",
        ch('R'),
        &[Positions],
        Group::Positions,
    ),
    cmd(
        "pos.redeem_all",
        "Redeem all redeemable",
        "A",
        ch('A'),
        &[Positions],
        Group::Positions,
    ),
    cmd(
        "orders.amend",
        "Amend order (cancel + replace)",
        "e",
        ch('e'),
        &[Orders],
        Group::Positions,
    ),
    cmd(
        "orders.cancel",
        "Cancel highlighted order",
        "c",
        ch('c'),
        &[Orders],
        Group::Positions,
    ),
    cmd(
        "orders.cancel_all",
        "Cancel all orders",
        "C",
        ch('C'),
        &[Orders],
        Group::Positions,
    ),
    cmd(
        "pos.settled",
        "Show / hide losses and leftovers",
        "l",
        ch('l'),
        POS,
        Group::Positions,
    ),
    cmd(
        "pos.history",
        "Open orders ↔ trade history",
        "h",
        ch('h'),
        POS,
        Group::Positions,
    ),
    cmd(
        "pos.refresh",
        "Refresh balance, positions and orders",
        "r",
        ch('r'),
        POS,
        Group::Positions,
    ),
    cmd(
        "pos.range",
        "Net-worth chart range 1d/1w/1m/all",
        "t",
        ch('t'),
        POS,
        Group::Positions,
    ),
    // ── Analytics ─────────────────────────────────────────────────────────
    cmd(
        "analytics.snapshot",
        "Pull market snapshot",
        "p",
        ch('p'),
        &[Analytics],
        Group::Analytics,
    ),
    cmd(
        "analytics.recompute",
        "Recompute analytics",
        "r",
        ch('r'),
        &[Analytics],
        Group::Analytics,
    ),
    cmd(
        "analytics.copy",
        "Copy DB path",
        "c",
        ch('c'),
        &[Analytics],
        Group::Analytics,
    ),
    cmd(
        "analytics.open",
        "Open data folder",
        "o",
        ch('o'),
        &[Analytics],
        Group::Analytics,
    ),
    // ── Viewer ────────────────────────────────────────────────────────────
    cmd(
        "viewer.address",
        "Enter a wallet address",
        "/",
        ch('/'),
        &[Viewer],
        Group::Viewer,
    ),
    cmd(
        "viewer.load",
        "Load the address",
        "Enter",
        KeyCode::Enter,
        &[ViewerAddress],
        Group::Viewer,
    ),
    cmd(
        "viewer.recent",
        "Browse recent addresses",
        "↑ / ↓",
        KeyCode::Up,
        &[ViewerAddress],
        Group::Viewer,
    ),
    cmd(
        "viewer.cancel",
        "Cancel address entry",
        "Esc",
        KeyCode::Esc,
        &[ViewerAddress],
        Group::Viewer,
    ),
    cmd(
        "viewer.open",
        "Open the position's market",
        "Enter",
        KeyCode::Enter,
        &[Viewer],
        Group::Viewer,
    ),
    cmd(
        "viewer.refresh",
        "Refresh portfolio",
        "r",
        ch('r'),
        &[Viewer],
        Group::Viewer,
    ),
    // ── Strategies ────────────────────────────────────────────────────────
    cmd(
        "strategies.refresh",
        "Refresh strategies",
        "r",
        ch('r'),
        &[Strategies],
        Group::Strategies,
    ),
    cmd(
        "strategies.mode",
        "Change mode: off, paper, live",
        "m",
        ch('m'),
        &[Strategies],
        Group::Strategies,
    ),
    cmd(
        "strategies.off",
        "Show / hide strategies that are off",
        "o",
        ch('o'),
        &[Strategies],
        Group::Strategies,
    ),
    cmd(
        "strategies.stop",
        "Stop live trading: all to paper",
        "K",
        ch('K'),
        &[Strategies],
        Group::Strategies,
    ),
    // ── Price alerts ──────────────────────────────────────────────────────
    cmd(
        "alerts.list",
        "List price alerts",
        "A",
        ch('A'),
        &[Markets, Detail],
        Group::Alerts,
    ),
    cmd(
        "alert.set",
        "Set price alert",
        "a",
        ch('a'),
        &[Markets, Detail],
        Group::Alerts,
    ),
    cmd(
        "alert.save",
        "Save the alert",
        "Enter",
        KeyCode::Enter,
        &[AlertPrompt],
        Group::Alerts,
    ),
    cmd(
        "alert.cancel",
        "Cancel the alert",
        "Esc",
        KeyCode::Esc,
        &[AlertPrompt],
        Group::Alerts,
    ),
    cmd(
        "alerts.open",
        "Open the alert's market",
        "Enter",
        KeyCode::Enter,
        &[Alerts],
        Group::Alerts,
    ),
    cmd(
        "alerts.delete",
        "Delete alert",
        "d / Del",
        ch('d'),
        &[Alerts],
        Group::Alerts,
    ),
    cmd(
        "alerts.close",
        "Close alerts",
        "Esc / A / q",
        KeyCode::Esc,
        &[Alerts],
        Group::Alerts,
    ),
    // ── Confirmations ─────────────────────────────────────────────────────
    cmd(
        "confirm.no",
        "Cancel, do nothing",
        "Esc / n",
        KeyCode::Esc,
        &[Confirm, CloseConfirm],
        Group::Dialogs,
    ),
    cmd(
        "confirm.retry",
        "Retry the close price",
        "r",
        ch('r'),
        &[CloseConfirm],
        Group::Dialogs,
    ),
    cmd(
        "confirm.yes",
        "Confirm",
        "y / Enter",
        ch('y'),
        &[Confirm, CloseConfirm],
        Group::Dialogs,
    ),
    // ── Menu ──────────────────────────────────────────────────────────────
    cmd(
        "menu.cancel",
        "Close the menu",
        "Esc / n",
        KeyCode::Esc,
        &[QuitMenu],
        Group::Menu,
    ),
    cmd(
        "menu.select",
        "Run the highlighted item",
        "Enter",
        KeyCode::Enter,
        &[QuitMenu],
        Group::Menu,
    ),
    cmd(
        "menu.back",
        "Back one screen",
        "h",
        ch('h'),
        &[QuitMenu],
        Group::Menu,
    ),
    cmd(
        "menu.setup",
        "Setup wizard",
        "s",
        ch('s'),
        &[QuitMenu],
        Group::Menu,
    ),
    cmd("menu.help", "Help", "?", ch('?'), &[QuitMenu], Group::Menu),
    cmd(
        "menu.quit",
        "Quit",
        "q / y",
        ch('q'),
        &[QuitMenu],
        Group::Menu,
    ),
    // ── Setup ─────────────────────────────────────────────────────────────
    cmd(
        "setup.next",
        "Next step, then save",
        "Enter",
        KeyCode::Enter,
        &[Setup],
        Group::Setup,
    ),
    cmd(
        "setup.prev",
        "Previous step",
        "Shift+Tab",
        KeyCode::BackTab,
        &[Setup],
        Group::Setup,
    ),
    cmd(
        "setup.cancel",
        "Cancel setup",
        "Esc",
        KeyCode::Esc,
        &[Setup],
        Group::Setup,
    ),
];

impl Command {
    /// The keypress that runs it.
    pub fn event(&self) -> KeyEvent {
        KeyEvent::new(self.key, self.mods)
    }

    /// Whether the key does this in the state `app` is in.
    pub fn applies(&self, app: &App) -> bool {
        if self.id == PALETTE_ID {
            return can_open(app);
        }
        if !self.ctx.contains(&Ctx::of(app)) {
            return false;
        }
        // While an error is shown `c` copies it, whatever the screen, unless
        // keys are being typed.
        if self.key == ch('c') && self.mods.is_empty() {
            let error_shown = matches!(app.flash, Some((_, _, true)));
            return (self.id == COPY_ERROR_ID) == (error_shown && !keys_are_text(app));
        }
        // The digit of the tab already open does nothing on the tab itself;
        // from a screen pushed over it, it goes back to the tab.
        let on_tab_root = app.screen_stack.len() == 1;
        let own = Tab::ALL.iter().position(|(tab, _)| *tab == app.active_tab);
        let own_digit = own.and_then(|n| char::from_digit(n as u32 + 1, 10));
        !(on_tab_root && self.group == Group::Navigation && own_digit.map(ch) == Some(self.key))
    }
}

// ── Palette ───────────────────────────────────────────────────────────────────

/// The open command palette: what was typed and the highlighted row.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Palette {
    pub query: String,
    /// Row of `Palette::matches`.
    pub selected: usize,
}

/// `:` or Ctrl+K.
pub fn is_open_key(key: &KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    (key.code == ch(':') && !ctrl) || (key.code == ch('k') && ctrl)
}

/// Whether keys are typed into a prompt or form field rather than commands.
pub fn keys_are_text(app: &App) -> bool {
    match Ctx::of(app) {
        Search | FilterPrompt | AlertPrompt | OrderPrice | ViewerAddress | Setup => true,
        // Size and price are typed; the order-type field is not.
        Order => app.order_form.focused_field != 2,
        Markets | Detail | Rules | Alerts | AmendPicker | Confirm | CloseConfirm | Positions
        | Orders | History | Analytics | Viewer | Strategies | QuitMenu | Help => false,
    }
}

/// The palette opens wherever keys are commands: not while they are typed
/// into a prompt or form field, and not over a confirmation or a menu.
pub fn can_open(app: &App) -> bool {
    !keys_are_text(app)
        && !matches!(
            Ctx::of(app),
            Confirm | CloseConfirm | QuitMenu | AmendPicker
        )
}

impl Palette {
    /// The commands the palette lists for `app`: those of the screen under it
    /// first, then navigation, narrowed to rows whose label, key or group
    /// contains every word typed (case-insensitive).
    pub fn matches(&self, app: &App) -> Vec<&'static Command> {
        let query = self.query.to_lowercase();
        let hit = |c: &&Command| {
            let row = format!("{} {} {}", c.label, c.keys, c.group.label()).to_lowercase();
            query.split_whitespace().all(|word| row.contains(word))
        };
        let listed = |c: &&Command| c.id != PALETTE_ID && c.applies(app) && hit(c);
        let own = |c: &&Command| c.group != Group::Navigation;
        let mut rows: Vec<&Command> = COMMANDS.iter().filter(listed).filter(own).collect();
        rows.extend(COMMANDS.iter().filter(listed).filter(|c| !own(c)));
        rows
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::PolyClient;
    use crate::tui::alerts::{Alert, AlertPrompt as AlertPromptState, Direction};
    use crate::tui::keys::handle_key;
    use crate::tui::screens::setup::SetupStep;
    use crate::tui::widgets::status_bar;
    use crate::tui::{
        test_app, test_market, theme, AppEvent, FilterKind, FilterPrompt as FilterPromptState,
        OrderForm,
    };
    use crate::types::{
        Fill, Order as OpenOrder, OrderBook, OrderStatus, Position, PriceLevel, Side,
    };
    use std::sync::Arc;
    use tokio::sync::mpsc::UnboundedSender;

    /// Every context, for tests that walk all of them.
    const CONTEXTS: &[Ctx] = ANY;

    fn test_client() -> Arc<PolyClient> {
        // No wallet, no credentials, nothing listening: whatever a handler
        // spawns fails locally.
        Arc::new(PolyClient::new_test(
            "http://127.0.0.1:9",
            "http://127.0.0.1:9",
            "http://127.0.0.1:9",
        ))
    }

    fn position(token: &str, redeemable: bool) -> Position {
        Position {
            market_id: format!("0x{token}"),
            market_question: "q".into(),
            outcome: token.into(),
            token_id: token.into(),
            size: 10.0,
            avg_price: 0.5,
            current_price: 0.5,
            realized_pnl: 0.0,
            unrealized_pnl: 0.0,
            end_date: None,
            neg_risk: false,
            market_closed: redeemable,
            won: redeemable.then_some(true),
            redeemable,
            protocol_v2: false,
        }
    }

    /// An `App` in `ctx` with something under every cursor, each cursor on a
    /// middle row, so every key of the context has something to act on.
    /// Markets carry no token ids and no event slug, and alerts and positions
    /// point at markets that are not loaded: opening one starts no feed.
    fn app_in(ctx: Ctx) -> App {
        let mut app = test_app();
        app.db_path = std::env::temp_dir().join("poly-unit-tests/commands.db");
        app.markets = [("s1", 1500.0), ("e1", 800.0), ("s2", 600.0), ("e2", 500.0)]
            .into_iter()
            .map(|(id, volume)| {
                let mut m = test_market(id, id, volume);
                m.outcomes.iter_mut().for_each(|o| o.token_id.clear());
                if id.starts_with('e') {
                    m.event_id = "E".into();
                    m.event_title = "Event".into();
                }
                m
            })
            .collect();
        app.market_id_set = app.markets.iter().map(|m| m.condition_id.clone()).collect();
        app.group_events = true;
        app.rebuild_filter(); // rows: s1, event E, s2
        app.cached_categories = vec!["crypto".into()];
        app.market_list_state.select(Some(1));

        app.balance = Some(100.0);
        app.positions = vec![
            position("open", false),
            position("won", true),
            position("open2", false),
        ];
        app.positions_list_state.select(Some(1));
        app.orders = (0..3)
            .map(|i| OpenOrder {
                id: format!("order-{i}"),
                asset_id: "tok".into(),
                side: Side::Buy,
                price: 0.5,
                original_size: 10.0,
                size_matched: 0.0,
                status: OrderStatus::Live,
                outcome: "Yes".into(),
                market: "m".into(),
                created_at: String::new(),
            })
            .collect();
        app.orders_list_state.select(Some(1));
        app.fills = (0..3)
            .map(|i| Fill {
                timestamp: i,
                market: "m".into(),
                outcome: "Yes".into(),
                side: Side::Buy,
                price: 0.5,
                size: 5.0,
                token_id: String::new(),
                condition_id: String::new(),
                event_slug: String::new(),
            })
            .collect();
        app.fills_list_state.select(Some(1));
        app.alerts.items = (0..3)
            .map(|i| Alert {
                condition_id: format!("0xalert{i}"),
                token_id: format!("alert{i}-yes"),
                outcome: "Yes".into(),
                question: "Will it happen?".into(),
                direction: Direction::Above,
                threshold: 0.9,
                created_at: i,
                triggered_at: None,
            })
            .collect();
        app.alerts.selected = 1;
        app.viewer_address = Some(format!("0x{}", "a".repeat(40)));
        app.viewer_recent = vec![format!("0x{}", "b".repeat(40))];
        app.viewer_positions = app.positions.clone();
        app.viewer_list_state.select(Some(1));
        app.rules_scroll = 5;
        app.help_scroll = 5;

        let detail = |app: &mut App| {
            let mut market = test_market("0xabc", "Will it happen?", 1.0);
            market.description = Some("Resolves Yes if it happens.".into());
            app.selected_market = Some(market);
            app.screen_stack.push(Screen::MarketDetail);
        };
        let order = |app: &mut App, field: u8| {
            app.order_form = OrderForm {
                side: Some(Side::Buy),
                token_id: "tok".into(),
                outcome_name: "Yes".into(),
                size_input: "10".into(),
                price_input: "0.50".into(),
                dry_run: true,
                focused_field: field,
                tick_size: Some(0.01),
                ..Default::default()
            };
            let levels = |prices: &[f64]| -> Vec<PriceLevel> {
                prices
                    .iter()
                    .map(|&price| PriceLevel { price, size: 100.0 })
                    .collect()
            };
            app.order_books = vec![(
                "Yes".into(),
                OrderBook {
                    token_id: "tok".into(),
                    bids: levels(&[0.48, 0.45]),
                    asks: levels(&[0.55, 0.58]),
                },
            )];
            app.screen_stack.push(Screen::OrderEntry);
        };
        match ctx {
            Markets => {}
            Search => app.search_mode = true,
            FilterPrompt => {
                app.filter_prompt = Some(FilterPromptState {
                    kind: FilterKind::Date,
                    input: String::new(),
                    invalid: false,
                })
            }
            Detail => detail(&mut app),
            AlertPrompt => {
                detail(&mut app);
                app.alerts.prompt = Some(AlertPromptState::default());
            }
            Rules => {
                detail(&mut app);
                app.screen_stack.push(Screen::MarketRules);
            }
            Alerts => app.screen_stack.push(Screen::Alerts),
            AmendPicker => {
                detail(&mut app);
                // The market's own orders, on its first outcome.
                let token = app.selected_market.as_ref().unwrap().outcomes[0]
                    .token_id
                    .clone();
                app.orders
                    .iter_mut()
                    .for_each(|o| o.asset_id = token.clone());
                app.menu_index = 1;
                app.screen_stack.push(Screen::AmendPicker);
            }
            Order => order(&mut app, 0),
            OrderPrice => order(&mut app, 1),
            Confirm => {
                app.active_tab = Tab::Portfolio;
                app.positions_focus_orders = true;
                app.screen_stack.push(Screen::CancelAllConfirm);
            }
            CloseConfirm => {
                app.active_tab = Tab::Portfolio;
                app.close_confirm_pos_idx = Some(0);
                app.order_form = OrderForm {
                    side: Some(Side::Sell),
                    token_id: "open".into(),
                    size_input: "10.00".into(),
                    market_order: true,
                    market_price: Some(0.5),
                    close_position: true,
                    dry_run: true,
                    ..Default::default()
                };
                app.screen_stack.push(Screen::CloseConfirm);
            }
            Positions => app.active_tab = Tab::Portfolio,
            Orders => {
                app.active_tab = Tab::Portfolio;
                app.positions_focus_orders = true;
            }
            History => {
                app.active_tab = Tab::Portfolio;
                app.positions_focus_orders = true;
                app.positions_show_history = true;
            }
            Analytics => {
                app.active_tab = Tab::Research;
                app.research_view = ResearchView::Snapshots;
            }
            Viewer => app.active_tab = Tab::Research,
            ViewerAddress => {
                app.active_tab = Tab::Research;
                app.viewer_address_editing = true;
            }
            Strategies => {
                use crate::engine::Mode;
                use crate::tui::screens::strategies::test_report;
                app.active_tab = Tab::Strategies;
                app.strategies.reports = vec![
                    test_report("a", Mode::Paper),
                    test_report("b", Mode::Off),
                    test_report("c", Mode::Live),
                ];
                app.strategies.loaded = true;
                app.strategies.show_off = true;
                // Listed between the live one and the one that is off.
                app.strategies.selected = 0;
            }
            QuitMenu => {
                detail(&mut app);
                app.screen_stack.push(Screen::QuitConfirm);
            }
            Setup => app.screen_stack.push(Screen::Setup),
            Help => app.screen_stack.push(Screen::Help),
        }
        app
    }

    /// Everything a key can visibly change, as one comparable string.
    fn fingerprint(app: &App) -> String {
        let form = &app.order_form;
        [
            format!(
                "{:?} {:?} {:?}",
                app.screen_stack, app.active_tab, app.research_view
            ),
            format!("{:?}", app.flash.as_ref().map(|(m, _, e)| (m, e))),
            format!("{} {:?}", app.loading, app.palette),
            format!("{} {:?}", app.search_mode, app.filter_prompt),
            format!(
                "{:?} {:?} {:?} {:?} {:?}",
                app.sort_mode,
                app.date_filter,
                app.prob_filter,
                app.volume_filter,
                app.category_filter
            ),
            format!(
                "{} {} {} {:?}",
                app.group_events,
                app.watchlist_only,
                app.watchlist.len(),
                app.expanded_events
            ),
            format!(
                "{:?} {:?} {:?} {:?} {:?}",
                app.market_list_state.selected(),
                app.positions_list_state.selected(),
                app.orders_list_state.selected(),
                app.fills_list_state.selected(),
                app.viewer_list_state.selected()
            ),
            format!(
                "{} {} {} {} {}",
                app.detail_outcome_index,
                app.sparkline_interval,
                app.mouse_select_mode,
                app.rules_scroll,
                app.help_scroll
            ),
            format!(
                "{:?} {} {}",
                app.alerts.prompt.as_ref().map(|p| &p.error),
                app.alerts.selected,
                app.alerts.items.len()
            ),
            format!(
                "{} {} {:?} {} {:?} {} {}",
                form.focused_field,
                form.dry_run,
                form.order_type,
                form.market_order,
                form.market_price,
                form.size_input,
                form.price_input
            ),
            format!(
                "{} {} {}",
                app.positions_focus_orders, app.positions_show_history, app.show_settled_losses
            ),
            format!(
                "{:?} {} {}",
                app.net_worth_range, app.snapshot_in_progress, app.analytics_running
            ),
            format!(
                "{} {:?} {}",
                app.viewer_address_editing, app.viewer_recent_selected, app.menu_index
            ),
            format!("{:?} {:?}", app.setup_form.step, app.setup_form.error),
            format!(
                "{} {} {:?} {:?}",
                app.strategies.selected,
                app.strategies.show_off,
                app.strategies.confirm,
                app.strategies
                    .reports
                    .iter()
                    .map(|r| r.mode)
                    .collect::<Vec<_>>()
            ),
        ]
        .join("\n")
    }

    fn press(app: &mut App, key: KeyEvent, tx: &UnboundedSender<AppEvent>) -> bool {
        handle_key(app, key, test_client(), tx)
    }

    fn type_text(app: &mut App, text: &str, tx: &UnboundedSender<AppEvent>) {
        for c in text.chars() {
            press(app, KeyEvent::new(ch(c), KeyModifiers::NONE), tx);
        }
    }

    #[test]
    fn every_command_has_an_id_a_label_a_key_and_a_context() {
        // Help gives a description 38 columns at 140 wide.
        for c in COMMANDS {
            assert!(!c.id.is_empty() && !c.label.is_empty(), "{}", c.id);
            assert!(!c.keys.trim().is_empty(), "{} has no key text", c.id);
            assert!(!c.ctx.is_empty(), "{} has no context", c.id);
            assert!(
                c.label.chars().count() <= 38,
                "{}: label too long for help",
                c.id
            );
            assert!(c.keys.chars().count() <= 12, "{}: keys too long", c.id);
            assert_eq!(
                COMMANDS.iter().filter(|o| o.id == c.id).count(),
                1,
                "duplicate id {}",
                c.id
            );
        }
        for group in Group::ALL {
            assert!(COMMANDS.iter().any(|c| c.group == group), "{group:?}");
        }
    }

    #[test]
    fn fixtures_are_in_the_context_they_claim() {
        for &ctx in CONTEXTS {
            assert_eq!(Ctx::of(&app_in(ctx)), ctx);
        }
    }

    /// Two commands of one context on the same key would shadow each other.
    #[test]
    fn no_context_binds_a_key_twice() {
        for &ctx in CONTEXTS {
            let mut app = app_in(ctx);
            for error_shown in [false, true] {
                if error_shown {
                    app.set_error_flash("boom");
                }
                let live: Vec<&Command> = COMMANDS.iter().filter(|c| c.applies(&app)).collect();
                for c in &live {
                    let same = live
                        .iter()
                        .filter(|o| (o.key, o.mods) == (c.key, c.mods))
                        .count();
                    assert_eq!(same, 1, "{ctx:?}: {} shares its key", c.id);
                }
            }
        }
    }

    /// The key texts a status-bar hint advertises: `b/s` is two keys, `↑↓[]`
    /// four, `/` one.
    fn hint_keys(hint: &str) -> Vec<String> {
        if !hint.chars().any(char::is_alphanumeric) {
            return hint.chars().map(String::from).collect();
        }
        hint.split('/').map(String::from).collect()
    }

    #[test]
    fn every_key_the_status_bar_advertises_is_in_the_table() {
        for &ctx in CONTEXTS {
            // The form has one hint row; its price keys need the price field.
            if ctx == Order {
                continue;
            }
            let app = app_in(ctx);
            let known: Vec<&str> = COMMANDS
                .iter()
                .filter(|c| c.applies(&app))
                .flat_map(|c| c.keys.split(" / "))
                .collect();
            let hints = status_bar::key_hint_spans(&app);
            let advertised = hints
                .iter()
                .filter(|s| s.style.fg == Some(theme::CYAN))
                .flat_map(|s| hint_keys(&s.content));
            for key in advertised {
                assert!(
                    known.contains(&key.as_str()),
                    "{ctx:?}: status bar advertises {key:?}, which no command of that context has"
                );
            }
        }
    }

    /// Commands the dispatch test leaves alone, and why.
    const NOT_DISPATCHED: &[(&str, &str)] = &[
        ("detail.copy", "writes the system clipboard"),
        ("analytics.copy", "writes the system clipboard"),
        (COPY_ERROR_ID, "writes the system clipboard"),
        ("detail.open", "opens the browser"),
        ("analytics.open", "opens the file manager"),
        ("confirm.yes", "starts the confirmed request"),
    ];

    /// Pairs where the key works but changes nothing a test can see.
    const NOTHING_TO_SEE: &[(&str, Ctx)] = &[
        // On a limit order `r` only re-fetches the book.
        ("order.refresh", OrderPrice),
    ];

    /// The handlers and the table must agree: in every context, each command
    /// listed for it has a key that does something there.
    #[tokio::test]
    async fn every_command_key_does_something_in_its_context() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut reached: Vec<&str> = Vec::new();
        for &ctx in CONTEXTS {
            let fixture = app_in(ctx);
            for c in COMMANDS.iter().filter(|c| c.applies(&fixture)) {
                if NOT_DISPATCHED.iter().any(|(id, _)| *id == c.id)
                    || NOTHING_TO_SEE.contains(&(c.id, ctx))
                {
                    continue;
                }
                let mut app = app_in(ctx);
                match c.id {
                    // Only an open event has something to collapse.
                    "markets.collapse" => app.set_event_expanded("E", true),
                    "markets.clear" => app.watchlist_only = true,
                    // A market order has a price for `r` to drop.
                    "order.refresh" => {
                        app.order_form.market_order = true;
                        app.order_form.market_price = Some(0.5);
                    }
                    // The first step has none before it.
                    "setup.prev" => app.setup_form.step = SetupStep::ApiKey,
                    _ => {}
                }
                let before = fingerprint(&app);
                let quit = press(&mut app, c.event(), &tx);
                assert!(
                    quit || fingerprint(&app) != before,
                    "{ctx:?}: {} ({}) changed nothing",
                    c.id,
                    c.keys
                );
                reached.push(c.id);
            }
        }
        for c in COMMANDS {
            assert!(
                reached.contains(&c.id) || NOT_DISPATCHED.iter().any(|(id, _)| *id == c.id),
                "{} was never dispatched: no fixture lists it",
                c.id
            );
        }
    }

    #[tokio::test]
    async fn palette_opens_where_keys_are_commands_and_nowhere_else() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let open_keys = [
            KeyEvent::new(ch(':'), KeyModifiers::NONE),
            KeyEvent::new(ch(':'), KeyModifiers::SHIFT),
            KeyEvent::new(ch('k'), KeyModifiers::CONTROL),
        ];
        for &ctx in CONTEXTS {
            let opens = matches!(
                ctx,
                Markets
                    | Detail
                    | Rules
                    | Alerts
                    | Positions
                    | Orders
                    | History
                    | Analytics
                    | Viewer
                    | Strategies
                    | Help
            );
            for key in open_keys {
                let mut app = app_in(ctx);
                press(&mut app, key, &tx);
                assert_eq!(app.palette.is_some(), opens, "{ctx:?} {key:?}");
                assert_eq!(Ctx::of(&app), ctx, "{ctx:?}: opening changed the screen");
            }
        }

        // Text prompts take `:` as text.
        let mut app = app_in(Search);
        type_text(&mut app, ":", &tx);
        assert_eq!(app.search_query, ":");

        // The order form: only from the order-type field.
        let mut app = app_in(Order);
        app.order_form.focused_field = 2;
        type_text(&mut app, ":", &tx);
        assert!(app.palette.is_some());
    }

    #[tokio::test]
    async fn palette_filters_moves_and_closes() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = app_in(Markets);
        type_text(&mut app, ":", &tx);
        let all = app.palette.clone().unwrap().matches(&app);
        // The screen's own commands first, navigation after; never itself.
        assert_eq!(all[0].id, "markets.open");
        assert_eq!(all.last().unwrap().id, "quit.force");
        assert!(all.iter().all(|c| c.id != PALETTE_ID));
        assert!(all.iter().all(|c| c.id != "tab.markets"), "already there");
        assert!(all.iter().any(|c| c.id == "tab.portfolio"));
        assert!(all.iter().all(|c| c.id != "pos.close"), "other screen");

        // Keys typed here are text: `q` must not open the menu, `s` not sort.
        type_text(&mut app, "SORT q", &tx);
        assert_eq!(app.palette.as_ref().unwrap().query, "SORT q");
        assert_eq!(app.current_screen(), Some(&Screen::MarketList));
        assert!(app.palette.clone().unwrap().matches(&app).is_empty());
        for _ in 0..2 {
            press(
                &mut app,
                KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
                &tx,
            );
        }
        let ids = |app: &App| -> Vec<&str> {
            let palette = app.palette.clone().unwrap();
            palette.matches(app).iter().map(|c| c.id).collect()
        };
        assert_eq!(ids(&app), ["markets.sort"]);

        // A key matches too.
        app.palette.as_mut().unwrap().query = "ctrl".into();
        assert_eq!(ids(&app), ["quit.force"]);

        // ↑↓ and Ctrl+N / Ctrl+P move, clamped at both ends.
        app.palette.as_mut().unwrap().query.clear();
        let selected = |app: &App| app.palette.as_ref().unwrap().selected;
        let ctrl = |c| KeyEvent::new(ch(c), KeyModifiers::CONTROL);
        let plain = |code| KeyEvent::new(code, KeyModifiers::NONE);
        press(&mut app, plain(KeyCode::Up), &tx);
        assert_eq!(selected(&app), 0);
        press(&mut app, plain(KeyCode::Down), &tx);
        press(&mut app, ctrl('n'), &tx);
        assert_eq!(selected(&app), 2);
        press(&mut app, ctrl('p'), &tx);
        assert_eq!(selected(&app), 1);
        for _ in 0..200 {
            press(&mut app, plain(KeyCode::Down), &tx);
        }
        assert_eq!(selected(&app), all.len() - 1);
        // Typing starts over from the first match.
        type_text(&mut app, "s", &tx);
        assert_eq!(selected(&app), 0);

        let before = fingerprint(&app_in(Markets));
        press(&mut app, plain(KeyCode::Esc), &tx);
        assert_eq!(app.palette, None);
        assert_eq!(fingerprint(&app), before, "Esc ran something");
    }

    /// While an error is shown `c` copies it on every screen, so the palette
    /// offers that instead of the screen's own `c`.
    #[test]
    fn palette_follows_what_c_does_while_an_error_is_shown() {
        let mut app = app_in(Orders);
        let ids = |app: &App| -> Vec<&str> {
            let palette = Palette::default();
            palette.matches(app).iter().map(|c| c.id).collect()
        };
        assert!(ids(&app).contains(&"orders.cancel"));
        assert!(!ids(&app).contains(&COPY_ERROR_ID));
        app.set_error_flash("boom");
        assert!(!ids(&app).contains(&"orders.cancel"));
        assert!(ids(&app).contains(&COPY_ERROR_ID));
    }

    #[tokio::test]
    async fn palette_runs_a_command_through_its_key() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);

        let mut app = app_in(Markets);
        type_text(&mut app, ":sort", &tx);
        press(&mut app, enter, &tx);
        assert_eq!(app.palette, None);
        assert_eq!(app.sort_mode, crate::tui::SortMode::default().next());

        // Nothing matches: Enter closes and runs nothing.
        let mut app = app_in(Markets);
        let before = fingerprint(&app);
        type_text(&mut app, ":zzzz", &tx);
        press(&mut app, enter, &tx);
        assert_eq!(fingerprint(&app), before);

        // A command that quits hands that back to the run loop.
        let mut app = app_in(Analytics);
        type_text(&mut app, ":immediately", &tx);
        assert!(press(&mut app, enter, &tx));
    }

    /// Chosen from the palette, a destructive command stops at the same
    /// confirmation its key does.
    #[tokio::test]
    async fn palette_lands_destructive_commands_on_their_confirmation() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        for (ctx, typed, confirm) in [
            (Orders, "cancel highlighted", Screen::CancelOrderConfirm),
            (Orders, "cancel all", Screen::CancelAllConfirm),
            (Positions, "close position", Screen::CloseConfirm),
            (Positions, "redeem won", Screen::RedeemConfirm),
            (Positions, "redeem all", Screen::RedeemAllConfirm),
        ] {
            let mut app = app_in(ctx);
            type_text(&mut app, ":", &tx);
            type_text(&mut app, typed, &tx);
            press(&mut app, enter, &tx);
            assert_eq!(app.palette, None, "{typed}");
            assert_eq!(app.current_screen(), Some(&confirm), "{typed}");
            // Nothing was sent: no request is in flight and nothing changed.
            assert!(!app.loading, "{typed}");
            assert_eq!(app.orders.len(), 3, "{typed}");
            assert_eq!(app.positions.len(), 3, "{typed}");
            // The dialog is live, and declining it leaves everything alone.
            assert!(!can_open(&app), "{typed}: palette over a confirmation");
            press(
                &mut app,
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                &tx,
            );
            assert_eq!(app.current_screen(), Some(&Screen::MarketList), "{typed}");
            assert!(!app.loading, "{typed}");
        }

        // The order form's Enter, from the palette, still asks before an
        // order that would fill at once (a market order).
        let mut app = app_in(Order);
        app.order_form.focused_field = 2;
        app.order_form.dry_run = false;
        app.order_form.market_order = true;
        app.order_form.market_price = Some(0.55);
        type_text(&mut app, ":submit", &tx);
        press(&mut app, enter, &tx);
        assert_eq!(app.current_screen(), Some(&Screen::OrderConfirm));
        assert!(!app.loading);

        // No handler reported an order, a cancel or a redemption.
        tokio::task::yield_now().await;
        while let Ok(event) = rx.try_recv() {
            assert!(
                !matches!(
                    event,
                    AppEvent::OrderPlaced(..)
                        | AppEvent::OrderCancelled(..)
                        | AppEvent::Redeemed(..)
                ),
                "a request went out"
            );
        }
    }
}
