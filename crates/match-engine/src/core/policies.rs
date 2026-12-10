use uuid::Uuid;

use crate::core::{
    storage::BookSide,
    types::{
        Amount, CancelReason, CoreConfig, OrderSide, Price, PriceKey, ProcessOrder, RejectReason,
        SelfTradeAction, TimeInForce,
    },
};

#[derive(Debug, Clone, Copy)]
pub struct PolicyChecker {
    config: CoreConfig,
}

impl PolicyChecker {
    pub fn new(config: CoreConfig) -> Self {
        Self { config }
    }

    pub fn check_order_amount(&self, order: &ProcessOrder) -> Result<(), RejectReason> {
        if !order.amount.is_positive() || order.amount > Amount::MAX_ORDER {
            return Err(RejectReason::InvalidAmount);
        }
        Ok(())
    }

    pub fn check_price_match(
        &self,
        side: OrderSide,
        maker_price: Price,
        aggressor_price: Price,
        is_market: bool,
    ) -> bool {
        if is_market {
            return true;
        }
        match side {
            OrderSide::Buy => maker_price <= aggressor_price,
            OrderSide::Sell => maker_price >= aggressor_price,
        }
    }

    pub fn check_liquidity<K: PriceKey>(
        &self,
        order: &ProcessOrder,
        book: &BookSide<K>,
    ) -> Result<(), CancelReason> {
        if !matches!(order.tif, TimeInForce::FOK) {
            return Ok(());
        }

        let book_liquidity = match self.config.self_trade_action {
            SelfTradeAction::Allow => book.get_all_liquidity(order.price),
            _ => book.get_non_self_liquidity(order.price, order.user_id),
        };

        if order.amount > book_liquidity {
            return Err(CancelReason::FokLiquidityShortage);
        }
        Ok(())
    }

    pub fn check_post_only_market(&self, order: &ProcessOrder) -> Result<(), RejectReason> {
        if order.post_only {
            return Err(RejectReason::PostOnlyViolation);
        }
        Ok(())
    }

    pub fn check_post_only_limit<K: PriceKey>(
        &self,
        order: &ProcessOrder,
        book: &BookSide<K>,
    ) -> Result<(), RejectReason> {
        if !order.post_only {
            return Ok(());
        }
        if !matches!(order.tif, TimeInForce::GTC) {
            return Err(RejectReason::PostOnlyViolation);
        }
        let crosses_book = match order.side {
            OrderSide::Buy => book.best_price().is_some_and(|p| order.price >= p),
            OrderSide::Sell => book.best_price().is_some_and(|p| order.price <= p),
        };
        if crosses_book {
            return Err(RejectReason::PostOnlyViolation);
        }
        Ok(())
    }

    pub fn check_order_price(&self, order: &ProcessOrder) -> Result<(), RejectReason> {
        if !order.price.is_positive() {
            return Err(RejectReason::InvalidPrice);
        }
        Ok(())
    }

    pub fn check_self_trade(&self, agressor_user_id: Uuid, order_user_id: Uuid) -> SelfTradeAction {
        if agressor_user_id == order_user_id {
            return self.config.self_trade_action;
        }
        SelfTradeAction::Allow
    }
}
