use alloy::primitives::{keccak256, Address, B256, U256};
use alloy::signers::local::PrivateKeySigner;
use alloy::signers::SignerSync;
use alloy::sol;
use chrono::{DateTime, NaiveDate, Utc};
use rand::Rng;
use reqwest::Client;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::Semaphore;

use crate::auth::ClobAuth;
use crate::error::AppError;
use crate::types::{
    Exchange, Fill, Market, MarketStatus, MatchMarket, Order, OrderBook, OrderFillStatus,
    OrderStatus, OrderType, Outcome, PlaceOrderParams, Position, PriceLevel, PricePoint,
    RewardEarning, RewardMarket, Side, Trade,
};

pub type Result<T> = std::result::Result<T, AppError>;

/// Which half of `PolyClient::replace_order` failed.
#[derive(Debug)]
pub enum ReplaceError {
    /// The old order was not cancelled; nothing was placed.
    Cancel(AppError),
    /// The old order is cancelled and the new one was not placed.
    Place(AppError),
}

fn net_err(e: reqwest::Error) -> AppError {
    AppError::from_reqwest(e)
}

async fn api_err(resp: reqwest::Response) -> AppError {
    let status = resp.status().as_u16();
    let url = resp.url().to_string();
    let body = resp.text().await.unwrap_or_default();
    tracing::error!(status, url = %url, body = %body, "API error");
    AppError::from_api_body(status, &body)
}

/// Execute a request with up to 3 retries on 429 (rate-limit) or 5xx (transient server error).
/// `build` is called fresh on every attempt since `RequestBuilder` is consumed by `.send()`.
/// Respects the `Retry-After` header when present; otherwise uses exponential backoff (1 s → 2 s → 4 s).
/// On exhaustion the final response is returned as-is so callers can still inspect the status.
async fn send_with_retry<F>(build: F) -> reqwest::Result<reqwest::Response>
where
    F: Fn() -> reqwest::RequestBuilder,
{
    const MAX_ATTEMPTS: u32 = 4;
    let mut delay = std::time::Duration::from_secs(1);
    for attempt in 0..MAX_ATTEMPTS {
        let resp = build().send().await?;
        let status = resp.status().as_u16();
        if (status == 429 || status >= 500) && attempt + 1 < MAX_ATTEMPTS {
            let wait = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .map(std::time::Duration::from_secs)
                .unwrap_or(delay);
            tracing::warn!(
                status,
                attempt = attempt + 1,
                wait_ms = wait.as_millis() as u64,
                "retrying request"
            );
            tokio::time::sleep(wait).await;
            delay = (delay * 2).min(std::time::Duration::from_secs(16));
            continue;
        }
        return Ok(resp);
    }
    unreachable!()
}

/// The CLOB paginates some endpoints as `{"data": [...], "next_cursor": "..."}`.
/// This normalises both a bare array and the wrapped form into a plain Vec.
fn extract_data_array(v: serde_json::Value) -> Vec<serde_json::Value> {
    match v {
        serde_json::Value::Array(arr) => arr,
        serde_json::Value::Object(ref obj) => obj
            .get("data")
            .and_then(|d| d.as_array())
            .cloned()
            .unwrap_or_default(),
        _ => vec![],
    }
}

/// An order's `created_at` as RFC 3339 text: the CLOB sends unix seconds.
fn created_at_text(v: Option<serde_json::Value>) -> String {
    match v {
        Some(serde_json::Value::Number(n)) => n
            .as_i64()
            .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
            .map(|t| t.to_rfc3339())
            .unwrap_or_default(),
        Some(serde_json::Value::String(s)) => s,
        _ => String::new(),
    }
}

const GAMMA_API: &str = "https://gamma-api.polymarket.com";
const CLOB_API: &str = "https://clob.polymarket.com";
const DATA_API: &str = "https://data-api.polymarket.com";
// V2 (post-2026-04-28) exchange addresses.
const CTF_EXCHANGE: &str = "0xE111180000d2663C0091e4f400237545B87B996B";
const NEG_RISK_CTF_EXCHANGE: &str = "0xe2222d279d744050d28e00520010520000310F59";
/// Polymarket Protocol V2 exchange: every `version: "v2"` market, neg-risk or not.
const EXCHANGE_V3: &str = "0xe3333700cA9d93003F00f0F71f8515005F6c00Aa";

/// EIP-712 inputs for a Polymarket order (CTF Exchange V2 or ExchangeV3 — same
/// struct, different domain). Amount fields are in
/// pUSD micro-units (6 decimals). `expiration` and `taker` are server-side body
/// fields and are intentionally NOT in this struct — V2 omits them from the
/// signed payload. Exposed for regression testing.
#[derive(Debug, Clone)]
pub struct OrderSigningInputs {
    pub salt: U256,
    pub maker: Address,
    pub signer: Address,
    pub token_id: U256,
    pub maker_amount: u64,
    pub taker_amount: u64,
    pub side_u8: u8,
    pub signature_type: u8,
    pub timestamp_ms: u64,
    pub metadata: [u8; 32],
    pub builder: [u8; 32],
    pub exchange: Exchange,
}

/// Compute the EIP-712 digest for a Polymarket CTF Exchange order.
///
/// Returns the 32-byte `keccak256(0x1901 || domainSeparator || structHash)`
/// that `LocalWallet::sign_hash` should be invoked on. Pure function — no
/// randomness, no I/O — so it is directly testable against golden vectors.
pub fn order_eip712_digest(i: &OrderSigningInputs) -> [u8; 32] {
    // V2 typehash — 11 fields, no taker/expiration/nonce/feeRateBps. Field
    // order matches `clob-client-v2/src/order-utils/model/ctfExchangeV2TypedData.ts`.
    let type_hash = keccak256(
        b"Order(uint256 salt,address maker,address signer,uint256 tokenId,uint256 makerAmount,uint256 takerAmount,uint8 side,uint8 signatureType,uint256 timestamp,bytes32 metadata,bytes32 builder)",
    );

    let domain_type_hash = keccak256(
        b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)",
    );
    let domain_name_hash = keccak256(b"Polymarket CTF Exchange");
    // ExchangeV3 keeps the CTF Exchange V2 order struct and name; only the
    // domain version and verifying contract differ.
    let (version, exchange_addr) = match i.exchange {
        Exchange::Ctf => (&b"2"[..], CTF_EXCHANGE),
        Exchange::NegRiskCtf => (&b"2"[..], NEG_RISK_CTF_EXCHANGE),
        Exchange::V3 => (&b"3"[..], EXCHANGE_V3),
    };
    let domain_version_hash = keccak256(version);
    let chain_id = U256::from(137u64);
    let verifying_contract: Address = exchange_addr.parse().expect("valid exchange address");

    let domain_separator = {
        let mut enc = Vec::with_capacity(5 * 32);
        enc.extend_from_slice(domain_type_hash.as_slice());
        enc.extend_from_slice(domain_name_hash.as_slice());
        enc.extend_from_slice(domain_version_hash.as_slice());
        enc.extend_from_slice(&chain_id.to_be_bytes::<32>());
        let mut v = [0u8; 32];
        v[12..].copy_from_slice(verifying_contract.as_slice());
        enc.extend_from_slice(&v);
        keccak256(&enc)
    };

    let struct_hash = {
        let mut enc = Vec::with_capacity(12 * 32);
        enc.extend_from_slice(type_hash.as_slice());
        enc.extend_from_slice(&i.salt.to_be_bytes::<32>());
        let mut v = [0u8; 32];
        v[12..].copy_from_slice(i.maker.as_slice());
        enc.extend_from_slice(&v);
        let mut v = [0u8; 32];
        v[12..].copy_from_slice(i.signer.as_slice());
        enc.extend_from_slice(&v);
        enc.extend_from_slice(&i.token_id.to_be_bytes::<32>());
        enc.extend_from_slice(&U256::from(i.maker_amount).to_be_bytes::<32>());
        enc.extend_from_slice(&U256::from(i.taker_amount).to_be_bytes::<32>());
        let mut v = [0u8; 32];
        v[31] = i.side_u8;
        enc.extend_from_slice(&v);
        let mut v = [0u8; 32];
        v[31] = i.signature_type;
        enc.extend_from_slice(&v);
        enc.extend_from_slice(&U256::from(i.timestamp_ms).to_be_bytes::<32>());
        enc.extend_from_slice(&i.metadata);
        enc.extend_from_slice(&i.builder);
        keccak256(&enc)
    };

    let mut msg = [0u8; 66];
    msg[0] = 0x19;
    msg[1] = 0x01;
    msg[2..34].copy_from_slice(domain_separator.as_slice());
    msg[34..66].copy_from_slice(struct_hash.as_slice());
    keccak256(msg).0
}

/// Encode an EIP-712 signature as `0x` + 65-byte hex (`r || s || v`) with the
/// legacy `v ∈ {27, 28}` recovery convention the Polymarket CLOB expects. This
/// reproduces byte-for-byte what ethers' `Signature` Display produced before
/// the alloy migration, so signed orders stay wire-compatible.
pub fn eip712_sig_hex(sig: &alloy::primitives::Signature) -> String {
    let mut out = [0u8; 65];
    out[..32].copy_from_slice(&sig.r().to_be_bytes::<32>());
    out[32..64].copy_from_slice(&sig.s().to_be_bytes::<32>());
    out[64] = 27 + sig.v() as u8;
    format!("0x{}", hex::encode(out))
}
// V2 collateral: pUSD (Polymarket USD), 6 decimals, ERC-20 on Polygon. Backed
// 1:1 by USDC via the Collateral Onramp. Replaces USDC.e at the V2 cutover.
const COLLATERAL_ADDRESS: &str = "0xC011a7E12a19f7B1f670d46F03B03f3342E82DFB";
/// Gnosis ConditionalTokens contract — holds ERC-1155 outcome tokens and handles redemption.
const CTF_ADDRESS: &str = "0x4D97DCd97eC945f40cF65F87097ACe5EA0476045";
/// Protocol V2 ERC-1155 ledger: V2 positions, and the operator approval
/// ExchangeV3 needs to sell them.
const POSITION_MANAGER: &str = "0x006F54F7f9A22e0000CC2AB60031000000ae9fEF";
/// Redeems approved holders' resolved Protocol V2 positions for them.
const AUTO_REDEEMER: &str = "0xa1200000d0002264C9a1698e001292D00E1b00af";

sol! {
    #[sol(rpc)]
    contract ERC20 {
        function balanceOf(address account) external view returns (uint256);
        function allowance(address owner, address spender) external view returns (uint256);
    }
}

sol! {
    #[sol(rpc)]
    contract ERC1155 {
        function isApprovedForAll(address account, address operator) external view returns (bool);
    }
}

sol! {
    #[sol(rpc)]
    contract ConditionalTokens {
        function redeemPositions(address collateralToken, bytes32 parentCollectionId, bytes32 conditionId, uint256[] indexSets) external;
    }
}

// ── Raw Gamma API types ───────────────────────────────────────────────────────

#[derive(Deserialize)]
struct GammaMarket {
    #[serde(rename = "conditionId", default)]
    condition_id: String,
    #[serde(default)]
    question: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(rename = "marketSlug", default)]
    market_slug: String,
    #[serde(default)]
    slug: String,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    closed: bool,
    #[serde(rename = "endDate", default)]
    end_date: Option<String>,
    #[serde(default)]
    volume: Option<serde_json::Value>,
    #[serde(default)]
    liquidity: Option<serde_json::Value>,
    #[serde(default)]
    outcomes: Option<String>,
    #[serde(rename = "outcomePrices", default)]
    outcome_prices: Option<String>,
    #[serde(rename = "clobTokenIds", default)]
    clob_token_ids: Option<String>,
    /// Protocol V2 outcome ids, a plain array (not JSON text). The trading id
    /// for a `version: "v2"` market even when `clobTokenIds` is also sent.
    #[serde(rename = "positionIds", default)]
    position_ids: Option<Vec<String>>,
    #[serde(rename = "groupItemTitle", default)]
    group_item_title: Option<String>,
    #[serde(rename = "groupSlug", default)]
    group_slug: String,
    /// Parent event(s). Present on `/markets` rows; a market nested in an
    /// `/events` response has none.
    #[serde(default)]
    events: Option<Vec<GammaEventRef>>,
    #[serde(rename = "category", default)]
    category: Option<String>,
    #[serde(default)]
    tags: Option<Vec<TagEntry>>,
    #[serde(rename = "negRisk", default)]
    neg_risk: bool,
    // Top of book and 24h stats for the first outcome. Kept as raw values:
    // Gamma mixes numbers and numeric strings across fields.
    #[serde(rename = "bestBid", default)]
    best_bid: Option<serde_json::Value>,
    #[serde(rename = "bestAsk", default)]
    best_ask: Option<serde_json::Value>,
    #[serde(rename = "oneDayPriceChange", default)]
    one_day_price_change: Option<serde_json::Value>,
    #[serde(rename = "volume24hr", default)]
    volume_24hr: Option<serde_json::Value>,
    /// Polymarket protocol: `"v1"` (CTF markets, CTF Exchange V2) or `"v2"`
    /// (Protocol V2: `positionIds`, ExchangeV3, Router redemption).
    #[serde(default)]
    version: Option<String>,
}

/// Whether a Gamma market `version` is Protocol V2. Absent means v1.
fn is_protocol_v2(version: Option<&str>) -> bool {
    version == Some("v2")
}

#[derive(Deserialize)]
struct TagEntry {
    #[serde(default)]
    label: String,
}

