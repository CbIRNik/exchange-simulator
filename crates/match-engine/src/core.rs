#[macro_use]
mod macros;

pub mod contract;
pub mod matcher;
pub mod policies;
pub mod sequential;
pub mod storage;
pub mod types;

use std::cmp::Reverse;

use smallvec::{SmallVec, smallvec};

use crate::core::{
    contract::Core,
    matcher::Matcher,
    policies::PolicyChecker,
    sequential::{OrderId, Sequential, TradeId},
    storage::BookSide,
    types::{
        Amount, BookOrder, CancelReason, CoreConfig, CoreEvent, CoreOrder, OrderSide, Price,
        ProcessOrder, TimeInForce,
    },
};

pub struct CoreEngine {
    pub config: CoreConfig,
    asks: BookSide<Price>,
    bids: BookSide<Reverse<Price>>,
    trade_id: TradeId,
    order_id: OrderId,
    matcher: Matcher,
    policy_checker: PolicyChecker,
}

impl Default for CoreEngine {
    fn default() -> Self {
        Self::new(CoreConfig::default())
    }
}

impl CoreEngine {
    pub fn new(config: CoreConfig) -> Self {
        let policy_checker = PolicyChecker::new(config);
        Self {
            config,
            asks: BookSide::new(),
            bids: BookSide::new(),
            trade_id: TradeId::default(),
            order_id: OrderId::default(),
            matcher: Matcher::new(policy_checker),
            policy_checker,
        }
    }

    pub fn process(&mut self, order: CoreOrder) -> SmallVec<[CoreEvent; 16]> {
        let process_order = &mut ProcessOrder::from_core(order, self.order_id.get());
        if let Err(reason) = self.policy_checker.check_order_amount(process_order) {
            return smallvec![CoreEvent::OrderRejected { reason }];
        }

        if process_order.is_market {
            self.handle_market(process_order)
        } else {
            self.handle_limit(process_order)
        }
    }

    pub fn cancel(&mut self, order_id: OrderId, side: OrderSide) -> Option<CoreEvent> {
        let removed = match side {
            OrderSide::Buy => self.bids.remove(order_id),
            OrderSide::Sell => self.asks.remove(order_id),
        }?;

        Some(CoreEvent::OrderCancelled {
            order_id: removed.order_id,
            remaining_amount: removed.amount,
            reason: CancelReason::UserRequest,
        })
    }

    pub fn bids(&self) -> &BookSide<Reverse<Price>> {
        &self.bids
    }

    pub fn asks(&self) -> &BookSide<Price> {
        &self.asks
    }

    fn handle_market(&mut self, order: &mut ProcessOrder) -> SmallVec<[CoreEvent; 16]> {
        if let Err(reason) = self.policy_checker.check_post_only_market(order) {
            return smallvec![CoreEvent::OrderRejected { reason }];
        }

        let mut events = match order.side {
            OrderSide::Buy => self
                .matcher
                .hard_match(order, &mut self.asks, &mut self.trade_id),
            OrderSide::Sell => self
                .matcher
                .hard_match(order, &mut self.bids, &mut self.trade_id),
        };

        if order.amount.is_positive() {
            events.push(CoreEvent::OrderCancelled {
                order_id: order.order_id,
                remaining_amount: order.amount,
                reason: CancelReason::IocExpired,
            });
        }
        events
    }

    fn handle_limit(&mut self, order: &mut ProcessOrder) -> SmallVec<[CoreEvent; 16]> {
        if let Err(reason) = self.policy_checker.check_order_price(order) {
            return smallvec![CoreEvent::OrderRejected { reason }];
        }

        let post_only_check = match order.side {
            OrderSide::Buy => self.policy_checker.check_post_only_limit(order, &self.asks),
            OrderSide::Sell => self.policy_checker.check_post_only_limit(order, &self.bids),
        };
        if let Err(reason) = post_only_check {
            return smallvec![CoreEvent::OrderRejected { reason }];
        }

        let liquidity_check = match order.side {
            OrderSide::Buy => self.policy_checker.check_liquidity(order, &self.asks),
            OrderSide::Sell => self.policy_checker.check_liquidity(order, &self.bids),
        };
        if let Err(reason) = liquidity_check {
            return smallvec![CoreEvent::OrderCancelled {
                order_id: order.order_id,
                remaining_amount: order.amount,
                reason,
            }];
        }

        let mut events = match order.side {
            OrderSide::Buy => self
                .matcher
                .hard_match(order, &mut self.asks, &mut self.trade_id),
            OrderSide::Sell => self
                .matcher
                .hard_match(order, &mut self.bids, &mut self.trade_id),
        };

        if order.amount.is_positive() {
            match order.tif {
                TimeInForce::GTC => {
                    let order_id = self.order_id.next();
                    let book_order = BookOrder {
                        user_id: order.user_id,
                        order_id,
                        price: order.price,
                        amount: order.amount,
                    };
                    match order.side {
                        OrderSide::Buy => self.bids.insert(book_order),
                        OrderSide::Sell => self.asks.insert(book_order),
                    };
                    events.push(CoreEvent::OrderPlaced {
                        order_id,
                        amount: order.amount,
                        price: order.price,
                        side: order.side,
                    });
                }
                TimeInForce::IOC => {
                    events.push(CoreEvent::OrderCancelled {
                        order_id: order.order_id,
                        remaining_amount: order.amount,
                        reason: CancelReason::IocExpired,
                    });
                }
                TimeInForce::FOK => (),
            }
        }
        events
    }
}

impl Core for CoreEngine {
    fn new(config: CoreConfig) -> Self {
        CoreEngine::new(config)
    }

    fn process(&mut self, order: CoreOrder) -> SmallVec<[CoreEvent; 16]> {
        CoreEngine::process(self, order)
    }

    fn cancel(&mut self, order_id: OrderId, side: OrderSide) -> Option<CoreEvent> {
        CoreEngine::cancel(self, order_id, side)
    }

    fn best_bid(&self) -> Option<Price> {
        self.bids.best_price()
    }

    fn best_ask(&self) -> Option<Price> {
        self.asks.best_price()
    }

    fn best_bid_level(&self) -> Option<(Price, Amount)> {
        self.bids.best_level()
    }

    fn best_ask_level(&self) -> Option<(Price, Amount)> {
        self.asks.best_level()
    }

    fn bid_levels(&self) -> impl Iterator<Item = (Price, Amount)> + '_ {
        self.bids.levels()
    }

    fn ask_levels(&self) -> impl Iterator<Item = (Price, Amount)> + '_ {
        self.asks.levels()
    }

    fn bid_orders(&self) -> impl Iterator<Item = &BookOrder> + '_ {
        self.bids.iter()
    }

    fn ask_orders(&self) -> impl Iterator<Item = &BookOrder> + '_ {
        self.asks.iter()
    }
}
