use std::collections::VecDeque;

use rust_decimal::Decimal;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    accounts::{try_amount_to_decimal, try_price_to_decimal},
    contract::{Asset, ExecEvent, MarketPayload, OrderRole, Symbol},
    journal::{Journal, JournalRecord},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candle {
    pub open_ts_ns: u64,
    pub close_ts_ns: u64,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume_base: Decimal,
    pub volume_quote: Decimal,
    pub trade_count: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketStats {
    pub last_price: Option<Decimal>,
    pub best_bid: Option<Decimal>,
    pub best_ask: Option<Decimal>,
    pub spread: Option<Decimal>,
    pub mid_price: Option<Decimal>,
    pub total_volume_base: Decimal,
    pub total_volume_quote: Decimal,
    pub trade_count: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMetrics {
    pub placed_orders: u64,
    pub amended_orders: u64,
    pub cancelled_orders: u64,
    pub rejected_orders: u64,
    pub maker_trades: u64,
    pub taker_trades: u64,
    pub maker_volume_base: Decimal,
    pub taker_volume_base: Decimal,
    pub fees_paid: FxHashMap<Asset, Decimal>,
}

pub struct ExchangeAnalytics {
    timeframe_ns: u64,
    max_candles: usize,
    last_seq: Option<u64>,
    candles: FxHashMap<Symbol, VecDeque<Candle>>,
    market_stats: FxHashMap<Symbol, MarketStats>,
    bot_metrics: FxHashMap<Uuid, BotMetrics>,
}

impl ExchangeAnalytics {
    pub fn new(timeframe_ns: u64, max_candles: usize) -> Self {
        assert!(timeframe_ns > 0, "timeframe_ns must be positive");
        Self {
            timeframe_ns,
            max_candles,
            last_seq: None,
            candles: FxHashMap::default(),
            market_stats: FxHashMap::default(),
            bot_metrics: FxHashMap::default(),
        }
    }

    pub fn consume_journal(
        &mut self,
        journal: &Journal,
        scales: &FxHashMap<Symbol, (u32, u32)>,
    ) {
        for record in journal.records_since(self.last_seq) {
            let (price_scale, amount_scale) = scales.get(&record.symbol).copied().unwrap_or((8, 6));
            self.ingest_record(record, price_scale, amount_scale);
        }
    }

    pub fn ingest_record(&mut self, record: &JournalRecord, price_scale: u32, amount_scale: u32) {
        if self.last_seq.is_some_and(|prev| record.seq <= prev) {
            return;
        }
        self.last_seq = Some(record.seq);

        for rep in &record.reports {
            let m = self.bot_metrics.entry(rep.user_id).or_default();
            match &rep.event {
                ExecEvent::Placed { .. } => m.placed_orders += 1,
                ExecEvent::Amended { .. } => m.amended_orders += 1,
                ExecEvent::Cancelled { .. } => m.cancelled_orders += 1,
                ExecEvent::Rejected { .. } => m.rejected_orders += 1,
                ExecEvent::Trade {
                    role,
                    amount,
                    fee,
                    fee_asset,
                    ..
                } => {
                    let qty = try_amount_to_decimal(*amount, amount_scale).unwrap_or(Decimal::ZERO);
                    match role {
                        OrderRole::Maker => {
                            m.maker_trades += 1;
                            m.maker_volume_base += qty;
                        }
                        OrderRole::Taker => {
                            m.taker_trades += 1;
                            m.taker_volume_base += qty;
                        }
                    }
                    if !fee.is_zero() {
                        *m.fees_paid.entry(fee_asset.clone()).or_default() += *fee;
                    }
                }
            }
        }

        for ev in &record.market_events {
            let stats = self.market_stats.entry(ev.symbol.clone()).or_default();
            match &ev.payload {
                MarketPayload::Bbo(bbo) => {
                    stats.best_bid = bbo
                        .bid
                        .and_then(|b| try_price_to_decimal(b.price, price_scale).ok());
                    stats.best_ask = bbo
                        .ask
                        .and_then(|a| try_price_to_decimal(a.price, price_scale).ok());
                    match (stats.best_bid, stats.best_ask) {
                        (Some(bid), Some(ask)) => {
                            stats.spread = Some((ask - bid).normalize());
                            stats.mid_price = Some(((bid + ask) / Decimal::TWO).normalize());
                        }
                        _ => {
                            stats.spread = None;
                            stats.mid_price = None;
                        }
                    }
                }
                MarketPayload::Trade(trade) => {
                    let px = try_price_to_decimal(trade.price, price_scale).unwrap_or(Decimal::ZERO);
                    let qty = try_amount_to_decimal(trade.amount, amount_scale)
                        .unwrap_or(Decimal::ZERO);
                    let quote_vol = (px * qty).normalize();

                    stats.last_price = Some(px);
                    stats.total_volume_base += qty;
                    stats.total_volume_quote += quote_vol;
                    stats.trade_count += 1;

                    self.update_candle(&ev.symbol, ev.ts_ns, px, qty, quote_vol);
                }
            }
        }
    }

    fn update_candle(
        &mut self,
        symbol: &Symbol,
        ts_ns: u64,
        price: Decimal,
        qty_base: Decimal,
        qty_quote: Decimal,
    ) {
        if self.max_candles == 0 {
            return;
        }
        let bucket_start = (ts_ns / self.timeframe_ns) * self.timeframe_ns;
        let bucket_end = bucket_start.saturating_add(self.timeframe_ns);
        let list = self.candles.entry(symbol.clone()).or_default();

        if let Some(last) = list.back_mut()
            && last.open_ts_ns == bucket_start
        {
            last.high = last.high.max(price);
            last.low = last.low.min(price);
            last.close = price;
            last.volume_base += qty_base;
            last.volume_quote += qty_quote;
            last.trade_count += 1;
            return;
        }

        while list.len() >= self.max_candles {
            list.pop_front();
        }
        list.push_back(Candle {
            open_ts_ns: bucket_start,
            close_ts_ns: bucket_end,
            open: price,
            high: price,
            low: price,
            close: price,
            volume_base: qty_base,
            volume_quote: qty_quote,
            trade_count: 1,
        });
    }

    pub fn candles(&self, symbol: &Symbol) -> Option<&VecDeque<Candle>> {
        self.candles.get(symbol)
    }

    pub fn market_stats(&self, symbol: &Symbol) -> Option<&MarketStats> {
        self.market_stats.get(symbol)
    }

    pub fn bot_metrics(&self, user_id: Uuid) -> Option<&BotMetrics> {
        self.bot_metrics.get(&user_id)
    }

    pub fn all_bot_metrics(&self) -> &FxHashMap<Uuid, BotMetrics> {
        &self.bot_metrics
    }
}