/// The parent event as embedded in a `/markets` row.
#[derive(Deserialize)]
struct GammaEventRef {
    /// A numeric string today; kept raw in case Gamma sends a number.
    #[serde(default)]
    id: Option<serde_json::Value>,
    #[serde(default)]
    slug: String,
    #[serde(default)]
    title: String,
}

impl GammaEventRef {
    fn id(&self) -> String {
        match &self.id {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Number(n)) => n.to_string(),
            _ => String::new(),
        }
    }
}

#[derive(Deserialize)]
struct GammaEvent {
    #[serde(flatten)]
    event: GammaEventRef,
    #[serde(default)]
    markets: Vec<GammaMarket>,
}

/// One page of Gamma's `/markets/keyset` listing.
#[derive(Deserialize)]
struct GammaKeysetPage<T> {
    markets: Vec<T>,
    /// Passed back as `after_cursor` to get the next page; Gamma omits it on
    /// the last one.
    #[serde(default)]
    next_cursor: Option<String>,
}

/// Raw shape of a closed/resolved market from the Gamma API.
/// The Gamma API does not expose a `resolution` string directly; the resolved
/// outcome is instead indicated by the `outcomePrices` array: the winning
/// outcome settles to a price of "1" while losers settle to "0".
#[derive(Deserialize)]
struct GammaClosedMarket {
    #[serde(rename = "conditionId", default)]
    condition_id: String,
    #[serde(default)]
    question: String,
    #[serde(rename = "marketSlug", default)]
    market_slug: String,
    #[serde(default)]
    slug: String,
    #[serde(rename = "endDate", default)]
    end_date: Option<String>,
    /// Resolution-rule prose — used to recover the airport ICAO for weather
    /// markets so we can override Polymarket's noon-UTC placeholder `end_date`
    /// with the actual local end-of-day expiry.
    #[serde(default)]
    description: Option<String>,
    /// JSON-encoded outcome names, e.g. `"[\"Yes\", \"No\"]"`.
    #[serde(default)]
    outcomes: Option<String>,
    /// JSON-encoded settlement prices, e.g. `"[\"0\", \"1\"]"`.
    /// Winning outcome has price ≈ 1.0; use `derive_resolution` to extract it.
    #[serde(rename = "outcomePrices", default)]
    outcome_prices: Option<String>,
    /// Last traded YES-outcome price before the market closed.
    #[serde(rename = "lastTradePrice", default)]
    last_trade_price: Option<f64>,
    /// JSON-encoded CLOB token IDs, e.g. `"[\"<yes_id>\", \"<no_id>\"]"`.
    /// The first element is the Yes token used for price history lookups.
    #[serde(rename = "clobTokenIds", default)]
    clob_token_ids: Option<String>,
    /// Polymarket recurring-series slug. Empty for one-off markets.
    #[serde(rename = "groupSlug", default)]
    group_slug: String,
}

/// A confirmed market resolution as returned by the Gamma API.
#[derive(Debug, Clone)]
pub struct MarketResolution {
    pub condition_id: String,
    pub question: String,
    pub slug: String,
    pub end_date: Option<String>,
    /// The winning outcome name, e.g. "Yes", "No", "Donald Trump".
    pub resolution: String,
    /// Last traded YES-outcome price before the market closed.
    pub last_trade_price: Option<f64>,
    /// CLOB Yes-token ID (first element of `clobTokenIds`).
    pub clob_token_id: Option<String>,
    /// Polymarket recurring-series slug. Empty for one-off markets.
    pub group_slug: String,
}

// ── Raw CLOB order book types ─────────────────────────────────────────────────

#[derive(Deserialize)]
struct BookEntry {
    price: String,
    size: String,
}

#[derive(Deserialize)]
struct BookResponse {
    #[serde(default)]
    bids: Vec<BookEntry>,
    #[serde(default)]
    asks: Vec<BookEntry>,
}

// ── PolyClient ────────────────────────────────────────────────────────────────

/// Maximum number of API requests the client will have in-flight at once.
/// This prevents the TUI's parallel refresh tasks from overwhelming the
/// Polymarket API and triggering 429 rate-limit responses.
const MAX_CONCURRENT_REQUESTS: usize = 8;

#[derive(Clone)]
pub struct PolyClient {
    http: Client,
    wallet: Option<PrivateKeySigner>,
    funder_address: Option<Address>,
    pub auth: Option<ClobAuth>,
    /// Polygon RPC endpoint (`POLYGON_RPC_URL`). Providers are built on demand
    /// from this in the few methods that touch the chain, avoiding alloy's
    /// verbose concrete provider type in the struct.
    rpc_url: Option<String>,
    gamma_url: String,
    clob_url: String,
    data_url: String,
    /// Semaphore that limits concurrent HTTP requests to the Polymarket APIs.
    api_semaphore: Arc<Semaphore>,
}

