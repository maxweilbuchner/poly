//! Market discovery for the Mirror bot — reuses the weather bot's full
//! temperature-ladder discovery and keeps only the one city we mirror.

use crate::types::Market;
use crate::weatherbot::discover::{discover_open_temp_markets, WeatherBotMarket};

/// Discover open temperature ladders for a single ICAO (e.g. Wuhan = `ZHHH`).
pub fn discover_city_ladders(markets: &[Market], icao: &str) -> Vec<WeatherBotMarket> {
    discover_open_temp_markets(markets)
        .into_iter()
        .filter(|m| m.icao.eq_ignore_ascii_case(icao))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Market, MarketStatus, Outcome};

    fn mkt(question: &str, slug: &str, desc: &str, cond: &str) -> Market {
        let outcome = |name: &str, tid: &str| Outcome {
            name: name.into(),
            token_id: tid.into(),
            price: 0.0,
            bid: 0.0,
            ask: 0.0,
            bid_depth: 0.0,
            ask_depth: 0.0,
        };
        Market {
            condition_id: cond.into(),
            question: question.to_string(),
            description: Some(desc.to_string()),
            slug: slug.to_string(),
            group_slug: String::new(),
            status: MarketStatus::Active,
            end_date: None,
            volume: 0.0,
            liquidity: 0.0,
            outcomes: vec![outcome("Yes", "y"), outcome("No", "n")],
            category: None,
            tags: Vec::new(),
            neg_risk: false,
        }
    }

    #[test]
    fn keeps_only_target_city() {
        let wuhan = "https://www.wunderground.com/history/daily/cn/wuhan/ZHHH";
        let shanghai = "https://www.wunderground.com/history/daily/cn/shanghai/ZSPD";
        let markets = vec![
            mkt(
                "Will the highest temperature in Wuhan be 27°C on May 28?",
                "highest-temperature-in-wuhan-on-may-28-2026-27c",
                wuhan,
                "0xw27",
            ),
            mkt(
                "Will the highest temperature in Wuhan be 28°C on May 28?",
                "highest-temperature-in-wuhan-on-may-28-2026-28c",
                wuhan,
                "0xw28",
            ),
            mkt(
                "Will the highest temperature in Shanghai be 24°C on May 28?",
                "highest-temperature-in-shanghai-on-may-28-2026-24c",
                shanghai,
                "0xs24",
            ),
        ];
        let got = discover_city_ladders(&markets, "ZHHH");
        assert_eq!(got.len(), 1, "one Wuhan ladder, Shanghai excluded");
        assert_eq!(got[0].icao, "ZHHH");
        assert_eq!(got[0].city, "Wuhan");
    }
}
