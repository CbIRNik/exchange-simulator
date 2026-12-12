use serde::{Deserialize, Serialize};

use crate::{
    adapter::external::{Price, Trade},
    core::{
        sequential::TradeId,
        types::{Amount, OrderSide},
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriceLevel {
    pub price: Price,
    pub amount: Amount,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Bbo {
    pub bid: Option<PriceLevel>,
    pub ask: Option<PriceLevel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OrderBookSnapshot {
    pub bids: Vec<PriceLevel>,
    pub asks: Vec<PriceLevel>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicTrade {
    pub trade_id: TradeId,
    pub price: Price,
    pub amount: Amount,
    pub aggressor_side: OrderSide,
}

impl PublicTrade {
    pub fn from_trade(trade: &Trade, aggressor_side: OrderSide) -> Self {
        Self {
            trade_id: trade.trade_id,
            price: trade.price,
            amount: trade.amount,
            aggressor_side,
        }
    }
}
