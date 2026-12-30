mod auth;
mod client;
mod collect;
mod config;
mod db;
mod display;
mod engine;
mod error;
mod persist;
mod setup;
mod tui;
mod types;
mod weather;

use clap::{CommandFactory, Parser, Subcommand};
use client::PolyClient;
use error::AppError;
use std::io::IsTerminal;
use types::{Exchange, OrderType, PlaceOrderParams, Side};

struct TradeArgs {
    token_id: String,
    price: Option<f64>,
    size: f64,
    side: Side,
    order_type: String,
    market: bool,
    expiry: Option<u64>,
    dry_run: bool,
    json: bool,
}

/// What `--version` says: the release, with the commit where the build names
/// one (`scripts/build-linux.sh`, for the engine server).
const VERSION: &str = match option_env!("POLY_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

#[derive(Parser)]
#[command(
    name = "poly",
    about = "Universal Polymarket CLI trading tool",
    version = VERSION,
    long_about = None,
    after_help = "\x1b[1mQuick start:\x1b[0m\n  \
        poly setup                          Configure credentials\n  \
        poly search \"Bitcoin\"               Find markets\n  \
        poly market <slug|condition-id>     View market details\n  \
        poly buy <token-id> 10 0.65         Buy 10 shares at $0.65\n  \
        poly positions                      View your positions\n  \
        poly                                Launch the TUI dashboard"
)]
struct Cli {
    /// Dry-run mode: build and validate the order but do not submit it
    #[arg(long, global = true)]
    dry_run: bool,

    /// Output result as JSON instead of formatted text
    #[arg(long, global = true)]
    json: bool,

    /// Write structured logs to a file (default: $XDG_DATA_HOME/poly/poly.log).
    /// Set RUST_LOG to control level (e.g. RUST_LOG=debug).
    #[arg(long, global = true)]
    log_file: Option<Option<String>>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum EngineCommand {
    /// Run every configured strategy until interrupted
    ///
    /// Only one engine runs at a time; a second one exits with an error.
    Run {
        /// Evaluate every strategy once, settle, and exit.
        #[arg(long)]
        once: bool,
    },
    /// Show whether the engine is running and what each strategy holds
    Status,
    /// Show each strategy's paper track record and verdict
    ///
    /// With a strategy id: that strategy's quoting market by market — what
    /// it estimates it earned against what its fills came to.
    Report {
        /// Strategy id from strategies.toml
        id: Option<String>,
    },
    /// Turn a strategy off or back to paper
    ///
    /// A running engine applies the change on its next tick.
    Mode {
        /// Strategy id from strategies.toml
        id: String,
        #[arg(value_parser = ["off", "paper"])]
        mode: String,
    },
}

#[derive(Subcommand)]
enum Command {
    // ── Browse ───────────────────────────────────────────────────────────────
    /// Search markets by keyword
    #[command(display_order = 1)]
    Search {
        /// Search query (e.g. "Trump", "Bitcoin", "World Cup")
        query: String,

        /// Maximum number of results to show
        #[arg(short, long, default_value_t = 20)]
        limit: usize,

        /// Include closed markets in results
        #[arg(long)]
        all: bool,
    },

    /// Show detailed info and order book for a market
    ///
    /// Accepts a market slug (e.g. "will-trump-win-2024") or a condition ID (hex).
    #[command(display_order = 2)]
    Market {
        /// Market slug or condition ID
        id: String,

        /// Show the full CLOB order book for each outcome
        #[arg(long)]
        book: bool,
    },

    /// Show the order book for a specific outcome token
    #[command(display_order = 3)]
    Book {
        /// CLOB token ID (decimal integer string from `poly market`)
        token_id: String,

        /// Label to display (e.g. "Yes", "No")
        #[arg(long, default_value = "")]
        label: String,
    },

