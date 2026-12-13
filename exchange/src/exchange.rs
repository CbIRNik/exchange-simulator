use std::cmp::min;

use clock::{Clock, SystemClock};
use match_engine::{
    AmendOrder, Amount, Bbo, Engine, EngineConfigError, EngineEvent, IncomingOrder, MatchEngine,
    OrderBookSnapshot, OrderSide, OrderType, PublicTrade, SelfTradeAction, Trade,
};
use rust_decimal::Decimal;
use rustc_hash::FxHashMap;
use smallvec::smallvec;
use uuid::Uuid;

use crate::{
    accounts::{
        AccountValuation, Accounts, FeeSchedule, try_amount_to_decimal, try_price_to_decimal,
    },
    analytics::ExchangeAnalytics,
    contract::{
        AmendOrderCmd, Asset, Balance, CancelAllCmd, CancelOrderCmd, Exchange, ExchangeOutput,
        ExchangeRejectReason, ExecEvent, ExecutionReport, MarketEvent, MarketEventsVec,
        MarketPayload, OrderRole, PlaceOrderCmd, ReportsVec, Symbol,
    },
    journal::Journal,
    market::{Market, MarketSpec},
    oms::{Oms, OrderStatus, TrackedOrder},
};

struct MarketEntry<E: Engine> {
    market: Market<E>,
    base_idx: usize,
    quote_idx: usize,
}

pub struct SpotExchange<C: Clock = SystemClock, E: Engine = MatchEngine> {
    clock: C,
    markets: FxHashMap<Symbol, MarketEntry<E>>,
    oms: Oms,
    accounts: Accounts,
    journal: Journal,
}

impl<C: Clock, E: Engine> SpotExchange<C, E> {
    pub fn new(clock: C) -> Self {
        Self::with_default_fee(clock, FeeSchedule::default())
    }

    pub fn with_default_fee(clock: C, default_fee: FeeSchedule) -> Self {
        Self {
            clock,
            markets: FxHashMap::default(),
            oms: Oms::new(),
            accounts: Accounts::new(default_fee),
            journal: Journal::new(),
        }
    }

    pub fn with_max_journal_records(mut self, limit: usize) -> Self {
        self.journal.set_max_records(Some(limit));
        self
    }

    pub fn with_max_closed_orders(mut self, limit: usize) -> Self {
        self.oms.set_max_closed_orders(Some(limit));
        self
    }

    pub fn add_market(&mut self, market: Market<E>) {
        let base_idx = self.accounts.ensure_asset_idx(&market.spec.base_asset);
        let quote_idx = self.accounts.ensure_asset_idx(&market.spec.quote_asset);
        self.markets.insert(
            market.spec.symbol.clone(),
            MarketEntry {
                market,
                base_idx,
                quote_idx,
            },
        );
    }

    pub fn deposit(&mut self, user_id: Uuid, asset: impl Into<Asset>, amount: Decimal) {
        self.accounts.deposit(user_id, asset, amount);
    }

    pub fn set_user_fee(&mut self, user_id: Uuid, fee: FeeSchedule) {
        self.accounts.set_user_fee(user_id, fee);
    }

    pub fn accounts(&self) -> &Accounts {
        &self.accounts
    }

