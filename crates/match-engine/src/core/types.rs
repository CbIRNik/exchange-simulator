use std::{
    cmp::Reverse,
    iter::Sum,
    ops::{Add, AddAssign, Sub, SubAssign},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::core::sequential::{OrderId, TradeId};

/// Common fixed-point arithmetic and validation contract for core scalar types.
pub trait FixedPoint:
    Copy
    + Eq
    + Ord
    + Add<Output = Self>
    + Sub<Output = Self>
    + AddAssign
    + SubAssign
    + Sum
{
    const ZERO: Self;
    const MAX: Self;

    fn is_zero(self) -> bool;
    fn is_positive(self) -> bool;
    fn checked_add(self, rhs: Self) -> Option<Self>;
    fn checked_sub(self, rhs: Self) -> Option<Self>;
    fn saturating_add(self, rhs: Self) -> Self;
    fn saturating_sub(self, rhs: Self) -> Self;
}

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Price(pub u128);

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Amount(pub u128);

impl_fixed_point!(Price(u128), Amount(u128));

impl Amount {
    pub const MAX_ORDER: Self = Self(u64::MAX as u128);
}

#[derive(Debug, Clone, Copy)]
pub struct CoreConfig {
    pub self_trade_action: SelfTradeAction,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            self_trade_action: SelfTradeAction::Skip,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderSide {
    Buy,
    Sell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimeInForce {
    GTC, // Good Till Cancelled
    IOC, // Immediate Or Cancel
    FOK, // Fill Or Kill
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SelfTradeAction {
    CancelBoth,
    CancelMaker,
    CancelTaker,
    Allow,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CancelReason {
    UserRequest,
    IocExpired,
    FokLiquidityShortage,
}

impl std::fmt::Display for CancelReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CancelReason::UserRequest => write!(f, "UserRequest"),
            CancelReason::IocExpired => write!(f, "IocExpired"),
            CancelReason::FokLiquidityShortage => write!(f, "FokLiquidityShortage"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectReason {
    PostOnlyViolation,
    InvalidPrice,
    InvalidTickSize,
    InvalidAmount,
    SymbolNotFound,
}

impl std::fmt::Display for RejectReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RejectReason::PostOnlyViolation => write!(f, "PostOnlyViolation"),
            RejectReason::InvalidPrice => write!(f, "InvalidPrice"),
            RejectReason::InvalidTickSize => write!(f, "InvalidTickSize"),
            RejectReason::InvalidAmount => write!(f, "InvalidAmount"),
            RejectReason::SymbolNotFound => write!(f, "SymbolNotFound"),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CoreOrder {
    pub user_id: Uuid,
    pub side: OrderSide,
    pub amount: Amount,
    pub price: Price,
    pub post_only: bool,
    pub is_market: bool,
    pub tif: TimeInForce,
}

#[derive(Debug, Clone, Copy)]
pub struct ProcessOrder {
    pub order_id: OrderId,
    pub user_id: Uuid,
    pub side: OrderSide,
    pub amount: Amount,
    pub price: Price,
    pub post_only: bool,
    pub is_market: bool,
    pub tif: TimeInForce,
}

impl ProcessOrder {
    pub fn from_core(order: CoreOrder, order_id: OrderId) -> Self {
        ProcessOrder {
            order_id,
            user_id: order.user_id,
            side: order.side,
            amount: order.amount,
            price: order.price,
            post_only: order.post_only,
            is_market: order.is_market,
            tif: order.tif,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct BookOrder {
    pub order_id: OrderId,
    pub user_id: Uuid,
    pub price: Price,
    pub amount: Amount,
}

#[derive(Debug, Clone, Copy)]
pub struct CoreTrade {
    pub trade_id: TradeId,
    pub maker_order_id: OrderId,
    pub buyer_id: Uuid,
    pub seller_id: Uuid,
    pub price: Price,
    pub amount: Amount,
}

#[derive(Debug, Clone, Copy)]
pub enum CoreEvent {
    OrderPlaced {
        order_id: OrderId,
        amount: Amount,
        price: Price,
        side: OrderSide,
    },
    TradeExecuted(CoreTrade),
    MakerFilled {
        order_id: OrderId,
    },
    OrderCancelled {
        order_id: OrderId,
        remaining_amount: Amount,
        reason: CancelReason,
    },
    OrderRejected {
        reason: RejectReason,
    },
}

pub trait PriceKey: Ord + Copy + Clone {
    fn from_price(price: Price) -> Self;
    fn as_price(&self) -> Price;
}

impl PriceKey for Price {
    fn as_price(&self) -> Price {
        *self
    }
    fn from_price(price: Price) -> Self {
        price
    }
}

impl PriceKey for Reverse<Price> {
    fn as_price(&self) -> Price {
        self.0
    }
    fn from_price(price: Price) -> Self {
        Reverse(price)
    }
}
