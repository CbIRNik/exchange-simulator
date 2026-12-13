use std::collections::VecDeque;

use match_engine::{Amount, ClientOrderId, OrderSide, Price};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    contract::{AmendOrderCmd, CancelOrderCmd, ExchangeRejectReason, PlaceOrderCmd, Symbol},
    market::MarketSpec,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    active_orders: FxHashMap<ClientOrderId, TrackedOrder>,
    closed_orders: FxHashMap<ClientOrderId, TrackedOrder>,
    closed_queue: VecDeque<ClientOrderId>,
    max_closed_orders: Option<usize>,
}

impl Oms {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_closed_orders(limit: usize) -> Self {
        Self {
            max_closed_orders: Some(limit),
            ..Self::default()
        }
    }

    pub fn set_max_closed_orders(&mut self, limit: Option<usize>) {
        self.max_closed_orders = limit;
        self.evict_closed_if_needed();
    }

    pub fn get(&self, client_order_id: ClientOrderId) -> Option<&TrackedOrder> {
        self.active_orders
            .get(&client_order_id)
            .or_else(|| self.closed_orders.get(&client_order_id))
    }

    pub fn open_orders(&self, user_id: Uuid, symbol: Option<&Symbol>) -> Vec<TrackedOrder> {
        let mut out: Vec<TrackedOrder> = self
            .active_orders
            .values()
            .filter(|o| o.user_id == user_id && symbol.is_none_or(|s| &o.symbol == s))
            .cloned()
            .collect();
        out.sort_by_key(|o| (o.created_at_ns, o.client_order_id));
        out
    }

    pub fn active_count(&self) -> usize {
        self.active_orders.len()
    }

    pub fn closed_count(&self) -> usize {
        self.closed_orders.len()
    }

    fn archive_closed(&mut self, order: TrackedOrder) {
        if self.max_closed_orders == Some(0) {
            return;
        }
        let cid = order.client_order_id;
        if self.closed_orders.insert(cid, order).is_none() {
            self.closed_queue.push_back(cid);
        }
        self.evict_closed_if_needed();
    }

    fn evict_closed_if_needed(&mut self) {
        let Some(limit) = self.max_closed_orders else {
            return;
        };
        while self.closed_queue.len() > limit {
            if let Some(oldest_cid) = self.closed_queue.pop_front() {
                self.closed_orders.remove(&oldest_cid);
            }
        }
    }

    pub fn pre_check_new_order(
        &self,
        cmd: &PlaceOrderCmd,
        spec: &MarketSpec,
    ) -> Result<(), ExchangeRejectReason> {
        if self.active_orders.contains_key(&cmd.client_order_id)
            || (!self.closed_orders.is_empty()
                && self.closed_orders.contains_key(&cmd.client_order_id))
        {
            return Err(ExchangeRejectReason::DuplicateClientOrderId);
        }
        if spec.lot_size > 1 && !cmd.amount.raw().is_multiple_of(spec.lot_size) {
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
        self.archive_closed(TrackedOrder {
            client_order_id: cmd.client_order_id,
            user_id: cmd.user_id,
            symbol: cmd.symbol.clone(),
            side: cmd.side,
            price,
            initial_amount: cmd.amount,
            remaining_amount: Amount::ZERO,
            status: OrderStatus::Rejected(reason),
            created_at_ns: ts_ns,
        });
    }

    pub fn record_placed(
        &mut self,
        cmd: &PlaceOrderCmd,
        remaining_amount: Amount,
        price: Price,
        ts_ns: u64,
    ) {
        let status = if remaining_amount.is_zero() {
            OrderStatus::Filled
        } else if remaining_amount < cmd.amount {
            OrderStatus::PartiallyFilled
        } else {
            OrderStatus::Open
        };
        let tracked = TrackedOrder {
            client_order_id: cmd.client_order_id,
            user_id: cmd.user_id,
            symbol: cmd.symbol.clone(),
            side: cmd.side,
            price: Some(price),
            initial_amount: cmd.amount,
            remaining_amount,
            status,
            created_at_ns: ts_ns,
        };
        if tracked.status.is_active() {
            self.active_orders.insert(cmd.client_order_id, tracked);
        } else {
            self.archive_closed(tracked);
        }
    }

    pub fn record_terminal_taker(&mut self, cmd: &PlaceOrderCmd, status: OrderStatus, ts_ns: u64) {
        let price = match cmd.order_type {
            match_engine::OrderType::Limit { price, .. } => Some(price),
            match_engine::OrderType::Market => None,
        };
        self.archive_closed(TrackedOrder {
            client_order_id: cmd.client_order_id,
            user_id: cmd.user_id,
            symbol: cmd.symbol.clone(),
            side: cmd.side,
            price,
            initial_amount: cmd.amount,
            remaining_amount: Amount::ZERO,
            status,
            created_at_ns: ts_ns,
        });
    }

    pub fn on_maker_fill(&mut self, maker_order_id: ClientOrderId, filled: Amount) -> OrderSide {
        let order = self
            .active_orders
            .get_mut(&maker_order_id)
            .expect("resting maker must exist in OMS active orders");
        order.remaining_amount -= filled;
        let side = order.side;
        if order.remaining_amount.is_zero() {
            let mut completed = self
                .active_orders
                .remove(&maker_order_id)
                .expect("checked active order");
            completed.status = OrderStatus::Filled;
            self.archive_closed(completed);
        } else {
            order.status = OrderStatus::PartiallyFilled;
        }
        side
    }

    pub fn open_sell_amount(&self, user_id: Uuid, symbol: &Symbol) -> u128 {
        if self.active_orders.is_empty() {
            return 0;
        }
        self.active_orders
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
            .get(cmd.client_order_id)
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
        if let Some(mut order) = self.active_orders.remove(&client_order_id) {
            order.remaining_amount = Amount::ZERO;
            order.status = OrderStatus::Cancelled;
            self.archive_closed(order);
        }
    }

    pub fn pre_check_amend(
        &self,
        cmd: &AmendOrderCmd,
        spec: &MarketSpec,
    ) -> Result<&TrackedOrder, ExchangeRejectReason> {
        let order = self
            .get(cmd.client_order_id)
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
        if let Some(new_amount) = cmd.new_amount
            && spec.lot_size > 1
            && !new_amount.raw().is_multiple_of(spec.lot_size)
        {
            return Err(ExchangeRejectReason::InvalidLotSize);
        }
        Ok(order)
    }

    pub fn apply_amended(
        &mut self,
        client_order_id: ClientOrderId,
        new_remaining: Amount,
        new_price: Price,
    ) {
        if let Some(order) = self.active_orders.get_mut(&client_order_id) {
            order.remaining_amount = new_remaining;
            order.price = Some(new_price);
            if new_remaining > order.initial_amount {
                order.initial_amount = new_remaining;
            }
            order.status = if new_remaining < order.initial_amount {
                OrderStatus::PartiallyFilled
            } else {
                OrderStatus::Open
            };
        }
    }

    pub fn mark_filled(&mut self, client_order_id: ClientOrderId) {
        if let Some(mut order) = self.active_orders.remove(&client_order_id) {
            order.remaining_amount = Amount::ZERO;
            order.status = OrderStatus::Filled;
            self.archive_closed(order);
        }
    }
}
