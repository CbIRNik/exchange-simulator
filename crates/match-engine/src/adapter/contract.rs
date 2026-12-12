use smallvec::SmallVec;

use crate::adapter::{
    external::{ClientOrderId, EngineEvent, IncomingOrder, Price},
    public_data::{Bbo, OrderBookSnapshot},
};

pub trait Engine {
    fn process(&mut self, order: IncomingOrder) -> SmallVec<[EngineEvent; 16]>;
    fn cancel_order(&mut self, client_order_id: ClientOrderId) -> Option<EngineEvent>;
    fn best_bid(&self) -> Option<Price>;
    fn best_ask(&self) -> Option<Price>;
    fn bbo(&self) -> Bbo;
    fn depth(&self, limit: usize) -> OrderBookSnapshot;
}
