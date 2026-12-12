use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

use clock::SimClock;
use exchange::{Asset, Exchange, FeeSchedule, MarketSpec, SpotExchange, Symbol};
use gateway::{
    Bot, BotAccountConfig, BotCommand, Gateway, SyncBot, ThinkPolicy, ThreadedBot, TickConfig,
    TickDecision, TickInput,
};
use match_engine::{
    Amount, ClientOrderId, OrderSide, OrderType, Price, SelfTradeAction, TimeInForce,
};
use rust_decimal::Decimal;
use uuid::Uuid;

const ONE_BTC: u128 = 1_000_000;
const MS: u64 = 1_000_000;

struct SimpleMarketMaker {
    symbol: Symbol,
    next_cid: u128,
    active_bid: Option<ClientOrderId>,
    active_ask: Option<ClientOrderId>,
}

impl SimpleMarketMaker {
    fn new(symbol: Symbol) -> Self {
        Self {
            symbol,
            next_cid: 1,
            active_bid: None,
            active_ask: None,
        }
    }

    fn alloc_cid(&mut self) -> ClientOrderId {
        let id = self.next_cid;
        self.next_cid += 1;
        Uuid::from_u128(0xAA00 + id)
    }
}

impl SyncBot for SimpleMarketMaker {
    fn on_tick(&mut self, input: &TickInput) -> Vec<BotCommand> {
        if input.tick % 2 != 0 {
            return Vec::new();
        }
        let mut cmds = Vec::with_capacity(4);
        if let Some(old_bid) = self.active_bid.take() {
            cmds.push(BotCommand::CancelOrder {
                symbol: self.symbol.clone(),
                client_order_id: old_bid,
            });
        }
        if let Some(old_ask) = self.active_ask.take() {
            cmds.push(BotCommand::CancelOrder {
                symbol: self.symbol.clone(),
                client_order_id: old_ask,
            });
        }

        let bid_cid = self.alloc_cid();
        let ask_cid = self.alloc_cid();
        self.active_bid = Some(bid_cid);
        self.active_ask = Some(ask_cid);

        cmds.push(BotCommand::PlaceOrder {
            symbol: self.symbol.clone(),
            client_order_id: bid_cid,
            side: OrderSide::Buy,
            amount: Amount(ONE_BTC),
            order_type: OrderType::Limit {
                post_only: true,
                price: Price(Decimal::new(10_000_000, 2)), // 100,000.00
                tif: TimeInForce::GTC,
            },
        });
        cmds.push(BotCommand::PlaceOrder {
            symbol: self.symbol.clone(),
            client_order_id: ask_cid,
            side: OrderSide::Sell,
            amount: Amount(ONE_BTC),
            order_type: OrderType::Limit {
                post_only: true,
                price: Price(Decimal::new(10_005_000, 2)), // 100,050.00
                tif: TimeInForce::GTC,
            },
        });
        cmds
    }
}

/// Slow bot wrapped in `ThreadedBot`: takes 12 ms on ticks where `tick % 5 == 1`,
/// causing `ThinkPolicy::Budget(3ms)` to record `NotReady` on that tick while the
/// bot continues receiving every subsequent tick's market data without stalling.
struct SlowComputeBot {
    symbol: Symbol,
    next_cid: u128,
    received_ticks: Arc<AtomicU64>,
    seen_events: Arc<AtomicU64>,
}

impl SyncBot for SlowComputeBot {
    fn on_tick(&mut self, input: &TickInput) -> Vec<BotCommand> {
        self.received_ticks.fetch_add(1, Ordering::Relaxed);
        self.seen_events
            .fetch_add(input.events.len() as u64, Ordering::Relaxed);

        if input.tick % 5 == 1 {
            std::thread::sleep(Duration::from_millis(12));
            self.next_cid += 1;
            return vec![BotCommand::PlaceOrder {
                symbol: self.symbol.clone(),
                client_order_id: Uuid::from_u128(0xBB00 + self.next_cid),
                side: OrderSide::Buy,
                amount: Amount(ONE_BTC / 4),
                order_type: OrderType::Market,
            }];
        }
        Vec::new()
    }
}

/// Direct implementation of the split `Bot` trait (`push_tick` + `poll_decision`),
/// explicitly returning `NotReady` for `think_ticks` ticks while still reading incoming data.
struct SplitIoBot {
    symbol: Symbol,
    seen_ticks: Arc<AtomicU64>,
    pending_until_tick: Option<u64>,
    current_tick: u64,
    next_cid: u128,
}

impl Bot for SplitIoBot {
    fn push_tick(&mut self, input: &TickInput) {
        self.current_tick = input.tick;
        self.seen_ticks.fetch_add(1, Ordering::Relaxed);
        if input.tick == 2 && self.pending_until_tick.is_none() {
            // Start multi-tick computation on tick 2; decision finishes on tick 4.
            self.pending_until_tick = Some(4);
        }
    }

