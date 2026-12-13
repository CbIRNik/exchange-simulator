use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use clock::SimClock;
use exchange::{Asset, Exchange, FeeSchedule, MarketSpec, SpotExchange, Symbol};
use gateway::{
    Bot, BotAccountConfig, BotCommand, Gateway, GatewayError, SyncBot, ThinkPolicy, ThreadedBot,
    TickConfig, TickDecision, TickInput,
};
use match_engine::{Amount, OrderSide, OrderType, Price, SelfTradeAction, TimeInForce};
use rust_decimal::Decimal;
use uuid::Uuid;

const UNIT: u128 = 1_000_000;

fn btc() -> Asset {
    Asset::from("BTC")
}

fn usdt() -> Asset {
    Asset::from("USDT")
}

fn sym() -> Symbol {
    Symbol::from("BTC/USDT")
}

fn px(s: &str) -> Price {
    let val = (s.parse::<Decimal>().unwrap() * Decimal::from(100))
        .round()
        .mantissa();
    Price(u128::try_from(val).unwrap())
}

fn build_exchange(clock: SimClock) -> SpotExchange<SimClock> {
    let mut ex = SpotExchange::with_default_fee(clock, FeeSchedule::default());
    let mut spec = MarketSpec::new(sym(), btc(), usdt());
    spec.price_scale = 2;
    spec.amount_scale = 6;
    spec.tick_size = Some(px("0.50"));
    spec.lot_size = Some(Amount(100_000));
    spec.self_trade_action = SelfTradeAction::Skip;
    ex.add_spot_market(spec).unwrap();
    ex
}

struct OneShotSnipeBot {
    cid: Uuid,
    sent: bool,
}

impl SyncBot for OneShotSnipeBot {
    fn on_tick(&mut self, _input: &TickInput) -> Vec<BotCommand> {
        if self.sent {
            return Vec::new();
        }
        self.sent = true;
        vec![BotCommand::PlaceOrder {
            symbol: sym(),
            client_order_id: self.cid,
            side: OrderSide::Buy,
            amount: Amount(UNIT),
            order_type: OrderType::Limit {
                post_only: false,
                price: px("100.00"),
                tif: TimeInForce::IOC,
            },
        }]
    }
}

#[test]
fn latency_determines_race_winner_across_synchronized_ticks() {
    let clock = SimClock::new(10_000);
    let mut ex = build_exchange(clock.clone());

    let maker_id = Uuid::from_u128(1);
    let slow_id = Uuid::from_u128(2);
    let fast_id = Uuid::from_u128(3);

    ex.deposit(maker_id, btc(), Decimal::new(1, 0));
    ex.deposit(slow_id, usdt(), Decimal::new(1000, 0));
    ex.deposit(fast_id, usdt(), Decimal::new(1000, 0));

    let mut gw = Gateway::new(ex, clock.clone());
    gw.register_account(BotAccountConfig::new(maker_id, 0, 0));

    // Both bots decide on tick 0 (t=10_000): slow has 5_000 ns latency, fast has 200 ns latency.
    gw.register_sync_bot(
        BotAccountConfig::new(slow_id, 5_000, 5_000),
        OneShotSnipeBot {
            cid: Uuid::from_u128(0xAA),
            sent: false,
        },
    );
    gw.register_sync_bot(
        BotAccountConfig::new(fast_id, 200, 200),
        OneShotSnipeBot {
            cid: Uuid::from_u128(0xBB),
            sent: false,
        },
    );

    gw.submit(
        maker_id,
        BotCommand::PlaceOrder {
            symbol: sym(),
            client_order_id: Uuid::from_u128(0x01),
            side: OrderSide::Sell,
            amount: Amount(UNIT),
            order_type: OrderType::Limit {
                post_only: false,
                price: px("100.00"),
                tif: TimeInForce::GTC,
            },
        },
    )
    .unwrap();

    gw.run_ticks(
        3,
        TickConfig {
            tick_step_ns: 10_000,
            max_tick_wall_time: Some(Duration::from_millis(50)),
        },
    );

    let fast_btc = gw.exchange().balance(fast_id, &btc()).unwrap().available;
    let slow_btc = gw.exchange().balance(slow_id, &btc());
    assert!(fast_btc > Decimal::ZERO);
    assert!(slow_btc.is_none() || slow_btc.unwrap().available == Decimal::ZERO);
}