    // ── Trading ──────────────────────────────────────────────────────────────
    /// Place a limit buy order
    #[command(
        display_order = 10,
        long_about = "Place a limit buy order\n\n\
            Limit:  poly buy <token-id> <size> <price>\n  \
            e.g.  poly buy 12345...789 10 0.65   \u{2014} 10 shares at $0.65\n\n\
            Market: poly buy <token-id> <size> --market\n  \
            e.g.  poly buy 12345...789 10 --market \u{2014} 10 shares at best ask (FOK)"
    )]
    Buy {
        /// CLOB token ID (from `poly market`)
        token_id: String,

        /// Number of shares (min 5, min $1 total)
        size: f64,

        /// Limit price in USD (above 0, below 1, e.g. 0.65 or 0.9975); omit when using --market
        price: Option<f64>,

        /// Order type: GTC (default), FOK, IOC; ignored when --market is used
        #[arg(long, default_value = "GTC")]
        order_type: String,

        /// Buy at the best available ask price; submits as FOK
        #[arg(long)]
        market: bool,

        /// Order expiry as a Unix timestamp (seconds); omit for no expiry
        #[arg(long)]
        expiry: Option<u64>,
    },

    /// Place a limit sell order
    #[command(
        display_order = 11,
        long_about = "Place a limit sell order\n\n\
            Limit:  poly sell <token-id> <size> <price>\n  \
            e.g.  poly sell 12345...789 10 0.90\n\n\
            Market: poly sell <token-id> <size> --market\n  \
            e.g.  poly sell 12345...789 10 --market \u{2014} sells at best bid (FOK)"
    )]
    Sell {
        /// CLOB token ID (from `poly market` or `poly positions`)
        token_id: String,

        /// Number of shares to sell
        size: f64,

        /// Limit price in USD (above 0, below 1, e.g. 0.65 or 0.9975); omit when using --market
        price: Option<f64>,

        /// Order type: GTC (default), FOK, IOC; ignored when --market is used
        #[arg(long, default_value = "GTC")]
        order_type: String,

        /// Sell at the best available bid price; submits as FOK
        #[arg(long)]
        market: bool,

        /// Order expiry as a Unix timestamp (seconds); omit for no expiry
        #[arg(long)]
        expiry: Option<u64>,
    },

    /// List your open orders
    #[command(display_order = 12)]
    Orders,

    /// List your current positions
    #[command(display_order = 13)]
    Positions,

    /// Watch the liquidity rewards your wallet earns, by day and market
    ///
    /// In a terminal this opens a live view that refreshes every 30 seconds.
    /// With --once or --json, or when the output is piped, it prints a day's
    /// markets, or one line per day of a range, and exits.
    #[command(display_order = 13)]
    Rewards {
        /// Day as YYYY-MM-DD (UTC); today when omitted (yesterday when printing)
        first_date: Option<String>,
        /// Last day of a range, inclusive
        second_date: Option<String>,
        /// The same as FIRST_DATE
        #[arg(long, hide = true, conflicts_with = "first_date")]
        date: Option<String>,
        /// Print and exit instead of opening the live view
        #[arg(long)]
        once: bool,
    },

    /// Cancel a specific order
    #[command(display_order = 14)]
    Cancel {
        /// Order ID (from `poly orders`)
        order_id: String,
    },

    /// Cancel all open orders
    #[command(display_order = 15)]
    CancelAll,

    /// Show on-chain USDC balance and CTF allowance
    #[command(display_order = 16)]
    Balance,

    /// List top markets by trading volume
    #[command(display_order = 4)]
    Top {
        /// Maximum number of results to show
        #[arg(short, long, default_value_t = 20)]
        limit: usize,

        /// Filter by category (e.g. "politics", "crypto", "sports")
        #[arg(long)]
        category: Option<String>,
    },

    /// Show your wallet's recent fills
    #[command(display_order = 17)]
    History {
        /// Maximum number of past fills to show (most recent first)
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
    },

    /// Show fill status for a single order
    #[command(display_order = 17)]
    Order {
        /// Order ID (from `poly orders` or a `poly buy`/`sell` response)
        order_id: String,
    },

    /// Redeem a resolved winning position on-chain
    ///
    /// Calls ConditionalTokens.redeemPositions for the market's condition ID.
    /// Requires POLY_PRIVATE_KEY and POLYGON_RPC_URL. Irreversible.
    #[command(display_order = 19)]
    Redeem {
        /// Market condition ID (hex, with or without 0x prefix)
        condition_id: String,
    },

    /// Show price history for a market outcome
    #[command(
        display_order = 6,
        long_about = "Show price history for a market outcome\n\n\
            Accepts a CLOB token ID, or a condition ID (charts its first outcome).\n  \
            e.g.  poly price-history <token-id> --interval 1w --fidelity 60"
    )]
    PriceHistory {
        /// CLOB token ID (or condition ID)
        id: String,

        /// Time window: e.g. "1d", "1w", "1m", "max"
        #[arg(long, default_value = "1d")]
        interval: String,

        /// Resolution in minutes per data point
        #[arg(long, default_value_t = 60)]
        fidelity: u32,
    },

    /// Watch an order book, refreshing in-place until Ctrl+C
    #[command(display_order = 5)]
    Watch {
        /// CLOB token ID (from `poly market`)
        token_id: String,

        /// Label to display (e.g. "Yes", "No")
        #[arg(long, default_value = "")]
        label: String,

        /// Refresh interval in seconds
        #[arg(short, long, default_value_t = 2)]
        interval: u64,
    },

    /// Cancel all open orders for a specific market
    ///
    /// Looks up the market's outcome token IDs and cancels any open orders
    /// whose asset matches. Accepts a condition ID (hex).
    #[command(display_order = 18)]
    CancelMarket {
        /// Market condition ID (hex, with or without 0x prefix)
        condition_id: String,
    },

    // ── Utility ──────────────────────────────────────────────────────────────
    /// Export positions or orders to CSV (stdout or file)
    #[command(display_order = 20)]
    Export {
        /// What to export: "positions" or "orders"
        what: String,

        /// Write to a file instead of stdout
        #[arg(short, long)]
        output: Option<String>,
    },

    /// Open the interactive TUI dashboard (default when no subcommand is given)
    #[command(display_order = 21)]
    Tui,

    /// Derive CLOB API credentials from your private key
    ///
    /// Signs a ClobAuth EIP-712 message with POLY_MARKET_KEY and calls
    /// /auth/api-key on the CLOB. Prints the credentials to add to .env.
    #[command(display_order = 22)]
    DeriveKeys,

    /// Reclaim disk space: drop redundant index and VACUUM the database.
    ///
    /// Run after `poly prune` for maximum savings — VACUUM rewrites the file
    /// at minimum size and needs roughly equal free disk space while it runs.
    #[command(display_order = 23)]
    Compact,

    /// Delete pre-resolution snapshot history for already-calibrated markets.
    ///
    /// Once a resolved market has a stored calibration price, its older
    /// snapshots are no longer used by analytics. This deletes them — keeping
    /// the most recent `--keep-days` as a safety buffer.
    #[command(display_order = 23)]
    Prune {
        /// Keep snapshots from the last N days even for calibrated markets.
        #[arg(long, default_value_t = 30)]
        keep_days: u64,
    },

    /// Collect hourly market snapshots without the TUI.
    ///
    /// Writes the same snapshots and resolutions the TUI's Analytics tab
    /// collects, to the same database, and prints one line per run. Safe to
    /// run next to the TUI: whichever starts an hour's snapshot second skips it.
    #[command(display_order = 23)]
    Collect {
        /// Run a single pass and exit (non-zero on failure) — for cron/launchd.
        #[arg(long)]
        once: bool,
        /// Skip a pass when the last snapshot is newer than this many minutes
        /// [default: 60, or 55 with --once so an hourly job never skips its slot]
        #[arg(long, value_name = "MINS", value_parser = clap::value_parser!(u64).range(1..))]
        interval_mins: Option<u64>,
    },

    /// Run trading strategies on paper and review their track record
    ///
    /// Strategies are configured in `strategies.toml` in the config folder:
    /// each `[[strategy]]` names an `id`, a `kind`, and optional `params` and
    /// `risk` tables. Every strategy trades on paper against the live order
    /// book; no order reaches the exchange.
    #[command(display_order = 24)]
    Engine {
        #[command(subcommand)]
        action: EngineCommand,
    },

    /// Interactive setup wizard — configure credentials for trading
    ///
    /// Walks you through setting up your private key, CLOB API credentials,
    /// and optional RPC URL. Can auto-derive CLOB keys from your wallet.
    #[command(display_order = 25)]
    Setup,

    /// Generate shell completions for bash, zsh, or fish
    #[command(
        display_order = 25,
        long_about = "Generate shell completions for bash, zsh, or fish\n\n\
            Install:\n  \
            poly completions bash > ~/.local/share/bash-completion/completions/poly\n  \
            poly completions zsh  > ~/.zfunc/_poly\n  \
            poly completions fish > ~/.config/fish/completions/poly.fish"
    )]
    Completions {
        /// Shell to generate completions for
        shell: clap_complete::Shell,
    },

    /// Diagnose configuration — check credentials, connectivity, and on-chain state
    ///
    /// Runs a series of checks: config file presence/permissions, wallet key,
    /// CLOB API credentials, API auth probe, RPC connectivity, USDC balance,
    /// and CTF allowance. Exits non-zero if any critical check fails.
    #[command(display_order = 26)]
    Doctor,
}

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();

    let cli = Cli::parse();

    // ── Structured logging ───────────────────────────────────────────────────
    // Activated by `--log-file` (with optional path) or `RUST_LOG` env var.
    // File defaults to $XDG_DATA_HOME/poly/poly.log.
    let _log_guard = init_logging(&cli);

    let command = cli.command.unwrap_or(Command::Tui);

    // `poly setup` and `poly completions` run before building the client.
    if matches!(command, Command::Setup) {
        if let Err(e) = setup::run().await {
            display::print_error(&e.to_string());
            std::process::exit(1);
        }
        return;
    }
    if let Command::Completions { shell } = &command {
        clap_complete::generate(*shell, &mut Cli::command(), "poly", &mut std::io::stdout());
        return;
    }

    // Suggest setup when no config exists and command needs credentials
    if !setup::has_config() && needs_auth(&command) {
        display::print_error(
            "No configuration found. Run `poly setup` to configure your credentials.",
        );
        std::process::exit(1);
    }

    warn_config_permissions();

    let client = build_client();

    let json = cli.json;
    let result = match command {
        Command::Tui => tui::run(client.clone(), build_tui_config()).await,
        Command::Search { query, limit, all } => {
            cmd_search(&client, &query, limit, !all, json).await
        }
        Command::Market { id, book } => cmd_market(&client, &id, book, json).await,
        Command::Book { token_id, label } => cmd_book(&client, &token_id, &label, json).await,
        Command::Buy {
            token_id,
            size,
            price,
            order_type,
            market,
            expiry,
        } => {
            cmd_trade(
                &client,
                TradeArgs {
                    token_id,
                    price,
                    size,
                    side: Side::Buy,
                    order_type,
                    market,
                    expiry,
                    dry_run: cli.dry_run,
                    json,
                },
            )
            .await
        }
        Command::Sell {
            token_id,
            size,
            price,
            order_type,
            market,
            expiry,
        } => {
            cmd_trade(
                &client,
                TradeArgs {
                    token_id,
                    price,
                    size,
                    side: Side::Sell,
                    order_type,
                    market,
                    expiry,
                    dry_run: cli.dry_run,
                    json,
                },
            )
            .await
        }
        Command::Orders => cmd_orders(&client, json).await,
        Command::Positions => cmd_positions(&client, json).await,
        Command::Rewards {
            first_date,
            second_date,
            date,
            once,
        } => cmd_rewards(client.clone(), date.or(first_date), second_date, once, json).await,
        Command::Cancel { order_id } => cmd_cancel(&client, &order_id, json).await,
        Command::CancelAll => cmd_cancel_all(&client, json).await,
        Command::Balance => cmd_balance(&client, json).await,
        Command::History { limit } => cmd_history(&client, limit, json).await,
        Command::Order { order_id } => cmd_order(&client, &order_id, json).await,
        Command::Redeem { condition_id } => cmd_redeem(&client, &condition_id, json).await,
        Command::PriceHistory {
            id,
            interval,
            fidelity,
        } => cmd_price_history(&client, &id, &interval, fidelity, json).await,
        Command::Watch {
            token_id,
            label,
            interval,
        } => cmd_watch(&client, &token_id, &label, interval).await,
        Command::Top { limit, category } => {
            cmd_top(&client, limit, category.as_deref(), json).await
        }
        Command::CancelMarket { condition_id } => {
            cmd_cancel_market(&client, &condition_id, json).await
        }
        Command::Export { what, output } => cmd_export(&client, &what, output.as_deref()).await,
        Command::DeriveKeys => cmd_derive_keys(&client).await,
        Command::Collect {
            once,
            interval_mins,
        } => cmd_collect(&client, once, interval_mins).await,
        Command::Compact => cmd_compact().await,
        Command::Prune { keep_days } => cmd_prune(keep_days).await,
        Command::Doctor => cmd_doctor(&client, json).await,
        Command::Engine { action } => cmd_engine(&client, action, json).await,
        Command::Setup | Command::Completions { .. } => unreachable!(),
    };

    if let Err(e) = result {
        display::print_error(&e.to_string());
        std::process::exit(1);
    }
}

