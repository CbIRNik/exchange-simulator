use std::{hint::black_box, time::Duration};

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use match_engine::{
    Amount, ClientOrderId, EngineConfig, EngineEvent, IncomingOrder, MatchEngine, OrderSide,
    OrderType, Price, SelfTradeAction, TimeInForce,
};
use rust_decimal::Decimal;
use uuid::Uuid;

const UNIT_AMOUNT: u128 = 1_000_000;

/// Детерминированный LCG-генератор для воспроизводимых сценариев без зависимости `rand`.
#[derive(Clone, Copy)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }

    #[inline]
    fn gen_range(&mut self, upper: usize) -> usize {
        ((self.next_u64() >> 16) as usize) % upper
    }

    fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = self.gen_range(i + 1);
            slice.swap(i, j);
        }
    }
}

#[inline]
fn price_cents(cents: i64) -> Price {
    Price(Decimal::new(cents, 2))
}

#[inline]
fn cid(id: u128) -> ClientOrderId {
    Uuid::from_u128(0x0000_0001_0000_0000_0000_0000_0000_0000 + id)
}

#[inline]
fn user(idx: usize) -> Uuid {
    Uuid::from_u128(0x0000_0002_0000_0000_0000_0000_0000_0000 + idx as u128)
}

#[inline]
fn make_limit(
    id: u128,
    user_idx: usize,
    side: OrderSide,
    amount_units: u128,
    cents: i64,
    tif: TimeInForce,
    post_only: bool,
) -> IncomingOrder {
    IncomingOrder {
        client_order_id: cid(id),
        user_id: user(user_idx),
        side,
        amount: Amount(amount_units * UNIT_AMOUNT),
        order_type: OrderType::Limit {
            post_only,
            price: price_cents(cents),
            tif,
        },
    }
}

#[inline]
fn make_market(id: u128, user_idx: usize, side: OrderSide, amount_units: u128) -> IncomingOrder {
    IncomingOrder {
        client_order_id: cid(id),
        user_id: user(user_idx),
        side,
        amount: Amount(amount_units * UNIT_AMOUNT),
        order_type: OrderType::Market,
    }
}

/// Строит прогретый стакан с заданным числом ценовых уровней и ордеров на уровень.
fn build_warm_book(
    self_trade_action: SelfTradeAction,
    levels_per_side: usize,
    orders_per_level: usize,
    users_count: usize,
    amount_units: u128,
) -> (MatchEngine, Vec<ClientOrderId>, u128) {
    let mut engine: MatchEngine = MatchEngine::new(EngineConfig {
        self_trade_action,
        ..EngineConfig::default()
    });
    let mut active_cids = Vec::with_capacity(levels_per_side * orders_per_level * 2);
    let mut next_id = 1u128;

    for lvl in 0..levels_per_side {
        let bid_cents = 9_999 - lvl as i64;
        let ask_cents = 10_001 + lvl as i64;
        for ord in 0..orders_per_level {
            let u = (lvl * orders_per_level + ord) % users_count;
            let bid_id = next_id;
            next_id += 1;
            engine.process(make_limit(
                bid_id,
                u,
                OrderSide::Buy,
                amount_units,
                bid_cents,
                TimeInForce::GTC,
                false,
            ));
            active_cids.push(cid(bid_id));

            let ask_id = next_id;
            next_id += 1;
            engine.process(make_limit(
                ask_id,
                u,
                OrderSide::Sell,
                amount_units,
                ask_cents,
                TimeInForce::GTC,
                false,
            ));
            active_cids.push(cid(ask_id));
        }
    }

    (engine, active_cids, next_id)
}

