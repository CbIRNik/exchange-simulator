pub mod external;
pub mod id_map;
pub mod logger;

use smallvec::SmallVec;

use crate::{
    adapter::{
        external::{
            ClientOrderId, EngineConfig, EngineEvent, IncomingOrder, Trade, core_price_to_decimal,
        },
        id_map::OrderIdMap,
    },
    core::{
        CoreEngine,
        types::{CoreConfig, CoreEvent, CoreOrder},
    },
};

#[derive(Default)]
pub struct MatchEngine {
    pub config: EngineConfig,
    core: CoreEngine,
    id_map: OrderIdMap,
}

impl MatchEngine {
    pub fn new(config: EngineConfig) -> Self {
        Self {
            config,
            core: CoreEngine::new(CoreConfig::from(&config)),
            id_map: OrderIdMap::new(),
        }
    }

    pub fn process(&mut self, order: IncomingOrder) -> SmallVec<[EngineEvent; 16]> {
        let client_order_id = order.client_order_id;
        let core_order = match CoreOrder::try_from(&order) {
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
                        price: core_price_to_decimal(price),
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
                        price: core_price_to_decimal(trade.price),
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

    pub(crate) fn core(&self) -> &CoreEngine {
        &self.core
    }

    pub(crate) fn id_map(&self) -> &OrderIdMap {
        &self.id_map
    }
}