// ── Command handlers ──────────────────────────────────────────────────────────

async fn cmd_search(
    client: &PolyClient,
    query: &str,
    limit: usize,
    active_only: bool,
    json: bool,
) -> client::Result<()> {
    if !json {
        display::print_info(&format!("Searching for \"{}\"…", query));
    }
    let markets = client.search_markets(query, active_only, limit).await?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&markets).map_err(AppError::other)?
        );
    } else {
        display::print_market_list(&markets);
    }
    Ok(())
}

async fn cmd_market(
    client: &PolyClient,
    id: &str,
    show_book: bool,
    json: bool,
) -> client::Result<()> {
    // Accept full polymarket.com URLs, e.g.
    //   https://polymarket.com/event/will-trump-win-the-2024-us-presidential-election
    // Strip query string, fragment, and trailing slash, then take the last path segment.
    let slug_buf: String;
    let id: &str = if id.starts_with("http") {
        slug_buf = id
            .split(['?', '#'])
            .next()
            .unwrap_or(id)
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(id)
            .to_string();
        &slug_buf
    } else {
        id
    };

    // Validate: must be non-empty and contain only alphanumeric, hyphens, or
    // hex-prefix for condition IDs.
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        display::print_error("Invalid market identifier. Expected a slug (e.g. \"will-trump-win\"), condition ID (0x…), or CLOB token ID.");
        return Ok(());
    }

    if !json {
        display::print_info(&format!("Fetching market \"{}\"…", id));
    }

    // Route by identifier shape: CLOB token ID (long decimal int) → token lookup,
    // 64/66-char hex → condition ID, otherwise treat as a slug.
    let markets = if looks_like_token_id(id) {
        match client.get_market_by_token_id(id).await? {
            Some(m) => vec![m],
            None => vec![],
        }
    } else if id.len() == 66 || (id.len() == 64 && id.chars().all(|c| c.is_ascii_hexdigit())) {
        // Looks like a condition ID
        let cid = id.strip_prefix("0x").unwrap_or(id);
        let full_id = format!("0x{}", cid);
        match client.get_market_by_id(&full_id).await? {
            Some(m) => vec![m],
            None => vec![],
        }
    } else {
        client.get_market_by_slug(id).await?
    };

    if markets.is_empty() {
        display::print_error(
            "Market not found. Try `poly search <keyword>` to find the right slug or ID.",
        );
        return Ok(());
    }

    if json {
        if show_book {
            let mut out = Vec::new();
            for market in &markets {
                let mut books = Vec::new();
                for outcome in &market.outcomes {
                    if outcome.token_id.is_empty() {
                        continue;
                    }
                    let book = client.get_order_book(&outcome.token_id).await?;
                    books.push(serde_json::json!({
                        "outcome": outcome.name,
                        "book": book,
                    }));
                }
                out.push(serde_json::json!({ "market": market, "books": books }));
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&out).map_err(AppError::other)?
            );
        } else {
            println!(
                "{}",
                serde_json::to_string_pretty(&markets).map_err(AppError::other)?
            );
        }
    } else {
        for market in &markets {
            display::print_market_detail(market);

            if show_book {
                for outcome in &market.outcomes {
                    if outcome.token_id.is_empty() {
                        continue;
                    }
                    let book = client.get_order_book(&outcome.token_id).await?;
                    display::print_order_book(&book, &outcome.name);
                }
            }
        }
    }

    Ok(())
}

async fn cmd_book(
    client: &PolyClient,
    token_id: &str,
    label: &str,
    json: bool,
) -> client::Result<()> {
    let book = client.get_order_book(token_id).await?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&book).map_err(AppError::other)?
        );
    } else {
        let name = if label.is_empty() { token_id } else { label };
        display::print_order_book(&book, name);
    }
    Ok(())
}

async fn cmd_trade(client: &PolyClient, args: TradeArgs) -> client::Result<()> {
    let TradeArgs {
        token_id,
        price: price_arg,
        size,
        side,
        order_type: order_type_str,
        market,
        expiry,
        dry_run,
        json,
    } = args;
    // Resolve price and order type: market orders fetch best price from the book
    // and always use FOK; limit orders require an explicit price.
    let (price, order_type) = if market {
        let book = client.get_order_book(&token_id).await?;
        let best = match &side {
            Side::Buy => book.asks.first().map(|l| l.price),
            Side::Sell => book.bids.first().map(|l| l.price),
        };
        match best {
            Some(p) => (p, OrderType::Fok),
            None => return Err("Order book is empty — cannot place market order".into()),
        }
    } else {
        match price_arg {
            Some(p) => (p, parse_order_type(&order_type_str)?),
            None => return Err("Price is required unless --market is used".into()),
        }
    };

    // Validate expiry is in the future when provided
    if let Some(exp) = expiry {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if exp <= now {
            return Err("--expiry timestamp must be in the future".into());
        }
    }

    // Validate price and size. Reject non-finite values first: every comparison
    // with NaN is false, so a `nan`/`inf` parsed from input would slip past the
    // range checks below and reach order signing.
    if !price.is_finite() || !size.is_finite() {
        return Err("Price and size must be finite numbers".into());
    }
    if !types::is_valid_order_price(price) {
        return Err(types::ORDER_PRICE_RULE.into());
    }
    if size < 5.0 {
        return Err("Minimum order size is 5 shares".into());
    }
    if size * price < 1.0 {
        return Err("Minimum order value is $1.00 pUSD".into());
    }

    if dry_run {
        let cost = size * price;
        let fee_rate_bps = client.get_fee_rate(&token_id).await;
        let fee = fee_rate_bps.map(|bps| PolyClient::calculate_fee(size, price, bps));
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "dry_run": true,
                    "side": side.to_string(),
                    "token_id": token_id,
                    "price": price,
                    "size": size,
                    "cost": cost,
                    "fee": fee,
                    "fee_rate_bps": fee_rate_bps,
                    "expiry": expiry,
                })
            );
        } else {
            let expiry_note = expiry
                .map(|e| format!("  expiry: {}", e))
                .unwrap_or_default();
            let fee_note = fee
                .map(|f| format!("  est. fee: ${:.4}", f))
                .unwrap_or_default();
            display::print_info(&format!(
                "DRY RUN — {} {} shares of {} @ {:.4} (cost: ${:.4}){}{}",
                side, size, token_id, price, cost, fee_note, expiry_note
            ));
        }
        return Ok(());
    }

    let exchange = client
        .get_exchange(&token_id)
        .await
        .unwrap_or(Exchange::Ctf);
    let params = PlaceOrderParams {
        token_id,
        price,
        size,
        side,
        order_type,
        expiry,
        exchange,
    };
    let order_id = client.place_order(&params).await?;
    if json {
        println!("{}", serde_json::json!({ "order_id": order_id }));
    } else {
        display::print_order_placed(&order_id, &side, &params.token_id, price, size);
    }
    Ok(())
}

