use std::{
    cmp::{Ordering, Reverse, min},
    collections::{BinaryHeap, VecDeque},
    time::Instant,
};

use clock::{Clock, SimClock};
use exchange::{
    AmendOrderCmd, CancelAllCmd, CancelOrderCmd, Exchange, ExchangeOutput, MarketEvent,
    PlaceOrderCmd, Symbol,
};
use match_engine::{Bbo, OrderBookSnapshot};
use rustc_hash::FxHashMap;
use uuid::Uuid;

use crate::{
    bot::{Bot, SyncBot, SyncBotAdapter},
    protocol::{
        BotAccountConfig, BotCommand, BotEvent, BotSnapshot, GatewayError, ThinkPolicy,
        TickConfig, TickDecision, TickInput,
    },
};

#[derive(Debug, Clone)]
enum TaskKind {
    InboundCommand { user_id: Uuid, cmd: BotCommand },
    DeliverEvent { user_id: Uuid, event: BotEvent },
}

#[derive(Debug, Clone)]
struct ScheduledTask {
    deliver_at_ns: u64,
    seq: u64,
    kind: TaskKind,
}

impl PartialEq for ScheduledTask {
    fn eq(&self, other: &Self) -> bool {
        self.deliver_at_ns == other.deliver_at_ns && self.seq == other.seq
    }
}

impl Eq for ScheduledTask {}

impl PartialOrd for ScheduledTask {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ScheduledTask {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.deliver_at_ns, self.seq).cmp(&(other.deliver_at_ns, other.seq))
    }
}

struct AccountEntry {
    config: BotAccountConfig,
    inbox: VecDeque<BotEvent>,
    next_market_idx: u64,
    bot: Option<Box<dyn Bot>>,
}

pub struct Gateway<X: Exchange, C: Clock = SimClock> {
    exchange: X,
    clock: C,
    delays_enabled: bool,
    accounts: FxHashMap<Uuid, AccountEntry>,
    account_order: Vec<Uuid>,
    subscribers_by_symbol: FxHashMap<Symbol, Vec<Uuid>>,
    queue: BinaryHeap<Reverse<ScheduledTask>>,
    market_stream: VecDeque<MarketEvent>,
    market_stream_base: u64,
    next_seq: u64,
    current_tick: u64,
    base_ts_ns: Option<u64>,
    jitter_state: u64,
    tick_bbo_cache: FxHashMap<Symbol, Bbo>,
    tick_depth_cache: FxHashMap<(Symbol, usize), OrderBookSnapshot>,
    active_bots_buf: Vec<(Uuid, ThinkPolicy)>,
    tick_commands_buf: Vec<(Uuid, BotCommand)>,
    scratch_events: Vec<BotEvent>,
    scratch_snapshot: BotSnapshot,
}

const DEFAULT_JITTER_SEED: u64 = 0x9E37_79B9_7F4A_7C15;

impl<X: Exchange, C: Clock> Gateway<X, C> {
    pub fn new(exchange: X, clock: C) -> Self {
        Self {
            exchange,
            clock,
            delays_enabled: true,
            accounts: FxHashMap::default(),
            account_order: Vec::new(),
            subscribers_by_symbol: FxHashMap::default(),
            queue: BinaryHeap::new(),
            market_stream: VecDeque::new(),
            market_stream_base: 0,
            next_seq: 0,
            current_tick: 0,
            base_ts_ns: None,
            jitter_state: DEFAULT_JITTER_SEED,
            tick_bbo_cache: FxHashMap::default(),
            tick_depth_cache: FxHashMap::default(),
            active_bots_buf: Vec::new(),
            tick_commands_buf: Vec::new(),
            scratch_events: Vec::new(),
            scratch_snapshot: BotSnapshot::default(),
        }
    }

    pub fn with_jitter_seed(mut self, seed: u64) -> Self {
        self.jitter_state = if seed == 0 { DEFAULT_JITTER_SEED } else { seed };
        self
    }

    pub fn with_delays(mut self, enabled: bool) -> Self {
        self.delays_enabled = enabled;
        self
    }

    pub fn set_delays_enabled(&mut self, enabled: bool) {
        self.delays_enabled = enabled;
    }