#[test]
fn slow_bot_returns_not_ready_and_continues_reading_ticks_and_tick_cap_holds() {
    struct MultiTickThinkingBot {
        seen_ticks: Arc<AtomicU64>,
        triggered: bool,
        cid: Uuid,
    }

    impl SyncBot for MultiTickThinkingBot {
        fn on_tick(&mut self, input: &TickInput) -> Vec<BotCommand> {
            self.seen_ticks.fetch_add(1, Ordering::Relaxed);
            if !self.triggered && input.tick == 0 {
                self.triggered = true;
                // Think longer than a single tick budget (~18 ms vs 3 ms tick cap)
                thread::sleep(Duration::from_millis(18));
                return vec![BotCommand::PlaceOrder {
                    symbol: sym(),
                    client_order_id: self.cid,
                    side: OrderSide::Buy,
                    amount: Amount(UNIT),
                    order_type: OrderType::Limit {
                        post_only: false,
                        price: px("99.00"),
                        tif: TimeInForce::GTC,
                    },
                }];
            }
            Vec::new()
        }
    }

    let clock = SimClock::new(0);
    let mut ex = build_exchange(clock);
    let u = Uuid::from_u128(55);
    ex.deposit(u, usdt(), Decimal::new(1000, 0));

    let seen_ticks = Arc::new(AtomicU64::new(0));
    let mut gw = Gateway::new(ex, SimClock::new(0));
    gw.register_bot(
        BotAccountConfig::new(u, 0, 0)
            // Even with Blocking policy, global max_tick_wall_time caps single tick wait!
            .with_think_policy(ThinkPolicy::Blocking)
            .with_subscriptions(vec![sym()]),
        ThreadedBot::spawn(MultiTickThinkingBot {
            seen_ticks: seen_ticks.clone(),
            triggered: false,
            cid: Uuid::from_u128(0x55),
        }),
    );

    let t0 = Instant::now();
    let cfg = TickConfig {
        tick_step_ns: 1_000_000,
        max_tick_wall_time: Some(Duration::from_millis(4)),
    };

    // Tick 0: hits the 4 ms wall-time cap -> returns NotReady
    let d0 = gw.step_tick(cfg);
    assert!(matches!(d0[0].1, TickDecision::NotReady));
    assert!(
        t0.elapsed() < Duration::from_millis(15),
        "tick 0 should be bounded by max_tick_wall_time"
    );

    // Run more ticks: bot keeps receiving ticks (Input never blocked!) and eventually finishes & places order
    let mut saw_ready_with_cmd = false;
    for _ in 0..10 {
        let res = gw.step_tick(cfg);
        if let TickDecision::Ready(cmds) = &res[0].1
            && !cmds.is_empty()
        {
            saw_ready_with_cmd = true;
        }
    }
    assert!(saw_ready_with_cmd, "bot should eventually deliver its delayed command");
    gw.flush_until(100_000_000);
    assert!(gw.exchange().bbo(&sym()).unwrap().bid.is_some());
    assert_eq!(seen_ticks.load(Ordering::Relaxed), 11);
}

#[test]
fn passthrough_mode_disables_delays_for_direct_network_mode() {
    let clock = SimClock::new(42_000);
    let mut ex = build_exchange(clock.clone());

    let seller = Uuid::from_u128(10);
    let buyer = Uuid::from_u128(11);
    ex.deposit(seller, btc(), Decimal::new(5, 0));
    ex.deposit(buyer, usdt(), Decimal::new(5000, 0));

    let mut gw = Gateway::new(ex, clock.clone()).with_delays(false);
    gw.register_account(
        BotAccountConfig::new(seller, 999_999, 999_999).with_subscriptions(vec![sym()]),
    );
    gw.register_account(
        BotAccountConfig::new(buyer, 999_999, 999_999).with_subscriptions(vec![sym()]),
    );

    let unreg = gw.submit(
        Uuid::from_u128(999),
        BotCommand::CancelOrder {
            symbol: sym(),
            client_order_id: Uuid::from_u128(1),
        },
    );
    assert_eq!(unreg, Err(GatewayError::AccountNotRegistered));

    gw.submit(
        seller,
        BotCommand::PlaceOrder {
            symbol: sym(),
            client_order_id: Uuid::from_u128(101),
            side: OrderSide::Sell,
            amount: Amount(UNIT),
            order_type: OrderType::Limit {
                post_only: false,
                price: px("100.00"),
                tif: TimeInForce::GTC,
            },
        },
    )
    .unwrap();

    assert_eq!(gw.pending_tasks(), 0);
    assert_eq!(clock.now_ns(), 42_000);

    let seller_events = gw.poll_events(seller);
    assert_eq!(seller_events.len(), 2);
    assert_eq!(seller_events[0].ts_ns(), 42_000);

    gw.submit(
        buyer,
        BotCommand::PlaceOrder {
            symbol: sym(),
            client_order_id: Uuid::from_u128(102),
            side: OrderSide::Buy,
            amount: Amount(UNIT),
            order_type: OrderType::Market,
        },
    )
    .unwrap();

    assert!(gw.exchange().balance(buyer, &btc()).unwrap().available > Decimal::ZERO);
    assert!(!gw.poll_events(buyer).is_empty());
}

