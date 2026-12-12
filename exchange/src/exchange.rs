use std::cmp::min;

use clock::{Clock, SystemClock};
use match_engine::{
    Amount, Bbo, Engine, EngineConfigError, EngineEvent, IncomingOrder, MatchEngine,
    OrderBookSnapshot, OrderSide, OrderType, PublicTrade, SelfTradeAction,
};
use rust_decimal::Decimal;
use rustc_hash::FxHashMap;
use uuid::Uuid;

use crate::{
    accounts::{Accounts, FeeSchedule, try_amount_to_decimal},
    contract::{
        Asset, Balance, CancelOrderCmd, Exchange, ExchangeOutput, ExchangeRejectReason,
        ExecEvent, ExecutionReport, MarketEvent, MarketPayload, OrderRole, PlaceOrderCmd, Symbol,
    },
    journal::Journal,
    market::{Market, MarketSpec},
    oms::{Oms, OrderStatus},
};

pub struct SpotExchange<C: Clock = SystemClock, E: Engine = MatchEngine> {
    clock: C,
    markets: FxHashMap<Symbol, Market<E>>,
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

    pub fn add_market(&mut self, market: Market<E>) {
        self.markets.insert(market.spec.symbol.clone(), market);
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
        self.journal
            .append(seq, ts_ns, cmd.symbol.clone(), vec![report], Vec::new())
    }

    fn reject_cancel(
        &mut self,
        cmd: &CancelOrderCmd,
        reason: ExchangeRejectReason,
    ) -> ExchangeOutput {
        let ts_ns = self.clock.now_ns();
        let seq = self.journal.alloc_seq();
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
        self.journal
            .append(seq, ts_ns, cmd.symbol.clone(), vec![report], Vec::new())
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
        let Some(market) = self.markets.get(&cmd.symbol) else {
            return self.reject_place(&cmd, ExchangeRejectReason::SymbolNotFound);
        };
        let spec = market.spec.clone();

        if let Err(reason) = self.oms.pre_check_new_order(&cmd, &spec) {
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

        if let Err(reason) = self.accounts.reserve_for_order(
            cmd.user_id,
            cmd.client_order_id,
            cmd.side,
            cmd.amount,
            &cmd.order_type,
            &spec,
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

        let engine_events = self
            .markets
            .get_mut(&cmd.symbol)
            .expect("market checked above")
            .engine
            .process(incoming);

        let ts_ns = self.clock.now_ns();
        let seq = self.journal.alloc_seq();
        let mut reports = Vec::with_capacity(engine_events.len() * 2);
        let mut market_events = Vec::with_capacity(engine_events.len() + 1);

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
                    let maker_side = self.oms.on_maker_fill(trade.maker_order_id, trade.amount);
                    let (buyer_order_id, seller_order_id, buyer_role, seller_role) =
                        match cmd.side {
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

                    let (buyer_fee, seller_fee) = self.accounts.settle_trade(
                        trade.buyer_id,
                        trade.seller_id,
                        buyer_order_id,
                        seller_order_id,
                        buyer_role,
                        seller_role,
                        trade.price.0,
                        trade.amount,
                        &spec,
                    );

                    let (maker_id, maker_fee, maker_fee_asset, taker_fee, taker_fee_asset) =
                        match cmd.side {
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
                        symbol: cmd.symbol.clone(),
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
                        user_id: cmd.user_id,
                        symbol: cmd.symbol.clone(),
                        event: ExecEvent::Trade {
                            trade_id: trade.trade_id,
                            order_id: trade.taker_order_id,
                            role: OrderRole::Taker,
                            side: cmd.side,
                            price: trade.price,
                            amount: trade.amount,
                            fee: taker_fee,
                            fee_asset: taker_fee_asset,
                        },
                    });

                    market_events.push(MarketEvent {
                        seq,
                        ts_ns,
                        symbol: cmd.symbol.clone(),
                        payload: MarketPayload::Trade(PublicTrade::from_trade(&trade, cmd.side)),
                    });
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

        if book_changed
            && let Some(bbo) = self.bbo(&cmd.symbol)
        {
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
        if !self.markets.contains_key(&cmd.symbol) {
            return self.reject_cancel(&cmd, ExchangeRejectReason::SymbolNotFound);
        }

        if let Err(reason) = self.oms.pre_check_cancel(&cmd) {
            return self.reject_cancel(&cmd, reason);
        }

        let engine_event = self
            .markets
            .get_mut(&cmd.symbol)
            .expect("market checked above")
            .engine
            .cancel_order(cmd.client_order_id);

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
        let mut market_events = Vec::new();
        if let Some(bbo) = self.bbo(&cmd.symbol) {
            market_events.push(MarketEvent {
                seq,
                ts_ns,
                symbol: cmd.symbol.clone(),
                payload: MarketPayload::Bbo(bbo),
            });
        }

        self.journal
            .append(seq, ts_ns, cmd.symbol, vec![report], market_events)
    }

    fn bbo(&self, symbol: &Symbol) -> Option<Bbo> {
        self.markets.get(symbol).map(|m| m.engine.bbo())
    }

    fn depth(&self, symbol: &Symbol, limit: usize) -> Option<OrderBookSnapshot> {
        self.markets.get(symbol).map(|m| m.engine.depth(limit))
    }

    fn balance(&self, user_id: Uuid, asset: &Asset) -> Option<Balance> {
        self.accounts.balance(user_id, asset)
    }
}

fn estimate_market_buy_cost<E: Engine>(
    market: &Market<E>,
    cmd: &PlaceOrderCmd,
    mut skip_raw: u128,
) -> Result<Decimal, ExchangeRejectReason> {
    // Validates amount bounds first so InvalidAmount takes precedence over InsufficientBalance.
    let _ = try_amount_to_decimal(cmd.amount, market.spec.amount_scale)?;
    let snapshot = market.engine.depth(usize::MAX);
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
        let cost = lvl
            .price
            .0
            .normalize()
            .checked_mul(take_dec)
            .ok_or(ExchangeRejectReason::InsufficientBalance)?;
        total_cost += cost;
        need_raw -= take_raw;
    }

    Ok(total_cost.normalize())
}
