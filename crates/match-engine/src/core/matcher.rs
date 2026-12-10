use std::cmp::min;

use smallvec::SmallVec;

use crate::core::{
    policies::PolicyChecker,
    sequential::{Sequential, TradeId},
    storage::BookSide,
    types::{
        BookOrder, CoreEvent, CoreTrade, OrderSide, PriceKey, ProcessOrder, SelfTradeAction,
    },
};

pub struct Matcher {
    policy_checker: PolicyChecker,
}

impl Matcher {
    pub fn new(policy_checker: PolicyChecker) -> Self {
        Self { policy_checker }
    }

    pub fn hard_match<K: PriceKey>(
        &self,
        aggressor: &mut ProcessOrder,
        book: &mut BookSide<K>,
        trade_id: &mut TradeId,
    ) -> SmallVec<[CoreEvent; 16]> {
        let mut events: SmallVec<[CoreEvent; 16]> = SmallVec::new();

        let filter = |order: &BookOrder| {
            let self_trade_action = self
                .policy_checker
                .check_self_trade(aggressor.user_id, order.user_id);
            match self_trade_action {
                SelfTradeAction::Skip => false,
                SelfTradeAction::Allow => true,
                _ => true,
            }
        };

        while aggressor.amount.is_positive() {
            let (key, maker_order_ref) = match book.peek_best_entry(filter) {
                Some(entry) => entry,
                None => break,
            };

            let is_match = self.policy_checker.check_price_match(
                aggressor.side,
                maker_order_ref.price,
                aggressor.price,
                aggressor.is_market,
            );

            if !is_match {
                break;
            }

            let trade_amount = min(aggressor.amount, maker_order_ref.amount);
            let maker_order = match book.consume_at(key, trade_amount) {
                Some(o) => o,
                None => break,
            };

            let trade = CoreTrade {
                trade_id: trade_id.next(),
                maker_order_id: maker_order.order_id,
                amount: trade_amount,
                buyer_id: match aggressor.side {
                    OrderSide::Buy => aggressor.user_id,
                    OrderSide::Sell => maker_order.user_id,
                },
                seller_id: match aggressor.side {
                    OrderSide::Buy => maker_order.user_id,
                    OrderSide::Sell => aggressor.user_id,
                },
                price: maker_order.price,
            };

            events.push(CoreEvent::TradeExecuted(trade));

            aggressor.amount -= trade_amount;

            if maker_order.amount == trade_amount {
                events.push(CoreEvent::MakerFilled {
                    order_id: maker_order.order_id,
                });
            }
        }
        events
    }
}