    pub fn delays_enabled(&self) -> bool {
        self.delays_enabled
    }

    pub fn clock(&self) -> &C {
        &self.clock
    }

    pub fn exchange(&self) -> &X {
        &self.exchange
    }

    pub fn exchange_mut(&mut self) -> &mut X {
        &mut self.exchange
    }

    pub fn current_tick(&self) -> u64 {
        self.current_tick
    }

    pub fn register_account(&mut self, config: BotAccountConfig) {
        self.upsert_account(config, None);
    }

    pub fn register_bot(&mut self, config: BotAccountConfig, bot: impl Bot + 'static) {
        self.upsert_account(config, Some(Box::new(bot)));
    }

    pub fn register_sync_bot(&mut self, config: BotAccountConfig, bot: impl SyncBot + 'static) {
        self.upsert_account(config, Some(Box::new(SyncBotAdapter::new(bot))));
    }

    fn upsert_account(&mut self, config: BotAccountConfig, bot: Option<Box<dyn Bot>>) {
        let user_id = config.user_id;
        if let Some(old_acc) = self.accounts.get(&user_id) {
            for sym in &old_acc.config.subscriptions {
                if let Some(list) = self.subscribers_by_symbol.get_mut(sym) {
                    list.retain(|&u| u != user_id);
                }
            }
        } else {
            self.account_order.push(user_id);
        }
        for sym in &config.subscriptions {
            let list = self.subscribers_by_symbol.entry(sym.clone()).or_default();
            if !list.contains(&user_id) {
                list.push(user_id);
            }
        }
        let stream_tail = self.market_stream_base + self.market_stream.len() as u64;
        self.accounts.insert(
            user_id,
            AccountEntry {
                config,
                inbox: VecDeque::new(),
                next_market_idx: stream_tail,
                bot,
            },
        );
    }

    pub fn submit(&mut self, user_id: Uuid, cmd: BotCommand) -> Result<(), GatewayError> {
        let Some(acc) = self.accounts.get(&user_id) else {
            return Err(GatewayError::AccountNotRegistered);
        };
        let tx_base = acc.config.tx_latency_ns;
        let tx_jitter = acc.config.tx_jitter_ns;

        let now = self.clock.now_ns();
        if self.delays_enabled {
            let latency = self.sample_latency_ns(tx_base, tx_jitter);
            let deliver_at_ns = now.saturating_add(latency);
            self.schedule(deliver_at_ns, TaskKind::InboundCommand { user_id, cmd });
        } else {
            self.execute_command_now(user_id, cmd);
        }
        Ok(())
    }

    pub fn poll_events(&mut self, user_id: Uuid) -> Vec<BotEvent> {
        let up_to_ns = self.clock.now_ns();
        let mut out = Vec::new();
        self.collect_ready_events(user_id, up_to_ns, &mut out);
        self.gc_market_stream();
        out
    }

    pub fn market_stream_len(&self) -> usize {
        self.market_stream.len()
    }

    pub fn pending_tasks(&self) -> usize {
        self.queue.len()
    }

