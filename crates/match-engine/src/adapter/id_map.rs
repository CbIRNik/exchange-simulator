use rustc_hash::FxHashMap;

use crate::{
    adapter::external::ClientOrderId,
    core::{sequential::OrderId, types::OrderSide},
};

#[derive(Default)]
pub struct OrderIdMap {
    by_order: FxHashMap<OrderId, ClientOrderId>,
    by_client: FxHashMap<ClientOrderId, (OrderId, OrderSide)>,
}

impl OrderIdMap {
    pub fn new() -> Self {
        Self {
            by_order: FxHashMap::default(),
            by_client: FxHashMap::default(),
        }
    }

    pub fn insert(&mut self, order_id: OrderId, client_order_id: ClientOrderId, side: OrderSide) {
        self.by_order.insert(order_id, client_order_id);
        self.by_client.insert(client_order_id, (order_id, side));
    }

    pub fn get(&self, order_id: OrderId) -> Option<ClientOrderId> {
        self.by_order.get(&order_id).copied()
    }

    pub fn get_by_client(&self, client_order_id: ClientOrderId) -> Option<(OrderId, OrderSide)> {
        self.by_client.get(&client_order_id).copied()
    }

    pub fn remove(&mut self, order_id: OrderId) -> Option<ClientOrderId> {
        let cid = self.by_order.remove(&order_id)?;
        if let Some((mapped_id, _)) = self.by_client.get(&cid)
            && *mapped_id == order_id
        {
            self.by_client.remove(&cid);
        }
        Some(cid)
    }
}