// ============================================================
// 1. Построение стакана (GTC Insert без пересечения спреда)
// ============================================================
fn bench_book_building(c: &mut Criterion) {
    let mut group = c.benchmark_group("1. Book Building (GTC Insert)");
    let mut rng = Rng::new(42);

    for total_orders in [1_000usize, 10_000, 50_000] {
        let mut orders = Vec::with_capacity(total_orders);
        for i in 0..total_orders {
            let side = if i % 2 == 0 {
                OrderSide::Buy
            } else {
                OrderSide::Sell
            };
            let level_offset = rng.gen_range(200) as i64;
            let cents = match side {
                OrderSide::Buy => 9_999 - level_offset,
                OrderSide::Sell => 10_001 + level_offset,
            };
            orders.push(make_limit(
                (i + 1) as u128,
                rng.gen_range(32),
                side,
                1 + (rng.gen_range(10) as u128),
                cents,
                TimeInForce::GTC,
                false,
            ));
        }

        group.throughput(Throughput::Elements(total_orders as u64));
        if total_orders >= 50_000 {
            group.sample_size(20);
        } else {
            group.sample_size(50);
        }

        group.bench_with_input(
            BenchmarkId::from_parameter(total_orders),
            &orders,
            |b, input| {
                b.iter_batched(
                    || (input.clone(), MatchEngine::default()),
                    |(batch, mut engine)| {
                        for order in batch {
                            black_box(engine.process(order));
                        }
                        engine // Drop большого стакана вне таймера
                    },
                    BatchSize::PerIteration,
                );
            },
        );
    }

    group.finish();
}

// ============================================================
// 2. Steady-State: постановка и отмена на прогретом стакане
// ============================================================
fn bench_steady_state_cancel(c: &mut Criterion) {
    let mut group = c.benchmark_group("2. Steady-State Insert & Cancel");

    // 2a. Одиночный цикл place + cancel на фоне стакана из 5 000 ордеров (100 уровней/сторона)
    let (mut engine, _, mut next_id) = build_warm_book(SelfTradeAction::Allow, 100, 25, 32, 10);
    let mut rng = Rng::new(1337);

    group.bench_function("place + cancel (5k resting)", |b| {
        b.iter(|| {
            let id = next_id;
            next_id += 1;
            let side = if id % 2 == 0 {
                OrderSide::Buy
            } else {
                OrderSide::Sell
            };
            let offset = rng.gen_range(100) as i64;
            let cents = match side {
                OrderSide::Buy => 9_999 - offset,
                OrderSide::Sell => 10_001 + offset,
            };
            let order = make_limit(
                id,
                (id as usize) % 32,
                side,
                5,
                cents,
                TimeInForce::GTC,
                false,
            );
            black_box(engine.process(order));
            black_box(engine.cancel_order(cid(id)));
        });
    });

    // 2b. Батч из 5 000 случайных отмен (голова/середина/хвост уровней)
    const CANCEL_COUNT: usize = 5_000;
    group.throughput(Throughput::Elements(CANCEL_COUNT as u64));
    group.sample_size(30);
    group.bench_function("random cancel batch (5k orders)", |b| {
        let mut shuffle_rng = Rng::new(777);
        b.iter_batched(
            || {
                let (book, mut cids, _) = build_warm_book(SelfTradeAction::Allow, 100, 25, 32, 10);
                shuffle_rng.shuffle(&mut cids);
                (book, cids)
            },
            |(mut book, cids)| {
                for order_cid in cids {
                    black_box(book.cancel_order(order_cid));
                }
                book
            },
            BatchSize::PerIteration,
        );
    });

    group.finish();
}