async fn cmd_orders(client: &PolyClient, json: bool) -> client::Result<()> {
    if !json {
        display::print_info("Fetching open orders…");
    }
    let orders = client.get_open_orders().await?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&orders).map_err(AppError::other)?
        );
    } else {
        display::print_orders(&orders);
    }
    Ok(())
}

/// Longest range `poly rewards` reads: a request per day.
const MAX_REWARD_DAYS: i64 = 366;

async fn cmd_rewards(
    client: PolyClient,
    first: Option<String>,
    second: Option<String>,
    once: bool,
    json: bool,
) -> client::Result<()> {
    let day = |d: &str| {
        chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d")
            .map_err(|_| AppError::from(format!("{d}: a day is YYYY-MM-DD")))
    };
    let first = first.map(|d| day(&d)).transpose()?;
    let second = second.map(|d| day(&d)).transpose()?;
    use tui::screens::rewards::{run, Amount, Days};
    let terminal = std::io::stdout().is_terminal() && std::io::stdin().is_terminal();
    if terminal && !once && !json {
        let days = match (first, second) {
            (Some(first), Some(second)) => {
                reward_days(first, Some(second))?;
                Days::Range(first, second)
            }
            (Some(day), None) => Days::Until(day),
            _ => Days::Recent,
        };
        return run(client, days).await;
    }
    let client = &client;
    // Rewards are paid out per finished day.
    let first =
        first.unwrap_or_else(|| (chrono::Utc::now() - chrono::Duration::days(1)).date_naive());
    let range = second.is_some();
    let days = reward_days(first, second)?;
    if !json {
        let what = if range {
            format!("{} to {}", days[0], days[days.len() - 1])
        } else {
            days[0].clone()
        };
        display::print_info(&format!("Fetching liquidity rewards for {what}…"));
    }
    // A request a day, read together.
    let earned: Vec<_> =
        futures_util::future::try_join_all(days.iter().map(|d| client.get_reward_earnings(d)))
            .await?;
    // What the engine's live quotes estimated for each day, if it ever ran.
    let estimated = engine::ledger::live_estimates_for(&engine::EnginePaths::default().db, &days);
    let mut days: Vec<display::RewardDay> = days
        .into_iter()
        .zip(earned)
        .zip(estimated)
        .map(|((d, e), est)| (d, e, est))
        .collect();
    if !range {
        name_markets(client, &mut days[0]).await;
    }
    // The exchange forgets a day's earnings after about a week; what it paid
    // out stays on record.
    let today = chrono::Utc::now().date_naive().to_string();
    let paid = if json || days.iter().any(|(d, e, _)| e.is_empty() && *d < today) {
        client.get_rewards_paid().await?
    } else {
        Default::default()
    };
    let paid_on = |d: &str| d.parse().ok().and_then(|d| paid.get(&d).copied());
    if json {
        let json_day = |(date, earned, estimated): &display::RewardDay| serde_json::json!({ "date": date, "paid": paid_on(date), "markets": earned, "estimated": estimated });
        let value = if range {
            serde_json::Value::Array(days.iter().map(json_day).collect())
        } else {
            json_day(&days[0])
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&value).map_err(AppError::other)?
        );
        return Ok(());
    }
    let amounts: Vec<Amount> = days
        .iter()
        .map(|(d, earned, estimated)| {
            // An unfinished day's estimate stands beside a true zero.
            let estimated = if *d < today { &estimated[..] } else { &[] };
            Amount::of(earned, paid_on(d), estimated)
        })
        .collect();
    if range {
        display::print_reward_range(&days, &amounts);
    } else {
        let (date, earned, estimated) = &days[0];
        display::print_reward_earnings(date, earned, estimated, amounts[0]);
    }
    Ok(())
}

/// The days from `first` to `second` inclusive, in either order, as
/// YYYY-MM-DD; `first` alone without `second`.
fn reward_days(
    first: chrono::NaiveDate,
    second: Option<chrono::NaiveDate>,
) -> client::Result<Vec<String>> {
    let second = second.unwrap_or(first);
    let (from, to) = (first.min(second), first.max(second));
    let n = (to - from).num_days() + 1;
    if n > MAX_REWARD_DAYS {
        return Err(format!("a range is at most {MAX_REWARD_DAYS} days").into());
    }
    Ok(from
        .iter_days()
        .take(n as usize)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .collect())
}

/// Gives each market of `day` its question: the engine's, else Gamma's,
/// else its condition id.
async fn name_markets(client: &PolyClient, day: &mut display::RewardDay) {
    let (_, earned, estimated) = day;
    for e in earned.iter_mut() {
        if let Some(est) = estimated.iter().find(|x| x.condition_id == e.condition_id) {
            e.question = est.question.clone();
        }
    }
    let missing: Vec<String> = earned
        .iter()
        .filter(|e| e.question.is_empty())
        .map(|e| e.condition_id.clone())
        .collect();
    if missing.is_empty() {
        return;
    }
    let questions = client.get_questions(&missing).await.unwrap_or_else(|e| {
        tracing::warn!("rewards: questions unavailable: {e}");
        Default::default()
    });
    for e in earned.iter_mut().filter(|e| e.question.is_empty()) {
        e.question = questions
            .get(&e.condition_id)
            .cloned()
            .unwrap_or_else(|| e.condition_id.clone());
    }
}

async fn cmd_positions(client: &PolyClient, json: bool) -> client::Result<()> {
    if !json {
        display::print_info("Fetching positions…");
    }
    let positions = client.get_positions().await?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&positions).map_err(AppError::other)?
        );
    } else {
        display::print_positions(&positions);
    }
    Ok(())
}

async fn cmd_export(client: &PolyClient, what: &str, output: Option<&str>) -> client::Result<()> {
    let csv = match what.to_lowercase().as_str() {
        "positions" | "pos" | "p" => {
            display::print_info("Fetching positions…");
            let positions = client.get_positions().await?;
            let mut buf = String::from(
                "market_id,question,outcome,token_id,size,avg_price,current_price,realized_pnl,unrealized_pnl\n",
            );
            for p in &positions {
                buf.push_str(&format!(
                    "{},{},{},{},{:.6},{:.6},{:.6},{:.6},{:.6}\n",
                    csv_escape(&p.market_id),
                    csv_escape(&p.market_question),
                    csv_escape(&p.outcome),
                    csv_escape(&p.token_id),
                    p.size,
                    p.avg_price,
                    p.current_price,
                    p.realized_pnl,
                    p.unrealized_pnl,
                ));
            }
            buf
        }
        "orders" | "ord" | "o" => {
            display::print_info("Fetching orders…");
            let orders = client.get_open_orders().await?;
            let mut buf = String::from(
                "id,side,outcome,market,price,original_size,size_matched,status,created_at\n",
            );
            for o in &orders {
                buf.push_str(&format!(
                    "{},{},{},{},{:.6},{:.6},{:.6},{},{}\n",
                    csv_escape(&o.id),
                    o.side,
                    csv_escape(&o.outcome),
                    csv_escape(&o.market),
                    o.price,
                    o.original_size,
                    o.size_matched,
                    o.status,
                    csv_escape(&o.created_at),
                ));
            }
            buf
        }
        other => {
            return Err(format!(
                "Unknown export target '{}'. Use 'positions' or 'orders'.",
                other
            )
            .into());
        }
    };

    match output {
        Some(path) => {
            std::fs::write(path, &csv).map_err(|e| format!("Failed to write '{}': {}", path, e))?;
            display::print_info(&format!("Wrote {}", path));
        }
        None => print!("{}", csv),
    }
    Ok(())
}

/// Wrap a field in quotes if it contains a comma, quote, or newline; escape inner quotes.
fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

async fn cmd_cancel(client: &PolyClient, order_id: &str, json: bool) -> client::Result<()> {
    client.cancel_order(order_id).await?;
    if json {
        println!("{}", serde_json::json!({ "cancelled": order_id }));
    } else {
        display::print_cancelled(order_id);
    }
    Ok(())
}

