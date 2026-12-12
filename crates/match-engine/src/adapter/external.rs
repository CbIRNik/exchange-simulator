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

pub const DEFAULT_PRICE_SCALE: u32 = 8;
pub const MAX_PRICE_SCALE: u32 = 18;
const MAX_DECIMAL_MANTISSA: i128 = (1_i128 << 96) - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineConfigError {
    InvalidPriceScale(u32),
    InvalidTickSize,
}

impl std::fmt::Display for EngineConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineConfigError::InvalidPriceScale(scale) => {
                write!(f, "price_scale {scale} exceeds max {MAX_PRICE_SCALE}")
            }
            EngineConfigError::InvalidTickSize => {
                write!(f, "tick_size must be positive and fit into price_scale")
            }
        }
    }
}

impl std::error::Error for EngineConfigError {}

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

pub fn decimal_to_core_price(price: Price, price_scale: u32) -> Result<CorePrice, RejectReason> {
    if price_scale > MAX_PRICE_SCALE {
        return Err(RejectReason::InvalidPrice);
    }
    let norm = price.0.normalize();
    if norm.is_sign_negative() || norm.scale() > price_scale {
        return Err(RejectReason::InvalidPrice);
    }

    let factor = 10_i128.pow(price_scale - norm.scale());
    let scaled = norm
        .mantissa()
        .checked_mul(factor)
        .filter(|&v| v <= MAX_DECIMAL_MANTISSA)
        .ok_or(RejectReason::InvalidPrice)?;

    u128::try_from(scaled)
        .map(CorePrice::new)
        .map_err(|_| RejectReason::InvalidPrice)
}

pub fn core_price_to_decimal(price: CorePrice, price_scale: u32) -> Price {
    let value = i128::try_from(price.raw()).expect("core price fits into i128");
    Price(Decimal::from_i128_with_scale(value, price_scale).normalize())
}

#[derive(Debug, Clone, Copy)]
pub struct EngineConfig {
    pub self_trade_action: SelfTradeAction,
    pub price_scale: u32,
    pub tick_size: Option<Price>,
}

impl EngineConfig {
    pub fn with_self_trade_action(mut self, self_trade_action: SelfTradeAction) -> Self {
        self.self_trade_action = self_trade_action;
        self
    }

    pub fn with_price_scale(mut self, price_scale: u32) -> Self {
        self.price_scale = price_scale;
        self
    }

    pub fn with_tick_size(mut self, tick_size: Price) -> Self {
        self.tick_size = Some(tick_size);
        self
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            self_trade_action: SelfTradeAction::Skip,
            price_scale: DEFAULT_PRICE_SCALE,
            tick_size: None,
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

pub(crate) fn to_core_order(
    order: &IncomingOrder,
    price_scale: u32,
    core_tick_size: u128,
) -> Result<CoreOrder, RejectReason> {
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
        } => {
            let core_price = decimal_to_core_price(price, price_scale)?;
            if !core_price.is_positive() {
                return Err(RejectReason::InvalidPrice);
            }
            if core_price.raw() % core_tick_size != 0 {
                return Err(RejectReason::InvalidTickSize);
            }
            Ok(CoreOrder {
                user_id: order.user_id,
                side: order.side,
                amount: order.amount,
                price: core_price,
                post_only,
                is_market: false,
                tif,
            })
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