// ============================================================
// 3. Матчинг и пробой уровней (Crossing / Deep Sweep)
// ============================================================
fn bench_matching(c: &mut Criterion) {
    let mut group = c.benchmark_group("3. Matching & Sweep");

    // 3a. 10 000 последовательных пересечений 1-к-1 (IOC против 100 уровней по 100 ордеров)
    const TRADES_1TO1: usize = 10_000;
    group.throughput(Throughput::Elements(TRADES_1TO1 as u64));
    group.sample_size(25);
    group.bench_function("1-to-1 crossing (10k IOC trades)", |b| {
        b.iter_batched(
            || {
                let mut engine = MatchEngine::default();
                let mut next_id = 1u128;
                for lvl in 0..100 {
                    let cents = 10_001 + lvl as i64;
                    for u in 0..100 {
                        engine.process(make_limit(
                            next_id,
                            u % 32,
                            OrderSide::Sell,
                            10,
                            cents,
                            TimeInForce::GTC,
                            false,
                        ));
                        next_id += 1;
                    }
                }
                let mut takers = Vec::with_capacity(TRADES_1TO1);
                for i in 0..TRADES_1TO1 {
                    takers.push(make_limit(
                        next_id + i as u128,
                        33 + (i % 8),
                        OrderSide::Buy,
                        10,
                        10_100,
                        TimeInForce::IOC,
                        false,
                    ));
                }
                (engine, takers)
            },
            |(mut engine, takers)| {
                for order in takers {
                    black_box(engine.process(order));
                }
                engine
            },
            BatchSize::PerIteration,
        );
    });

    // 3b. Глубокий пробой одним Market-ордером: 100 уровней x 50 ордеров = 5 000 мейкеров
    const SWEEP_MAKERS: usize = 5_000;
    group.throughput(Throughput::Elements(SWEEP_MAKERS as u64));
    group.sample_size(30);
    group.bench_function("market sweep (100 levels x 50 makers)", |b| {
        b.iter_batched(
            || {
                let mut engine = MatchEngine::default();
                let mut next_id = 1u128;
                for lvl in 0..100 {
                    let cents = 10_001 + lvl as i64;
                    for u in 0..50 {
                        engine.process(make_limit(
                            next_id,
                            u % 32,
                            OrderSide::Sell,
                            10,
                            cents,
                            TimeInForce::GTC,
                            false,
                        ));
                        next_id += 1;
                    }
                }
                let sweep = make_market(next_id, 99, OrderSide::Buy, 50_000);
                (engine, sweep)
            },
            |(mut engine, sweep)| {
                black_box(engine.process(sweep));
                engine
            },
            BatchSize::PerIteration,
        );
    });

    // 3c. Пробой одного плотного уровня: 1 уровень x 5 000 мейкеров
    group.bench_function("market sweep (1 level x 5k makers)", |b| {
        b.iter_batched(
            || {
                let mut engine = MatchEngine::default();
                for i in 0..SWEEP_MAKERS {
                    engine.process(make_limit(
                        (i + 1) as u128,
                        i % 32,
                        OrderSide::Sell,
                        10,
                        10_001,
                        TimeInForce::GTC,
                        false,
                    ));
                }
                let sweep = make_market((SWEEP_MAKERS + 1) as u128, 99, OrderSide::Buy, 50_000);
                (engine, sweep)
            },
            |(mut engine, sweep)| {
                black_box(engine.process(sweep));
                engine
            },
            BatchSize::PerIteration,
        );
    });

    group.finish();
}

// ============================================================
// 4. Стресс-тест Self-Trade Prevention (Skip)
// ============================================================
fn bench_stp_skip(c: &mut Criterion) {
    let mut group = c.benchmark_group("4. STP Skip Stress");
    const TAKER_STEPS: usize = 100;
    group.throughput(Throughput::Elements(TAKER_STEPS as u64));
    group.sample_size(25);

    for own_front_orders in [50usize, 250, 500] {
        group.bench_with_input(
            BenchmarkId::new("skip own orders in front", own_front_orders),
            &own_front_orders,
            |b, &own_count| {
                b.iter_batched(
                    || {
                        let mut engine: MatchEngine = MatchEngine::new(EngineConfig {
                            self_trade_action: SelfTradeAction::Skip,
                            ..EngineConfig::default()
                        });
                        let mut next_id = 1u128;

                        // Свои ордера пользователя 1 в голове стакана (10 лучших уровней)
                        for i in 0..own_count {
                            engine.process(make_limit(
                                next_id,
                                1,
                                OrderSide::Sell,
                                5,
                                10_001 + (i % 10) as i64,
                                TimeInForce::GTC,
                                false,
                            ));
                            next_id += 1;
                        }

                        // Чужая ликвидность пользователя 2 сразу за ними
                        for _ in 0..TAKER_STEPS {
                            engine.process(make_limit(
                                next_id,
                                2,
                                OrderSide::Sell,
                                5,
                                10_020,
                                TimeInForce::GTC,
                                false,
                            ));
                            next_id += 1;
                        }

                        let mut takers = Vec::with_capacity(TAKER_STEPS);
                        for i in 0..TAKER_STEPS {
                            takers.push(make_limit(
                                next_id + i as u128,
                                1,
                                OrderSide::Buy,
                                5,
                                10_020,
                                TimeInForce::IOC,
                                false,
                            ));
                        }
                        (engine, takers)
                    },
                    |(mut engine, takers)| {
                        for order in takers {
                            black_box(engine.process(order));
                        }
                        engine
                    },
                    BatchSize::PerIteration,
                );
            },
        );
    }

    group.finish();
}

