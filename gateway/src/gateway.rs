use std::{
    cmp::{Ordering, Reverse, min},
    collections::{BinaryHeap, VecDeque},
    time::Instant,
};

use clock::{Clock, SimClock};
use exchange::{
    AmendOrderCmd, CancelAllCmd, CancelOrderCmd, Exchange, ExchangeOutput, PlaceOrderCmd,
};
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
    bot: Option<Box<dyn Bot>>,
}

pub struct Gateway<X: Exchange, C: Clock = SimClock> {
    exchange: X,
    clock: C,
    delays_enabled: bool,
    accounts: FxHashMap<Uuid, AccountEntry>,
    account_order: Vec<Uuid>,
    queue: BinaryHeap<Reverse<ScheduledTask>>,
    next_seq: u64,
    current_tick: u64,
    base_ts_ns: Option<u64>,
    jitter_state: u64,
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
            queue: BinaryHeap::new(),
            next_seq: 0,
            current_tick: 0,
            base_ts_ns: None,
            jitter_state: DEFAULT_JITTER_SEED,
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
        if !self.accounts.contains_key(&user_id) {
            self.account_order.push(user_id);
        }
        self.accounts.insert(
            user_id,
            AccountEntry {
                config,
                inbox: VecDeque::new(),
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
        self.accounts
            .get_mut(&user_id)
            .map(|acc| acc.inbox.drain(..).collect())
            .unwrap_or_default()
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

    fn sample_latency_ns(&mut self, base_ns: u64, jitter_ns: u64) -> u64 {
        if jitter_ns == 0 {
            return base_ns;
        }
        // Deterministic SplitMix64/LCG step for reproducible jitter.
        self.jitter_state = self
            .jitter_state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let span = jitter_ns.saturating_add(1);
        let offset = (self.jitter_state >> 16) % span;
        base_ns.saturating_add(offset)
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
            self.route_event(target_user, event, now);
        }

        for market_ev in output.market_events {
            let subscribers: Vec<Uuid> = self
                .account_order
                .iter()
                .copied()
                .filter(|uid| {
                    self.accounts
                        .get(uid)
                        .is_some_and(|a| a.config.subscriptions.contains(&market_ev.symbol))
                })
                .collect();

            for uid in subscribers {
                self.route_event(uid, BotEvent::Market(market_ev.clone()), now);
            }
        }
    }

    fn route_event(&mut self, user_id: Uuid, event: BotEvent, now_ns: u64) {
        let Some(acc) = self.accounts.get(&user_id) else {
            return;
        };
        let rx_base = acc.config.rx_latency_ns;
        let rx_jitter = acc.config.rx_jitter_ns;

        if self.delays_enabled {
            let latency = self.sample_latency_ns(rx_base, rx_jitter);
            let deliver_at_ns = now_ns.saturating_add(latency);
            self.schedule(deliver_at_ns, TaskKind::DeliverEvent { user_id, event });
        } else if let Some(acc) = self.accounts.get_mut(&user_id) {
            acc.inbox.push_back(event);
        }
    }

    fn build_tick_input(&mut self, user_id: Uuid, tick: u64, ts_ns: u64, tick_step_ns: u64) -> Option<TickInput> {
        let acc = self.accounts.get_mut(&user_id)?;
        let events: Vec<BotEvent> = acc.inbox.drain(..).collect();

        let snapshot = if acc.config.include_snapshot {
            let mut bbo = FxHashMap::default();
            let mut depth = FxHashMap::default();
            for sym in &acc.config.subscriptions {
                if let Some(level) = self.exchange.bbo(sym) {
                    bbo.insert(sym.clone(), level);
                }
                if let Some(limit) = acc.config.snapshot_depth_limit
                    && let Some(book_depth) = self.exchange.depth(sym, limit)
                {
                    depth.insert(sym.clone(), book_depth);
                }
            }
            let mut balances = FxHashMap::default();
            for asset in &acc.config.snapshot_assets {
                if let Some(bal) = self.exchange.balance(user_id, asset) {
                    balances.insert(asset.clone(), bal);
                }
            }
            let open_orders = if acc.config.include_open_orders {
                self.exchange.open_orders(user_id, None)
            } else {
                Vec::new()
            };
            Some(BotSnapshot {
                bbo,
                balances,
                depth,
                open_orders,
            })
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
        let base = *self.base_ts_ns.get_or_insert_with(|| self.clock.now_ns());
        let tick = self.current_tick;
        let ts_ns = base.saturating_add(tick.saturating_mul(tick_cfg.tick_step_ns));

        self.flush_until(ts_ns);

        // Phase 1: Fan-out inputs to all registered bots
        let mut active_bots = Vec::with_capacity(self.account_order.len());
        let users = self.account_order.clone();
        for user_id in users {
            let has_bot = self
                .accounts
                .get(&user_id)
                .is_some_and(|acc| acc.bot.is_some());
            if !has_bot {
                continue;
            }
            if let Some(input) = self.build_tick_input(user_id, tick, ts_ns, tick_cfg.tick_step_ns)
                && let Some(acc) = self.accounts.get_mut(&user_id)
                && let Some(bot) = acc.bot.as_mut()
            {
                bot.push_tick(&input);
                active_bots.push((user_id, acc.config.think_policy));
            }
        }

        // Phase 2: Fan-in decisions bounded by global tick wall-time cap and per-bot think budget
        let tick_deadline = tick_cfg.max_tick_wall_time.map(|d| Instant::now() + d);
        let mut decisions = Vec::with_capacity(active_bots.len());
        let mut commands_to_submit = Vec::new();

        for (user_id, think_policy) in active_bots {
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

            if let TickDecision::Ready(ref cmds) = decision {
                for cmd in cmds {
                    commands_to_submit.push((user_id, cmd.clone()));
                }
            }
            decisions.push((user_id, decision));
        }

        for (user_id, cmd) in commands_to_submit {
            let _ = self.submit(user_id, cmd);
        }

        self.current_tick += 1;
        decisions
    }

    pub fn run_ticks(&mut self, tick_count: u64, tick_cfg: TickConfig) {
        for _ in 0..tick_count {
            let _ = self.step_tick(tick_cfg);
        }
    }
}