impl PolyClient {
    pub fn new(
        private_key: Option<String>,
        funder_address_str: Option<String>,
        auth: Option<ClobAuth>,
        rpc_url: Option<String>,
    ) -> Self {
        let wallet = private_key.and_then(|k| k.parse::<PrivateKeySigner>().ok());
        let funder_address = funder_address_str.and_then(|a| a.parse::<Address>().ok());
        let http = Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("HTTP client");
        Self {
            http,
            wallet,
            funder_address,
            auth,
            rpc_url,
            gamma_url: GAMMA_API.to_string(),
            clob_url: crate::config::clob_url_override().unwrap_or_else(|| CLOB_API.to_string()),
            data_url: DATA_API.to_string(),
            api_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS)),
        }
    }

    /// Constructor for tests — overrides base URLs so mock servers can intercept calls.
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn new_test(gamma_url: &str, clob_url: &str, data_url: &str) -> Self {
        Self {
            http: Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("HTTP client"),
            wallet: None,
            funder_address: None,
            auth: None,
            rpc_url: None,
            gamma_url: gamma_url.to_string(),
            clob_url: clob_url.to_string(),
            data_url: data_url.to_string(),
            api_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS)),
        }
    }

    /// Constructor for tests that exercise authenticated endpoints (order
    /// placement) — like [`new_test`](Self::new_test) but with a wallet and
    /// CLOB credentials so `require_auth` succeeds.
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn new_test_with_auth(
        gamma_url: &str,
        clob_url: &str,
        data_url: &str,
        private_key: &str,
        auth: ClobAuth,
    ) -> Self {
        let mut c = Self::new_test(gamma_url, clob_url, data_url);
        c.wallet = private_key.parse::<PrivateKeySigner>().ok();
        c.auth = Some(auth);
        c
    }

    /// For tests: reads the chain through `url`.
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn with_rpc(mut self, url: &str) -> Self {
        self.rpc_url = Some(url.to_string());
        self
    }

    /// Send an HTTP request with retry logic, respecting the concurrency limit.
    /// Acquires a semaphore permit before sending so that at most
    /// [`MAX_CONCURRENT_REQUESTS`] requests are in-flight at any time.
    async fn throttled_send<F>(&self, build: F) -> reqwest::Result<reqwest::Response>
    where
        F: Fn() -> reqwest::RequestBuilder,
    {
        // The semaphore is never closed; if acquisition ever fails anyway,
        // degrade to an unthrottled send rather than panicking mid-session.
        let _permit = self.api_semaphore.acquire().await.ok();
        send_with_retry(build).await
    }

    /// Send a single request respecting the concurrency limit but with NO
    /// automatic retry. Use this for non-idempotent writes (order placement)
    /// where a blind retry of a 429/5xx could double-submit if the first
    /// attempt actually landed server-side.
    async fn throttled_send_once<F>(&self, build: F) -> reqwest::Result<reqwest::Response>
    where
        F: Fn() -> reqwest::RequestBuilder,
    {
        // See `throttled_send`: never panic on a failed acquire.
        let _permit = self.api_semaphore.acquire().await.ok();
        build().send().await
    }

    /// GET `url` through the rate limiter and deserialize the JSON body.
    /// Transport failures map to `Network`; non-2xx responses to `Api`.
    async fn api_get<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T> {
        let resp = self
            .throttled_send(|| self.http.get(url))
            .await
            .map_err(net_err)?;
        if !resp.status().is_success() {
            return Err(api_err(resp).await);
        }
        Ok(resp.json().await?)
    }

    /// GET `url` and drop the answer. For `[engine] ping_url`, whose service
    /// only waits for the request.
    pub async fn ping(&self, url: &str) -> reqwest::Result<()> {
        self.http
            .get(url)
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    // ── Market search / discovery ─────────────────────────────────────────────

    /// Search Polymarket markets by keyword.
    ///
    /// The Gamma API's `search` parameter matches across all metadata (tags,
    /// descriptions, group titles) and returns results sorted by volume, so
    /// unrelated high-volume markets can appear. We fetch a larger batch from
    /// the API and then filter client-side to those whose question or slug
    /// contains the query term (case-insensitive), returning the top `limit`.
    pub async fn search_markets(
        &self,
        query: &str,
        active_only: bool,
        limit: usize,
    ) -> Result<Vec<Market>> {
        let active_param = if active_only {
            "&active=true&closed=false"
        } else {
            ""
        };
        // Fetch a generous over-fetch so client-side filtering has enough to work with
        let fetch_limit = (limit * 8).max(100);
        let url = format!(
            "{}/markets?search={}&limit={}{}",
            self.gamma_url,
            urlencoded(query),
            fetch_limit,
            active_param
        );

        let raw: Vec<GammaMarket> = self.api_get(&url).await?;
        let q_lower = query.to_lowercase();

        let mut markets = Vec::new();
        for gm in raw {
            // Filter: question or slug must contain the search term
            let q_match = gm.question.to_lowercase().contains(&q_lower);
            let s_match = gm.market_slug.to_lowercase().contains(&q_lower);
            let g_match = gm
                .group_item_title
                .as_deref()
                .map(|g| g.to_lowercase().contains(&q_lower))
                .unwrap_or(false);

            if !q_match && !s_match && !g_match {
                continue;
            }

            if let Some(m) = self.gamma_to_market(gm, false).await {
                markets.push(m);
                if markets.len() >= limit {
                    break;
                }
            }
        }
        Ok(markets)
    }

    /// Fetch top markets by volume (active only).
    ///
    /// Over-fetches from the Gamma API (which returns by volume desc by default)
    /// and drops any markets that fail to deserialise, returning up to `limit` results.
    pub async fn get_top_markets(
        &self,
        limit: usize,
        category: Option<&str>,
    ) -> Result<Vec<Market>> {
        // Over-fetch so category filtering still yields `limit` results.
        let fetch_limit = if category.is_some() {
            (limit * 4).max(100)
        } else {
            limit
        };
        let url = format!(
            "{}/markets?active=true&closed=false&order=volume&ascending=false&limit={}",
            self.gamma_url, fetch_limit
        );

        let raw: Vec<GammaMarket> = self.api_get(&url).await?;
        let cat_lower = category.map(|c| c.to_lowercase());

        let mut markets = Vec::new();
        for gm in raw {
            if let Some(ref cat) = cat_lower {
                let gm_cat = gm.category.as_deref().unwrap_or("").to_lowercase();
                if !gm_cat.contains(cat.as_str()) {
                    continue;
                }
            }
            if let Some(m) = self.gamma_to_market(gm, false).await {
                markets.push(m);
                if markets.len() >= limit {
                    break;
                }
            }
        }
        Ok(markets)
    }

    /// Fetch one page of Gamma's keyset listing: `filter` is the query without
    /// paging, `cursor` the previous page's `next_cursor` (`None` for the
    /// first page). `/markets?offset=` answers 422 past offset 2000, and both
    /// endpoints cap `limit` at 100.
    async fn get_keyset_page<T: serde::de::DeserializeOwned>(
        &self,
        filter: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<GammaKeysetPage<T>> {
        let mut url = format!(
            "{}/markets/keyset?{}&limit={}",
            self.gamma_url, filter, limit
        );
        if let Some(cursor) = cursor {
            url.push_str("&after_cursor=");
            url.push_str(&urlencoded(cursor));
        }
        self.api_get(&url).await
    }

    /// Fetch one page of open markets sorted by 24h volume descending, and the
    /// cursor for the page after it (`None` on the last page). Shared by the
    /// TUI list and the snapshot pass.
    pub async fn get_markets_page(
        &self,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<Market>, Option<String>)> {
        // NOTE: Gamma's `order=volume` is broken — it string-sorts the volume
        // field rather than numeric-sorts, so a $93 market lands on page 1 while
        // a $43K market gets buried thousands of rows down. `order=volume24hr`
        // sorts correctly and is a better signal anyway (recent activity >
        // lifetime cumulative for trader discovery).
        let page: GammaKeysetPage<GammaMarket> = self
            .get_keyset_page(
                "closed=false&order=volume24hr&ascending=false",
                cursor,
                limit,
            )
            .await?;
        let mut markets = Vec::new();
        for gm in page.markets {
            if let Some(m) = self.gamma_to_market(gm, false).await {
                markets.push(m);
            }
        }
        Ok((markets, page.next_cursor))
    }

    /// Fetch one page of closed markets ordered by actual resolution time
    /// (`closedTime`) descending, keeping only those that carry an explicit
    /// `resolution` value (confirmed by Polymarket).
    ///
    /// Ordering by `closedTime` (when the market actually resolved) rather than
    /// `endDate` is deliberate: many closed markets carry placeholder *future*
    /// end dates (e.g. "FDV one day after launch" → 2028-01-01), so an
    /// `endDate`-descending sort buries genuinely-recent resolutions — notably
    /// daily weather markets — far beyond the 10k rows the snapshot pass reads.
    pub async fn get_resolved_markets_page(
        &self,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<MarketResolution>, Option<String>)> {
        let page: GammaKeysetPage<GammaClosedMarket> = self
            .get_keyset_page(
                "closed=true&order=closedTime&ascending=false",
                cursor,
                limit,
            )
            .await?;
        let resolved = page
            .markets
            .into_iter()
            .filter_map(|m| {
                let resolution =
                    derive_resolution(m.outcomes.as_deref(), m.outcome_prices.as_deref())?;
                let slug = if m.slug.is_empty() {
                    m.market_slug
                } else {
                    m.slug
                };
                let clob_token_id = parse_yes_token_id(m.clob_token_ids.as_deref());
                let end_date = crate::weather::weather_end_date_override(
                    &m.question,
                    &slug,
                    m.description.as_deref(),
                )
                .or(m.end_date);
                Some(MarketResolution {
                    condition_id: m.condition_id,
                    question: m.question,
                    slug,
                    end_date,
                    resolution,
                    last_trade_price: m.last_trade_price,
                    clob_token_id,
                    group_slug: m.group_slug,
                })
            })
            .collect();
        Ok((resolved, page.next_cursor))
    }

    /// Fetch a single market by condition ID and return its resolution if confirmed.
    /// Returns `Ok(None)` when the market exists but has no resolution yet.
    pub async fn get_market_resolution(
        &self,
        condition_id: &str,
    ) -> Result<Option<MarketResolution>> {
        // Only closed markets carry a resolution, and Gamma hides closed
        // markets unless `closed=true` is passed.
        let m: GammaClosedMarket = match self.gamma_market_by_condition(condition_id, true).await? {
            Some(m) => m,
            None => return Ok(None),
        };
        let resolution = match derive_resolution(m.outcomes.as_deref(), m.outcome_prices.as_deref())
        {
            Some(r) => r,
            None => return Ok(None),
        };
        let slug = if m.slug.is_empty() {
            m.market_slug
        } else {
            m.slug
        };
        let clob_token_id = parse_yes_token_id(m.clob_token_ids.as_deref());
        let end_date =
            crate::weather::weather_end_date_override(&m.question, &slug, m.description.as_deref())
                .or(m.end_date);
        Ok(Some(MarketResolution {
            condition_id: m.condition_id,
            question: m.question,
            slug,
            end_date,
            resolution,
            last_trade_price: m.last_trade_price,
            clob_token_id,
            group_slug: m.group_slug,
        }))
    }

    /// The taker fee rate of a market: the `rate` in
    /// `fee = shares × rate × price × (1 − price)`, read from Gamma's
    /// `feeSchedule`. `Ok(Some(0.0))` for a fee-free market, `Ok(None)` when
    /// the market is not found among the open ones. (The CLOB's `base_fee`
    /// is not this rate.)
    pub async fn get_taker_fee_rate(&self, condition_id: &str) -> Result<Option<f64>> {
        Ok(self
            .gamma_market_by_condition::<GammaFees>(condition_id, false)
            .await?
            .map(|m| m.taker_rate()))
    }

    /// What the wallet earned in liquidity rewards on `date` (`YYYY-MM-DD`,
    /// UTC), market by market, most first. Markets it earned nothing in are
    /// left out. The rows carry no question: see [`Self::get_questions`].
    ///
    /// The endpoint lists only the markets the wallet earned in — one page
    /// for a small book, where `/rewards/user/markets` lists all of the
    /// several thousand reward markets.
    pub async fn get_reward_earnings(&self, date: &str) -> Result<Vec<RewardEarning>> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            data: Vec<Row>,
            #[serde(default)]
            next_cursor: Option<String>,
        }
        /// One market's earnings in one asset.
        #[derive(Deserialize)]
        struct Row {
            #[serde(default)]
            condition_id: String,
            #[serde(default)]
            earnings: f64,
        }

        let (auth, wallet) = self.require_auth()?;
        let signer = wallet.address();
        let signer_str = format!("{signer:#x}");
        let path = "/rewards/user";
        // As for orders: 1 when a proxy wallet holds the funds.
        let signature_type =
            u8::from(self.funder_address.is_some() && self.funder_address != Some(signer));
        let mut earned: Vec<RewardEarning> = Vec::new();
        let mut cursor: Option<String> = None;
        // Far above the pages a real list needs; see `get_reward_markets`.
        for _ in 0..200 {
            let mut params = vec![
                ("date", date.to_string()),
                ("signature_type", signature_type.to_string()),
            ];
            if let Some(c) = &cursor {
                params.push(("next_cursor", c.clone()));
            }
            let url = reqwest::Url::parse_with_params(&format!("{}{path}", self.clob_url), &params)
                .map_err(AppError::other)?;
            let headers = auth.headers("GET", path, None, &signer_str)?;
            let resp = self
                .throttled_send(|| self.http.get(url.clone()).headers(headers.clone()))
                .await
                .map_err(net_err)?;
            if !resp.status().is_success() {
                return Err(api_err(resp).await);
            }
            let page: Page = resp.json().await?;
            let rows = page.data.len();
            for row in page.data.into_iter().filter(|r| r.earnings > 0.0) {
                match earned
                    .iter_mut()
                    .find(|e| e.condition_id == row.condition_id)
                {
                    Some(e) => e.usd += row.earnings,
                    None => earned.push(RewardEarning {
                        condition_id: row.condition_id,
                        question: String::new(),
                        usd: row.earnings,
                    }),
                }
            }
            cursor = page.next_cursor.filter(|c| !c.is_empty() && c != "LTE=");
            if rows == 0 || cursor.is_none() {
                break;
            }
        }
        earned.sort_by(|a, b| b.usd.total_cmp(&a.usd));
        Ok(earned)
    }

    /// The wallet's share of each reward market's pool right now, in percent,
    /// by condition id, as the exchange computes it from its live orders.
    pub async fn get_reward_percentages(&self) -> Result<std::collections::HashMap<String, f64>> {
        let (auth, wallet) = self.require_auth()?;
        let signer = wallet.address();
        let path = "/rewards/user/percentages";
        let signature_type =
            u8::from(self.funder_address.is_some() && self.funder_address != Some(signer));
        let url = reqwest::Url::parse_with_params(
            &format!("{}{path}", self.clob_url),
            &[("signature_type", signature_type.to_string())],
        )
        .map_err(AppError::other)?;
        let headers = auth.headers("GET", path, None, &format!("{signer:#x}"))?;
        let resp = self
            .throttled_send(|| self.http.get(url.clone()).headers(headers.clone()))
            .await
            .map_err(net_err)?;
        if !resp.status().is_success() {
            return Err(api_err(resp).await);
        }
        Ok(resp.json().await?)
    }

    /// The question of each of `condition_ids`, open or closed, in one Gamma
    /// request for each (two when some are closed). Ids Gamma doesn't know
    /// are left out.
    pub async fn get_questions(
        &self,
        condition_ids: &[String],
    ) -> Result<std::collections::HashMap<String, String>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Row {
            #[serde(default)]
            condition_id: String,
            #[serde(default)]
            question: String,
        }
        let mut questions = std::collections::HashMap::new();
        for closed in [false, true] {
            let missing: Vec<&String> = condition_ids
                .iter()
                .filter(|c| !questions.contains_key(*c))
                .collect();
            if missing.is_empty() {
                break;
            }
            let mut params: Vec<(&str, String)> = missing
                .iter()
                .map(|c| ("condition_ids", (*c).clone()))
                .collect();
            params.push(("closed", closed.to_string()));
            params.push(("limit", missing.len().to_string()));
            let url =
                reqwest::Url::parse_with_params(&format!("{}/markets", self.gamma_url), &params)
                    .map_err(AppError::other)?;
            let rows: Vec<Row> = self.api_get(url.as_str()).await?;
            questions.extend(rows.into_iter().map(|r| (r.condition_id, r.question)));
        }
        Ok(questions)
    }

    /// The liquidity-reward pool of one market, in USD per day: 0 when it has
    /// none. One small request, where the whole list is dozens of pages.
    pub async fn get_reward_rate(&self, condition_id: &str) -> Result<f64> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            data: Vec<Row>,
        }
        #[derive(Deserialize)]
        struct Row {
            #[serde(default)]
            rewards_config: Vec<Config>,
        }
        #[derive(Deserialize)]
        struct Config {
            #[serde(default)]
            rate_per_day: f64,
        }
        let url = format!(
            "{}/rewards/markets/{}",
            self.clob_url,
            urlencoded(condition_id)
        );
        let page: Page = self.api_get(&url).await?;
        Ok(page
            .data
            .iter()
            .flat_map(|m| &m.rewards_config)
            .map(|c| c.rate_per_day)
            .sum())
    }

    /// The match-result markets of every open game under a Gamma tag (a
    /// league's, say): each team to win and the draw, with the game's start.
    pub async fn get_match_markets(&self, tag_id: &str) -> Result<Vec<MatchMarket>> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            events: Vec<Event>,
            #[serde(default)]
            next_cursor: Option<String>,
        }
        #[derive(Deserialize)]
        struct Event {
            #[serde(default)]
            slug: String,
            #[serde(default)]
            title: String,
            #[serde(default)]
            markets: Vec<Raw>,
        }
        #[derive(Deserialize)]
        struct Raw {
            #[serde(rename = "conditionId", default)]
            condition_id: String,
            #[serde(default)]
            question: String,
            #[serde(rename = "clobTokenIds", default)]
            clob_token_ids: Option<String>,
            #[serde(rename = "gameStartTime", default)]
            game_start_time: Option<String>,
            #[serde(rename = "sportsMarketType", default)]
            sports_market_type: Option<String>,
            #[serde(rename = "bestAsk", default)]
            best_ask: Option<serde_json::Value>,
        }

        let mut markets = Vec::new();
        let mut cursor: Option<String> = None;
        // A league has a few pages of open events; a cursor that never ends
        // must not loop forever.
        for _ in 0..40 {
            // Pages above 50 events are served compressed only.
            let mut params = vec![
                ("closed", "false".to_string()),
                ("tag_id", tag_id.to_string()),
                ("limit", "50".to_string()),
            ];
            if let Some(c) = &cursor {
                params.push(("after_cursor", c.clone()));
            }
            let url = reqwest::Url::parse_with_params(
                &format!("{}/events/keyset", self.gamma_url),
                &params,
            )
            .map_err(AppError::other)?;
            let page: Page = self.api_get(url.as_str()).await?;
            let empty = page.events.is_empty();
            for event in page.events {
                for m in event.markets {
                    if m.sports_market_type.as_deref() != Some("moneyline") {
                        continue;
                    }
                    // "2026-11-28 14:30:00+00"
                    let kickoff = m.game_start_time.as_deref().and_then(|t| {
                        chrono::DateTime::parse_from_str(t, "%Y-%m-%d %H:%M:%S%#z").ok()
                    });
                    let token = parse_yes_token_id(m.clob_token_ids.as_deref());
                    if let (Some(kickoff), Some(token_id)) = (kickoff, token) {
                        markets.push(MatchMarket {
                            condition_id: m.condition_id,
                            question: m.question,
                            event_slug: event.slug.clone(),
                            token_id,
                            kickoff: kickoff.timestamp(),
                            game: event.title.clone(),
                            ask: parse_value_f64(&m.best_ask).filter(|a| *a > 0.0),
                        });
                    }
                }
            }
            cursor = page.next_cursor.filter(|c| !c.is_empty());
            if cursor.is_none() || empty {
                break;
            }
        }
        Ok(markets)
    }

    /// Every market with an active liquidity-reward pool, largest pool first.
    ///
    /// The list is sorted by daily rate and has far more rows without a pool
    /// than with one, so paging stops at the first page that has none.
    pub async fn get_reward_markets(&self) -> Result<Vec<RewardMarket>> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            data: Vec<Raw>,
            #[serde(default)]
            next_cursor: Option<String>,
        }
        #[derive(Deserialize)]
        struct Raw {
            #[serde(default)]
            condition_id: String,
            #[serde(default)]
            question: String,
            #[serde(default)]
            event_slug: String,
            #[serde(default)]
            end_date: Option<String>,
            #[serde(default)]
            rewards_min_size: f64,
            /// In cents.
            #[serde(default)]
            rewards_max_spread: f64,
            #[serde(default)]
            rewards_config: Vec<RawConfig>,
            #[serde(default)]
            tokens: Vec<RawToken>,
        }
        #[derive(Deserialize)]
        struct RawConfig {
            #[serde(default)]
            rate_per_day: f64,
        }
        #[derive(Deserialize)]
        struct RawToken {
            #[serde(default)]
            token_id: String,
            #[serde(default)]
            outcome: String,
        }

        let mut markets = Vec::new();
        let mut cursor: Option<String> = None;
        // Far above the pages a real list needs; a cursor that never ends
        // must not loop forever.
        for _ in 0..200 {
            let mut params = vec![
                ("order_by", "rate_per_day".to_string()),
                ("position", "DESC".to_string()),
                ("page_size", "500".to_string()),
            ];
            if let Some(c) = &cursor {
                params.push(("next_cursor", c.clone()));
            }
            let url = reqwest::Url::parse_with_params(
                &format!("{}/rewards/markets/multi", self.clob_url),
                &params,
            )
            .map_err(AppError::other)?;
            let page: Page = self.api_get(url.as_str()).await?;
            let before = markets.len();
            for m in page.data {
                let rate: f64 = m.rewards_config.iter().map(|c| c.rate_per_day).sum();
                if rate <= 0.0 {
                    continue;
                }
                markets.push(RewardMarket {
                    condition_id: m.condition_id,
                    question: m.question,
                    event_slug: m.event_slug,
                    // "2026-12-10 04:59:00+00" → RFC 3339.
                    end_date: m.end_date.map(|d| {
                        let d = d.replacen(' ', "T", 1);
                        match d.strip_suffix("+00") {
                            Some(utc) => format!("{utc}+00:00"),
                            None => d,
                        }
                    }),
                    min_size: m.rewards_min_size,
                    max_spread: m.rewards_max_spread / 100.0,
                    rate_per_day: rate,
                    tokens: m
                        .tokens
                        .into_iter()
                        .map(|t| (t.token_id, t.outcome))
                        .collect(),
                });
            }
            cursor = page.next_cursor.filter(|c| !c.is_empty() && c != "LTE=");
            if markets.len() == before || cursor.is_none() {
                break;
            }
        }
        Ok(markets)
    }

    /// When market `condition_id` itself ends (Gamma `endDate`, RFC 3339),
    /// its tag labels, and when it opened for orders. The CLOB's reward list
    /// gives its event's end, which can be months later. `None` for a market
    /// Gamma doesn't list as open.
    pub async fn get_market_end(
        &self,
        condition_id: &str,
    ) -> Result<Option<(Option<String>, Vec<String>, Option<DateTime<Utc>>)>> {
        #[derive(Deserialize)]
        struct Tag {
            #[serde(default)]
            label: String,
        }
        #[derive(Deserialize)]
        struct End {
            #[serde(rename = "endDate", default)]
            end_date: Option<String>,
            #[serde(default)]
            tags: Vec<Tag>,
            #[serde(rename = "acceptingOrdersTimestamp", default)]
            opened: Option<String>,
        }
        let url = format!(
            "{}/markets?condition_ids={}&closed=false&limit=1&include_tag=true",
            self.gamma_url,
            urlencoded(condition_id)
        );
        let markets: Vec<End> = self.api_get(&url).await?;
        Ok(markets.into_iter().next().map(|m| {
            let tags = m.tags.into_iter().map(|t| t.label).collect();
            let opened = m.opened.and_then(|at| at.parse().ok());
            (m.end_date, tags, opened)
        }))
    }

    /// Fetch a single market by its condition ID (hex string), open or closed.
    pub async fn get_market_by_id(&self, condition_id: &str) -> Result<Option<Market>> {
        let gm: GammaMarket = match self.gamma_market_by_condition(condition_id, false).await? {
            Some(gm) => gm,
            None => match self.gamma_market_by_condition(condition_id, true).await? {
                Some(gm) => gm,
                None => return Ok(None),
            },
        };
        Ok(self.gamma_to_market(gm, true).await)
    }

    /// Look up one Gamma market by condition ID. `GET /markets/{id}` only
    /// accepts Gamma's numeric id (a condition ID is rejected with "id is
    /// invalid"), so this filters the list endpoint instead. Gamma's `closed`
    /// filter defaults to `false`, so a closed market is only found with
    /// `closed = true`.
    async fn gamma_market_by_condition<T: serde::de::DeserializeOwned>(
        &self,
        condition_id: &str,
        closed: bool,
    ) -> Result<Option<T>> {
        let url = format!(
            "{}/markets?condition_ids={}&closed={}&limit=1",
            self.gamma_url,
            urlencoded(condition_id),
            closed
        );
        let markets: Vec<T> = self.api_get(&url).await?;
        Ok(markets.into_iter().next())
    }

    /// Look up a market by one of its CLOB token IDs (useful for neg-risk markets
    /// whose condition ID may not be directly queryable via `/markets/{id}`).
    pub async fn get_market_by_token_id(&self, token_id: &str) -> Result<Option<Market>> {
        let url = format!(
            "{}/markets?clob_token_ids={}&limit=1",
            self.gamma_url, token_id
        );
        let markets: Vec<GammaMarket> = self.api_get(&url).await?;
        match markets.into_iter().next() {
            Some(gm) => Ok(self.gamma_to_market(gm, true).await),
            None => Ok(None),
        }
    }

    /// Look up a market by its question text (useful for neg-risk markets where
    /// both condition ID and token ID lookups fail).
    /// Searches the Gamma API and matches the result by exact question.
    pub async fn get_market_by_question(&self, question: &str) -> Result<Option<Market>> {
        // Strip non-ASCII (e.g. °) for the search query — the Gamma search
        // engine works best with plain ASCII terms.
        let ascii_query: String = question
            .chars()
            .filter(|c| c.is_ascii())
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let search_term: String = ascii_query.chars().take(80).collect();
        if search_term.is_empty() {
            return Ok(None);
        }
        let url = format!(
            "{}/markets?search={}&limit=20",
            self.gamma_url,
            urlencoded(&search_term)
        );
        let markets: Vec<GammaMarket> = self.api_get(&url).await?;
        // Find the market whose question matches exactly
        for gm in markets {
            if gm.question == question {
                return Ok(self.gamma_to_market(gm, true).await);
            }
        }
        Ok(None)
    }

    /// Fetch a market (or markets within an event) by slug.
    /// Tries the /events endpoint first (event slug), then /markets directly.
    pub async fn get_market_by_slug(&self, slug: &str) -> Result<Vec<Market>> {
        let markets = self.markets_by_slug(slug, "").await?;
        if !markets.is_empty() {
            return Ok(markets);
        }
        // Gamma has left Protocol V2 markets out of slug lookups that do not
        // ask for the version.
        self.markets_by_slug(slug, "&version=v2").await
    }

    async fn markets_by_slug(&self, slug: &str, extra: &str) -> Result<Vec<Market>> {
        // Try as an event slug first
        let url = format!("{}/events?slug={}{extra}", self.gamma_url, urlencoded(slug));
        let resp = self
            .throttled_send(|| self.http.get(&url))
            .await
            .map_err(net_err)?;
        if resp.status().is_success() {
            let events: Vec<GammaEvent> = resp.json().await?;
            let mut markets = Vec::new();
            for event in events {
                for gm in event.markets {
                    if let Some(m) = self.gamma_to_market(gm, true).await {
                        markets.push(m);
                    }
                }
            }
            if !markets.is_empty() {
                return Ok(markets);
            }
        }

        // Try as a direct market slug (correct param name is `slug`, not `market_slug`)
        let url2 = format!(
            "{}/markets?slug={}{extra}",
            self.gamma_url,
            urlencoded(slug)
        );
        let resp2 = self
            .throttled_send(|| self.http.get(&url2))
            .await
            .map_err(net_err)?;
        let mut markets = Vec::new();
        if resp2.status().is_success() {
            let raw: Vec<GammaMarket> = resp2.json().await?;
            for gm in raw {
                if let Some(m) = self.gamma_to_market(gm, true).await {
                    markets.push(m);
                }
            }
        }
        Ok(markets)
    }

    /// Every open market of the event with this slug, each carrying the
    /// event's id, slug and title. This is the event's own market list, so
    /// it includes the markets the volume-ordered list page never reached.
    pub async fn get_event_markets(&self, slug: &str) -> Result<Vec<Market>> {
        let url = format!("{}/events?slug={}", self.gamma_url, urlencoded(slug));
        let events: Vec<GammaEvent> = self.api_get(&url).await?;
        let mut markets = Vec::new();
        for event in events {
            for gm in event.markets {
                if gm.closed || !gm.active {
                    continue;
                }
                if let Some(mut m) = self.gamma_to_market(gm, false).await {
                    m.event_id = event.event.id();
                    m.event_slug = event.event.slug.clone();
                    m.event_title = event.event.title.clone();
                    markets.push(m);
                }
            }
        }
        Ok(markets)
    }

    // ── Order book ────────────────────────────────────────────────────────────

    /// Fetch the full order book for a token ID.
    pub async fn get_order_book(&self, token_id: &str) -> Result<OrderBook> {
        let url = format!("{}/book?token_id={}", self.clob_url, token_id);
        let book: BookResponse = self.api_get(&url).await?;

        let parse_levels = |entries: Vec<BookEntry>| -> Vec<PriceLevel> {
            let mut levels: Vec<PriceLevel> = entries
                .into_iter()
                .filter_map(|e| {
                    let price = e.price.parse::<f64>().ok()?;
                    let size = e.size.parse::<f64>().ok()?;
                    Some(PriceLevel { price, size })
                })
                .collect();
            levels.sort_by(|a, b| b.price.total_cmp(&a.price));
            levels
        };

        let mut bids = parse_levels(book.bids);
        let mut asks = parse_levels(book.asks);
        // bids: highest first, asks: lowest first
        bids.sort_by(|a, b| b.price.total_cmp(&a.price));
        asks.sort_by(|a, b| a.price.total_cmp(&b.price));

        Ok(OrderBook {
            token_id: token_id.to_string(),
            bids,
            asks,
        })
    }

    // ── Account info ──────────────────────────────────────────────────────────

    /// USDC balance on-chain (Polygon mainnet).
    pub async fn get_balance(&self) -> Result<f64> {
        let provider = self.read_provider()?;
        let address = self
            .funder_address
            .or_else(|| self.wallet.as_ref().map(|w| w.address()))
            .ok_or_else(|| {
                AppError::Auth("No wallet or funder address configured (POLY_PRIVATE_KEY)".into())
            })?;

        let usdc: Address = COLLATERAL_ADDRESS.parse().map_err(AppError::other)?;
        let contract = ERC20::new(usdc, &provider);
        let raw = contract
            .balanceOf(address)
            .call()
            .await
            .map_err(AppError::other)?;
        Ok(raw.to_string().parse::<f64>().unwrap_or(0.0) / 1_000_000.0)
    }

    /// pUSD allowance the trading wallet granted `exchange` — what its buys
    /// can spend.
    pub async fn get_allowance(&self, exchange: Exchange) -> Result<f64> {
        let provider = self.read_provider()?;
        let address = self.holder_address()?;

        let usdc: Address = COLLATERAL_ADDRESS.parse().map_err(AppError::other)?;
        let spender = match exchange {
            Exchange::Ctf => CTF_EXCHANGE,
            Exchange::NegRiskCtf => NEG_RISK_CTF_EXCHANGE,
            Exchange::V3 => EXCHANGE_V3,
        };
        let spender: Address = spender.parse().map_err(AppError::other)?;
        let contract = ERC20::new(usdc, &provider);
        let raw = contract
            .allowance(address, spender)
            .call()
            .await
            .map_err(AppError::other)?;
        Ok(raw.to_string().parse::<f64>().unwrap_or(0.0) / 1_000_000.0)
    }

    /// Whether ExchangeV3 may move the wallet's Protocol V2 positions, which
    /// selling them needs (`setApprovalForAll` on PositionManager).
    pub async fn v2_positions_approved(&self) -> Result<bool> {
        self.position_manager_operator(EXCHANGE_V3).await
    }

    /// Whether Polymarket's AutoRedeemer may redeem the wallet's resolved
    /// Protocol V2 positions — how V2 winnings are paid out without a
    /// transaction of the holder's own.
    pub async fn v2_auto_redeem_approved(&self) -> Result<bool> {
        self.position_manager_operator(AUTO_REDEEMER).await
    }

    async fn position_manager_operator(&self, operator: &str) -> Result<bool> {
        let provider = self.read_provider()?;
        let address = self.holder_address()?;
        let manager: Address = POSITION_MANAGER.parse().map_err(AppError::other)?;
        let operator: Address = operator.parse().map_err(AppError::other)?;
        ERC1155::new(manager, &provider)
            .isApprovedForAll(address, operator)
            .call()
            .await
            .map_err(AppError::other)
    }

    /// The address holding funds and positions: the funder, else the signer.
    fn holder_address(&self) -> Result<Address> {
        self.funder_address
            .or_else(|| self.wallet.as_ref().map(|w| w.address()))
            .ok_or_else(|| {
                AppError::Auth("No wallet or funder address configured (POLY_PRIVATE_KEY)".into())
            })
    }

    // ── Orders ────────────────────────────────────────────────────────────────

    /// List open orders for the authenticated user.
    pub async fn get_open_orders(&self) -> Result<Vec<Order>> {
        let (auth, wallet) = self.require_auth()?;
        let sign_path = "/data/orders";
        let url = format!("{}{}", self.clob_url, "/data/orders?status=live");
        let signer_str = format!("{:#x}", wallet.address());
        let headers = auth.headers("GET", sign_path, None, &signer_str)?;

        let resp = self
            .throttled_send(|| self.http.get(&url).headers(headers.clone()))
            .await
            .map_err(net_err)?;
        if !resp.status().is_success() {
            return Err(api_err(resp).await);
        }

        #[derive(Deserialize)]
        struct RawOrder {
            id: Option<String>,
            #[serde(rename = "asset_id", default)]
            asset_id: String,
            side: Option<String>,
            price: Option<serde_json::Value>,
            #[serde(rename = "original_size", default)]
            original_size: Option<serde_json::Value>,
            #[serde(rename = "size_matched", default)]
            size_matched: Option<serde_json::Value>,
            status: Option<String>,
            outcome: Option<String>,
            market: Option<String>,
            #[serde(rename = "created_at", default)]
            created_at: Option<serde_json::Value>,
        }

        // CLOB may return a bare array or a paginated {"data": [...], "next_cursor": "..."}.
        let body: serde_json::Value = resp.json().await?;
        let arr = extract_data_array(body);
        let raw: Vec<RawOrder> =
            serde_json::from_value(serde_json::Value::Array(arr)).unwrap_or_default();
        Ok(raw
            .into_iter()
            .filter_map(|o| {
                Some(Order {
                    id: o.id?,
                    asset_id: o.asset_id,
                    side: match o.side?.as_str() {
                        "BUY" => Side::Buy,
                        "SELL" => Side::Sell,
                        _ => return None,
                    },
                    price: parse_value_f64(&o.price).unwrap_or(0.0),
                    original_size: parse_value_f64(&o.original_size).unwrap_or(0.0),
                    size_matched: parse_value_f64(&o.size_matched).unwrap_or(0.0),
                    status: parse_order_status(o.status.as_deref()),
                    outcome: o.outcome.unwrap_or_default(),
                    market: o.market.unwrap_or_default(),
                    created_at: created_at_text(o.created_at),
                })
            })
            .collect())
    }

    /// Fetch filled order history for the authenticated user.
    ///
    /// Hits `/data/orders?status=matched` and returns up to `limit` orders,
    /// most recent first (as returned by the CLOB API).
    pub async fn get_order_history(&self, limit: usize) -> Result<Vec<Order>> {
        let (auth, wallet) = self.require_auth()?;
        let sign_path = "/data/orders";
        let url = format!("{}{}", self.clob_url, "/data/orders?status=matched");
        let signer_str = format!("{:#x}", wallet.address());
        let headers = auth.headers("GET", sign_path, None, &signer_str)?;

        let resp = self
            .throttled_send(|| self.http.get(&url).headers(headers.clone()))
            .await
            .map_err(net_err)?;
        if !resp.status().is_success() {
            return Err(api_err(resp).await);
        }

        #[derive(Deserialize)]
        struct RawOrder {
            id: Option<String>,
            #[serde(rename = "asset_id", default)]
            asset_id: String,
            side: Option<String>,
            price: Option<serde_json::Value>,
            #[serde(rename = "original_size", default)]
            original_size: Option<serde_json::Value>,
            #[serde(rename = "size_matched", default)]
            size_matched: Option<serde_json::Value>,
            status: Option<String>,
            outcome: Option<String>,
            market: Option<String>,
            #[serde(rename = "created_at", default)]
            created_at: Option<serde_json::Value>,
        }

        let body: serde_json::Value = resp.json().await?;
        let arr = extract_data_array(body);
        let raw: Vec<RawOrder> =
            serde_json::from_value(serde_json::Value::Array(arr)).unwrap_or_default();
        Ok(raw
            .into_iter()
            .filter_map(|o| {
                Some(Order {
                    id: o.id?,
                    asset_id: o.asset_id,
                    side: match o.side?.as_str() {
                        "BUY" => Side::Buy,
                        "SELL" => Side::Sell,
                        _ => return None,
                    },
                    price: parse_value_f64(&o.price).unwrap_or(0.0),
                    original_size: parse_value_f64(&o.original_size).unwrap_or(0.0),
                    size_matched: parse_value_f64(&o.size_matched).unwrap_or(0.0),
                    status: parse_order_status(o.status.as_deref()),
                    outcome: o.outcome.unwrap_or_default(),
                    market: o.market.unwrap_or_default(),
                    created_at: created_at_text(o.created_at),
                })
            })
            .take(limit)
            .collect())
    }

    /// Get a single order by ID (raw JSON for inspection).
    #[allow(dead_code)]
    pub async fn get_order(&self, order_id: &str) -> Result<serde_json::Value> {
        let (auth, wallet) = self.require_auth()?;
        let path = format!("/data/order/{}", order_id);
        let url = format!("{}{}", self.clob_url, path);
        let signer_str = format!("{:#x}", wallet.address());
        let headers = auth.headers("GET", &path, None, &signer_str)?;

        let resp = self
            .throttled_send(|| self.http.get(&url).headers(headers.clone()))
            .await
            .map_err(net_err)?;
        if !resp.status().is_success() {
            return Err(api_err(resp).await);
        }
        Ok(resp.json().await?)
    }

    /// Fetch fill status for a single order by ID.
    ///
    /// Returns `Ok(None)` when the order is not found (a fully-matched FOK can
    /// drop out of the live `/data/order` store); callers should then fall back
    /// to matched-order history. Backs `poly order`.
    pub async fn get_order_status(&self, order_id: &str) -> Result<Option<OrderFillStatus>> {
        let (auth, wallet) = self.require_auth()?;
        let path = format!("/data/order/{}", order_id);
        let url = format!("{}{}", self.clob_url, path);
        let signer_str = format!("{:#x}", wallet.address());
        let headers = auth.headers("GET", &path, None, &signer_str)?;

        let resp = self
            .throttled_send(|| self.http.get(&url).headers(headers.clone()))
            .await
            .map_err(net_err)?;
        if resp.status().as_u16() == 404 {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(api_err(resp).await);
        }
        let body: serde_json::Value = resp.json().await?;
        // The endpoint may wrap the order in `{"data": {...}}` or return it bare.
        let obj = body
            .get("data")
            .cloned()
            .filter(|v| v.is_object())
            .unwrap_or(body);
        if !obj.is_object() {
            return Ok(None);
        }
        let status = parse_order_status(obj.get("status").and_then(|v| v.as_str()));
        let size_matched = parse_value_f64(&obj.get("size_matched").cloned()).unwrap_or(0.0);
        let original_size = parse_value_f64(&obj.get("original_size").cloned()).unwrap_or(0.0);
        Ok(Some(OrderFillStatus {
            status,
            size_matched,
            original_size,
        }))
    }

    // ── Positions ─────────────────────────────────────────────────────────────

    /// List current positions for the authenticated user.
    pub async fn get_positions(&self) -> Result<Vec<Position>> {
        let (_auth, wallet) = self.require_auth()?;
        let address = self.funder_address.unwrap_or(wallet.address());
        self.fetch_positions(&format!("{:#x}", address)).await
    }

    /// List positions for an arbitrary address (public endpoint, no auth required).
    pub async fn get_positions_for_address(&self, address: &str) -> Result<Vec<Position>> {
        self.fetch_positions(address).await
    }

    /// Held positions of `address` from Data API v2, enriched with on-chain
    /// resolution from `/v2/tokens`.
    async fn fetch_positions(&self, address: &str) -> Result<Vec<Position>> {
        #[derive(Deserialize)]
        #[serde(bound(deserialize = "T: Deserialize<'de>"))]
        struct Page<T> {
            #[serde(default)]
            data: Option<Vec<T>>,
            #[serde(default)]
            pagination: Option<Pagination>,
        }
        #[derive(Deserialize)]
        struct Pagination {
            #[serde(default)]
            next_cursor: Option<String>,
        }
        #[derive(Deserialize)]
        struct RawPosition {
            #[serde(default)]
            token_id: String,
            #[serde(default)]
            condition_id: String,
            #[serde(default)]
            outcome: Option<String>,
            #[serde(default)]
            title: Option<String>,
            // `current_size` is the holding; `total_size` is lifetime shares bought.
            #[serde(default)]
            current_size: Option<serde_json::Value>,
            #[serde(default)]
            avg_price: Option<serde_json::Value>,
            #[serde(default)]
            current_price: Option<serde_json::Value>,
            #[serde(default)]
            realized_pnl: Option<serde_json::Value>,
            #[serde(default)]
            unrealized_pnl: Option<serde_json::Value>,
            #[serde(default)]
            end_date: Option<String>,
            #[serde(default)]
            negative_risk: Option<bool>,
            #[serde(default)]
            redeemable: Option<bool>,
        }
        #[derive(Deserialize)]
        struct RawToken {
            #[serde(default)]
            token_id: String,
            #[serde(default)]
            module: String,
            #[serde(default)]
            closed: Option<bool>,
            #[serde(default)]
            resolved: Option<bool>,
            #[serde(default)]
            final_price: Option<f64>,
        }

        // `status` defaults to OPEN, which includes settled-but-unredeemed
        // positions; the default dust floor (0.1 shares) matches v1's
        // `sizeThreshold=0.1`. Archived markets are excluded unless asked for.
        // Pages come sorted by current value (largest first); stop after
        // MAX_PAGES so a whale wallet in the viewer can't fan out into
        // thousands of rows and hundreds of token lookups.
        const MAX_PAGES: usize = 5;
        let mut raw: Vec<RawPosition> = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut params = vec![
                ("user", address.to_string()),
                ("limit", "1000".to_string()),
                ("include_archived", "true".to_string()),
            ];
            if let Some(c) = cursor.take() {
                params.push(("cursor", c));
            }
            let url = reqwest::Url::parse_with_params(
                &format!("{}/v2/positions", self.data_url),
                &params,
            )
            .map_err(AppError::other)?;
            let page: Page<RawPosition> = self.api_get(url.as_str()).await?;
            raw.extend(page.data.unwrap_or_default());
            cursor = page.pagination.and_then(|p| p.next_cursor);
            if cursor.is_none() {
                break;
            }
        }

        let mut positions: Vec<Position> = raw
            .into_iter()
            .map(|p| {
                let redeemable = p.redeemable.unwrap_or(false);
                Position {
                    market_id: p.condition_id,
                    market_question: p.title.unwrap_or_default(),
                    outcome: p.outcome.unwrap_or_default(),
                    token_id: p.token_id,
                    size: parse_value_f64(&p.current_size).unwrap_or(0.0),
                    avg_price: parse_value_f64(&p.avg_price).unwrap_or(0.0),
                    current_price: parse_value_f64(&p.current_price).unwrap_or(0.0),
                    realized_pnl: parse_value_f64(&p.realized_pnl).unwrap_or(0.0),
                    unrealized_pnl: parse_value_f64(&p.unrealized_pnl).unwrap_or(0.0),
                    // `1970-01-01` is the API's "no end date" sentinel.
                    end_date: p
                        .end_date
                        .filter(|d| !d.is_empty() && !d.starts_with("1970-01-01")),
                    neg_risk: p.negative_risk.unwrap_or(false),
                    market_closed: false,
                    won: None,
                    // Provisional: only kept below if the token resolved as a
                    // CTF winner.
                    redeemable,
                    protocol_v2: false,
                }
            })
            .collect();

        // Resolution per token, at most 50 ids per `/v2/tokens` call. A failed
        // lookup leaves those positions unresolved rather than failing the list.
        let token_ids: Vec<String> = positions.iter().map(|p| p.token_id.clone()).collect();
        let urls = token_ids
            .chunks(50)
            .map(|chunk| {
                reqwest::Url::parse_with_params(
                    &format!("{}/v2/tokens", self.data_url),
                    &[("token_id", chunk.join(","))],
                )
                .map_err(AppError::other)
            })
            .collect::<Result<Vec<_>>>()?;
        let pages = futures_util::future::join_all(
            urls.iter()
                .map(|u| self.api_get::<Page<RawToken>>(u.as_str())),
        )
        .await;
        let tokens: std::collections::HashMap<String, RawToken> = pages
            .into_iter()
            .filter_map(|r| r.ok())
            .flat_map(|page| page.data.unwrap_or_default())
            .map(|t| (t.token_id.clone(), t))
            .collect();

        for p in &mut positions {
            let held_redeemable = p.redeemable;
            p.redeemable = false;
            let Some(t) = tokens.get(&p.token_id) else {
                continue;
            };
            p.market_closed = t.closed.unwrap_or(false);
            // Protocol V2 tokens report their module (`binary`, `neg_risk`, …)
            // instead of `v1_ctf`; an unknown module stays V1.
            p.protocol_v2 = !t.module.is_empty() && t.module != "v1_ctf";
            // Win/loss is the on-chain settlement payout of this outcome, not a
            // last-trade-price guess.
            p.won = if t.resolved.unwrap_or(false) {
                t.final_price.map(|fp| fp > 0.5)
            } else {
                None
            };
            // Only CTF (`v1_ctf`) non-neg-risk winners can be redeemed through
            // `redeemPositions`; Protocol V2 positions use a different contract.
            p.redeemable =
                held_redeemable && p.won == Some(true) && !p.neg_risk && t.module == "v1_ctf";
        }

        Ok(positions)
    }

    /// Liquidity rewards actually paid to the authenticated wallet, in pUSD
    /// per UTC day they were earned on: its `REWARD` rows in Data API v2
    /// `/v2/activity`, which arrive within minutes of that day's end. Days
    /// that earned under the $1 payout floor have no row.
    pub async fn get_rewards_paid(&self) -> Result<BTreeMap<NaiveDate, f64>> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            data: Option<Vec<Row>>,
            #[serde(default)]
            pagination: Option<Pagination>,
        }
        #[derive(Deserialize)]
        struct Pagination {
            #[serde(default)]
            next_cursor: Option<String>,
        }
        #[derive(Deserialize)]
        struct Row {
            #[serde(default)]
            usdc_size: Option<serde_json::Value>,
            timestamp: i64,
        }
        const MAX_PAGES: usize = 10;
        let (_auth, wallet) = self.require_auth()?;
        let address = format!("{:#x}", self.funder_address.unwrap_or(wallet.address()));
        let mut paid = BTreeMap::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut params = vec![
                ("user", address.clone()),
                ("type", "REWARD".to_string()),
                ("limit", "500".to_string()),
            ];
            if let Some(c) = cursor.take() {
                params.push(("cursor", c));
            }
            let url =
                reqwest::Url::parse_with_params(&format!("{}/v2/activity", self.data_url), &params)
                    .map_err(AppError::other)?;
            let page: Page = self.api_get(url.as_str()).await?;
            for row in page.data.unwrap_or_default() {
                let earned_on = DateTime::from_timestamp(row.timestamp, 0)
                    .and_then(|at| at.date_naive().pred_opt());
                if let (Some(day), Some(usd)) = (earned_on, parse_value_f64(&row.usdc_size)) {
                    *paid.entry(day).or_default() += usd;
                }
            }
            cursor = page.pagination.and_then(|p| p.next_cursor);
            if cursor.is_none() {
                break;
            }
        }
        Ok(paid)
    }

    // ── Trade history ─────────────────────────────────────────────────────────

    /// Most recent fills of the authenticated user, newest first.
    pub async fn get_fills(&self, limit: usize) -> Result<Vec<Fill>> {
        let (_auth, wallet) = self.require_auth()?;
        let address = self.funder_address.unwrap_or(wallet.address());
        self.get_fills_for_address(&format!("{:#x}", address), limit)
            .await
    }

    /// Most recent fills of `address` from Data API v2 `/v2/trades` (public),
    /// newest first; one page of at most `limit` (≤ 1000) rows.
    pub async fn get_fills_for_address(&self, address: &str, limit: usize) -> Result<Vec<Fill>> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            data: Option<Vec<RawTrade>>,
        }
        #[derive(Deserialize)]
        struct RawTrade {
            #[serde(default)]
            side: String,
            #[serde(default)]
            size: Option<serde_json::Value>,
            #[serde(default)]
            price: Option<serde_json::Value>,
            #[serde(default)]
            timestamp: i64,
            #[serde(default)]
            title: String,
            #[serde(default)]
            outcome: String,
            #[serde(default)]
            token_id: String,
            #[serde(default)]
            condition_id: String,
            #[serde(default)]
            event_slug: String,
        }

        // `taker_only` defaults to true, which hides fills of the wallet's own
        // resting orders.
        let url = reqwest::Url::parse_with_params(
            &format!("{}/v2/trades", self.data_url),
            &[
                ("user", address.to_string()),
                ("limit", limit.min(1000).to_string()),
                ("taker_only", "false".to_string()),
            ],
        )
        .map_err(AppError::other)?;
        let page: Page = self.api_get(url.as_str()).await?;
        Ok(page
            .data
            .unwrap_or_default()
            .into_iter()
            .filter_map(|t| {
                let side = match t.side.as_str() {
                    "BUY" => Side::Buy,
                    "SELL" => Side::Sell,
                    _ => return None,
                };
                Some(Fill {
                    timestamp: t.timestamp,
                    market: t.title,
                    outcome: t.outcome,
                    side,
                    price: parse_value_f64(&t.price).unwrap_or(0.0),
                    size: parse_value_f64(&t.size).unwrap_or(0.0),
                    token_id: t.token_id,
                    condition_id: t.condition_id,
                    event_slug: t.event_slug,
                })
            })
            .collect())
    }

    /// Realized P&L of the authenticated user's closed positions; see
    /// [`get_closed_realized_pnl_for_address`](Self::get_closed_realized_pnl_for_address).
    pub async fn get_closed_realized_pnl(&self) -> Result<Option<f64>> {
        let (_auth, wallet) = self.require_auth()?;
        let address = self.funder_address.unwrap_or(wallet.address());
        self.get_closed_realized_pnl_for_address(&format!("{:#x}", address))
            .await
    }

    /// Sum of the API's per-position `realized_pnl` over the positions
    /// `address` no longer holds (`/v2/positions?status=CLOSED`). `None` when
    /// the wallet has more closed positions than `MAX_PAGES` pages, because a
    /// partial sum would be a wrong total.
    pub async fn get_closed_realized_pnl_for_address(&self, address: &str) -> Result<Option<f64>> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            data: Option<Vec<RawClosed>>,
            #[serde(default)]
            pagination: Option<Pagination>,
        }
        #[derive(Deserialize)]
        struct Pagination {
            #[serde(default)]
            next_cursor: Option<String>,
        }
        #[derive(Deserialize)]
        struct RawClosed {
            #[serde(default)]
            realized_pnl: Option<serde_json::Value>,
        }

        const MAX_PAGES: usize = 10;
        let mut total = 0.0;
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut params = vec![
                ("user", address.to_string()),
                ("status", "CLOSED".to_string()),
                ("limit", "1000".to_string()),
            ];
            if let Some(c) = cursor.take() {
                params.push(("cursor", c));
            }
            let url = reqwest::Url::parse_with_params(
                &format!("{}/v2/positions", self.data_url),
                &params,
            )
            .map_err(AppError::other)?;
            let page: Page = self.api_get(url.as_str()).await?;
            total += page
                .data
                .unwrap_or_default()
                .iter()
                .filter_map(|p| parse_value_f64(&p.realized_pnl))
                .sum::<f64>();
            cursor = page.pagination.and_then(|p| p.next_cursor);
            if cursor.is_none() {
                return Ok(Some(total));
            }
        }
        Ok(None)
    }

    /// After a failed placement attempt, check whether the order actually landed.
    /// Looks in live orders first (GTC), then matched (FOK fills).
    /// Matches on token_id + side + price + size so we don't false-positive on an
    /// unrelated order with the same asset/side that was placed around the same time.
    /// Returns the order ID if a matching order is found.
    pub async fn find_recent_order(
        &self,
        token_id: &str,
        side: &Side,
        price: f64,
        size: f64,
    ) -> Result<String> {
        let matches = |o: &crate::types::Order| -> bool {
            o.asset_id == token_id
                && &o.side == side
                && (o.price - price).abs() < 1e-6
                && (o.original_size - size).abs() < 1e-4
        };
        if let Ok(orders) = self.get_open_orders().await {
            if let Some(o) = orders.iter().find(|o| matches(o)) {
                return Ok(o.id.clone());
            }
        }
        if let Ok(orders) = self.get_order_history(20).await {
            if let Some(o) = orders.iter().find(|o| matches(o)) {
                return Ok(o.id.clone());
            }
        }
        Err(AppError::Other("no matching order found".into()))
    }

    // ── Order placement ───────────────────────────────────────────────────────

    /// Place a limit order on the CLOB.
    ///
    /// `token_id` is the CLOB token ID for the specific outcome.
    /// `params.price` is in (0, 1), at most 4 decimals.
    /// `params.size` is the number of shares (min 5, min $1 USDC).
    /// Returns the CLOB `orderID` on success.
    ///
    /// Sent via [`throttled_send_once`] with NO automatic retry: this is a
    /// non-idempotent write, and a blind retry of a 429/5xx could double-submit
    /// if the first attempt landed server-side. The `salt` is generated once
    /// outside the send closure, so even an exchange-side replay would hash to
    /// the same order and be rejected as a duplicate rather than filled twice.
    #[tracing::instrument(skip(self), fields(token_id = %params.token_id, side = ?params.side, price = params.price, size = params.size))]
    pub async fn place_order(&self, params: &PlaceOrderParams) -> Result<String> {
        let token_id = params.token_id.as_str();
        let price = params.price;
        let size = params.size;
        let side = params.side;
        let order_type = params.order_type;
        let expiry = params.expiry;
        let exchange = params.exchange;

        // Defensive backstop: this is the single chokepoint every order source
        // (CLI, TUI) funnels through, so validate here
        // rather than trust each caller. NaN/inf slip past range checks (all
        // comparisons with NaN are false) and `as u64` saturates them to a junk
        // amount, so reject non-finite values before anything is signed.
        if !price.is_finite() || !size.is_finite() {
            return Err(AppError::Other("price and size must be finite".into()));
        }
        if !crate::types::is_valid_order_price(price) {
            return Err(AppError::Other(crate::types::ORDER_PRICE_RULE.into()));
        }
        if size <= 0.0 {
            return Err(AppError::Other("size must be positive".into()));
        }

        // V2: fees are protocol-set at match time and not part of the signed order.
        let (auth, wallet) = self.require_auth()?;

        let salt_u64 = rand::rng().random_range(1u64..=9_007_199_254_740_991u64);
        let salt = U256::from(salt_u64);

        let token_id_u256 = U256::from_str_radix(token_id, 10)
            .map_err(|_| format!("Invalid token_id (must be decimal integer): {}", token_id))?;

        let signer = wallet.address();
        let maker = self.funder_address.unwrap_or(signer);
        // `taker` is unsigned in V2 (sent in JSON body, not in EIP-712 struct).
        let taker = Address::ZERO;
        let timestamp_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let metadata = [0u8; 32];
        let builder = [0u8; 32];

        // Round to CLOB-acceptable precision.
        // Market buy (FOK/IOC + Buy): maker=USDC cost (max 2dp), taker=shares (max 5dp).
        // GTC orders and sells: cost carries size (2dp) × price
        // decimals exactly — 4dp on the cent grid, 5 on 0.001, 6 on 0.0025 —
        // so the implied price stays on the tick.
        let rounded_size = (size * 100.0).round() / 100.0;
        let market = matches!(order_type, OrderType::Fok | OrderType::Ioc);
        let cost_dp = if market && side == Side::Buy {
            100.0
        } else {
            let price_dp = crate::types::price_decimals(price).unwrap_or(4);
            10f64.powi(2 + price_dp as i32)
        };
        let rounded_cost = (rounded_size * price * cost_dp).round() / cost_dp;

        let decimals = 1_000_000_f64;
        let size_scaled = (rounded_size * decimals).round() as u64;
        let cost_scaled = (rounded_cost * decimals).round() as u64;

        let (maker_amount, taker_amount, side_u8) = match side {
            Side::Buy => (cost_scaled, size_scaled, 0u8),
            Side::Sell => (size_scaled, cost_scaled, 1u8),
        };

        // 0 = EOA (maker == signer), 1 = proxy wallet (funder/maker != signer EOA)
        let signature_type: u8 =
            if self.funder_address.is_some() && self.funder_address != Some(signer) {
                1
            } else {
                0
            };

        let digest = order_eip712_digest(&OrderSigningInputs {
            salt,
            maker,
            signer,
            token_id: token_id_u256,
            maker_amount,
            taker_amount,
            side_u8,
            signature_type,
            timestamp_ms,
            metadata,
            builder,
            exchange,
        });

        let signature = wallet
            .sign_hash_sync(&B256::from(digest))
            .map_err(AppError::other)?;
        let sig_str = eip712_sig_hex(&signature);

        let zero_bytes32 = format!("0x{}", "0".repeat(64));
        // V2 JSON body: `salt` is an integer (V2 SDK does parseInt(order.salt, 10));
        // `taker` and `expiration` are unsigned server-side fields kept here for the API.
        let body = serde_json::json!({
            "order": {
                "salt": salt_u64,
                "maker": format!("{:#x}", maker),
                "signer": format!("{:#x}", signer),
                "taker": format!("{:#x}", taker),
                "tokenId": token_id_u256.to_string(),
                "makerAmount": U256::from(maker_amount).to_string(),
                "takerAmount": U256::from(taker_amount).to_string(),
                "side": match side { Side::Buy => "BUY", Side::Sell => "SELL" },
                "signatureType": signature_type,
                "timestamp": timestamp_ms.to_string(),
                "expiration": expiry.unwrap_or(0).to_string(),
                "metadata": zero_bytes32,
                "builder": zero_bytes32,
                "signature": sig_str
            },
            "owner": auth.key,
            // The CLOB calls immediate-or-cancel FAK (fill-and-kill) and
            // rejects "IOC" as an unknown order type. A resting order with
            // an expiration is GTD to it; GTC takes none.
            "orderType": match order_type {
                OrderType::Ioc => "FAK".to_string(),
                OrderType::Gtc if expiry.is_some() => "GTD".to_string(),
                other => other.to_string(),
            },
            "deferExec": false
        });

        let body_str = body.to_string();
        // POLY_ADDRESS is always the EOA signer — that's what the API key is registered to.
        let signer_str = format!("{:#x}", signer);
        let mut headers = auth.headers("POST", "/order", Some(&body_str), &signer_str)?;
        headers.insert(
            "Content-Type",
            "application/json".parse().map_err(AppError::other)?,
        );

        let clob_url = self.clob_url.clone();
        let resp = self
            .throttled_send_once(|| {
                self.http
                    .post(format!("{}/order", clob_url))
                    .headers(headers.clone())
                    .body(body_str.clone())
            })
            .await
            .map_err(net_err)?;

        if !resp.status().is_success() {
            return Err(api_err(resp).await);
        }

        let json: serde_json::Value = resp.json().await?;

        // Polymarket can return HTTP 200 with success:false for application-level rejections.
        if json.get("success").and_then(|v| v.as_bool()) == Some(false) {
            let msg = json
                .get("errorMsg")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("order rejected by exchange")
                .to_string();
            return Err(AppError::Api {
                status: 200,
                message: msg,
            });
        }

        // A 200 without an orderID means the order most likely landed but we
        // can't track it. Surface as `Other` (fate unknown), NOT `Api`: `Api`
        // reads as "definitely failed → safe to retry", and a retry here could
        // double-submit.
        let order_id = json
            .get("orderID")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AppError::Other(
                    format!("order may have been accepted but response has no orderID: {json}")
                        .into(),
                )
            })?
            .to_string();

        Ok(order_id)
    }

    /// Cancel a single open order by its CLOB order ID.
    #[tracing::instrument(skip(self))]
    pub async fn cancel_order(&self, order_id: &str) -> Result<()> {
        let body = self.cancel_order_body(order_id).await?;
        // A 200 can still list the order under `not_canceled` (already
        // filled, say) with the reason; that is not a cancel.
        let body: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        if let Some(reason) = body["not_canceled"][order_id].as_str() {
            return Err(AppError::Other(
                format!("order not cancelled: {}", reason).into(),
            ));
        }
        Ok(())
    }

    /// Amend a resting order: cancel `order_id`, then place `params`. The new
    /// order is sent only once the exchange lists the old one as cancelled —
    /// an order it could not cancel (already filled, say) is not replaced.
    pub async fn replace_order(
        &self,
        order_id: &str,
        params: &PlaceOrderParams,
    ) -> std::result::Result<String, ReplaceError> {
        let body = self
            .cancel_order_body(order_id)
            .await
            .map_err(ReplaceError::Cancel)?;
        let body: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        let cancelled = body["canceled"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(order_id)));
        if !cancelled {
            let why = match body["not_canceled"][order_id].as_str() {
                Some(reason) => format!("order not cancelled: {}", reason),
                None => "the exchange did not confirm the cancel".to_string(),
            };
            return Err(ReplaceError::Cancel(AppError::Other(why.into())));
        }
        self.place_order(params).await.map_err(ReplaceError::Place)
    }

    /// `DELETE /order`; the response body lists what was and was not cancelled.
    async fn cancel_order_body(&self, order_id: &str) -> Result<String> {
        let (auth, wallet) = self.require_auth()?;
        let body = serde_json::json!({ "orderID": order_id });
        let body_str = body.to_string();
        let signer_str = format!("{:#x}", wallet.address());
        let mut headers = auth.headers("DELETE", "/order", Some(&body_str), &signer_str)?;
        headers.insert(
            "Content-Type",
            "application/json".parse().map_err(AppError::other)?,
        );

        let clob_url = self.clob_url.clone();
        let resp = self
            .throttled_send(|| {
                self.http
                    .delete(format!("{}/order", clob_url))
                    .headers(headers.clone())
                    .body(body_str.clone())
            })
            .await
            .map_err(net_err)?;

        if !resp.status().is_success() {
            return Err(api_err(resp).await);
        }
        Ok(resp.text().await.unwrap_or_default())
    }

    /// Cancel all open orders for the authenticated user.
    pub async fn cancel_all_orders(&self) -> Result<()> {
        let (auth, wallet) = self.require_auth()?;
        let signer_str = format!("{:#x}", wallet.address());
        // V2 moved cancel-all from `DELETE /orders` to `POST /cancel-all`.
        let headers = auth.headers("POST", "/cancel-all", None, &signer_str)?;

        let clob_url = self.clob_url.clone();
        let resp = self
            .throttled_send(|| {
                self.http
                    .post(format!("{}/cancel-all", clob_url))
                    .headers(headers.clone())
            })
            .await
            .map_err(net_err)?;

        if !resp.status().is_success() {
            return Err(api_err(resp).await);
        }
        Ok(())
    }

    // ── Redemption ───────────────────────────────────────────────────────────

    /// Redeem a resolved winning position on-chain via the Gnosis ConditionalTokens contract.
    ///
    /// Sends `redeemPositions(USDC, 0x0, conditionId, [1, 2])` from the wallet.
    /// Returns the transaction hash on success.
    ///
    /// Requires `POLY_PRIVATE_KEY` and `POLYGON_RPC_URL` to be set.
    /// If a proxy/funder address is configured, the tokens are held by that address
    /// and cannot be redeemed directly from the EOA — returns an error in that case.
    pub async fn redeem_position(&self, condition_id: &str) -> Result<String> {
        let wallet = self.wallet.as_ref().ok_or_else(|| {
            AppError::Auth("POLY_PRIVATE_KEY required for on-chain redemption".into())
        })?;

        // If a distinct funder/proxy address is configured, the CTF tokens live there
        // and the EOA cannot redeem directly.
        if let Some(funder) = self.funder_address {
            if funder != wallet.address() {
                return Err(AppError::Other(
                    "Redemption with a proxy/funder address is not yet supported — \
                     redeem on polymarket.com instead"
                        .into(),
                ));
            }
        }

        // Parse conditionId hex string → bytes32.
        let hex = condition_id.trim_start_matches("0x");
        let decoded = hex::decode(hex).map_err(AppError::other)?;
        let mut cid_bytes = [0u8; 32];
        let offset = 32usize.saturating_sub(decoded.len());
        cid_bytes[offset..].copy_from_slice(&decoded[..decoded.len().min(32)]);

        let ctf_addr: Address = CTF_ADDRESS.parse().map_err(AppError::other)?;
        let collateral: Address = COLLATERAL_ADDRESS.parse().map_err(AppError::other)?;

        let rpc = self.rpc_url.as_ref().ok_or_else(|| {
            AppError::Auth("POLYGON_RPC_URL required for on-chain redemption".into())
        })?;
        let eth_wallet = alloy::network::EthereumWallet::from(wallet.clone());
        let provider = alloy::providers::ProviderBuilder::new()
            .wallet(eth_wallet)
            .connect_http(rpc.parse().map_err(AppError::other)?);
        let ctf = ConditionalTokens::new(ctf_addr, &provider);

        let parent = B256::ZERO;
        let condition = B256::from(cid_bytes);
        let index_sets = vec![U256::from(1u64), U256::from(2u64)];

        let receipt = ctf
            .redeemPositions(collateral, parent, condition, index_sets)
            .send()
            .await
            .map_err(AppError::other)?
            .get_receipt()
            .await
            .map_err(AppError::other)?;

        Ok(format!("{:#x}", receipt.transaction_hash))
    }

    // ── Internal helpers ──────────────────────────────────────────────────────

    /// The taker fee rate of a token's market in basis points (0.05 → 500),
    /// from the same fee schedule as `get_taker_fee_rate`. `None` when the
    /// lookup fails or no open market has the token.
    pub async fn get_fee_rate(&self, token_id: &str) -> Option<u64> {
        let url = format!(
            "{}/markets?clob_token_ids={}&limit=1",
            self.gamma_url, token_id
        );
        let markets: Vec<GammaFees> = self.api_get(&url).await.ok()?;
        let rate = markets.first()?.taker_rate();
        Some((rate * 10_000.0).round() as u64)
    }

    /// The price tick of a token's market (0.01, 0.001 or 0.0025).
    pub async fn get_tick_size(&self, token_id: &str) -> Option<f64> {
        let url = format!("{}/tick-size?token_id={}", self.clob_url, token_id);
        let resp = self.throttled_send(|| self.http.get(&url)).await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let body: serde_json::Value = resp.json().await.ok()?;
        let v = body.get("minimum_tick_size")?;
        v.as_f64()
            .or_else(|| v.as_str()?.parse().ok())
            .filter(|t| t.is_finite() && *t > 0.0 && *t < 1.0)
    }

    /// The exchange a token's orders are signed for, from its Gamma market's
    /// `version` and `negRisk`. `None` when the lookup fails: the caller falls
    /// back to what it knows, and a wrong guess is only an invalid signature
    /// the CLOB rejects.
    pub async fn get_exchange(&self, token_id: &str) -> Option<Exchange> {
        let url = format!(
            "{}/markets?clob_token_ids={}&limit=1",
            self.gamma_url, token_id
        );
        let resp = self.throttled_send(|| self.http.get(&url)).await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let markets: Vec<serde_json::Value> = resp.json().await.ok()?;
        let m = markets.first()?;
        Some(Exchange::of(
            m.get("negRisk").and_then(|v| v.as_bool()).unwrap_or(false),
            is_protocol_v2(m.get("version").and_then(|v| v.as_str())),
        ))
    }

    /// Fetch price history for one outcome token from Data API v2.
    /// Returns a list of `(unix_timestamp, price)` pairs sorted oldest→newest.
    /// `interval` is e.g. `"1d"` or `"1w"`, `fidelity` is minutes per point (e.g. `60`).
    /// The endpoint takes token ids only; a condition id is rejected.
    pub async fn get_price_history(
        &self,
        token_id: &str,
        interval: &str,
        fidelity: u32,
    ) -> Result<Vec<PricePoint>> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            data: Vec<RawPoint>,
            #[serde(default)]
            pagination: Option<Pagination>,
        }
        #[derive(Deserialize)]
        struct Pagination {
            #[serde(default)]
            next_cursor: Option<String>,
        }
        #[derive(Deserialize)]
        struct RawPoint {
            timestamp: u64,
            price: f64,
        }

        let mut points = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut params = vec![
                ("token_id", token_id.to_string()),
                ("interval", interval.to_string()),
                ("bucket_seconds", (u64::from(fidelity) * 60).to_string()),
            ];
            if let Some(c) = cursor.take() {
                params.push(("cursor", c));
            }
            let url = reqwest::Url::parse_with_params(
                &format!("{}/v2/prices-history", self.data_url),
                &params,
            )
            .map_err(AppError::other)?;
            let page: Page = self.api_get(url.as_str()).await?;
            points.extend(page.data.into_iter().map(|pt| (pt.timestamp, pt.price)));
            cursor = page.pagination.and_then(|p| p.next_cursor);
            if cursor.is_none() {
                break;
            }
        }
        Ok(points)
    }

    /// The most recent public trades on a market from Data API v2, newest
    /// first, at most `limit` (the API caps a page at 1000). Each fill is
    /// served once, on its taker side. The endpoint filters by condition id
    /// only, so the rows cover every outcome token of the market.
    pub async fn get_trades(&self, condition_id: &str, limit: u32) -> Result<Vec<Trade>> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            data: Vec<RawTrade>,
        }
        #[derive(Deserialize)]
        struct RawTrade {
            #[serde(default)]
            side: String,
            token_id: String,
            #[serde(default)]
            condition_id: String,
            size: f64,
            price: f64,
            timestamp: u64,
        }

        let url = reqwest::Url::parse_with_params(
            &format!("{}/v2/trades", self.data_url),
            &[
                ("condition", condition_id.to_string()),
                ("limit", limit.to_string()),
            ],
        )
        .map_err(AppError::other)?;
        let page: Page = self.api_get(url.as_str()).await?;
        Ok(page
            .data
            .into_iter()
            // An unknown query parameter is ignored and serves the global
            // feed: never show another market's trades as this one's.
            .filter(|t| t.condition_id.eq_ignore_ascii_case(condition_id))
            .map(|t| Trade {
                token_id: t.token_id,
                timestamp: t.timestamp,
                price: t.price,
                size: t.size,
                side: match t.side.as_str() {
                    "BUY" => Some(Side::Buy),
                    "SELL" => Some(Side::Sell),
                    _ => None,
                },
            })
            .collect())
    }

    /// Calculate the taker fee in USDC for an order using Polymarket's bell-curve formula:
    ///   fee = size × (fee_rate_bps / 10_000) × price × (1 − price)
    /// The fee peaks at p = 0.50 and is symmetric around it.
    pub fn calculate_fee(size: f64, price: f64, fee_rate_bps: u64) -> f64 {
        let rate = fee_rate_bps as f64 / 10_000.0;
        (size * rate * price * (1.0 - price) * 100_000.0).round() / 100_000.0
    }

    /// Convert a raw Gamma market into our Market type.
    /// If `fetch_books` is true, supplement prices from the CLOB order book.
    async fn gamma_to_market(&self, gm: GammaMarket, fetch_books: bool) -> Option<Market> {
        if gm.condition_id.is_empty() && gm.question.is_empty() {
            return None;
        }
        let outcomes_raw = parse_json_str_array(gm.outcomes.as_deref().unwrap_or("[]"));
        let prices_raw = parse_json_str_array(gm.outcome_prices.as_deref().unwrap_or("[]"));
        let token_ids = match gm.position_ids {
            Some(ids) if is_protocol_v2(gm.version.as_deref()) => ids,
            _ => parse_json_str_array(gm.clob_token_ids.as_deref().unwrap_or("[]")),
        };

        let status = if gm.closed {
            MarketStatus::Closed
        } else if gm.active {
            MarketStatus::Active
        } else {
            MarketStatus::Unknown
        };

        let volume = value_to_f64_str(&gm.volume);
        let liquidity = value_to_f64_str(&gm.liquidity);

        let tags: Vec<String> = gm
            .tags
            .unwrap_or_default()
            .into_iter()
            .map(|t| t.label)
            .collect();

        let mut outcomes = Vec::new();
        for (i, name) in outcomes_raw.iter().enumerate() {
            let gamma_price: f64 = prices_raw
                .get(i)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0.5);
            let token_id = token_ids.get(i).cloned().unwrap_or_default();

            let (bid, ask, bid_depth, ask_depth) = if fetch_books && !token_id.is_empty() {
                match self.get_order_book(&token_id).await {
                    Ok(book) => {
                        let best_bid = book.bids.first().map(|l| l.price).unwrap_or(gamma_price);
                        let best_ask = book.asks.first().map(|l| l.price).unwrap_or(gamma_price);
                        let bd: f64 = book.bids.iter().map(|l| l.size).sum();
                        let ad: f64 = book.asks.iter().map(|l| l.size).sum();
                        (best_bid, best_ask, bd, ad)
                    }
                    Err(_) => (gamma_price, gamma_price, 0.0, 0.0),
                }
            } else {
                (gamma_price, gamma_price, 0.0, 0.0)
            };

            outcomes.push(Outcome {
                name: name.clone(),
                token_id,
                price: (bid + ask) / 2.0,
                bid,
                ask,
                bid_depth,
                ask_depth,
            });
        }

        let slug = if !gm.slug.is_empty() {
            gm.slug.clone()
        } else {
            gm.market_slug.clone()
        };
        let group_slug = gm.group_slug.clone();
        let event = gm.events.as_ref().and_then(|e| e.first());

        let end_date = crate::weather::weather_end_date_override(
            &gm.question,
            &slug,
            gm.description.as_deref(),
        )
        .or(gm.end_date);
        Some(Market {
            condition_id: gm.condition_id,
            question: gm.question,
            description: gm.description,
            slug,
            group_slug,
            event_id: event.map(GammaEventRef::id).unwrap_or_default(),
            event_slug: event.map(|e| e.slug.clone()).unwrap_or_default(),
            event_title: event.map(|e| e.title.clone()).unwrap_or_default(),
            group_item_title: gm.group_item_title.unwrap_or_default(),
            status,
            end_date,
            volume,
            liquidity,
            outcomes,
            category: gm.category,
            tags,
            neg_risk: gm.neg_risk,
            best_bid: parse_value_f64(&gm.best_bid),
            best_ask: parse_value_f64(&gm.best_ask),
            day_change: parse_value_f64(&gm.one_day_price_change),
            volume_24h: value_to_f64_str(&gm.volume_24hr),
        })
    }

    fn require_auth(&self) -> Result<(&ClobAuth, &PrivateKeySigner)> {
        let auth = self.auth.as_ref().ok_or_else(|| {
            AppError::Auth(
                "No CLOB credentials configured (POLY_API_KEY / POLY_API_SECRET / POLY_API_PASSPHRASE)".into()
            )
        })?;
        let wallet = self.wallet.as_ref().ok_or_else(|| {
            AppError::Auth("No wallet private key configured (POLY_PRIVATE_KEY)".into())
        })?;
        Ok((auth, wallet))
    }

    /// Build a read-only HTTP provider from the configured Polygon RPC URL.
    fn read_provider(&self) -> Result<impl alloy::providers::Provider> {
        let url = self
            .rpc_url
            .as_ref()
            .ok_or_else(|| AppError::Auth("No RPC URL configured (POLYGON_RPC_URL)".into()))?;
        Ok(alloy::providers::ProviderBuilder::new()
            .connect_http(url.parse().map_err(AppError::other)?))
    }

    /// Returns `true` when both a wallet private key and CLOB API credentials are present.
    pub fn has_credentials(&self) -> bool {
        self.wallet.is_some() && self.auth.is_some()
    }

    /// Lightweight startup credential probe.
    ///
    /// Returns `None` when credentials are absent (anonymous mode — not an error) or valid.
    /// Returns `Some(message)` when credentials are present but the API rejects them, so the
    /// TUI can show a persistent warning before the user tries to place an order.
    pub async fn check_credentials(&self) -> Option<String> {
        if !self.has_credentials() {
            return None; // no credentials configured — anonymous mode is fine
        }
        match self.get_open_orders().await {
            Ok(_) => None, // accepted — credentials are valid
            Err(AppError::Auth(msg)) => Some(msg),
            Err(AppError::Api { status: 401, .. }) => {
                Some("API key rejected (401 Unauthorized) — check POLY_API_KEY".into())
            }
            Err(AppError::Api { status: 403, .. }) => {
                Some("API key forbidden (403) — key may be expired or for wrong environment".into())
            }
            Err(_) => None, // network / transient error — don't treat as bad credentials
        }
    }

    /// Return the EOA address string (from POLY_MARKET_KEY / POLY_PRIVATE_KEY).
    pub fn wallet_address_str(&self) -> String {
        self.wallet
            .as_ref()
            .map(|w| format!("{:#x}", w.address()))
            .unwrap_or_else(|| "<no wallet>".to_string())
    }

    /// Derive CLOB API credentials by signing a ClobAuth EIP-712 message with
    /// the configured private key and POSTing to `/auth/api-key`.
    ///
    /// Returns `(api_key, secret, passphrase)` which should be saved to .env as
    /// POLY_API_KEY, POLY_API_SECRET, POLY_API_PASSPHRASE.
    pub async fn derive_api_creds(&self) -> Result<(String, String, String)> {
        let wallet = self.wallet.as_ref().ok_or_else(|| {
            AppError::Auth("No wallet configured (POLY_PRIVATE_KEY / POLY_MARKET_KEY)".into())
        })?;

        let address = wallet.address();

        // Fetch server timestamp — CLOB rejects requests with large clock skew.
        // The /time endpoint returns a plain integer string (e.g. "1775295881").
        let timestamp: String = {
            let t_resp = self
                .http
                .get(format!("{}/time", self.clob_url))
                .send()
                .await
                .map_err(net_err)?;
            let body = t_resp.text().await.unwrap_or_default();
            let trimmed = body.trim().trim_matches('"');
            // Accept plain integer or {"time": N} or {"timestamp": N}
            if trimmed.chars().all(|c| c.is_ascii_digit()) {
                trimmed.to_string()
            } else if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) {
                v.get("time")
                    .or_else(|| v.get("timestamp"))
                    .and_then(|x| x.as_f64())
                    .map(|f| (f as u64).to_string())
                    .unwrap_or_else(|| {
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .expect("system clock before Unix epoch")
                            .as_secs()
                            .to_string()
                    })
            } else {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("system clock before Unix epoch")
                    .as_secs()
                    .to_string()
            }
        };

        // ── EIP-712 ClobAuth signing ──────────────────────────────────────────
        // Domain has no verifyingContract (3-field variant)
        let domain_type_hash =
            keccak256(b"EIP712Domain(string name,string version,uint256 chainId)");
        let domain_name_hash = keccak256(b"ClobAuthDomain");
        let domain_version_hash = keccak256(b"1");

        let domain_separator = {
            let mut enc = Vec::with_capacity(4 * 32);
            enc.extend_from_slice(domain_type_hash.as_slice());
            enc.extend_from_slice(domain_name_hash.as_slice());
            enc.extend_from_slice(domain_version_hash.as_slice());
            enc.extend_from_slice(&U256::from(137u64).to_be_bytes::<32>());
            keccak256(&enc)
        };

        let type_hash =
            keccak256(b"ClobAuth(address address,string timestamp,uint256 nonce,string message)");

        let message = "This message attests that I control the given wallet";
        let timestamp_hash = keccak256(timestamp.as_bytes());
        let message_hash = keccak256(message.as_bytes());

        let nonce_val: u64 = if self.funder_address.is_some() { 2 } else { 0 };
        let struct_hash = {
            let mut enc = Vec::with_capacity(5 * 32);
            enc.extend_from_slice(type_hash.as_slice());
            let mut v = [0u8; 32];
            v[12..].copy_from_slice(address.as_slice());
            enc.extend_from_slice(&v);
            enc.extend_from_slice(timestamp_hash.as_slice());
            enc.extend_from_slice(&U256::from(nonce_val).to_be_bytes::<32>());
            enc.extend_from_slice(message_hash.as_slice());
            keccak256(&enc)
        };

        let digest = {
            let mut msg = [0u8; 66];
            msg[0] = 0x19;
            msg[1] = 0x01;
            msg[2..34].copy_from_slice(domain_separator.as_slice());
            msg[34..66].copy_from_slice(struct_hash.as_slice());
            keccak256(msg)
        };

        let signature = wallet.sign_hash_sync(&digest).map_err(AppError::other)?;
        let sig_str = eip712_sig_hex(&signature);
        let addr_str = format!("{:#x}", address);

        // ── POST /auth/api-key ────────────────────────────────────────────────
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("POLY_ADDRESS", addr_str.parse().map_err(AppError::other)?);
        headers.insert("POLY_SIGNATURE", sig_str.parse().map_err(AppError::other)?);
        headers.insert(
            "POLY_TIMESTAMP",
            timestamp.parse().map_err(AppError::other)?,
        );
        headers.insert(
            "POLY_NONCE",
            nonce_val.to_string().parse().map_err(AppError::other)?,
        );

        let clob_url = self.clob_url.clone();
        let resp = self
            .throttled_send(|| {
                self.http
                    .post(format!("{}/auth/api-key", clob_url))
                    .headers(headers.clone())
            })
            .await
            .map_err(net_err)?;

        if !resp.status().is_success() {
            return Err(api_err(resp).await);
        }

        #[derive(Deserialize)]
        struct RawCreds {
            #[serde(rename = "apiKey")]
            api_key: String,
            secret: String,
            passphrase: String,
        }

        let creds: RawCreds = resp.json().await?;
        Ok((creds.api_key, creds.secret, creds.passphrase))
    }

    /// Fetch the YES-token price from Data API v2 `prices-history` as of
    /// `hours_before` hours before `end_date_unix` (Unix seconds).
    ///
    /// `as_of` returns the last recorded price at or before
    /// `end_date_unix − hours_before × 3600`.  Returns `Ok(None)` when
    /// no data is available for the requested window. A rate limit or server
    /// error is an `Err`: callers remember `Ok(None)` as "nothing to fetch".
    pub async fn get_calibration_price(
        &self,
        token_id: &str,
        end_date_unix: i64,
        hours_before: u64,
    ) -> Result<Option<f64>> {
        self.get_price_at(token_id, end_date_unix - (hours_before * 3600) as i64)
            .await
    }

    /// The last recorded price of `token_id` at or before `unix` (seconds),
    /// from Data API v2 `prices-history`. `Ok(None)` when there is none; a
    /// rate limit or server error is an `Err`.
    pub async fn get_price_at(&self, token_id: &str, unix: i64) -> Result<Option<f64>> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            data: Vec<RawPoint>,
        }
        #[derive(Deserialize)]
        struct RawPoint {
            price: f64,
        }

        let url = format!(
            "{}/v2/prices-history?token_id={}&as_of={}",
            self.data_url, token_id, unix,
        );
        let resp = self
            .throttled_send(|| self.http.get(&url))
            .await
            .map_err(net_err)?;
        let status = resp.status();
        if status.as_u16() == 429 || status.is_server_error() {
            return Err(api_err(resp).await);
        }
        if !status.is_success() {
            return Ok(None);
        }
        let body: Page = resp.json().await?;
        Ok(body.data.last().map(|pt| pt.price))
    }
}