// ============================================================
// 5. FOK-проверка ликвидности на глубоком стакане (200 уровней)
// ============================================================
fn bench_fok_liquidity(c: &mut Criterion) {
    let mut group = c.benchmark_group("5. FOK Liquidity Check (200 levels)");

    // 5a. Отказ по нехватке ликвидности (стакан не мутирует — чистый steady-state замер)
    let (mut engine_allow, _, mut next_allow) =
        build_warm_book(SelfTradeAction::Allow, 200, 10, 32, 10);
    // 200 уровней * 10 ордеров * 10 = 20_000 суммарного объёма по ask -> просим 20_001
    group.bench_function("FOK shortage scan (Allow, 200 levels)", |b| {
        b.iter(|| {
            let id = next_allow;
            next_allow += 1;
            black_box(engine_allow.process(make_limit(
                id,
                0,
                OrderSide::Buy,
                20_001,
                10_200,
                TimeInForce::FOK,
                false,
            )));
        });
    });

    let (mut engine_skip, _, mut next_skip) =
        build_warm_book(SelfTradeAction::Skip, 200, 10, 32, 10);
    group.bench_function("FOK shortage scan (Skip, 200 levels)", |b| {
        b.iter(|| {
            let id = next_skip;
            next_skip += 1;
            black_box(engine_skip.process(make_limit(
                id,
                0,
                OrderSide::Buy,
                20_001,
                10_200,
                TimeInForce::FOK,
                false,
            )));
        });
    });

    // 5b. FOK проходит уже на 1-м уровне при глубокой лимитной цене (проверка раннего выхода)
    const FOK_HITS: usize = 500;
    group.throughput(Throughput::Elements(FOK_HITS as u64));
    group.sample_size(25);
    group.bench_function("FOK hit on best level (early exit, 500 orders)", |b| {
        b.iter_batched(
            || {
                let mut engine: MatchEngine = MatchEngine::new(EngineConfig {
                    self_trade_action: SelfTradeAction::Skip,
                    ..EngineConfig::default()
                });
                let mut next_id = 1u128;
                // Много ликвидности на лучшем уровне 100.01 и ещё 199 уровней сверху
                for lvl in 0..200 {
                    let count = if lvl == 0 { 500 } else { 5 };
                    for u in 0..count {
                        engine.process(make_limit(
                            next_id,
                            1 + (u % 16),
                            OrderSide::Sell,
                            10,
                            10_001 + lvl as i64,
                            TimeInForce::GTC,
                            false,
                        ));
                        next_id += 1;
                    }
                }
                let mut foks = Vec::with_capacity(FOK_HITS);
                for i in 0..FOK_HITS {
                    foks.push(make_limit(
                        next_id + i as u128,
                        0,
                        OrderSide::Buy,
                        5,
                        10_200,
                        TimeInForce::FOK,
                        false,
                    ));
                }
                (engine, foks)
            },
            |(mut engine, foks)| {
                for order in foks {
                    black_box(engine.process(order));
                }
                engine
            },
            BatchSize::PerIteration,
        );
    });

    group.finish();
}

// ============================================================
// 6. Реалистичный смешанный поток (MFT Simulation)
// ============================================================
#[derive(Clone)]
enum FlowOp {
    Place(IncomingOrder),
    CancelRandom(usize),
}