async fn cmd_cancel_all(client: &PolyClient, json: bool) -> client::Result<()> {
    let orders = client.get_open_orders().await.unwrap_or_default();
    if orders.is_empty() {
        if json {
            println!("{}", serde_json::json!({ "cancelled_count": 0 }));
        } else {
            println!("{}", colored::Colorize::yellow("No open orders to cancel."));
        }
        return Ok(());
    }
    if !json {
        display::print_info(&format!("Cancelling {} open order(s)…", orders.len()));
    }
    client.cancel_all_orders().await?;
    if json {
        println!("{}", serde_json::json!({ "cancelled_count": orders.len() }));
    } else {
        display::print_cancelled_all();
    }
    Ok(())
}

async fn cmd_balance(client: &PolyClient, json: bool) -> client::Result<()> {
    let balance = client.get_balance().await?;
    let allowance = client.get_allowance(Exchange::Ctf).await.unwrap_or(0.0);
    let allowance_v2 = client.get_allowance(Exchange::V3).await.unwrap_or(0.0);
    if json {
        println!(
            "{}",
            serde_json::json!({
                "balance": balance,
                "allowance": allowance,
                "allowance_v2": allowance_v2,
            })
        );
    } else {
        display::print_balance(balance, allowance, allowance_v2);
    }
    Ok(())
}

async fn cmd_history(client: &PolyClient, limit: usize, json: bool) -> client::Result<()> {
    if !json {
        display::print_info(&format!("Fetching last {} fills…", limit));
    }
    // The CLOB lists open orders only; a wallet's fills come from the Data API.
    let fills = client.get_fills(limit).await?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&fills).map_err(AppError::other)?
        );
    } else {
        display::print_history(&fills);
    }
    Ok(())
}

async fn cmd_order(client: &PolyClient, order_id: &str, json: bool) -> client::Result<()> {
    if !json {
        display::print_info(&format!("Fetching status for order {}…", order_id));
    }
    let status = client.get_order_status(order_id).await?;
    if json {
        let value = match &status {
            Some(s) => serde_json::json!({
                "found": true,
                "order_id": order_id,
                "status": s.status.to_string(),
                "size_matched": s.size_matched,
                "original_size": s.original_size,
            }),
            None => serde_json::json!({ "found": false, "order_id": order_id }),
        };
        println!("{}", value);
    } else {
        display::print_order_status(order_id, status.as_ref());
    }
    Ok(())
}

async fn cmd_redeem(client: &PolyClient, condition_id: &str, json: bool) -> client::Result<()> {
    if !json {
        display::print_info(&format!("Redeeming position for market {}…", condition_id));
    }
    let tx_hash = client.redeem_position(condition_id).await?;
    if json {
        println!("{}", serde_json::json!({ "tx_hash": tx_hash }));
    } else {
        display::print_redeem(&tx_hash);
    }
    Ok(())
}

async fn cmd_price_history(
    client: &PolyClient,
    id: &str,
    interval: &str,
    fidelity: u32,
    json: bool,
) -> client::Result<()> {
    if !json {
        display::print_info(&format!(
            "Fetching price history for {} (interval {}, fidelity {})…",
            id, interval, fidelity
        ));
    }
    // prices-history takes token ids only; resolve a condition id to its
    // first (Yes) outcome token.
    let token_id = if id.starts_with("0x") {
        match client.get_market_by_id(id).await? {
            Some(m) if m.outcomes.first().is_some_and(|o| !o.token_id.is_empty()) => {
                m.outcomes[0].token_id.clone()
            }
            _ => return Err(format!("No market with condition ID {}", id).into()),
        }
    } else {
        id.to_string()
    };
    let points = client
        .get_price_history(&token_id, interval, fidelity)
        .await?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&points).map_err(AppError::other)?
        );
    } else {
        display::print_price_history(&points);
    }
    Ok(())
}

async fn cmd_watch(
    client: &PolyClient,
    token_id: &str,
    label: &str,
    interval_secs: u64,
) -> client::Result<()> {
    use std::io::Write;

    let name = if label.is_empty() { token_id } else { label };
    let duration = std::time::Duration::from_secs(interval_secs);

    loop {
        let book_result = client.get_order_book(token_id).await;

        // Clear screen and position cursor at top-left
        print!("\x1b[2J\x1b[H");
        std::io::stdout().flush().ok();

        let now = chrono::Local::now();
        println!(
            "  Watching {}   refreshes every {}s   Ctrl+C to quit   {}",
            name,
            interval_secs,
            now.format("%H:%M:%S"),
        );

        match book_result {
            Ok(book) => display::print_order_book(&book, name),
            Err(e) => display::print_error(&format!("Fetch failed: {}", e)),
        }

        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                print!("\x1b[2J\x1b[H");
                std::io::stdout().flush().ok();
                break;
            }
            _ = tokio::time::sleep(duration) => {}
        }
    }

    Ok(())
}

async fn cmd_top(
    client: &PolyClient,
    limit: usize,
    category: Option<&str>,
    json: bool,
) -> client::Result<()> {
    if !json {
        let label = match category {
            Some(c) => format!("top {} markets in \"{}\" by volume…", limit, c),
            None => format!("top {} markets by volume…", limit),
        };
        display::print_info(&label);
    }
    let markets = client.get_top_markets(limit, category).await?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&markets).map_err(AppError::other)?
        );
    } else {
        display::print_market_list(&markets);
    }
    Ok(())
}

async fn cmd_cancel_market(
    client: &PolyClient,
    condition_id: &str,
    json: bool,
) -> client::Result<()> {
    // Normalise to 0x-prefixed hex
    let cid = if condition_id.starts_with("0x") {
        condition_id.to_string()
    } else {
        format!("0x{}", condition_id)
    };

    // Resolve market to get its outcome token IDs
    if !json {
        display::print_info(&format!("Fetching market {}…", cid));
    }
    let market = client
        .get_market_by_id(&cid)
        .await?
        .ok_or_else(|| format!("Market not found: {}", cid))?;

    let token_ids: std::collections::HashSet<&str> = market
        .outcomes
        .iter()
        .map(|o| o.token_id.as_str())
        .collect();

    // Find open orders whose asset_id matches one of the market's outcome tokens
    if !json {
        display::print_info("Fetching open orders…");
    }
    let all_orders = client.get_open_orders().await?;
    let matching: Vec<_> = all_orders
        .into_iter()
        .filter(|o| token_ids.contains(o.asset_id.as_str()))
        .collect();

    if matching.is_empty() {
        if json {
            println!(
                "{}",
                serde_json::json!({ "cancelled": serde_json::Value::Array(vec![]) })
            );
        } else {
            println!(
                "{}",
                colored::Colorize::yellow("No open orders for that market.")
            );
        }
        return Ok(());
    }

    if !json {
        println!("Market : {}", market.question);
        display::print_info(&format!("Cancelling {} order(s)…", matching.len()));
        display::print_orders(&matching);
    }

    let mut cancelled_ids = Vec::new();
    for order in &matching {
        client.cancel_order(&order.id).await?;
        if json {
            cancelled_ids.push(order.id.clone());
        } else {
            display::print_cancelled(&order.id);
        }
    }

    if json {
        println!("{}", serde_json::json!({ "cancelled": cancelled_ids }));
    }

    Ok(())
}

async fn cmd_derive_keys(client: &PolyClient) -> client::Result<()> {
    let wallet = client.wallet_address_str();
    display::print_info(&format!(
        "Deriving CLOB API credentials for wallet {}…",
        wallet
    ));
    display::print_info("Fetching server timestamp from CLOB…");
    let (key, secret, passphrase) = client.derive_api_creds().await?;
    println!("\nSuccess! Add these to your .env:\n");
    println!("POLY_API_KEY={}", key);
    println!("POLY_API_SECRET={}", secret);
    println!("POLY_API_PASSPHRASE={}", passphrase);
    display::print_info("\nThese are secrets — clear your terminal scrollback after copying them.");
    Ok(())
}

