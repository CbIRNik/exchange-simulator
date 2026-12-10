use serde::{Deserialize, Serialize};

pub trait Sequential {
    fn get(&self) -> Self;
    fn next(&mut self) -> Self;
}

#[derive(
    Default, Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
pub struct OrderId {
    pub epoch: u64,
    pub seq: u64,
}

#[derive(
    Default, Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
pub struct TradeId {
    pub epoch: u64,
    pub seq: u64,
}

impl_sequential!(OrderId, TradeId);