    fn schedule(&mut self, deliver_at_ns: u64, kind: TaskKind) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.queue.push(Reverse(ScheduledTask {
            deliver_at_ns,
            seq,
            kind,
        }));
    }

    fn sample_latency_from(jitter_state: &mut u64, base_ns: u64, jitter_ns: u64) -> u64 {
        if jitter_ns == 0 {
            return base_ns;
        }
        *jitter_state = jitter_state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let span = jitter_ns.saturating_add(1);
        let offset = (*jitter_state >> 16) % span;
        base_ns.saturating_add(offset)
    }

    fn sample_latency_ns(&mut self, base_ns: u64, jitter_ns: u64) -> u64 {
        Self::sample_latency_from(&mut self.jitter_state, base_ns, jitter_ns)
    }

    fn execute_command_now(&mut self, user_id: Uuid, cmd: BotCommand) {
        let output = match cmd {
            BotCommand::PlaceOrder {
                symbol,
                client_order_id,
                side,
                amount,
                order_type,
            } => self.exchange.place_order(PlaceOrderCmd {
                symbol,
                client_order_id,
                user_id,
                side,
                amount,
                order_type,
            }),
            BotCommand::CancelOrder {
                symbol,
                client_order_id,
            } => self.exchange.cancel_order(CancelOrderCmd {
                symbol,
                client_order_id,
                user_id,
            }),
            BotCommand::AmendOrder {
                symbol,
                client_order_id,
                new_amount,
                new_price,
                post_only,
            } => self.exchange.amend_order(AmendOrderCmd {
                symbol,
                client_order_id,
                user_id,
                new_amount,
                new_price,
                post_only,
            }),
            BotCommand::CancelAll { symbol } => self.exchange.cancel_all(CancelAllCmd {
                user_id,
                symbol,
            }),
        };

        self.dispatch_exchange_output(output);
    }

    fn dispatch_exchange_output(&mut self, output: ExchangeOutput) {
        let now = self.clock.now_ns();

        for report in output.reports {
            let target_user = report.user_id;
            let event = BotEvent::Execution(report);
            Self::route_event_split(
                self.delays_enabled,
                &mut self.accounts,
                &mut self.queue,
                &mut self.next_seq,
                &mut self.jitter_state,
                target_user,
                event,
                now,
            );
        }

        for market_ev in output.market_events {
            let Some(subscribers) = self.subscribers_by_symbol.get(&market_ev.symbol) else {
                continue;
            };
            if subscribers.is_empty() {
                continue;
            }

            let mut any_cursor_consumer = false;
            for &uid in subscribers {
                let uses_jitter = self.delays_enabled
                    && self
                        .accounts
                        .get(&uid)
                        .is_some_and(|a| a.config.rx_jitter_ns > 0);
                if uses_jitter {
                    Self::route_event_split(
                        self.delays_enabled,
                        &mut self.accounts,
                        &mut self.queue,
                        &mut self.next_seq,
                        &mut self.jitter_state,
                        uid,
                        BotEvent::Market(market_ev.clone()),
                        now,
                    );
                } else {
                    any_cursor_consumer = true;
                }
            }

            if any_cursor_consumer {
                self.market_stream.push_back(market_ev);
            }
        }
    }

    fn collect_ready_events(&mut self, user_id: Uuid, up_to_ns: u64, out: &mut Vec<BotEvent>) {
        let Some(acc) = self.accounts.get_mut(&user_id) else {
            return;
        };

        for ev in acc.inbox.drain(..) {
            out.push(ev);
        }
        let had_inbox = !out.is_empty();

        if !self.delays_enabled || acc.config.rx_jitter_ns == 0 {
            let rx_lat = if self.delays_enabled {
                acc.config.rx_latency_ns
            } else {
                0
            };
            let offset = acc.next_market_idx.saturating_sub(self.market_stream_base) as usize;
            let mut consumed = 0usize;
            for ev in self.market_stream.iter().skip(offset) {
                if self.delays_enabled && ev.ts_ns.saturating_add(rx_lat) > up_to_ns {
                    break;
                }
                consumed += 1;
                if acc.config.subscriptions.contains(&ev.symbol) {
                    out.push(BotEvent::Market(ev.clone()));
                }
            }
            acc.next_market_idx += consumed as u64;
            if had_inbox && out.len() > 1 {
                out.sort_by_key(|ev| match ev {
                    BotEvent::Execution(r) => (r.ts_ns, r.seq, 0u8),
                    BotEvent::Market(m) => (m.ts_ns, m.seq, 1u8),
                });
            }
        } else {
            acc.next_market_idx = self.market_stream_base + self.market_stream.len() as u64;
        }
    }

    fn gc_market_stream(&mut self) {
        if self.market_stream.is_empty() {
            return;
        }
        let tail = self.market_stream_base + self.market_stream.len() as u64;
        let mut min_idx = tail;
        for acc in self.accounts.values() {
            let uses_stream = !acc.config.subscriptions.is_empty()
                && (!self.delays_enabled || acc.config.rx_jitter_ns == 0);
            if uses_stream && acc.next_market_idx < min_idx {
                min_idx = acc.next_market_idx;
            }
        }
        let drop_count = min_idx.saturating_sub(self.market_stream_base) as usize;
        for _ in 0..drop_count {
            self.market_stream.pop_front();
        }
        self.market_stream_base += drop_count as u64;
    }

    #[allow(clippy::too_many_arguments)]
    fn route_event_split(
        delays_enabled: bool,
        accounts: &mut FxHashMap<Uuid, AccountEntry>,
        queue: &mut BinaryHeap<Reverse<ScheduledTask>>,
        next_seq: &mut u64,
        jitter_state: &mut u64,
        user_id: Uuid,
        event: BotEvent,
        now_ns: u64,
    ) {
        if delays_enabled {
            let Some(acc) = accounts.get(&user_id) else {
                return;
            };
            let latency = Self::sample_latency_from(
                jitter_state,
                acc.config.rx_latency_ns,
                acc.config.rx_jitter_ns,
            );
            let deliver_at_ns = now_ns.saturating_add(latency);
            let seq = *next_seq;
            *next_seq += 1;
            queue.push(Reverse(ScheduledTask {
                deliver_at_ns,
                seq,
                kind: TaskKind::DeliverEvent { user_id, event },
            }));
        } else if let Some(acc) = accounts.get_mut(&user_id) {
            acc.inbox.push_back(event);
        }
    }

    fn take_tick_input(
        &mut self,
        user_id: Uuid,
        tick: u64,
        ts_ns: u64,
        tick_step_ns: u64,
    ) -> Option<TickInput> {
        if !self.accounts.contains_key(&user_id) {
            return None;
        }

        let mut events = std::mem::take(&mut self.scratch_events);
        events.clear();
        self.collect_ready_events(user_id, ts_ns, &mut events);

        let acc = self.accounts.get(&user_id)?;
        let snapshot = if acc.config.include_snapshot {
            let mut snap = std::mem::take(&mut self.scratch_snapshot);
            snap.bbo.clear();
            snap.balances.clear();
            snap.depth.clear();
            snap.open_orders.clear();

            for sym in &acc.config.subscriptions {
                let cached_bbo = if let Some(&level) = self.tick_bbo_cache.get(sym) {
                    Some(level)
                } else if let Some(level) = self.exchange.bbo(sym) {
                    self.tick_bbo_cache.insert(sym.clone(), level);
                    Some(level)
                } else {
                    None
                };
                if let Some(level) = cached_bbo {
                    snap.bbo.insert(sym.clone(), level);
                }

                if let Some(limit) = acc.config.snapshot_depth_limit {
                    let key = (sym.clone(), limit);
                    if let Some(cached) = self.tick_depth_cache.get(&key) {
                        snap.depth.insert(sym.clone(), cached.clone());
                    } else if let Some(book_depth) = self.exchange.depth(sym, limit) {
                        self.tick_depth_cache.insert(key, book_depth.clone());
                        snap.depth.insert(sym.clone(), book_depth);
                    }
                }
            }
            for asset in &acc.config.snapshot_assets {
                if let Some(bal) = self.exchange.balance(user_id, asset) {
                    snap.balances.insert(asset.clone(), bal);
                }
            }
            if acc.config.include_open_orders {
                snap.open_orders = self.exchange.open_orders(user_id, None);
            }
            Some(snap)
        } else {
            None
        };

        Some(TickInput {
            tick,
            ts_ns,
            tick_step_ns,
            events,
            snapshot,
        })
    }

    fn recycle_tick_input(&mut self, mut input: TickInput) {
        input.events.clear();
        self.scratch_events = input.events;
        if let Some(mut snap) = input.snapshot {
            snap.bbo.clear();
            snap.balances.clear();
            snap.depth.clear();
            snap.open_orders.clear();
            self.scratch_snapshot = snap;
        }
    }
}

