use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::contract::{
    ExchangeOutput, ExecutionReport, MarketEventsVec, ReportsVec, Symbol, serde_smallvec,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalRecord {
    pub seq: u64,
    pub ts_ns: u64,
    pub symbol: Symbol,
    #[serde(with = "serde_smallvec")]
    pub reports: ReportsVec,
    #[serde(with = "serde_smallvec")]
    pub market_events: MarketEventsVec,
}

#[derive(Debug, Default)]
pub struct Journal {
    next_seq: u64,
    records: VecDeque<JournalRecord>,
    max_records: Option<usize>,
}

impl Journal {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_records(limit: usize) -> Self {
        Self {
            max_records: Some(limit),
            ..Self::default()
        }
    }

    pub fn set_max_records(&mut self, limit: Option<usize>) {
        self.max_records = limit;
        if let Some(max) = limit {
            while self.records.len() > max {
                self.records.pop_front();
            }
        }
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
        reports: ReportsVec,
        market_events: MarketEventsVec,
    ) -> ExchangeOutput {
        if self.max_records != Some(0) {
            if let Some(max) = self.max_records {
                while self.records.len() >= max {
                    self.records.pop_front();
                }
            }
            self.records.push_back(JournalRecord {
                seq,
                ts_ns,
                symbol,
                reports: reports.clone(),
                market_events: market_events.clone(),
            });
        }
        ExchangeOutput {
            seq,
            ts_ns,
            reports,
            market_events,
        }
    }

    pub fn records(&self) -> &VecDeque<JournalRecord> {
        &self.records
    }

    /// Returns buffered records with `seq > after_seq` (or from oldest buffered if `None`).
    pub fn records_since(&self, after_seq: Option<u64>) -> impl Iterator<Item = &JournalRecord> {
        let start = match after_seq {
            None => 0,
            Some(target) => self.records.partition_point(|r| r.seq <= target),
        };
        self.records.iter().skip(start)
    }

    pub fn drain_records(&mut self) -> Vec<JournalRecord> {
        self.records.drain(..).collect()
    }

    pub fn total_emitted(&self) -> u64 {
        self.next_seq
    }

    pub fn latest_seq(&self) -> Option<u64> {
        self.records.back().map(|r| r.seq)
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
