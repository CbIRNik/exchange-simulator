use match_engine::{DEFAULT_PRICE_SCALE, Engine, EngineConfig, MatchEngine, Price, SelfTradeAction};

use crate::contract::{Asset, Symbol};

#[derive(Debug, Clone)]
pub struct MarketSpec {
    pub symbol: Symbol,
    pub base_asset: Asset,
    pub quote_asset: Asset,
    pub price_scale: u32,
    pub amount_scale: u32,
    pub tick_size: Option<Price>,
    /// Minimum order quantity step in raw `Amount` units (`0` or `1` disables step restriction).
    pub lot_size: u128,
    pub self_trade_action: SelfTradeAction,
}

impl MarketSpec {
    pub fn new(symbol: impl Into<Symbol>, base: impl Into<Asset>, quote: impl Into<Asset>) -> Self {
        Self {
            symbol: symbol.into(),
            base_asset: base.into(),
            quote_asset: quote.into(),
            price_scale: DEFAULT_PRICE_SCALE,
            amount_scale: 6,
            tick_size: None,
            lot_size: 1,
            self_trade_action: SelfTradeAction::Skip,
        }
    }

    pub fn engine_config(&self) -> EngineConfig {
        EngineConfig {
            self_trade_action: self.self_trade_action,
            price_scale: self.price_scale,
            tick_size: self.tick_size,
        }
    }
}

pub struct Market<E: Engine = MatchEngine> {
    pub spec: MarketSpec,
    pub engine: E,
}

impl Market<MatchEngine> {
    pub fn new(spec: MarketSpec) -> Result<Self, match_engine::EngineConfigError> {
        let engine = MatchEngine::try_new(spec.engine_config())?;
        Ok(Self { spec, engine })
    }
}

impl<E: Engine> Market<E> {
    pub fn with_engine(spec: MarketSpec, engine: E) -> Self {
        Self { spec, engine }
    }
}
