use smallvec::SmallVec;

use crate::core::{
    sequential::OrderId,
    types::{Amount, BookOrder, CoreConfig, CoreEvent, CoreOrder, OrderSide, Price},
};

pub trait Core {
    fn new(config: CoreConfig) -> Self;
    fn process(&mut self, order: CoreOrder) -> SmallVec<[CoreEvent; 16]>;
    fn cancel(&mut self, order_id: OrderId, side: OrderSide) -> Option<CoreEvent>;

    fn best_bid(&self) -> Option<Price>;
    fn best_ask(&self) -> Option<Price>;
    fn best_bid_level(&self) -> Option<(Price, Amount)>;
    fn best_ask_level(&self) -> Option<(Price, Amount)>;
    fn bid_levels(&self) -> impl Iterator<Item = (Price, Amount)> + '_;
    fn ask_levels(&self) -> impl Iterator<Item = (Price, Amount)> + '_;
    fn bid_orders(&self) -> impl Iterator<Item = &BookOrder> + '_;
    fn ask_orders(&self) -> impl Iterator<Item = &BookOrder> + '_;
}
