pub mod adapter;
mod core;

pub use crate::adapter::{
    MatchEngine,
    external::{ClientOrderId, EngineConfig, EngineEvent, IncomingOrder, OrderType, Price, Trade},
    logger::{Log, LogDiff, Logger, TestReport},
};
pub use crate::core::{
    sequential::TradeId,
    types::{
        Amount, CancelReason, FixedPoint, OrderSide, RejectReason, SelfTradeAction, TimeInForce,
    },
};