async fn cmd_prune(keep_days: u64) -> client::Result<()> {
    let db_path = persist::db_path();
    println!("Database: {}", db_path.display());
    println!("Pruning resolved+calibrated snapshots older than {keep_days} days…");

    let stats = tokio::task::spawn_blocking(move || -> client::Result<db::PruneStats> {
        let mut conn = db::open(&db_path).map_err(AppError::other)?;
        db::prune_resolved_snapshots(&mut conn, keep_days).map_err(AppError::other)
    })
    .await
    .map_err(AppError::other)??;

    println!(
        "Deleted {} snapshot rows across {} markets.",
        stats.rows_deleted, stats.markets_pruned
    );
    if stats.rows_deleted > 0 {
        println!("Run `poly compact` to reclaim disk space.");
    }
    Ok(())
}

async fn cmd_collect(
    client: &PolyClient,
    once: bool,
    interval_mins: Option<u64>,
) -> client::Result<()> {
    let client = std::sync::Arc::new(client.clone());
    let db_path = persist::db_path();
    let interval_mins = interval_mins.unwrap_or(if once { 55 } else { 60 });
    let interval_secs = (interval_mins * 60) as i64;
    let stamp = || chrono::Local::now().format("%Y-%m-%d %H:%M:%S");

    loop {
        let started = std::time::Instant::now();
        match collect::collect_once(client.clone(), db_path.clone(), interval_secs).await {
            Ok(Some(pass)) => {
                println!(
                    "{}  snapshot: {} markets, {} new resolutions, {:.1}s",
                    stamp(),
                    pass.markets,
                    pass.new_resolved_ids.len(),
                    started.elapsed().as_secs_f64()
                );
                if let Some(e) = pass.resolution_error {
                    eprintln!("{}  {}", stamp(), e);
                }
            }
            // The loop asks every 30 s, so only a single run reports a skip.
            Ok(None) if once => println!(
                "{}  skipped: a snapshot ran in the last {} min or is running now",
                stamp(),
                interval_mins
            ),
            Ok(None) => {}
            Err(e) if once => return Err(AppError::Other(format!("snapshot failed: {e}").into())),
            Err(e) => {
                eprintln!("{}  snapshot failed: {}", stamp(), e);
                tokio::time::sleep(std::time::Duration::from_secs(300)).await;
                continue;
            }
        }
        if once {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    }
}

async fn cmd_engine(client: &PolyClient, action: EngineCommand, json: bool) -> client::Result<()> {
    let paths = engine::EnginePaths::default();
    match action {
        EngineCommand::Run { once } => {
            let (cfg, instances) = engine::load_instances(&paths)?;
            if instances.is_empty() {
                return Err(format!(
                    "no strategies configured — add a [[strategy]] to {}",
                    paths.config.display()
                )
                .into());
            }
            let modes = engine::load_modes(&paths.state);
            for inst in &instances {
                display::print_info(&format!(
                    "{} ({}) — {}",
                    inst.id,
                    inst.kind,
                    modes.get(&inst.id).copied().unwrap_or_default().as_str()
                ));
            }
            let log = |line: &str| {
                println!(
                    "{}  {line}",
                    chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
                )
            };
            engine::run(
                std::sync::Arc::new(client.clone()),
                cfg,
                instances,
                &paths,
                once.then_some(1),
                &log,
            )
            .await?;
            Ok(())
        }
        EngineCommand::Mode { id, mode } => {
            let (_, instances) = engine::load_instances(&paths)?;
            if !instances.iter().any(|i| i.id == id) {
                return Err(format!("no strategy '{id}' in {}", paths.config.display()).into());
            }
            let mode = if mode == "off" {
                engine::Mode::Off
            } else {
                engine::Mode::Paper
            };
            engine::set_mode(&paths.state, &id, mode).map_err(AppError::other)?;
            if json {
                println!("{}", serde_json::json!({ "id": id, "mode": mode }));
            } else {
                display::print_info(&format!("{id} is now {}", mode.as_str()));
            }
            Ok(())
        }
        action @ (EngineCommand::Status | EngineCommand::Report { .. }) => {
            // A config that no longer parses must not hide the books.
            let (configured, runs_on) = match engine::load_instances(&paths) {
                Ok((cfg, instances)) => (instances, engine::runs_elsewhere(&cfg)),
                Err(e) => {
                    display::print_warning(&e);
                    (Vec::new(), None)
                }
            };
            let mut reports =
                engine::report(&paths, &configured, chrono::Utc::now()).map_err(AppError::other)?;
            let one = match &action {
                EngineCommand::Report { id: Some(id) } => {
                    reports.retain(|r| r.id == *id);
                    if reports.is_empty() {
                        return Err(format!("no strategy '{id}' has a track record").into());
                    }
                    true
                }
                _ => false,
            };
            let running = engine::is_running(&paths.lock);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &serde_json::json!({ "running": running, "runs_on": runs_on, "strategies": reports })
                    )
                    .map_err(AppError::other)?
                );
            } else if matches!(action, EngineCommand::Status) {
                display::print_engine_status(running, runs_on.as_deref(), &paths.config, &reports);
            } else if one {
                display::print_engine_quoting(&reports[0]);
            } else {
                display::print_engine_report(&reports);
            }
            Ok(())
        }
    }
}

async fn cmd_compact() -> client::Result<()> {
    let db_path = persist::db_path();
    println!("Database: {}", db_path.display());
    println!("Compacting (drop redundant index + VACUUM)… this may take a while.");

    let stats = tokio::task::spawn_blocking(move || -> client::Result<db::CompactStats> {
        let conn = db::open(&db_path).map_err(AppError::other)?;
        db::compact_database(&conn, &db_path).map_err(AppError::other)
    })
    .await
    .map_err(AppError::other)??;

    let mb = |b: u64| (b as f64) / 1_048_576.0;
    if stats.dim_rows_backfilled > 0 {
        println!(
            "Backfilled {} markets dim rows from snapshot history.",
            stats.dim_rows_backfilled
        );
    }
    if stats.dropped_legacy_columns {
        println!("Dropped redundant text columns from `snapshots`.");
    }
    if stats.dropped_redundant_index {
        println!("Dropped redundant index `idx_snap_cid`.");
    }
    println!(
        "Size: {:.1} MB → {:.1} MB ({:+.1} MB)",
        mb(stats.bytes_before),
        mb(stats.bytes_after),
        mb(stats.bytes_after) - mb(stats.bytes_before),
    );
    Ok(())
}

/// Outcome of a single `poly doctor` check.
enum CheckKind {
    Pass,
    Fail,
    Warn,
    Skip,
}

struct DoctorCheck {
    kind: CheckKind,
    label: String,
    detail: String,
}