impl<X: Exchange> Gateway<X, SimClock> {
    /// Executes all scheduled commands/events whose delivery time is `<= up_to_ns`.
    pub fn flush_until(&mut self, up_to_ns: u64) {
        while let Some(Reverse(peek)) = self.queue.peek() {
            if peek.deliver_at_ns > up_to_ns {
                break;
            }
            let Reverse(task) = self.queue.pop().expect("peeked task must exist");
            self.clock.advance_to(task.deliver_at_ns);
            match task.kind {
                TaskKind::InboundCommand { user_id, cmd } => {
                    self.execute_command_now(user_id, cmd);
                }
                TaskKind::DeliverEvent { user_id, event } => {
                    if let Some(acc) = self.accounts.get_mut(&user_id) {
                        acc.inbox.push_back(event);
                    }
                }
            }
        }
        self.clock.advance_to(up_to_ns);
    }

    /// Runs a single barrier-synchronized tick across all registered bots:
    /// 1. Advances `SimClock` and flushes due inbound commands & deliverable events up to tick time.
    /// 2. Fan-out: pushes `TickInput` to every bot (non-blocking).
    /// 3. Fan-in: collects `TickDecision` from every bot within `max_tick_wall_time` & `ThinkPolicy`.
    /// 4. Schedules commands from `Ready` bots into the latency queue.
    pub fn step_tick(&mut self, tick_cfg: TickConfig) -> Vec<(Uuid, TickDecision)> {
        self.step_tick_inner(tick_cfg, true)
    }