#[test]
fn deterministic_replay_produces_identical_journal() {
    fn run_once() -> Vec<exchange::JournalRecord> {
        let clock = SimClock::new(0);
        let mut ex = build_exchange(clock.clone());
        let u1 = Uuid::from_u128(1);
        let u2 = Uuid::from_u128(2);
        ex.deposit(u1, btc(), Decimal::new(10, 0));
        ex.deposit(u2, usdt(), Decimal::new(10_000, 0));

        let mut gw = Gateway::new(ex, clock);
        gw.register_account(BotAccountConfig::new(u1, 100, 100));
        gw.register_sync_bot(
            BotAccountConfig::new(u2, 300, 300),
            OneShotSnipeBot {
                cid: Uuid::from_u128(0xCC),
                sent: false,
            },
        );
        gw.submit(
            u1,
            BotCommand::PlaceOrder {
                symbol: sym(),
                client_order_id: Uuid::from_u128(0xDD),
                side: OrderSide::Sell,
                amount: Amount(UNIT),
                order_type: OrderType::Limit {
                    post_only: false,
                    price: px("100.00"),
                    tif: TimeInForce::GTC,
                },
            },
        )
        .unwrap();

        gw.run_ticks(
            5,
            TickConfig {
                tick_step_ns: 1_000,
                max_tick_wall_time: Some(Duration::from_millis(50)),
            },
        );
        gw.exchange().journal().records().iter().cloned().collect::<Vec<_>>()
    }

    let r1 = run_once();
    let r2 = run_once();
    assert_eq!(r1.len(), r2.len());
    for (a, b) in r1.iter().zip(r2.iter()) {
        assert_eq!(a.seq, b.seq);
        assert_eq!(a.ts_ns, b.ts_ns);
        assert_eq!(a.reports, b.reports);
        assert_eq!(a.market_events, b.market_events);
    }
}

#[allow(dead_code)]
fn _assert_bot_object_safe(_b: &dyn Bot) {}