// ── Utility functions ─────────────────────────────────────────────────────────

fn parse_json_str_array(s: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(s).unwrap_or_default()
}

/// Extract the Yes-outcome CLOB token ID (first element) from the
/// JSON-encoded `clobTokenIds` array, e.g. `"[\"12345\", \"67890\"]"`.
fn parse_yes_token_id(clob_token_ids: Option<&str>) -> Option<String> {
    let ids = parse_json_str_array(clob_token_ids?);
    ids.into_iter().next().filter(|s| !s.is_empty())
}

/// Derive the resolution outcome from `outcomePrices`.
/// The Gamma API encodes both as JSON-string arrays, e.g. `"[\"Yes\", \"No\"]"`.
/// The winning outcome is the one whose settlement price is ≈ 1.0.
/// Returns `None` if no clear winner is found (market unresolved or bad data).
fn derive_resolution(outcomes_json: Option<&str>, prices_json: Option<&str>) -> Option<String> {
    let outcomes = parse_json_str_array(outcomes_json.unwrap_or("[]"));
    let prices = parse_json_str_array(prices_json.unwrap_or("[]"));
    if outcomes.is_empty() || outcomes.len() != prices.len() {
        return None;
    }
    outcomes
        .into_iter()
        .zip(prices.iter())
        .find_map(|(name, price_str)| {
            let p: f64 = price_str.parse().ok()?;
            if (p - 1.0).abs() < 0.01 {
                Some(name)
            } else {
                None
            }
        })
}

