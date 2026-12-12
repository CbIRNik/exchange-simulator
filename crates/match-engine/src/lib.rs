pub mod adapter;
mod core;

pub use crate::adapter::{
    MatchEngine,
    contract::Engine,
    external::{
        ClientOrderId, DEFAULT_PRICE_SCALE, EngineConfig, EngineConfigError, EngineEvent,
        IncomingOrder, MAX_PRICE_SCALE, OrderType, Price, Trade,
    },
    logger::{Log, LogDiff, Logger, TestReport},
    public_data::{Bbo, OrderBookSnapshot, PriceLevel, PublicTrade},
};
pub use crate::core::{
    sequential::TradeId,
    types::{
        Amount, CancelReason, FixedPoint, OrderSide, RejectReason, SelfTradeAction, TimeInForce,
    },
};
