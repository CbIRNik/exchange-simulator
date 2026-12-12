use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::contract::{ExchangeOutput, ExecutionReport, MarketEvent, Symbol};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalRecord {
    pub seq: u64,
    pub ts_ns: u64,
    pub symbol: Symbol,
    pub reports: Vec<ExecutionReport>,
    pub market_events: Vec<MarketEvent>,
}

#[derive(Debug, Default)]
pub struct Journal {
    next_seq: u64,
    records: Vec<JournalRecord>,
}

impl Journal {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        seq
    }

    pub fn append(
        &mut self,
        seq: u64,
        ts_ns: u64,
        symbol: Symbol,
        reports: Vec<ExecutionReport>,
        market_events: Vec<MarketEvent>,
    ) -> ExchangeOutput {
        self.records.push(JournalRecord {
            seq,
            ts_ns,
            symbol,
            reports: reports.clone(),
            market_events: market_events.clone(),
        });
        ExchangeOutput {
            seq,
            ts_ns,
            reports,
            market_events,
        }
    }

    pub fn records(&self) -> &[JournalRecord] {
        &self.records
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn reports_for_user(&self, user_id: Uuid) -> Vec<&ExecutionReport> {
        self.records
            .iter()
            .flat_map(|r| r.reports.iter())
            .filter(|rep| rep.user_id == user_id)
            .collect()
    }
}