fn generate_mixed_flow(seed: u64, ops_count: usize, start_id: u128) -> Vec<FlowOp> {
    let mut rng = Rng::new(seed);
    let mut next_id = start_id;
    let mut mid_cents: i64 = 10_000;
    let mut ops = Vec::with_capacity(ops_count);

    for _ in 0..ops_count {
        // Небольшое случайное блуждание мида в диапазоне 98.00..102.00
        let step = rng.gen_range(5) as i64 - 2;
        mid_cents = (mid_cents + step).clamp(9_800, 10_200);

        let roll = rng.gen_range(100);
        if roll < 35 {
            ops.push(FlowOp::CancelRandom(rng.next_u64() as usize));
            continue;
        }

        let id = next_id;
        next_id += 1;
        let user_idx = rng.gen_range(16);
        let side = if rng.gen_range(2) == 0 {
            OrderSide::Buy
        } else {
            OrderSide::Sell
        };

        let order = if roll < 75 {
            // 40% — пассивный GTC на расстоянии 1..30 тиков от мида
            let offset = 1 + rng.gen_range(30) as i64;
            let cents = match side {
                OrderSide::Buy => mid_cents - offset,
                OrderSide::Sell => mid_cents + offset,
            };
            make_limit(
                id,
                user_idx,
                side,
                1 + rng.gen_range(15) as u128,
                cents,
                TimeInForce::GTC,
                false,
            )
        } else if roll < 85 {
            // 10% — PostOnly вокруг спреда
            let offset = rng.gen_range(10) as i64;
            let cents = match side {
                OrderSide::Buy => mid_cents - offset,
                OrderSide::Sell => mid_cents + offset,
            };
            make_limit(
                id,
                user_idx,
                side,
                1 + rng.gen_range(10) as u128,
                cents,
                TimeInForce::GTC,
                true,
            )
        } else if roll < 95 {
            // 10% — агрессивный IOC/FOK через спред
            let offset = rng.gen_range(12) as i64;
            let cents = match side {
                OrderSide::Buy => mid_cents + offset,
                OrderSide::Sell => mid_cents - offset,
            };
            let tif = if roll < 91 {
                TimeInForce::IOC
            } else {
                TimeInForce::FOK
            };
            make_limit(
                id,
                user_idx,
                side,
                1 + rng.gen_range(20) as u128,
                cents,
                tif,
                false,
            )
        } else {
            // 5% — Market-ордер
            make_market(id, user_idx, side, 1 + rng.gen_range(25) as u128)
        };

        ops.push(FlowOp::Place(order));
    }

    ops
}

fn bench_mixed_flow(c: &mut Criterion) {
    let mut group = c.benchmark_group("6. Realistic Mixed Flow");
    group.measurement_time(Duration::from_secs(10));

    for ops_count in [10_000usize, 50_000] {
        group.throughput(Throughput::Elements(ops_count as u64));
        group.sample_size(if ops_count >= 50_000 { 15 } else { 30 });

        let ops = generate_mixed_flow(20261210, ops_count, 100_000);

        group.bench_with_input(BenchmarkId::from_parameter(ops_count), &ops, |b, flow| {
            b.iter_batched(
                || {
                    let (engine, initial_cids, _) =
                        build_warm_book(SelfTradeAction::Skip, 60, 16, 16, 10);
                    let mut active = Vec::with_capacity(initial_cids.len() + flow.len());
                    active.extend_from_slice(&initial_cids);
                    (engine, active, flow.clone())
                },
                |(mut engine, mut active, flow)| {
                    for op in flow {
                        match op {
                            FlowOp::Place(order) => {
                                let events = engine.process(order);
                                for ev in &events {
                                    if let EngineEvent::OrderPlaced { order_id, .. } = ev {
                                        active.push(*order_id);
                                    }
                                }
                                black_box(events);
                            }
                            FlowOp::CancelRandom(pick) => {
                                if !active.is_empty() {
                                    let idx = pick % active.len();
                                    let cid = active.swap_remove(idx);
                                    black_box(engine.cancel_order(cid));
                                }
                            }
                        }
                    }
                    engine
                },
                BatchSize::PerIteration,
            );
        });
    }

    group.finish();
}

criterion_group!(
    benches,
    bench_book_building,
    bench_steady_state_cancel,
    bench_matching,
    bench_stp_skip,
    bench_fok_liquidity,
    bench_mixed_flow,
);
criterion_main!(benches);