    pub fn oms(&self) -> &Oms {
        &self.oms
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    pub fn clock(&self) -> &C {
        &self.clock
    }

    pub fn open_orders(&self, user_id: Uuid, symbol: Option<&Symbol>) -> Vec<TrackedOrder> {
        self.oms.open_orders(user_id, symbol)
    }

    /// Builds a mark-price map denominated in `quote_asset` using BBO mid/best prices of matching spot markets.
    pub fn spot_mark_prices(&self, quote_asset: &Asset) -> FxHashMap<Asset, Decimal> {
        let mut prices = FxHashMap::default();
        prices.insert(quote_asset.clone(), Decimal::ONE);
        for entry in self.markets.values() {
            let market = &entry.market;
            if market.spec.quote_asset != *quote_asset {
                continue;
            }
            let bbo = market.engine.bbo();
            let ps = market.spec.price_scale;
            let bid_px = bbo.bid.and_then(|b| try_price_to_decimal(b.price, ps).ok());
            let ask_px = bbo.ask.and_then(|a| try_price_to_decimal(a.price, ps).ok());
            let mark = match (bid_px, ask_px) {
                (Some(bid), Some(ask)) => Some((bid + ask) / Decimal::TWO),
                (Some(bid), None) => Some(bid),
                (None, Some(ask)) => Some(ask),
                (None, None) => None,
            };
            if let Some(px) = mark {
                prices.insert(market.spec.base_asset.clone(), px.normalize());
            }
        }
        prices
    }

    pub fn user_valuation(&self, user_id: Uuid, quote_asset: &Asset) -> AccountValuation {
        let prices = self.spot_mark_prices(quote_asset);
        self.accounts.account_valuation(user_id, &prices)
    }

    pub fn sync_analytics(&self, analytics: &mut ExchangeAnalytics) {
        let scales: FxHashMap<Symbol, (u32, u32)> = self
            .markets
            .iter()
            .map(|(sym, entry)| {
                (
                    sym.clone(),
                    (entry.market.spec.price_scale, entry.market.spec.amount_scale),
                )
            })
            .collect();
        analytics.consume_journal(&self.journal, &scales);
    }

    fn reject_place(
        &mut self,
        cmd: &PlaceOrderCmd,
        reason: ExchangeRejectReason,
    ) -> ExchangeOutput {
        let ts_ns = self.clock.now_ns();
        let seq = self.journal.alloc_seq();
        self.oms.record_rejected(cmd, reason, ts_ns);
        let report = ExecutionReport {
            seq,
            ts_ns,
            user_id: cmd.user_id,
            symbol: cmd.symbol.clone(),
            event: ExecEvent::Rejected {
                order_id: cmd.client_order_id,
                reason,
            },
        };
        self.journal.append(
            seq,
            ts_ns,
            cmd.symbol.clone(),
            smallvec![report],
            MarketEventsVec::new(),
        )
    }

    fn reject_cancel(
        &mut self,
        cmd: &CancelOrderCmd,
        reason: ExchangeRejectReason,
    ) -> ExchangeOutput {
        self.reject_simple(&cmd.symbol, cmd.user_id, cmd.client_order_id, reason)
    }

    fn reject_amend(
        &mut self,
        cmd: &AmendOrderCmd,
        reason: ExchangeRejectReason,
    ) -> ExchangeOutput {
        self.reject_simple(&cmd.symbol, cmd.user_id, cmd.client_order_id, reason)
    }

    fn reject_simple(
        &mut self,
        symbol: &Symbol,
        user_id: Uuid,
        client_order_id: match_engine::ClientOrderId,
        reason: ExchangeRejectReason,
    ) -> ExchangeOutput {
        let ts_ns = self.clock.now_ns();
        let seq = self.journal.alloc_seq();
        let report = ExecutionReport {
            seq,
            ts_ns,
            user_id,
            symbol: symbol.clone(),
            event: ExecEvent::Rejected {
                order_id: client_order_id,
                reason,
            },
        };
        self.journal.append(
            seq,
            ts_ns,
            symbol.clone(),
            smallvec![report],
            MarketEventsVec::new(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn settle_matched_trade(
        oms: &mut Oms,
        accounts: &mut Accounts,
        symbol: &Symbol,
        taker_user_id: Uuid,
        taker_side: OrderSide,
        trade: &Trade,
        spec: &MarketSpec,
        base_idx: usize,
        quote_idx: usize,
        seq: u64,
        ts_ns: u64,
        reports: &mut ReportsVec,
        market_events: &mut MarketEventsVec,
    ) {
        let maker_side = oms.on_maker_fill(trade.maker_order_id, trade.amount);
        let (buyer_order_id, seller_order_id, buyer_role, seller_role) = match taker_side {
            OrderSide::Buy => (
                trade.taker_order_id,
                trade.maker_order_id,
                OrderRole::Taker,
                OrderRole::Maker,
            ),
            OrderSide::Sell => (
                trade.maker_order_id,
                trade.taker_order_id,
                OrderRole::Maker,
                OrderRole::Taker,
            ),
        };

        let (buyer_fee, seller_fee) = accounts.settle_trade_indexed(
            trade.buyer_id,
            trade.seller_id,
            buyer_order_id,
            seller_order_id,
            buyer_role,
            seller_role,
            trade.price,
            trade.amount,
            spec.price_scale,
            spec.amount_scale,
            base_idx,
            quote_idx,
        );

        let (maker_id, maker_fee, maker_fee_asset, taker_fee, taker_fee_asset) = match taker_side {
            OrderSide::Buy => (
                trade.seller_id,
                seller_fee,
                spec.quote_asset.clone(),
                buyer_fee,
                spec.base_asset.clone(),
            ),
            OrderSide::Sell => (
                trade.buyer_id,
                buyer_fee,
                spec.base_asset.clone(),
                seller_fee,
                spec.quote_asset.clone(),
            ),
        };

        reports.push(ExecutionReport {
            seq,
            ts_ns,
            user_id: maker_id,
            symbol: symbol.clone(),
            event: ExecEvent::Trade {
                trade_id: trade.trade_id,
                order_id: trade.maker_order_id,
                role: OrderRole::Maker,
                side: maker_side,
                price: trade.price,
                amount: trade.amount,
                fee: maker_fee,
                fee_asset: maker_fee_asset,
            },
        });
        reports.push(ExecutionReport {
            seq,
            ts_ns,
            user_id: taker_user_id,
            symbol: symbol.clone(),
            event: ExecEvent::Trade {
                trade_id: trade.trade_id,
                order_id: trade.taker_order_id,
                role: OrderRole::Taker,
                side: taker_side,
                price: trade.price,
                amount: trade.amount,
                fee: taker_fee,
                fee_asset: taker_fee_asset,
            },
        });

        market_events.push(MarketEvent {
            seq,
            ts_ns,
            symbol: symbol.clone(),
            payload: MarketPayload::Trade(PublicTrade::from_trade(trade, taker_side)),
        });
    }
}

impl<C: Clock> SpotExchange<C, MatchEngine> {
    pub fn add_spot_market(&mut self, spec: MarketSpec) -> Result<(), EngineConfigError> {
        let market = Market::new(spec)?;
        self.add_market(market);
        Ok(())
    }
}

impl<C: Clock, E: Engine> Exchange for SpotExchange<C, E> {
    fn place_order(&mut self, cmd: PlaceOrderCmd) -> ExchangeOutput {
        let Some(entry) = self.markets.get_mut(&cmd.symbol) else {
            return self.reject_place(&cmd, ExchangeRejectReason::SymbolNotFound);
        };
        let base_idx = entry.base_idx;
        let quote_idx = entry.quote_idx;
        let market = &mut entry.market;
        let spec = &market.spec;

        if let Err(reason) = self.oms.pre_check_new_order(&cmd) {
            return self.reject_place(&cmd, reason);
        }

        let est_market_buy = if matches!(
            (&cmd.side, &cmd.order_type),
            (OrderSide::Buy, OrderType::Market)
        ) {
            let skip_raw = if matches!(spec.self_trade_action, SelfTradeAction::Skip) {
                self.oms.open_sell_amount(cmd.user_id, &cmd.symbol)
            } else {
                0
            };
            match estimate_market_buy_cost(market, &cmd, skip_raw) {
                Ok(cost) => cost,
                Err(reason) => return self.reject_place(&cmd, reason),
            }
        } else {
            Decimal::ZERO
        };

        if let Err(reason) = self.accounts.reserve_for_order_indexed(
            cmd.user_id,
            cmd.client_order_id,
            cmd.side,
            cmd.amount,
            &cmd.order_type,
            spec.price_scale,
            spec.amount_scale,
            base_idx,
            quote_idx,
            est_market_buy,
        ) {
            return self.reject_place(&cmd, reason);
        }

        let incoming = IncomingOrder {
            client_order_id: cmd.client_order_id,
            user_id: cmd.user_id,
            side: cmd.side,
            amount: cmd.amount,
            order_type: cmd.order_type.clone(),
        };

        let engine_events = market.engine.process(incoming);

        let ts_ns = self.clock.now_ns();
        let seq = self.journal.alloc_seq();
        let mut reports = ReportsVec::new();
        let mut market_events = MarketEventsVec::new();

        let mut taker_placed = false;
        let mut taker_rejected = false;
        let mut taker_cancelled = false;
        let mut book_changed = false;

        for ev in engine_events {
            match ev {
                EngineEvent::OrderRejected { order_id, reason } => {
                    taker_rejected = true;
                    let ex_reason = ExchangeRejectReason::Engine(reason);
                    self.accounts.release_reservation(order_id);
                    self.oms.record_rejected(&cmd, ex_reason, ts_ns);
                    reports.push(ExecutionReport {
                        seq,
                        ts_ns,
                        user_id: cmd.user_id,
                        symbol: cmd.symbol.clone(),
                        event: ExecEvent::Rejected {
                            order_id,
                            reason: ex_reason,
                        },
                    });
                }
                EngineEvent::TradeExecuted(trade) => {
                    book_changed = true;
                    Self::settle_matched_trade(
                        &mut self.oms,
                        &mut self.accounts,
                        &cmd.symbol,
                        cmd.user_id,
                        cmd.side,
                        &trade,
                        spec,
                        base_idx,
                        quote_idx,
                        seq,
                        ts_ns,
                        &mut reports,
                        &mut market_events,
                    );
                }
                EngineEvent::OrderPlaced {
                    order_id,
                    amount,
                    price,
                    side,
                } => {
                    taker_placed = true;
                    book_changed = true;
                    self.oms.record_placed(&cmd, amount, price, ts_ns);
                    reports.push(ExecutionReport {
                        seq,
                        ts_ns,
                        user_id: cmd.user_id,
                        symbol: cmd.symbol.clone(),
                        event: ExecEvent::Placed {
                            order_id,
                            side,
                            amount,
                            price,
                        },
                    });
                }
                EngineEvent::OrderCancelled {
                    order_id,
                    remaining_amount,
                    reason,
                } => {
                    taker_cancelled = true;
                    self.accounts.release_reservation(order_id);
                    self.oms
                        .record_terminal_taker(&cmd, OrderStatus::Cancelled, ts_ns);
                    reports.push(ExecutionReport {
                        seq,
                        ts_ns,
                        user_id: cmd.user_id,
                        symbol: cmd.symbol.clone(),
                        event: ExecEvent::Cancelled {
                            order_id,
                            remaining_amount,
                            reason,
                        },
                    });
                }
                EngineEvent::OrderAmended { .. } => {}
            }
        }

        if !taker_placed && !taker_rejected {
            // Ensure any leftover reservation (e.g. Market Buy excess locked quote) is released.
            self.accounts.release_reservation(cmd.client_order_id);
            if !taker_cancelled {
                self.oms
                    .record_terminal_taker(&cmd, OrderStatus::Filled, ts_ns);
            }
        }

        if book_changed {
            let bbo = market.engine.bbo();
            market_events.push(MarketEvent {
                seq,
                ts_ns,
                symbol: cmd.symbol.clone(),
                payload: MarketPayload::Bbo(bbo),
            });
        }

        self.journal
            .append(seq, ts_ns, cmd.symbol, reports, market_events)
    }

    fn cancel_order(&mut self, cmd: CancelOrderCmd) -> ExchangeOutput {
        let Some(entry) = self.markets.get_mut(&cmd.symbol) else {
            return self.reject_cancel(&cmd, ExchangeRejectReason::SymbolNotFound);
        };

        if let Err(reason) = self.oms.pre_check_cancel(&cmd) {
            return self.reject_cancel(&cmd, reason);
        }

        let engine_event = entry.market.engine.cancel_order(cmd.client_order_id);

        let Some(EngineEvent::OrderCancelled {
            order_id,
            remaining_amount,
            reason,
        }) = engine_event
        else {
            return self.reject_cancel(&cmd, ExchangeRejectReason::OrderNotFound);
        };

        self.accounts.release_reservation(order_id);
        self.oms.mark_cancelled(order_id);

        let ts_ns = self.clock.now_ns();
        let seq = self.journal.alloc_seq();
        let report = ExecutionReport {
            seq,
            ts_ns,
            user_id: cmd.user_id,
            symbol: cmd.symbol.clone(),
            event: ExecEvent::Cancelled {
                order_id,
                remaining_amount,
                reason,
            },
        };
        let bbo = entry.market.engine.bbo();
        let market_events = smallvec![MarketEvent {
            seq,
            ts_ns,
            symbol: cmd.symbol.clone(),
            payload: MarketPayload::Bbo(bbo),
        }];

        self.journal
            .append(seq, ts_ns, cmd.symbol, smallvec![report], market_events)
    }

    fn amend_order(&mut self, cmd: AmendOrderCmd) -> ExchangeOutput {
        let Some(entry) = self.markets.get_mut(&cmd.symbol) else {
            return self.reject_amend(&cmd, ExchangeRejectReason::SymbolNotFound);
        };
        let base_idx = entry.base_idx;
        let quote_idx = entry.quote_idx;
        let market = &mut entry.market;
        let spec = &market.spec;

        let tracked = match self.oms.pre_check_amend(&cmd) {
            Ok(order) => order.clone(),
            Err(reason) => return self.reject_amend(&cmd, reason),
        };
        let Some(old_price) = tracked.price else {
            return self.reject_amend(&cmd, ExchangeRejectReason::OrderAlreadyClosed);
        };

        let target_amount = cmd.new_amount.unwrap_or(tracked.remaining_amount);
        let target_price = cmd.new_price.unwrap_or(old_price);
        let snapshot = match self.accounts.adjust_reservation_for_amend(
            cmd.client_order_id,
            tracked.side,
            target_amount,
            target_price,
            spec,
        ) {
            Ok(snap) => snap,
            Err(reason) => return self.reject_amend(&cmd, reason),
        };

        let engine_events = market.engine.amend_order(AmendOrder {
            client_order_id: cmd.client_order_id,
            new_amount: cmd.new_amount,
            new_price: cmd.new_price,
            post_only: cmd.post_only,
        });

        let ts_ns = self.clock.now_ns();
        let seq = self.journal.alloc_seq();
        let mut reports = ReportsVec::new();
        let mut market_events = MarketEventsVec::new();

        let mut amended = false;
        let mut placed = false;
        let mut rejected = false;
        let mut cancelled = false;
        let mut book_changed = false;
        let mut snapshot = Some(snapshot);

        for ev in engine_events {
            match ev {
                EngineEvent::OrderRejected { order_id, reason } => {
                    rejected = true;
                    if let Some(snap) = snapshot.take() {
                        self.accounts.restore_reservation(order_id, snap);
                    }
                    reports.push(ExecutionReport {
                        seq,
                        ts_ns,
                        user_id: cmd.user_id,
                        symbol: cmd.symbol.clone(),
                        event: ExecEvent::Rejected {
                            order_id,
                            reason: ExchangeRejectReason::Engine(reason),
                        },
                    });
                }
                EngineEvent::OrderAmended {
                    order_id,
                    amount,
                    price,
                    side,
                } => {
                    amended = true;
                    book_changed = true;
                    self.oms.apply_amended(order_id, amount, price);
                    reports.push(ExecutionReport {
                        seq,
                        ts_ns,
                        user_id: cmd.user_id,
                        symbol: cmd.symbol.clone(),
                        event: ExecEvent::Amended {
                            order_id,
                            side,
                            amount,
                            price,
                        },
                    });
                }
                EngineEvent::TradeExecuted(trade) => {
                    book_changed = true;
                    Self::settle_matched_trade(
                        &mut self.oms,
                        &mut self.accounts,
                        &cmd.symbol,
                        cmd.user_id,
                        tracked.side,
                        &trade,
                        spec,
                        base_idx,
                        quote_idx,
                        seq,
                        ts_ns,
                        &mut reports,
                        &mut market_events,
                    );
                }
                EngineEvent::OrderPlaced {
                    order_id,
                    amount,
                    price,
                    side,
                } => {
                    placed = true;
                    book_changed = true;
                    self.oms.apply_amended(order_id, amount, price);
                    reports.push(ExecutionReport {
                        seq,
                        ts_ns,
                        user_id: cmd.user_id,
                        symbol: cmd.symbol.clone(),
                        event: ExecEvent::Placed {
                            order_id,
                            side,
                            amount,
                            price,
                        },
                    });
                }
                EngineEvent::OrderCancelled {
                    order_id,
                    remaining_amount,
                    reason,
                } => {
                    cancelled = true;
                    self.accounts.release_reservation(order_id);
                    self.oms.mark_cancelled(order_id);
                    reports.push(ExecutionReport {
                        seq,
                        ts_ns,
                        user_id: cmd.user_id,
                        symbol: cmd.symbol.clone(),
                        event: ExecEvent::Cancelled {
                            order_id,
                            remaining_amount,
                            reason,
                        },
                    });
                }
            }
        }

        if !amended && !placed && !rejected && !cancelled {
            self.accounts.release_reservation(cmd.client_order_id);
            self.oms.mark_filled(cmd.client_order_id);
        }

        if book_changed {
            let bbo = market.engine.bbo();
            market_events.push(MarketEvent {
                seq,
                ts_ns,
                symbol: cmd.symbol.clone(),
                payload: MarketPayload::Bbo(bbo),
            });
        }

        self.journal
            .append(seq, ts_ns, cmd.symbol, reports, market_events)
    }

    fn cancel_all(&mut self, cmd: CancelAllCmd) -> ExchangeOutput {
        if let Some(ref sym) = cmd.symbol
            && !self.markets.contains_key(sym)
        {
            return ExchangeOutput {
                seq: self.journal.total_emitted(),
                ts_ns: self.clock.now_ns(),
                reports: ReportsVec::new(),
                market_events: MarketEventsVec::new(),
            };
        }

        let open = self.oms.open_orders(cmd.user_id, cmd.symbol.as_ref());
        let ts_ns = self.clock.now_ns();
        if open.is_empty() {
            return ExchangeOutput {
                seq: self.journal.total_emitted(),
                ts_ns,
                reports: ReportsVec::new(),
                market_events: MarketEventsVec::new(),
            };
        }

        let mut by_symbol: FxHashMap<Symbol, ReportsVec> = FxHashMap::default();
        let mut symbol_order: Vec<Symbol> = Vec::new();
        for tracked in open {
            let Some(entry) = self.markets.get_mut(&tracked.symbol) else {
                continue;
            };
            let Some(EngineEvent::OrderCancelled {
                order_id,
                remaining_amount,
                reason,
            }) = entry.market.engine.cancel_order(tracked.client_order_id)
            else {
                continue;
            };

            self.accounts.release_reservation(order_id);
            self.oms.mark_cancelled(order_id);

            let list = by_symbol.entry(tracked.symbol.clone()).or_insert_with(|| {
                symbol_order.push(tracked.symbol.clone());
                ReportsVec::new()
            });
            list.push(ExecutionReport {
                seq: 0,
                ts_ns,
                user_id: cmd.user_id,
                symbol: tracked.symbol,
                event: ExecEvent::Cancelled {
                    order_id,
                    remaining_amount,
                    reason,
                },
            });
        }

        let mut seq = self.journal.total_emitted();
        let mut all_reports = ReportsVec::new();
        let mut all_market_events = MarketEventsVec::new();
        for sym in symbol_order {
            let Some(mut sym_reports) = by_symbol.remove(&sym) else {
                continue;
            };
            seq = self.journal.alloc_seq();
            for rep in &mut sym_reports {
                rep.seq = seq;
            }
            let mut sym_market_events = MarketEventsVec::new();
            if let Some(bbo) = self.bbo(&sym) {
                sym_market_events.push(MarketEvent {
                    seq,
                    ts_ns,
                    symbol: sym.clone(),
                    payload: MarketPayload::Bbo(bbo),
                });
            }
            let out = self
                .journal
                .append(seq, ts_ns, sym, sym_reports, sym_market_events);
            all_reports.extend(out.reports);
            all_market_events.extend(out.market_events);
        }

        ExchangeOutput {
            seq,
            ts_ns,
            reports: all_reports,
            market_events: all_market_events,
        }
    }

    fn bbo(&self, symbol: &Symbol) -> Option<Bbo> {
        self.markets.get(symbol).map(|e| e.market.engine.bbo())
    }

    fn depth(&self, symbol: &Symbol, limit: usize) -> Option<OrderBookSnapshot> {
        self.markets
            .get(symbol)
            .map(|e| e.market.engine.depth(limit))
    }

    fn balance(&self, user_id: Uuid, asset: &Asset) -> Option<Balance> {
        self.accounts.balance(user_id, asset)
    }

    fn open_orders(&self, user_id: Uuid, symbol: Option<&Symbol>) -> Vec<TrackedOrder> {
        SpotExchange::open_orders(self, user_id, symbol)
    }
}

fn estimate_market_buy_cost<E: Engine>(
    market: &Market<E>,
    cmd: &PlaceOrderCmd,
    skip_raw_init: u128,
) -> Result<Decimal, ExchangeRejectReason> {
    // Validates amount bounds first so InvalidAmount takes precedence over InsufficientBalance.
    let _ = try_amount_to_decimal(cmd.amount, market.spec.amount_scale)?;

    for limit in [16usize, 128, usize::MAX] {
        let snapshot = market.engine.depth(limit);
        let mut skip_raw = skip_raw_init;
        let mut need_raw = cmd.amount.raw();
        let mut total_cost = Decimal::ZERO;

        for lvl in &snapshot.asks {
            let mut lvl_raw = lvl.amount.raw();
            if skip_raw > 0 {
                let skipped = min(skip_raw, lvl_raw);
                skip_raw -= skipped;
                lvl_raw -= skipped;
            }
            if lvl_raw == 0 {
                continue;
            }
            if need_raw == 0 {
                break;
            }
            let take_raw = min(need_raw, lvl_raw);
            let take_dec = try_amount_to_decimal(Amount::new(take_raw), market.spec.amount_scale)?;
            let price_dec = try_price_to_decimal(lvl.price, market.spec.price_scale)?;
            let cost = price_dec
                .checked_mul(take_dec)
                .ok_or(ExchangeRejectReason::InsufficientBalance)?;
            total_cost += cost;
            need_raw -= take_raw;
        }

        if need_raw == 0 || snapshot.asks.len() < limit || limit == usize::MAX {
            return Ok(total_cost);
        }
    }

    Ok(Decimal::ZERO)
}