async fn cmd_doctor(client: &PolyClient, json: bool) -> client::Result<()> {
    let mut checks: Vec<DoctorCheck> = Vec::new();

    // Each macro pushes a check record; macros (not closures) so they can all
    // borrow `checks` mutably at their call sites without conflicting.
    macro_rules! record {
        ($kind:expr, $label:expr, $detail:expr) => {
            checks.push(DoctorCheck {
                kind: $kind,
                label: ($label).to_string(),
                detail: ($detail).to_string(),
            })
        };
    }
    macro_rules! pass {
        ($label:expr, $detail:expr) => {
            record!(CheckKind::Pass, $label, $detail)
        };
    }
    macro_rules! fail {
        ($label:expr, $detail:expr) => {
            record!(CheckKind::Fail, $label, $detail)
        };
    }
    macro_rules! warn {
        ($label:expr, $detail:expr) => {
            record!(CheckKind::Warn, $label, $detail)
        };
    }
    macro_rules! skip {
        ($label:expr, $detail:expr) => {
            record!(CheckKind::Skip, $label, $detail)
        };
    }

    // ── Config file ──────────────────────────────────────────────────────────
    match config::config_read_path() {
        Some(path) => {
            let path_str = path.display().to_string();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                match std::fs::metadata(&path) {
                    Ok(meta) => {
                        let mode = meta.permissions().mode() & 0o777;
                        if mode & 0o077 != 0 {
                            warn!(
                                "Config file",
                                format!(
                                    "{} (mode {:o} — run: chmod 600 {})",
                                    path_str, mode, path_str
                                )
                            );
                        } else {
                            pass!("Config file", format!("{} (mode {:o})", path_str, mode));
                        }
                    }
                    Err(_) => pass!("Config file", path_str),
                }
            }
            #[cfg(not(unix))]
            pass!("Config file", path_str);
        }
        None => {
            if config::env_credentials().private_key.is_some() {
                pass!("Config file", "none (using environment variables)");
            } else {
                warn!("Config file", "not found — run `poly setup`");
            }
        }
    }

    // ── Wallet / private key ─────────────────────────────────────────────────
    let wallet_addr = client.wallet_address_str();
    if wallet_addr == "<no wallet>" {
        fail!(
            "Private key",
            "missing — set POLY_PRIVATE_KEY or run `poly setup`"
        );
    } else {
        pass!("Private key", format!("loaded (wallet {})", wallet_addr));
    }

    // ── CLOB API credentials ─────────────────────────────────────────────────
    if client.has_credentials() {
        pass!("API credentials", "key, secret, passphrase present");
    } else if wallet_addr != "<no wallet>" {
        fail!(
            "API credentials",
            "missing — run `poly derive-keys` to generate them"
        );
    } else {
        fail!("API credentials", "missing");
    }

    // ── CLOB API auth probe ──────────────────────────────────────────────────
    if client.has_credentials() {
        match client.check_credentials().await {
            None => pass!("CLOB API", "credentials accepted"),
            Some(msg) => fail!("CLOB API", msg),
        }
    } else {
        skip!("CLOB API", "skipped (no credentials)");
    }

    // ── USDC balance (requires RPC + wallet) ─────────────────────────────────
    match client.get_balance().await {
        Ok(balance) => pass!("pUSD balance", format!("${:.4}", balance)),
        Err(AppError::Auth(msg)) => skip!("pUSD balance", format!("skipped — {}", msg)),
        Err(e) => fail!("pUSD balance", format!("{}", e)),
    }

    // ── Exchange allowances: CTF markets, then Protocol V2 ──────────────────
    for (label, exchange, name) in [
        ("CTF allowance", Exchange::Ctf, "CTF Exchange"),
        ("V2 allowance", Exchange::V3, "ExchangeV3"),
    ] {
        match client.get_allowance(exchange).await {
            Ok(allowance) => {
                if allowance < 1.0 {
                    warn!(
                        label,
                        format!(
                            "${:.4} — too low to trade (approve pUSD on {})",
                            allowance, name
                        )
                    );
                } else if allowance >= 1e15 {
                    pass!(label, "unlimited");
                } else {
                    pass!(label, format!("${:.4}", allowance));
                }
            }
            Err(AppError::Auth(_)) => skip!(label, "skipped (no RPC)"),
            Err(e) => fail!(label, format!("{}", e)),
        }
    }
    match client.v2_positions_approved().await {
        Ok(true) => pass!("V2 sell approval", "ExchangeV3 approved on PositionManager"),
        Ok(false) => warn!(
            "V2 sell approval",
            "missing — V2 positions can't be sold (accept the approval prompt on polymarket.com)"
        ),
        Err(AppError::Auth(_)) => skip!("V2 sell approval", "skipped (no RPC)"),
        Err(e) => fail!("V2 sell approval", format!("{}", e)),
    }
    match client.v2_auto_redeem_approved().await {
        Ok(true) => pass!("V2 auto-redeem", "AutoRedeemer pays out V2 winnings"),
        Ok(false) => warn!(
            "V2 auto-redeem",
            "not approved — V2 winnings stay unredeemed (accept the approval prompt on polymarket.com)"
        ),
        Err(AppError::Auth(_)) => skip!("V2 auto-redeem", "skipped (no RPC)"),
        Err(e) => fail!("V2 auto-redeem", format!("{}", e)),
    }

    // ── Data directory ───────────────────────────────────────────────────────
    let db_path = persist::db_path();
    let data_dir = db_path.parent().unwrap_or(&db_path).to_path_buf();
    if data_dir.exists() {
        pass!("Data directory", data_dir.display().to_string());
    } else {
        skip!("Data directory", "will be created on first TUI run");
    }

    let failures = checks
        .iter()
        .filter(|c| matches!(c.kind, CheckKind::Fail))
        .count();

    if json {
        let arr: Vec<serde_json::Value> = checks
            .iter()
            .map(|c| {
                let (status, ok) = match c.kind {
                    CheckKind::Pass => ("pass", true),
                    CheckKind::Fail => ("fail", false),
                    CheckKind::Warn => ("warn", true),
                    CheckKind::Skip => ("skip", true),
                };
                serde_json::json!({
                    "name": c.label,
                    "status": status,
                    "ok": ok,
                    "detail": c.detail,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": failures == 0,
                "failures": failures,
                "checks": arr,
            }))
            .map_err(AppError::other)?
        );
    } else {
        use colored::Colorize;
        println!("\n  {}\n", "poly doctor".bold());
        for c in &checks {
            match c.kind {
                CheckKind::Pass => println!(
                    "  {}  {:<18} {}",
                    "✓".green().bold(),
                    c.label,
                    c.detail.dimmed()
                ),
                CheckKind::Fail => {
                    println!("  {}  {:<18} {}", "✗".red().bold(), c.label, c.detail.red())
                }
                CheckKind::Warn => println!(
                    "  {}  {:<18} {}",
                    "!".yellow().bold(),
                    c.label,
                    c.detail.yellow()
                ),
                CheckKind::Skip => println!(
                    "  {}  {:<18} {}",
                    "○".dimmed(),
                    c.label.dimmed(),
                    c.detail.dimmed()
                ),
            }
        }
        println!();
        if failures == 0 {
            println!("  {}  All checks passed.\n", "✓".green().bold());
        } else {
            println!(
                "  {}  {} check(s) failed. See messages above.\n",
                "✗".red().bold(),
                failures
            );
        }
    }

    if failures == 0 {
        Ok(())
    } else {
        Err("poly doctor: one or more checks failed".into())
    }
}

// ── Config file ───────────────────────────────────────────────────────────────

/// Nested `[auth]` section (new format).
#[derive(serde::Deserialize, Default)]
struct AuthConfig {
    private_key: Option<String>,
    api_key: Option<String>,
    api_secret: Option<String>,
    api_passphrase: Option<String>,
    funder_address: Option<String>,
    polygon_rpc_url: Option<String>,
}

#[derive(serde::Deserialize, Default)]
struct PolyConfig {
    // New nested format
    auth: Option<AuthConfig>,
    pub tui: Option<tui::TuiConfig>,

    // Legacy flat format (backward-compat with existing ~/.poly/config.toml)
    private_key: Option<String>,
    api_key: Option<String>,
    api_secret: Option<String>,
    api_passphrase: Option<String>,
    rpc_url: Option<String>,
    funder_address: Option<String>,
}

fn load_config() -> PolyConfig {
    config::config_read_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default()
}

/// Warn (like SSH does) when the config file containing secrets is readable by
/// other users. Only effective on Unix; a no-op on Windows.
fn warn_config_permissions() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Some(path) = config::config_read_path() {
            if let Ok(meta) = std::fs::metadata(&path) {
                let mode = meta.permissions().mode();
                // group or other readable/writable bits
                if mode & 0o077 != 0 {
                    display::print_warning(&format!(
                        "Config file {} has permissions {:o}, which are too open.\n\
                         \x20        It is recommended that your config file is NOT accessible by others.\n\
                         \x20        Run: chmod 600 {}",
                        path.display(),
                        mode & 0o777,
                        path.display(),
                    ));
                }
            }
        }
    }
}

// ── Logging ──────────────────────────────────────────────────────────────────

fn default_log_path() -> std::path::PathBuf {
    config::data_dir().join("poly.log")
}