/// The fee fields of a Gamma market.
#[derive(Deserialize)]
struct GammaFees {
    #[serde(rename = "feesEnabled", default)]
    fees_enabled: Option<bool>,
    #[serde(rename = "feeSchedule", default)]
    fee_schedule: Option<GammaFeeSchedule>,
}

#[derive(Deserialize)]
struct GammaFeeSchedule {
    #[serde(default)]
    rate: Option<serde_json::Value>,
}

impl GammaFees {
    /// The `rate` of the schedule; 0 when fees are off or there is none.
    fn taker_rate(&self) -> f64 {
        if self.fees_enabled != Some(true) {
            return 0.0;
        }
        self.fee_schedule
            .as_ref()
            .map(|s| value_to_f64_str(&s.rate))
            .unwrap_or(0.0)
    }
}

fn value_to_f64_str(v: &Option<serde_json::Value>) -> f64 {
    match v {
        Some(serde_json::Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(serde_json::Value::String(s)) => s.parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

fn parse_value_f64(v: &Option<serde_json::Value>) -> Option<f64> {
    match v {
        Some(serde_json::Value::Number(n)) => n.as_f64(),
        Some(serde_json::Value::String(s)) => s.parse().ok(),
        _ => None,
    }
}

fn parse_order_status(s: Option<&str>) -> OrderStatus {
    match s {
        Some("LIVE" | "OPEN") => OrderStatus::Live,
        Some("MATCHED" | "FILLED") => OrderStatus::Filled,
        // INVALID: the exchange voided it (seen when the wallet's cash fell
        // short); it is as gone as a cancelled one.
        Some("CANCELED" | "CANCELLED" | "INVALID") => OrderStatus::Cancelled,
        _ => OrderStatus::Unknown,
    }
}

fn urlencoded(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            ' ' => '+',
            c if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' => c,
            _ => c, // reqwest will handle further encoding if needed
        })
        .collect()
}
