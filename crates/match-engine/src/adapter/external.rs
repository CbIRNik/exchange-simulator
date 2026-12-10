use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::core::{
    sequential::TradeId,
    types::{
        Amount, CancelReason, CoreConfig, CoreOrder, OrderSide, Price as CorePrice, RejectReason,
        SelfTradeAction, TimeInForce,
    },
};

pub type ClientOrderId = Uuid;

pub const PRICE_SCALE: u32 = 8;
const MAX_DECIMAL_MANTISSA: i128 = (1_i128 << 96) - 1;

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    Default,
)]
#[serde(transparent)]
pub struct Price(pub Decimal);

pub fn decimal_to_core_price(price: Price) -> Result<CorePrice, RejectReason> {
    let norm = price.0.normalize();
    if norm.is_sign_negative() || norm.scale() > PRICE_SCALE {
        return Err(RejectReason::InvalidPrice);
    }

    let factor = 10_i128.pow(PRICE_SCALE - norm.scale());
    let scaled = norm
        .mantissa()
        .checked_mul(factor)
        .filter(|&v| v <= MAX_DECIMAL_MANTISSA)
        .ok_or(RejectReason::InvalidPrice)?;

    u128::try_from(scaled)
        .map(CorePrice::new)
        .map_err(|_| RejectReason::InvalidPrice)
}

pub fn core_price_to_decimal(price: CorePrice) -> Price {
    let value = i128::try_from(price.raw()).expect("core price fits into i128");
    Price(Decimal::from_i128_with_scale(value, PRICE_SCALE).normalize())
}

#[derive(Debug, Clone, Copy)]
pub struct EngineConfig {
    pub self_trade_action: SelfTradeAction,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            self_trade_action: SelfTradeAction::Skip,
        }
    }
}

impl From<&EngineConfig> for CoreConfig {
    fn from(config: &EngineConfig) -> Self {
        CoreConfig {
            self_trade_action: config.self_trade_action,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum OrderType {
    Market,
    Limit {
        post_only: bool,
        price: Price,
        tif: TimeInForce,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncomingOrder {
    pub client_order_id: ClientOrderId,
    pub user_id: Uuid,
    pub side: OrderSide,
    pub amount: Amount,
    pub order_type: OrderType,
}

impl TryFrom<&IncomingOrder> for CoreOrder {
    type Error = RejectReason;

    fn try_from(order: &IncomingOrder) -> Result<Self, Self::Error> {
        if !order.amount.is_positive() || order.amount > Amount::MAX_ORDER {
            return Err(RejectReason::InvalidAmount);
        }

        match order.order_type {
            OrderType::Market => Ok(CoreOrder {
                user_id: order.user_id,
                side: order.side,
                amount: order.amount,
                price: CorePrice::ZERO,
                post_only: false,
                is_market: true,
                tif: TimeInForce::GTC,
            }),
            OrderType::Limit {
                post_only,
                price,
                tif,
            } => Ok(CoreOrder {
                user_id: order.user_id,
                side: order.side,
                amount: order.amount,
                price: decimal_to_core_price(price)?,
                post_only,
                is_market: false,
                tif,
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Trade {
    pub amount: Amount,
    pub buyer_id: Uuid,
    pub price: Price,
    pub seller_id: Uuid,
    pub trade_id: TradeId,
    pub maker_order_id: ClientOrderId,
    pub taker_order_id: ClientOrderId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum EngineEvent {
    OrderPlaced {
        order_id: ClientOrderId,
        amount: Amount,
        price: Price,
        side: OrderSide,
    },
    TradeExecuted(Trade),
    OrderCancelled {
        order_id: ClientOrderId,
        remaining_amount: Amount,
        reason: CancelReason,
    },
    OrderRejected {
        order_id: ClientOrderId,
        reason: RejectReason,
    },
}
