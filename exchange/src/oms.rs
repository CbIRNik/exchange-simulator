use match_engine::{Amount, ClientOrderId, OrderSide, Price};
use rustc_hash::FxHashMap;
use uuid::Uuid;

use crate::{
    contract::{CancelOrderCmd, ExchangeRejectReason, PlaceOrderCmd, Symbol},
    market::MarketSpec,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderStatus {
    Open,
    PartiallyFilled,
    Filled,
    Cancelled,
    Rejected(ExchangeRejectReason),
}

impl OrderStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Open | Self::PartiallyFilled)
    }
}

#[derive(Debug, Clone)]
pub struct TrackedOrder {
    pub client_order_id: ClientOrderId,
    pub user_id: Uuid,
    pub symbol: Symbol,
    pub side: OrderSide,
    pub price: Option<Price>,
    pub initial_amount: Amount,
    pub remaining_amount: Amount,
    pub status: OrderStatus,
    pub created_at_ns: u64,
}

#[derive(Default)]
pub struct Oms {
    orders: FxHashMap<ClientOrderId, TrackedOrder>,
}

impl Oms {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, client_order_id: ClientOrderId) -> Option<&TrackedOrder> {
        self.orders.get(&client_order_id)
    }

    pub fn pre_check_new_order(
        &self,
        cmd: &PlaceOrderCmd,
        spec: &MarketSpec,
    ) -> Result<(), ExchangeRejectReason> {
        if self.orders.contains_key(&cmd.client_order_id) {
            return Err(ExchangeRejectReason::DuplicateClientOrderId);
        }
        if spec.lot_size > 1 && cmd.amount.raw() % spec.lot_size != 0 {
            return Err(ExchangeRejectReason::InvalidLotSize);
        }
        Ok(())
    }

    pub fn record_rejected(&mut self, cmd: &PlaceOrderCmd, reason: ExchangeRejectReason, ts_ns: u64) {
        if matches!(reason, ExchangeRejectReason::DuplicateClientOrderId) {
            return;
        }
        let price = match cmd.order_type {
            match_engine::OrderType::Limit { price, .. } => Some(price),
            match_engine::OrderType::Market => None,
        };
        self.orders.insert(
            cmd.client_order_id,
            TrackedOrder {
                client_order_id: cmd.client_order_id,
                user_id: cmd.user_id,
                symbol: cmd.symbol.clone(),
                side: cmd.side,
                price,
                initial_amount: cmd.amount,
                remaining_amount: Amount::ZERO,
                status: OrderStatus::Rejected(reason),
                created_at_ns: ts_ns,
            },
        );
    }

    pub fn record_placed(
        &mut self,
        cmd: &PlaceOrderCmd,
        remaining_amount: Amount,
        price: Price,
        ts_ns: u64,
    ) {
        let status = if remaining_amount < cmd.amount {
            OrderStatus::PartiallyFilled
        } else {
            OrderStatus::Open
        };
        self.orders.insert(
            cmd.client_order_id,
            TrackedOrder {
                client_order_id: cmd.client_order_id,
                user_id: cmd.user_id,
                symbol: cmd.symbol.clone(),
                side: cmd.side,
                price: Some(price),
                initial_amount: cmd.amount,
                remaining_amount,
                status,
                created_at_ns: ts_ns,
            },
        );
    }

    pub fn record_terminal_taker(&mut self, cmd: &PlaceOrderCmd, status: OrderStatus, ts_ns: u64) {
        let price = match cmd.order_type {
            match_engine::OrderType::Limit { price, .. } => Some(price),
            match_engine::OrderType::Market => None,
        };
        self.orders.insert(
            cmd.client_order_id,
            TrackedOrder {
                client_order_id: cmd.client_order_id,
                user_id: cmd.user_id,
                symbol: cmd.symbol.clone(),
                side: cmd.side,
                price,
                initial_amount: cmd.amount,
                remaining_amount: Amount::ZERO,
                status,
                created_at_ns: ts_ns,
            },
        );
    }

    pub fn on_maker_fill(&mut self, maker_order_id: ClientOrderId, filled: Amount) -> OrderSide {
        let order = self
            .orders
            .get_mut(&maker_order_id)
            .expect("resting maker must exist in OMS");
        order.remaining_amount -= filled;
        if order.remaining_amount.is_zero() {
            order.status = OrderStatus::Filled;
        } else {
            order.status = OrderStatus::PartiallyFilled;
        }
        order.side
    }

    pub fn open_sell_amount(&self, user_id: Uuid, symbol: &Symbol) -> u128 {
        self.orders
            .values()
            .filter(|o| {
                o.user_id == user_id
                    && o.symbol == *symbol
                    && matches!(o.side, OrderSide::Sell)
                    && o.status.is_active()
            })
            .map(|o| o.remaining_amount.raw())
            .sum()
    }

    pub fn pre_check_cancel(&self, cmd: &CancelOrderCmd) -> Result<&TrackedOrder, ExchangeRejectReason> {
        let order = self
            .orders
            .get(&cmd.client_order_id)
            .ok_or(ExchangeRejectReason::OrderNotFound)?;
        if order.symbol != cmd.symbol {
            return Err(ExchangeRejectReason::OrderNotFound);
        }
        if order.user_id != cmd.user_id {
            return Err(ExchangeRejectReason::Unauthorized);
        }
        if !order.status.is_active() {
            return Err(ExchangeRejectReason::OrderAlreadyClosed);
        }
        Ok(order)
    }

    pub fn mark_cancelled(&mut self, client_order_id: ClientOrderId) {
        if let Some(order) = self.orders.get_mut(&client_order_id) {
            order.remaining_amount = Amount::ZERO;
            order.status = OrderStatus::Cancelled;
        }
    }
}
