use std::{
    cmp::min,
    collections::{BTreeMap, btree_map::Entry as BTreeEntry, hash_map::Entry as HashEntry},
};

use rustc_hash::FxHashMap;
use uuid::Uuid;

use crate::core::{
    sequential::OrderId,
    types::{Amount, BookOrder, Price, PriceKey},
};

pub struct BookSide<K: PriceKey> {
    orders: BTreeMap<(K, OrderId), BookOrder>,
    liquidity_index: LiquidityIndex<K>,
    index: OrderIndex,
}

impl<K: PriceKey> BookSide<K> {
    pub fn new() -> Self {
        BookSide {
            orders: BTreeMap::new(),
            liquidity_index: LiquidityIndex::new(),
            index: OrderIndex::new(),
        }
    }

    pub fn insert(&mut self, order: BookOrder) {
        let key: (K, OrderId) = (K::from_price(order.price), order.order_id);
        self.index.insert(order.order_id, order.price);
        self.liquidity_index
            .add_liquidity(K::from_price(order.price), order.user_id, order.amount);
        self.orders.insert(key, order);
    }

    pub fn remove(&mut self, order_id: OrderId) -> Option<BookOrder> {
        let price = *self.index.get(order_id)?;
        let key = (K::from_price(price), order_id);
        let order = self.orders.remove(&key)?;
        self.index.remove(order_id);
        self.liquidity_index.remove_liquidity(
            K::from_price(order.price),
            order.user_id,
            order.amount,
        );
        Some(order)
    }

    pub fn best_price(&self) -> Option<Price> {
        self.orders
            .keys()
            .next()
            .map(|(price_key, _)| price_key.as_price())
    }

    pub fn peek_best_entry<F>(&self, filter: F) -> Option<((K, OrderId), &BookOrder)>
    where
        F: Fn(&BookOrder) -> bool,
    {
        self.orders
            .iter()
            .find(|(_, order)| filter(order))
            .map(|(key, order)| (*key, order))
    }

    pub fn consume_at(&mut self, key: (K, OrderId), fill_amount: Amount) -> Option<BookOrder> {
        let BTreeEntry::Occupied(mut entry) = self.orders.entry(key) else {
            return None;
        };
        let snapshot = *entry.get();
        let consumed = min(fill_amount, snapshot.amount);

        self.liquidity_index.remove_liquidity(
            K::from_price(snapshot.price),
            snapshot.user_id,
            consumed,
        );

        if snapshot.amount > consumed {
            *entry.get_mut() = BookOrder {
                amount: snapshot.amount - consumed,
                ..snapshot
            };
        } else {
            entry.remove();
            self.index.remove(snapshot.order_id);
        }

        Some(snapshot)
    }

    pub fn get_non_self_liquidity(&self, price: Price, user_id: Uuid) -> Amount {
        self.liquidity_index
            .get_non_self_liquidity(K::from_price(price), user_id)
    }

    pub fn get_all_liquidity(&self, price: Price) -> Amount {
        self.liquidity_index.get_all_liquidity(K::from_price(price))
    }

    pub fn iter(&self) -> impl Iterator<Item = &BookOrder> {
        self.orders.values()
    }

    pub fn best_level(&self) -> Option<(Price, Amount)> {
        self.liquidity_index
            .levels
            .first_key_value()
            .map(|(k, level)| (k.as_price(), level.total))
    }

    pub fn levels(&self) -> impl Iterator<Item = (Price, Amount)> + '_ {
        self.liquidity_index
            .levels
            .iter()
            .map(|(k, level)| (k.as_price(), level.total))
    }
}

struct Level {
    total: Amount,
    by_user: FxHashMap<Uuid, Amount>,
}

struct LiquidityIndex<K: PriceKey> {
    levels: BTreeMap<K, Level>,
}

impl<K: PriceKey> LiquidityIndex<K> {
    pub fn new() -> Self {
        LiquidityIndex {
            levels: BTreeMap::new(),
        }
    }

    pub fn add_liquidity(&mut self, price: K, user_id: Uuid, amount: Amount) {
        self.levels
            .entry(price)
            .and_modify(|level| level.total += amount)
            .or_insert(Level {
                total: amount,
                by_user: FxHashMap::default(),
            })
            .by_user
            .entry(user_id)
            .and_modify(|a| *a += amount)
            .or_insert(amount);
    }

    pub fn remove_liquidity(&mut self, price: K, user_id: Uuid, amount: Amount) {
        let BTreeEntry::Occupied(mut entry) = self.levels.entry(price) else {
            return;
        };
        let level = entry.get_mut();
        if level.total <= amount {
            entry.remove();
            return;
        }
        level.total -= amount;
        let HashEntry::Occupied(mut user_entry) = level.by_user.entry(user_id) else {
            unreachable!("liquidity invariant violated: user missing in level.by_user");
        };
        if *user_entry.get() <= amount {
            user_entry.remove();
        } else {
            *user_entry.get_mut() -= amount;
        }
    }

    pub fn get_all_liquidity(&self, price: K) -> Amount {
        self.levels.range(..=price).map(|(_, l)| l.total).sum()
    }

    pub fn get_non_self_liquidity(&self, price: K, user_id: Uuid) -> Amount {
        let mut total_amount = Amount::ZERO;
        for (_, level) in self.levels.range(..=price) {
            let user_amount = level.by_user.get(&user_id).copied().unwrap_or(Amount::ZERO);
            total_amount += level.total - user_amount;
        }
        total_amount
    }
}

struct OrderIndex {
    index: FxHashMap<OrderId, Price>,
}

impl OrderIndex {
    pub fn new() -> Self {
        OrderIndex {
            index: FxHashMap::default(),
        }
    }
    pub fn insert(&mut self, order_id: OrderId, price: Price) {
        self.index.insert(order_id, price);
    }
    pub fn remove(&mut self, order_id: OrderId) {
        self.index.remove(&order_id);
    }
    pub fn get(&self, order_id: OrderId) -> Option<&Price> {
        self.index.get(&order_id)
    }
}
