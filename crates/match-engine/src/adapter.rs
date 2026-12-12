pub mod contract;
pub mod external;
pub mod id_map;
pub mod logger;
pub mod public_data;

use smallvec::SmallVec;

use crate::{
    adapter::{
        contract::Engine,
        external::{
            ClientOrderId, EngineConfig, EngineConfigError, EngineEvent, IncomingOrder,
            MAX_PRICE_SCALE, Price, Trade, core_price_to_decimal, decimal_to_core_price,
            to_core_order,
        },
        id_map::OrderIdMap,
        public_data::{Bbo, OrderBookSnapshot, PriceLevel},
    },
    core::{
        CoreEngine,
        contract::Core,
        types::{Amount, CoreConfig, CoreEvent, Price as CorePrice},
    },
};

pub struct MatchEngine<C: Core = CoreEngine> {
    pub config: EngineConfig,
    core_tick_size: u128,
    core: C,
    id_map: OrderIdMap,
}

impl Default for MatchEngine {
    fn default() -> Self {
        Self::new(EngineConfig::default())
    }
}

impl<C: Core> MatchEngine<C> {
    pub fn new(config: EngineConfig) -> Self {
        Self::try_new(config).expect("invalid EngineConfig")
    }

    pub fn try_new(config: EngineConfig) -> Result<Self, EngineConfigError> {
        if config.price_scale > MAX_PRICE_SCALE {
            return Err(EngineConfigError::InvalidPriceScale(config.price_scale));
        }

        let core_tick_size = match config.tick_size {
            None => 1,
            Some(tick) => {
                let core_tick = decimal_to_core_price(tick, config.price_scale)
                    .map_err(|_| EngineConfigError::InvalidTickSize)?;
                if !core_tick.is_positive() {
                    return Err(EngineConfigError::InvalidTickSize);
                }
                core_tick.raw()
            }
        };

        Ok(Self {
            config,
            core_tick_size,
            core: C::new(CoreConfig::from(&config)),
            id_map: OrderIdMap::new(),
        })
    }

    pub fn process(&mut self, order: IncomingOrder) -> SmallVec<[EngineEvent; 16]> {
        let client_order_id = order.client_order_id;
        let core_order = match to_core_order(&order, self.config.price_scale, self.core_tick_size) {
            Ok(core_order) => core_order,
            Err(reason) => {
                let mut events = SmallVec::new();
                events.push(EngineEvent::OrderRejected {
                    order_id: client_order_id,
                    reason,
                });
                return events;
            }
        };
        let core_events = self.core.process(core_order);
        let price_scale = self.config.price_scale;

        let mut events = SmallVec::with_capacity(core_events.len());
        for event in core_events {
            match event {
                CoreEvent::OrderPlaced {
                    order_id,
                    amount,
                    price,
                    side,
                } => {
                    self.id_map.insert(order_id, client_order_id, side);
                    events.push(EngineEvent::OrderPlaced {
                        order_id: client_order_id,
                        amount,
                        price: core_price_to_decimal(price, price_scale),
                        side,
                    });
                }
                CoreEvent::TradeExecuted(trade) => {
                    let maker_order_id = self
                        .id_map
                        .get(trade.maker_order_id)
                        .expect("resting maker order_id must exist in OrderIdMap");
                    events.push(EngineEvent::TradeExecuted(Trade {
                        amount: trade.amount,
                        buyer_id: trade.buyer_id,
                        price: core_price_to_decimal(trade.price, price_scale),
                        seller_id: trade.seller_id,
                        trade_id: trade.trade_id,
                        maker_order_id,
                        taker_order_id: client_order_id,
                    }));
                }
                CoreEvent::MakerFilled { order_id } => {
                    self.id_map.remove(order_id);
                }
                CoreEvent::OrderCancelled {
                    remaining_amount,
                    reason,
                    ..
                } => {
                    events.push(EngineEvent::OrderCancelled {
                        order_id: client_order_id,
                        remaining_amount,
                        reason,
                    });
                }
                CoreEvent::OrderRejected { reason } => {
                    events.push(EngineEvent::OrderRejected {
                        order_id: client_order_id,
                        reason,
                    });
                }
            }
        }
        events
    }

    pub fn cancel_order(&mut self, client_order_id: ClientOrderId) -> Option<EngineEvent> {
        let (order_id, side) = self.id_map.get_by_client(client_order_id)?;
        let CoreEvent::OrderCancelled {
            order_id,
            remaining_amount,
            reason,
        } = self.core.cancel(order_id, side)?
        else {
            return None;
        };

        self.id_map.remove(order_id);
        Some(EngineEvent::OrderCancelled {
            order_id: client_order_id,
            remaining_amount,
            reason,
        })
    }

    pub fn best_bid(&self) -> Option<Price> {
        self.core
            .best_bid()
            .map(|p| core_price_to_decimal(p, self.config.price_scale))
    }

    pub fn best_ask(&self) -> Option<Price> {
        self.core
            .best_ask()
            .map(|p| core_price_to_decimal(p, self.config.price_scale))
    }

    pub fn bbo(&self) -> Bbo {
        Bbo {
            bid: self
                .core
                .best_bid_level()
                .map(|lvl| self.to_price_level(lvl)),
            ask: self
                .core
                .best_ask_level()
                .map(|lvl| self.to_price_level(lvl)),
        }
    }

    pub fn depth(&self, limit: usize) -> OrderBookSnapshot {
        OrderBookSnapshot {
            bids: self
                .core
                .bid_levels()
                .take(limit)
                .map(|lvl| self.to_price_level(lvl))
                .collect(),
            asks: self
                .core
                .ask_levels()
                .take(limit)
                .map(|lvl| self.to_price_level(lvl))
                .collect(),
        }
    }

    fn to_price_level(&self, (price, amount): (CorePrice, Amount)) -> PriceLevel {
        PriceLevel {
            price: core_price_to_decimal(price, self.config.price_scale),
            amount,
        }
    }

    pub(crate) fn core(&self) -> &C {
        &self.core
    }

    pub(crate) fn id_map(&self) -> &OrderIdMap {
        &self.id_map
    }
}

impl<C: Core> Engine for MatchEngine<C> {
    fn process(&mut self, order: IncomingOrder) -> SmallVec<[EngineEvent; 16]> {
        MatchEngine::process(self, order)
    }

    fn cancel_order(&mut self, client_order_id: ClientOrderId) -> Option<EngineEvent> {
        MatchEngine::cancel_order(self, client_order_id)
    }

    fn best_bid(&self) -> Option<Price> {
        MatchEngine::best_bid(self)
    }

    fn best_ask(&self) -> Option<Price> {
        MatchEngine::best_ask(self)
    }

    fn bbo(&self) -> Bbo {
        MatchEngine::bbo(self)
    }

    fn depth(&self, limit: usize) -> OrderBookSnapshot {
        MatchEngine::depth(self, limit)
    }
}