fn init_logging(cli: &Cli) -> Option<tracing_appender::non_blocking::WorkerGuard> {
    let has_rust_log = config::rust_log_set();
    let log_file_flag = cli.log_file.as_ref();

    if log_file_flag.is_none() && !has_rust_log {
        return None;
    }

    let path = log_file_flag
        .and_then(|inner| inner.as_deref())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(default_log_path);

    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let file = match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) => {
            eprintln!("warning: could not open log file {}: {}", path.display(), e);
            return None;
        }
    };

    let (writer, guard) = tracing_appender::non_blocking(file);

    use tracing_subscriber::{fmt, EnvFilter};
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    fmt()
        .with_env_filter(filter)
        .with_writer(writer)
        .with_ansi(false)
        .with_target(true)
        .init();

    tracing::info!(log_path = %path.display(), "poly logging initialized");
    Some(guard)
}

// ── Client construction ───────────────────────────────────────────────────────

fn build_client() -> PolyClient {
    let cfg = load_config();

    // Priority: env var, then nested [auth], then legacy flat field.
    let env = config::env_credentials();
    let a = cfg.auth.as_ref();

    let private_key = env
        .private_key
        .or_else(|| a.and_then(|a| a.private_key.clone()))
        .or(cfg.private_key);
    let funder = env
        .funder_address
        .or_else(|| a.and_then(|a| a.funder_address.clone()))
        .or(cfg.funder_address);
    let rpc = env
        .rpc_url
        .or_else(|| a.and_then(|a| a.polygon_rpc_url.clone()))
        .or(cfg.rpc_url);

    let api_key = env
        .api_key
        .or_else(|| a.and_then(|a| a.api_key.clone()))
        .or(cfg.api_key);
    let api_secret = env
        .api_secret
        .or_else(|| a.and_then(|a| a.api_secret.clone()))
        .or(cfg.api_secret);
    let api_passphrase = env
        .api_passphrase
        .or_else(|| a.and_then(|a| a.api_passphrase.clone()))
        .or(cfg.api_passphrase);

    let auth = match (api_key, api_secret, api_passphrase) {
        (Some(k), Some(s), Some(p)) => Some(auth::ClobAuth::new(k, s, p)),
        _ => None,
    };

    PolyClient::new(private_key, funder, auth, rpc)
}

fn build_tui_config() -> tui::TuiConfig {
    load_config().tui.unwrap_or_default()
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn needs_auth(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::Buy { .. }
            | Command::Sell { .. }
            | Command::Orders
            | Command::Positions
            | Command::Rewards { .. }
            | Command::Cancel { .. }
            | Command::CancelAll
            | Command::CancelMarket { .. }
            | Command::Balance
            | Command::History { .. }
            | Command::Order { .. }
            | Command::Redeem { .. }
            | Command::Export { .. }
            | Command::DeriveKeys
    )
}

/// CLOB token IDs are large decimal integers (uint256, ~70+ digits). A purely
/// numeric identifier this long is unambiguous against hex condition IDs (which
/// contain hex letters or a 0x prefix and are 64/66 chars) and slugs (hyphens).
fn looks_like_token_id(id: &str) -> bool {
    id.len() >= 30 && id.chars().all(|c| c.is_ascii_digit())
}

fn parse_order_type(s: &str) -> client::Result<OrderType> {
    match s.to_uppercase().as_str() {
        "GTC" => Ok(OrderType::Gtc),
        "FOK" => Ok(OrderType::Fok),
        "IOC" => Ok(OrderType::Ioc),
        other => Err(format!("Unknown order type: {}. Use GTC, FOK, or IOC.", other).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        // Catches duplicate arg names, bad value parsers, conflicting flags, etc.
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_new_subcommands() {
        let cli = Cli::try_parse_from(["poly", "order", "0xabc"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Order { .. })));

        let cli = Cli::try_parse_from(["poly", "redeem", "0xdef"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Redeem { .. })));

        let cli =
            Cli::try_parse_from(["poly", "price-history", "12345", "--interval", "1w"]).unwrap();
        match cli.command {
            Some(Command::PriceHistory { interval, .. }) => assert_eq!(interval, "1w"),
            _ => panic!("expected PriceHistory"),
        }
    }

    #[test]
    fn parses_engine() {
        let action = |args: &[&str]| match Cli::try_parse_from(args).unwrap().command {
            Some(Command::Engine { action }) => action,
            _ => panic!("expected Engine"),
        };
        assert!(matches!(
            action(&["poly", "engine", "run"]),
            EngineCommand::Run { once: false }
        ));
        assert!(matches!(
            action(&["poly", "engine", "run", "--once"]),
            EngineCommand::Run { once: true }
        ));
        assert!(matches!(
            action(&["poly", "engine", "status"]),
            EngineCommand::Status
        ));
        assert!(matches!(
            action(&["poly", "engine", "report"]),
            EngineCommand::Report { id: None }
        ));
        assert!(matches!(
            action(&["poly", "engine", "report", "rabbit"]),
            EngineCommand::Report { id: Some(id) } if id == "rabbit"
        ));
        match action(&["poly", "engine", "mode", "rabbit", "off"]) {
            EngineCommand::Mode { id, mode } => {
                assert_eq!((id.as_str(), mode.as_str()), ("rabbit", "off"))
            }
            _ => panic!("expected Mode"),
        }
        // Live trading is not a mode the engine has.
        assert!(Cli::try_parse_from(["poly", "engine", "mode", "rabbit", "live"]).is_err());
        assert!(Cli::try_parse_from(["poly", "engine"]).is_err());
    }

    #[test]
    fn parses_collect() {
        let cli = Cli::try_parse_from(["poly", "collect"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Collect {
                once: false,
                interval_mins: None
            })
        ));

        let cli =
            Cli::try_parse_from(["poly", "collect", "--once", "--interval-mins", "30"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Collect {
                once: true,
                interval_mins: Some(30)
            })
        ));

        assert!(Cli::try_parse_from(["poly", "collect", "--interval-mins", "0"]).is_err());
    }

    #[test]
    fn parses_rewards_days() {
        let days = |args: &[&str]| match Cli::try_parse_from(args).unwrap().command {
            Some(Command::Rewards {
                first_date,
                second_date,
                date,
                once: _,
            }) => (date.or(first_date), second_date),
            _ => panic!("not rewards"),
        };
        let some = |d: &str| Some(d.to_string());
        assert_eq!(days(&["poly", "rewards"]), (None, None));
        assert_eq!(
            days(&["poly", "rewards", "2026-12-09", "2026-12-11"]),
            (some("2026-12-09"), some("2026-12-11"))
        );
        // The old flag still names the one day.
        assert_eq!(
            days(&["poly", "rewards", "--date", "2026-12-09"]),
            (some("2026-12-09"), None)
        );
        assert!(
            Cli::try_parse_from(["poly", "rewards", "--date", "2026-12-09", "2026-12-10"]).is_err()
        );
    }

    #[test]
    fn reward_days_run_inclusive_in_either_order() {
        let d = |s: &str| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        let want = ["2026-12-30", "2026-12-31", "2027-01-01"];
        assert_eq!(
            reward_days(d("2026-12-30"), Some(d("2027-01-01"))).unwrap(),
            want
        );
        assert_eq!(
            reward_days(d("2027-01-01"), Some(d("2026-12-30"))).unwrap(),
            want
        );
        assert_eq!(reward_days(d("2026-12-30"), None).unwrap(), ["2026-12-30"]);
        assert!(reward_days(d("2025-01-01"), Some(d("2026-12-31"))).is_err());
    }

    #[test]
    fn token_id_detection() {
        let token = "47942880964158617614279118228047750547985543191564455484169740327839925876869";
        assert!(looks_like_token_id(token));
        assert!(!looks_like_token_id(
            "0x1fad72fae204143ff1c3035e99e7c0f65ea8d5cd9bd1070987bd1a3316f772be"
        ));
        assert!(!looks_like_token_id("will-trump-win-2024"));
        assert!(!looks_like_token_id("12345"));
    }
}