#[test]
fn snapshot_includes_depth_and_open_orders_and_supports_amend_cancel_all_with_jitter() {
    use std::sync::{Arc, Mutex};

    struct InspectBot {
        seen_depth: Arc<Mutex<Vec<usize>>>,
        seen_open_orders: Arc<Mutex<Vec<usize>>>,
        placed_once: bool,
        amended_once: bool,
        cancelled_all: bool,
    }

    impl SyncBot for InspectBot {
        fn on_tick(&mut self, input: &gateway::TickInput) -> Vec<BotCommand> {
            if let Some(snap) = &input.snapshot {
                let ask_levels = snap
                    .depth
                    .get(&sym())
                    .map(|d| d.asks.len())
                    .unwrap_or(0);
                self.seen_depth.lock().unwrap().push(ask_levels);
                self.seen_open_orders
                    .lock()
                    .unwrap()
                    .push(snap.open_orders.len());
            }

            if !self.placed_once && input.tick == 0 {
                self.placed_once = true;
                return vec![
                    BotCommand::PlaceOrder {
                        symbol: sym(),
                        client_order_id: Uuid::from_u128(10),
                        side: OrderSide::Sell,
                        amount: Amount(UNIT),
                        order_type: OrderType::Limit {
                            post_only: true,
                            price: px("101.00"),
                            tif: TimeInForce::GTC,
                        },
                    },
                    BotCommand::PlaceOrder {
                        symbol: sym(),
                        client_order_id: Uuid::from_u128(11),
                        side: OrderSide::Sell,
                        amount: Amount(UNIT),
                        order_type: OrderType::Limit {
                            post_only: true,
                            price: px("102.00"),
                            tif: TimeInForce::GTC,
                        },
                    },
                ];
            }
            if !self.amended_once && input.tick == 3 {
                self.amended_once = true;
                return vec![BotCommand::AmendOrder {
                    symbol: sym(),
                    client_order_id: Uuid::from_u128(10),
                    new_amount: Some(Amount(UNIT / 2)),
                    new_price: None,
                    post_only: true,
                }];
            }
            if !self.cancelled_all && input.tick == 6 {
                self.cancelled_all = true;
                return vec![BotCommand::CancelAll { symbol: Some(sym()) }];
            }
            Vec::new()
        }
    }

    fn run_sim(seed: u64) -> (Vec<usize>, Vec<usize>, Vec<exchange::JournalRecord>) {
        let clock = SimClock::new(0);
        let mut ex = SpotExchange::new(clock.clone());
        let mut spec = MarketSpec::new(sym(), btc(), usdt());
        spec.price_scale = 2;
        spec.amount_scale = 6;
        ex.add_spot_market(spec).unwrap();
        let uid = Uuid::from_u128(1);
        ex.deposit(uid, btc(), Decimal::new(10, 0));

        let seen_depth = Arc::new(Mutex::new(Vec::new()));
        let seen_open_orders = Arc::new(Mutex::new(Vec::new()));
        let mut gw = Gateway::new(ex, clock).with_jitter_seed(seed);
        gw.register_sync_bot(
            BotAccountConfig::new(uid, 100, 100)
                .with_jitter_ns(300, 300)
                .with_subscriptions(vec![sym()])
                .with_snapshot_depth(5)
                .with_snapshot_open_orders(true),
            InspectBot {
                seen_depth: Arc::clone(&seen_depth),
                seen_open_orders: Arc::clone(&seen_open_orders),
                placed_once: false,
                amended_once: false,
                cancelled_all: false,
            },
        );
        gw.run_ticks(
            10,
            TickConfig {
                tick_step_ns: 1_000,
                max_tick_wall_time: Some(Duration::from_millis(50)),
            },
        );

        let d = seen_depth.lock().unwrap().clone();
        let o = seen_open_orders.lock().unwrap().clone();
        let j = gw.exchange().journal().records().iter().cloned().collect();
        (d, o, j)
    }

    let (d1, o1, j1) = run_sim(42);
    let (d2, o2, j2) = run_sim(42);

    // Same seed -> identical deterministic jitter & journal
    assert_eq!(d1, d2);
    assert_eq!(o1, o2);
    assert_eq!(j1.len(), j2.len());
    for (a, b) in j1.iter().zip(j2.iter()) {
        assert_eq!(a.seq, b.seq);
        assert_eq!(a.ts_ns, b.ts_ns);
        assert_eq!(a.reports, b.reports);
    }
    // Depth reached 2 levels, open orders reached 2, then dropped to 0 after CancelAll
    assert!(d1.contains(&2));
    assert!(o1.contains(&2));
    assert_eq!(*o1.last().unwrap(), 0);
}

#[test]
fn shared_market_stream_delivers_to_all_bots_and_reclaims_consumed_events() {
    struct ListenerBot {
        market_events: Arc<Mutex<usize>>,
        order_sent: bool,
        send_order: bool,
    }

    impl SyncBot for ListenerBot {
        fn on_tick(&mut self, input: &gateway::TickInput) -> Vec<BotCommand> {
            let count = input
                .events
                .iter()
                .filter(|e| matches!(e, gateway::BotEvent::Market(_)))
                .count();
            *self.market_events.lock().unwrap() += count;

            if self.send_order && !self.order_sent && input.tick == 0 {
                self.order_sent = true;
                return vec![BotCommand::PlaceOrder {
                    symbol: sym(),
                    client_order_id: Uuid::from_u128(999),
                    side: OrderSide::Sell,
                    amount: Amount(UNIT),
                    order_type: OrderType::Limit {
                        post_only: false,
                        price: px("100.00"),
                        tif: TimeInForce::GTC,
                    },
                }];
            }
            Vec::new()
        }
    }

    use std::sync::{Arc, Mutex};
    let clock = SimClock::new(0);
    let mut ex = build_exchange(clock.clone());
    ex.deposit(Uuid::from_u128(1), btc(), Decimal::new(5, 0));

    let mut gw = Gateway::new(ex, clock);
    let mut counters = Vec::new();
    for i in 1..=5u128 {
        let cnt = Arc::new(Mutex::new(0usize));
        counters.push(Arc::clone(&cnt));
        gw.register_sync_bot(
            BotAccountConfig::new(Uuid::from_u128(i), 100, 100 + (i as u64) * 100)
                .with_subscriptions(vec![sym()]),
            ListenerBot {
                market_events: cnt,
                order_sent: false,
                send_order: i == 1,
            },
        );
    }

    gw.run_ticks(
        5,
        TickConfig {
            tick_step_ns: 1_000,
            max_tick_wall_time: Some(Duration::from_millis(50)),
        },
    );

    for cnt in counters {
        assert_eq!(*cnt.lock().unwrap(), 1);
    }
    assert_eq!(gw.market_stream_len(), 0);
}