    fn poll_decision(&mut self, _deadline: Option<std::time::Instant>) -> TickDecision {
        if let Some(target_tick) = self.pending_until_tick {
            if self.current_tick < target_tick {
                return TickDecision::NotReady;
            }
            self.pending_until_tick = None;
            self.next_cid += 1;
            return TickDecision::Ready(vec![BotCommand::PlaceOrder {
                symbol: self.symbol.clone(),
                client_order_id: Uuid::from_u128(0xCC00 + self.next_cid),
                side: OrderSide::Sell,
                amount: Amount(ONE_BTC / 4),
                order_type: OrderType::Market,
            }]);
        }
        TickDecision::Ready(Vec::new())
    }
}

fn main() {
    let symbol: Symbol = "BTC/USDT".into();
    let btc: Asset = "BTC".into();
    let usdt: Asset = "USDT".into();

    let clock = SimClock::new(0);
    let mut exchange = SpotExchange::with_default_fee(
        clock.clone(),
        FeeSchedule {
            maker_rate: Decimal::new(1, 4), // 1 bps
            taker_rate: Decimal::new(5, 4), // 5 bps
        },
    );
    let mut spec = MarketSpec::new(symbol.clone(), btc.clone(), usdt.clone());
    spec.tick_size = Some(Price(Decimal::new(50, 2)));
    spec.price_scale = 2;
    spec.amount_scale = 6;
    spec.lot_size = 1_000;
    spec.self_trade_action = SelfTradeAction::Skip;
    exchange.add_spot_market(spec).expect("market spec");

    let mm_id = Uuid::from_u128(1);
    let slow_id = Uuid::from_u128(2);
    let split_id = Uuid::from_u128(3);

    exchange.deposit(mm_id, btc.clone(), Decimal::new(20, 0));
    exchange.deposit(mm_id, usdt.clone(), Decimal::new(2_000_000, 0));
    exchange.deposit(slow_id, btc.clone(), Decimal::new(5, 0));
    exchange.deposit(slow_id, usdt.clone(), Decimal::new(500_000, 0));
    exchange.deposit(split_id, btc.clone(), Decimal::new(5, 0));
    exchange.deposit(split_id, usdt.clone(), Decimal::new(500_000, 0));

    let init_btc = exchange.accounts().total_supply(&btc);
    let init_usdt = exchange.accounts().total_supply(&usdt);

    let mut gateway = Gateway::new(exchange, clock);

    gateway.register_sync_bot(
        BotAccountConfig::new(mm_id, 100_000, 100_000).with_subscriptions(vec![symbol.clone()]),
        SimpleMarketMaker::new(symbol.clone()),
    );

    let slow_ticks = Arc::new(AtomicU64::new(0));
    let slow_events = Arc::new(AtomicU64::new(0));
    gateway.register_bot(
        BotAccountConfig::new(slow_id, 200_000, 200_000)
            .with_subscriptions(vec![symbol.clone()])
            .with_snapshot_assets(vec![btc.clone(), usdt.clone()])
            .with_think_policy(ThinkPolicy::Budget(Duration::from_millis(3))),
        ThreadedBot::spawn(SlowComputeBot {
            symbol: symbol.clone(),
            next_cid: 0,
            received_ticks: Arc::clone(&slow_ticks),
            seen_events: Arc::clone(&slow_events),
        }),
    );

    let split_ticks = Arc::new(AtomicU64::new(0));
    gateway.register_bot(
        BotAccountConfig::new(split_id, 200_000, 200_000)
            .with_subscriptions(vec![symbol.clone()]),
        SplitIoBot {
            symbol: symbol.clone(),
            seen_ticks: Arc::clone(&split_ticks),
            pending_until_tick: None,
            current_tick: 0,
            next_cid: 0,
        },
    );

    let tick_cfg = TickConfig {
        tick_step_ns: MS,
        max_tick_wall_time: Some(Duration::from_millis(20)),
    };

    let mut slow_not_ready = 0usize;
    let mut split_not_ready = 0usize;
    for _ in 0..15 {
        let decisions = gateway.step_tick(tick_cfg);
        for (id, decision) in decisions {
            if matches!(decision, TickDecision::NotReady) {
                if id == slow_id {
                    slow_not_ready += 1;
                } else if id == split_id {
                    split_not_ready += 1;
                }
            }
        }
    }
    gateway.flush_until(gateway.exchange().clock().now_ns() + 10 * MS);

    let ex = gateway.exchange();
    let final_btc = ex.accounts().total_supply(&btc);
    let final_usdt = ex.accounts().total_supply(&usdt);
    assert_eq!(init_btc, final_btc, "BTC conservation violated");
    assert_eq!(init_usdt, final_usdt, "USDT conservation violated");

    println!("=== Rust Tick Bots Example ===");
    println!(
        "slow_bot: received_ticks={}, seen_events={}, not_ready_ticks={slow_not_ready}",
        slow_ticks.load(Ordering::Relaxed),
        slow_events.load(Ordering::Relaxed),
    );
    println!(
        "split_bot: seen_ticks={}, not_ready_ticks={split_not_ready}",
        split_ticks.load(Ordering::Relaxed),
    );
    println!(
        "journal_records={}, fee_vault_btc={}, fee_vault_usdt={}",
        ex.journal().len(),
        ex.accounts().fee_vault(&btc),
        ex.accounts().fee_vault(&usdt),
    );
    println!("final_bbo={:?}", ex.bbo(&symbol));
}
