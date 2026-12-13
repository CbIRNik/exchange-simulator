use std::{fmt, sync::Arc};

use match_engine::{
    Amount, Bbo, CancelReason, ClientOrderId, OrderBookSnapshot, OrderSide, OrderType, Price,
    PublicTrade, RejectReason, TradeId,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

use crate::oms::TrackedOrder;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Asset(pub Arc<str>);

impl From<&str> for Asset {
    fn from(s: &str) -> Self {
        Self(Arc::from(s))
    }
}

impl From<String> for Asset {
    fn from(s: String) -> Self {
        Self(Arc::from(s))
    }
}

impl AsRef<str> for Asset {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Asset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for Asset {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Asset {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(Self(Arc::from(s)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Symbol(pub Arc<str>);

impl From<&str> for Symbol {
    fn from(s: &str) -> Self {
        Self(Arc::from(s))
    }
}

impl From<String> for Symbol {
    fn from(s: String) -> Self {
        Self(Arc::from(s))
    }
}

impl AsRef<str> for Symbol {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for Symbol {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Symbol {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(Self(Arc::from(s)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Balance {
    pub available: Decimal,
    pub locked: Decimal,
}

impl Balance {
    pub fn total(self) -> Decimal {
        self.available + self.locked
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaceOrderCmd {
    pub symbol: Symbol,
    pub client_order_id: ClientOrderId,
    pub user_id: Uuid,
    pub side: OrderSide,
    pub amount: Amount,
    pub order_type: OrderType,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelOrderCmd {
    pub symbol: Symbol,
    pub client_order_id: ClientOrderId,
    pub user_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AmendOrderCmd {
    pub symbol: Symbol,
    pub client_order_id: ClientOrderId,
    pub user_id: Uuid,
    pub new_amount: Option<Amount>,
    pub new_price: Option<Price>,
    pub post_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelAllCmd {
    pub user_id: Uuid,
    pub symbol: Option<Symbol>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExchangeRejectReason {
    SymbolNotFound,
    DuplicateClientOrderId,
    InvalidLotSize,
    InsufficientBalance,
    OrderNotFound,
    Unauthorized,
    OrderAlreadyClosed,
    Engine(RejectReason),
}

impl fmt::Display for ExchangeRejectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SymbolNotFound => write!(f, "SymbolNotFound"),
            Self::DuplicateClientOrderId => write!(f, "DuplicateClientOrderId"),
            Self::InvalidLotSize => write!(f, "InvalidLotSize"),
            Self::InsufficientBalance => write!(f, "InsufficientBalance"),
            Self::OrderNotFound => write!(f, "OrderNotFound"),
            Self::Unauthorized => write!(f, "Unauthorized"),
            Self::OrderAlreadyClosed => write!(f, "OrderAlreadyClosed"),
            Self::Engine(reason) => write!(f, "{reason}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderRole {
    Maker,
    Taker,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExecEvent {
    Placed {
        order_id: ClientOrderId,
        side: OrderSide,
        amount: Amount,
        price: Price,
    },
    Amended {
        order_id: ClientOrderId,
        side: OrderSide,
        amount: Amount,
        price: Price,
    },
    Trade {
        trade_id: TradeId,
        order_id: ClientOrderId,
        role: OrderRole,
        side: OrderSide,
        price: Price,
        amount: Amount,
        fee: Decimal,
        fee_asset: Asset,
    },
    Cancelled {
        order_id: ClientOrderId,
        remaining_amount: Amount,
        reason: CancelReason,
    },
    Rejected {
        order_id: ClientOrderId,
        reason: ExchangeRejectReason,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionReport {
    pub seq: u64,
    pub ts_ns: u64,
    pub user_id: Uuid,
    pub symbol: Symbol,
    pub event: ExecEvent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarketPayload {
    Trade(PublicTrade),
    Bbo(Bbo),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketEvent {
    pub seq: u64,
    pub ts_ns: u64,
    pub symbol: Symbol,
    pub payload: MarketPayload,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExchangeOutput {
    pub seq: u64,
    pub ts_ns: u64,
    pub reports: Vec<ExecutionReport>,
    pub market_events: Vec<MarketEvent>,
}

/// Core contract implemented by an exchange and consumed by `Gateway`.
/// Implementations are synchronous and latency-agnostic.
pub trait Exchange {
    fn place_order(&mut self, cmd: PlaceOrderCmd) -> ExchangeOutput;
    fn cancel_order(&mut self, cmd: CancelOrderCmd) -> ExchangeOutput;
    fn amend_order(&mut self, cmd: AmendOrderCmd) -> ExchangeOutput;
    fn cancel_all(&mut self, cmd: CancelAllCmd) -> ExchangeOutput;
    fn bbo(&self, symbol: &Symbol) -> Option<Bbo>;
    fn depth(&self, symbol: &Symbol, limit: usize) -> Option<OrderBookSnapshot>;
    fn balance(&self, user_id: Uuid, asset: &Asset) -> Option<Balance>;
    fn open_orders(&self, user_id: Uuid, symbol: Option<&Symbol>) -> Vec<TrackedOrder>;
}