    pub fn run_ticks(&mut self, tick_count: u64, tick_cfg: TickConfig) {
        for _ in 0..tick_count {
            let _ = self.step_tick_inner(tick_cfg, false);
        }
    }

    fn step_tick_inner(
        &mut self,
        tick_cfg: TickConfig,
        collect_decisions: bool,
    ) -> Vec<(Uuid, TickDecision)> {
        let base = *self.base_ts_ns.get_or_insert_with(|| self.clock.now_ns());
        let tick = self.current_tick;
        let ts_ns = base.saturating_add(tick.saturating_mul(tick_cfg.tick_step_ns));

        self.flush_until(ts_ns);
        self.tick_bbo_cache.clear();
        self.tick_depth_cache.clear();
        self.active_bots_buf.clear();
        self.tick_commands_buf.clear();

        // Phase 1: Fan-out inputs to all registered bots
        for idx in 0..self.account_order.len() {
            let user_id = self.account_order[idx];
            let has_bot = self
                .accounts
                .get(&user_id)
                .is_some_and(|acc| acc.bot.is_some());
            if !has_bot {
                continue;
            }
            if let Some(input) = self.take_tick_input(user_id, tick, ts_ns, tick_cfg.tick_step_ns) {
                if let Some(acc) = self.accounts.get_mut(&user_id)
                    && let Some(bot) = acc.bot.as_mut()
                {
                    bot.push_tick(&input);
                    self.active_bots_buf.push((user_id, acc.config.think_policy));
                }
                self.recycle_tick_input(input);
            }
        }
        self.gc_market_stream();

        // Phase 2: Fan-in decisions bounded by global tick wall-time cap and per-bot think budget
        let tick_deadline = tick_cfg.max_tick_wall_time.map(|d| Instant::now() + d);
        let mut decisions = if collect_decisions {
            Vec::with_capacity(self.active_bots_buf.len())
        } else {
            Vec::new()
        };

        for idx in 0..self.active_bots_buf.len() {
            let (user_id, think_policy) = self.active_bots_buf[idx];
            let deadline = match think_policy {
                ThinkPolicy::Blocking => tick_deadline,
                ThinkPolicy::Budget(budget) => {
                    let bot_dl = Instant::now() + budget;
                    Some(match tick_deadline {
                        Some(global_dl) => min(global_dl, bot_dl),
                        None => bot_dl,
                    })
                }
            };

            let decision = self
                .accounts
                .get_mut(&user_id)
                .and_then(|acc| acc.bot.as_mut())
                .map(|bot| bot.poll_decision(deadline))
                .unwrap_or(TickDecision::NotReady);

            if collect_decisions {
                if let TickDecision::Ready(ref cmds) = decision {
                    for cmd in cmds {
                        self.tick_commands_buf.push((user_id, cmd.clone()));
                    }
                }
                decisions.push((user_id, decision));
            } else if let TickDecision::Ready(cmds) = decision {
                for cmd in cmds {
                    self.tick_commands_buf.push((user_id, cmd));
                }
            }
        }

        let mut cmds = std::mem::take(&mut self.tick_commands_buf);
        for (user_id, cmd) in cmds.drain(..) {
            let _ = self.submit(user_id, cmd);
        }
        self.tick_commands_buf = cmds;

        self.current_tick += 1;
        decisions
    }
}
