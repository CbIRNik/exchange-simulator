use std::cmp::{Ordering, min};

use match_engine::{
    Amount, CancelReason, ClientOrderId, EngineConfig, EngineEvent, IncomingOrder, MatchEngine,
    OrderSide, OrderType, Price, RejectReason, SelfTradeAction, TimeInForce,
};
use rust_decimal::Decimal;
use uuid::Uuid;

fn cid(id: u128) -> ClientOrderId {
    Uuid::from_u128(0x5000_0000 + id)
}

fn user(id: u128) -> Uuid {
    Uuid::from_u128(0x6000_0000 + id)
}

fn price(s: &str) -> Price {
    Price(s.parse::<Decimal>().unwrap())
}

fn limit(
    id: u128,
    uid: u128,
    side: OrderSide,
    amount: u128,
    p: &str,
    tif: TimeInForce,
    post_only: bool,
) -> IncomingOrder {
    IncomingOrder {
        client_order_id: cid(id),
        user_id: user(uid),
        side,
        amount: Amount(amount),
        order_type: OrderType::Limit {
            post_only,
            price: price(p),
            tif,
        },
    }
}

#[test]
fn cancel_head_middle_tail_preserves_fifo_order() {
    let mut engine = MatchEngine::default();

    // 5 orders on the same price level 100.00
    for id in 1..=5 {
        engine.process(limit(
            id,
            id,
            OrderSide::Sell,
            10,
            "100.00",
            TimeInForce::GTC,
            false,
        ));
    }

    // Cancel head (1), middle (3), tail (5)
    for target in [1u128, 3, 5] {
        let ev = engine.cancel_order(cid(target));
        assert!(matches!(
            ev,
            Some(EngineEvent::OrderCancelled {
                order_id,
                remaining_amount,
                reason: CancelReason::UserRequest
            }) if order_id == cid(target) && remaining_amount == Amount(10)
        ));
        // Second cancel of the same order must return None
        assert!(engine.cancel_order(cid(target)).is_none());
    }

    // Remaining orders must be [2, 4] in FIFO order
    let match_ev = engine.process(limit(
        10,
        99,
        OrderSide::Buy,
        20,
        "100.00",
        TimeInForce::GTC,
        false,
    ));
    assert_eq!(match_ev.len(), 2);
    assert!(matches!(
        &match_ev[0],
        EngineEvent::TradeExecuted(t) if t.maker_order_id == cid(2) && t.amount == Amount(10)
    ));
    assert!(matches!(
        &match_ev[1],
        EngineEvent::TradeExecuted(t) if t.maker_order_id == cid(4) && t.amount == Amount(10)
    ));

    // Filled makers must no longer be cancellable
    assert!(engine.cancel_order(cid(2)).is_none());
    assert!(engine.cancel_order(cid(4)).is_none());
}

#[test]
fn cancel_after_partial_fill_reports_remaining_and_updates_bbo() {
    let mut engine = MatchEngine::default();

    engine.process(limit(
        1,
        1,
        OrderSide::Sell,
        15,
        "100.00",
        TimeInForce::GTC,
        false,
    ));
    engine.process(limit(
        2,
        2,
        OrderSide::Sell,
        10,
        "102.00",
        TimeInForce::GTC,
        false,
    ));

    // Partially fill 6 units of order 1
    engine.process(limit(
        3,
        3,
        OrderSide::Buy,
        6,
        "100.00",
        TimeInForce::IOC,
        false,
    ));

    // Cancel remaining 9 units of order 1 -> best ask shifts from 100.00 to 102.00
    let cancel_ev = engine.cancel_order(cid(1));
    assert!(matches!(
        cancel_ev,
        Some(EngineEvent::OrderCancelled {
            order_id,
            remaining_amount,
            reason: CancelReason::UserRequest
        }) if order_id == cid(1) && remaining_amount == Amount(9)
    ));

    // PostOnly Buy at 101.00 is now valid because 100.00 level is gone and best ask is 102.00
    let po_ok = engine.process(limit(
        4,
        4,
        OrderSide::Buy,
        5,
        "101.00",
        TimeInForce::GTC,
        true,
    ));
    assert!(matches!(po_ok.as_slice(), [EngineEvent::OrderPlaced { .. }]));

    // PostOnly Buy at 102.00 must be rejected against shifted best ask 102.00
    let po_rej = engine.process(limit(
        5,
        4,
        OrderSide::Buy,
        5,
        "102.00",
        TimeInForce::GTC,
        true,
    ));
    assert!(matches!(
        po_rej.as_slice(),
        [EngineEvent::OrderRejected {
            reason: RejectReason::PostOnlyViolation,
            ..
        }]
    ));

    // Cancel nonexistent order on non-empty book -> None
    assert!(engine.cancel_order(cid(999)).is_none());
}

#[test]
fn cancel_updates_fok_liquidity_accurately() {
    let mut engine = MatchEngine::default();
    engine.process(limit(
        1,
        1,
        OrderSide::Sell,
        10,
        "100.00",
        TimeInForce::GTC,
        false,
    ));
    engine.process(limit(
        2,
        2,
        OrderSide::Sell,
        10,
        "100.00",
        TimeInForce::GTC,
        false,
    ));
    engine.cancel_order(cid(1));

    // Only 10 remains at 100.00
    let miss = engine.process(limit(
        3,
        9,
        OrderSide::Buy,
        11,
        "100.00",
        TimeInForce::FOK,
        false,
    ));
    assert!(matches!(
        miss.as_slice(),
        [EngineEvent::OrderCancelled {
            reason: CancelReason::FokLiquidityShortage,
            ..
        }]
    ));

    let hit = engine.process(limit(
        4,
        9,
        OrderSide::Buy,
        10,
        "100.00",
        TimeInForce::FOK,
        false,
    ));
    assert!(matches!(hit.as_slice(), [EngineEvent::TradeExecuted(_)]));
}

#[ignore = "not implemented: duplicate ClientOrderId for active order should not overwrite mapping"]
#[test]
fn duplicate_client_order_id_does_not_orphan_existing_order() {
    let mut engine = MatchEngine::default();
    let dup_cid = cid(777);

    let first = IncomingOrder {
        client_order_id: dup_cid,
        user_id: user(1),
        side: OrderSide::Buy,
        amount: Amount(10),
        order_type: OrderType::Limit {
            post_only: false,
            price: price("100.00"),
            tif: TimeInForce::GTC,
        },
    };
    let second = IncomingOrder {
        client_order_id: dup_cid,
        user_id: user(2),
        side: OrderSide::Buy,
        amount: Amount(20),
        order_type: OrderType::Limit {
            post_only: false,
            price: price("101.00"),
            tif: TimeInForce::GTC,
        },
    };

    assert!(matches!(
        engine.process(first).as_slice(),
        [EngineEvent::OrderPlaced { .. }]
    ));
    let second_ev = engine.process(second);
    assert!(
        matches!(second_ev.as_slice(), [EngineEvent::OrderRejected { .. }]),
        "duplicate active ClientOrderId should be rejected, got {second_ev:?}"
    );
}

// ============================================================
// Differential / Property Test against Naive Reference Book
// ============================================================
#[derive(Clone)]
struct RefOrder {
    seq: u64,
    cid: ClientOrderId,
    user_id: Uuid,
    side: OrderSide,
    price: Decimal,
    amount: u128,
}

struct NaiveBook {
    orders: Vec<RefOrder>,
    next_seq: u64,
    next_trade_id: u64,
}

impl NaiveBook {
    fn new() -> Self {
        Self {
            orders: Vec::new(),
            next_seq: 0,
            next_trade_id: 0,
        }
    }

    fn best_price(&self, side: OrderSide) -> Option<Decimal> {
        let iter = self.orders.iter().filter(|o| match (side, o.side) {
            (OrderSide::Buy, OrderSide::Buy) => true,
            (OrderSide::Sell, OrderSide::Sell) => true,
            _ => false,
        });
        match side {
            OrderSide::Buy => iter.map(|o| o.price).max(),
            OrderSide::Sell => iter.map(|o| o.price).min(),
        }
    }

    fn process(&mut self, incoming: IncomingOrder) -> Vec<EngineEvent> {
        if incoming.amount.raw() == 0 || incoming.amount.raw() > u128::from(u64::MAX) {
            return vec![EngineEvent::OrderRejected {
                order_id: incoming.client_order_id,
                reason: RejectReason::InvalidAmount,
            }];
        }

        let (is_market, post_only, raw_price, tif) = match incoming.order_type {
            OrderType::Market => (true, false, Decimal::ZERO, TimeInForce::IOC),
            OrderType::Limit {
                post_only,
                price: p,
                tif,
            } => {
                let norm = p.0.normalize();
                if norm.is_sign_negative() || norm.scale() > 8 || norm.is_zero() {
                    return vec![EngineEvent::OrderRejected {
                        order_id: incoming.client_order_id,
                        reason: RejectReason::InvalidPrice,
                    }];
                }
                (false, post_only, norm, tif)
            }
        };

        if post_only {
            if is_market || !matches!(tif, TimeInForce::GTC) {
                return vec![EngineEvent::OrderRejected {
                    order_id: incoming.client_order_id,
                    reason: RejectReason::PostOnlyViolation,
                }];
            }
            let crosses = match incoming.side {
                OrderSide::Buy => self
                    .best_price(OrderSide::Sell)
                    .is_some_and(|ask| raw_price >= ask),
                OrderSide::Sell => self
                    .best_price(OrderSide::Buy)
                    .is_some_and(|bid| raw_price <= bid),
            };
            if crosses {
                return vec![EngineEvent::OrderRejected {
                    order_id: incoming.client_order_id,
                    reason: RejectReason::PostOnlyViolation,
                }];
            }
        }

        if !is_market && matches!(tif, TimeInForce::FOK) {
            let avail: u128 = self
                .orders
                .iter()
                .filter(|o| match (incoming.side, o.side) {
                    (OrderSide::Buy, OrderSide::Sell) => {
                        o.user_id != incoming.user_id && o.price <= raw_price
                    }
                    (OrderSide::Sell, OrderSide::Buy) => {
                        o.user_id != incoming.user_id && o.price >= raw_price
                    }
                    _ => false,
                })
                .map(|o| o.amount)
                .sum();
            if incoming.amount.raw() > avail {
                return vec![EngineEvent::OrderCancelled {
                    order_id: incoming.client_order_id,
                    remaining_amount: incoming.amount,
                    reason: CancelReason::FokLiquidityShortage,
                }];
            }
        }

        let mut remaining = incoming.amount.raw();
        let mut events = Vec::new();

        while remaining > 0 {
            let best_idx = self
                .orders
                .iter()
                .enumerate()
                .filter(|(_, o)| match (incoming.side, o.side) {
                    (OrderSide::Buy, OrderSide::Sell) => o.user_id != incoming.user_id,
                    (OrderSide::Sell, OrderSide::Buy) => o.user_id != incoming.user_id,
                    _ => false,
                })
                .filter(|(_, o)| {
                    if is_market {
                        true
                    } else {
                        match incoming.side {
                            OrderSide::Buy => o.price <= raw_price,
                            OrderSide::Sell => o.price >= raw_price,
                        }
                    }
                })
                .min_by(|(_, a), (_, b)| {
                    let price_cmp = match incoming.side {
                        OrderSide::Buy => a.price.cmp(&b.price),
                        OrderSide::Sell => b.price.cmp(&a.price),
                    };
                    if price_cmp == Ordering::Equal {
                        a.seq.cmp(&b.seq)
                    } else {
                        price_cmp
                    }
                })
                .map(|(idx, _)| idx);

            let Some(idx) = best_idx else {
                break;
            };

            let trade_amt = min(remaining, self.orders[idx].amount);
            let maker = &mut self.orders[idx];
            let maker_cid = maker.cid;
            let maker_uid = maker.user_id;
            let exec_price = maker.price;
            maker.amount -= trade_amt;
            let filled = maker.amount == 0;
            if filled {
                self.orders.remove(idx);
            }

            let trade_seq = self.next_trade_id;
            self.next_trade_id += 1;

            events.push(EngineEvent::TradeExecuted(match_engine::Trade {
                amount: Amount(trade_amt),
                buyer_id: match incoming.side {
                    OrderSide::Buy => incoming.user_id,
                    OrderSide::Sell => maker_uid,
                },
                price: Price(exec_price),
                seller_id: match incoming.side {
                    OrderSide::Buy => maker_uid,
                    OrderSide::Sell => incoming.user_id,
                },
                trade_id: match_engine::TradeId {
                    epoch: 0,
                    seq: trade_seq,
                },
                maker_order_id: maker_cid,
                taker_order_id: incoming.client_order_id,
            }));

            remaining -= trade_amt;
        }

        if remaining > 0 {
            if is_market || matches!(tif, TimeInForce::IOC) {
                events.push(EngineEvent::OrderCancelled {
                    order_id: incoming.client_order_id,
                    remaining_amount: Amount(remaining),
                    reason: CancelReason::IocExpired,
                });
            } else if matches!(tif, TimeInForce::GTC) {
                let seq = self.next_seq;
                self.next_seq += 1;
                self.orders.push(RefOrder {
                    seq,
                    cid: incoming.client_order_id,
                    user_id: incoming.user_id,
                    side: incoming.side,
                    price: raw_price,
                    amount: remaining,
                });
                events.push(EngineEvent::OrderPlaced {
                    order_id: incoming.client_order_id,
                    amount: Amount(remaining),
                    price: Price(raw_price),
                    side: incoming.side,
                });
            }
        }

        events
    }

    fn cancel_order(&mut self, target_cid: ClientOrderId) -> Option<EngineEvent> {
        let pos = self.orders.iter().position(|o| o.cid == target_cid)?;
        let removed = self.orders.remove(pos);
        Some(EngineEvent::OrderCancelled {
            order_id: removed.cid,
            remaining_amount: Amount(removed.amount),
            reason: CancelReason::UserRequest,
        })
    }
}

fn events_signature(events: &[EngineEvent]) -> Vec<String> {
    events
        .iter()
        .map(|ev| match ev {
            EngineEvent::OrderPlaced {
                order_id,
                amount,
                price,
                side,
            } => format!("PLACED:{order_id}:{}:{}:{side:?}", amount.raw(), price.0.normalize()),
            EngineEvent::TradeExecuted(t) => format!(
                "TRADE:{}:{}:{}:{}:{}:{}:{}",
                t.trade_id.seq,
                t.maker_order_id,
                t.taker_order_id,
                t.buyer_id,
                t.seller_id,
                t.amount.raw(),
                t.price.0.normalize()
            ),
            EngineEvent::OrderCancelled {
                order_id,
                remaining_amount,
                reason,
            } => format!("CANCEL:{order_id}:{}:{reason}", remaining_amount.raw()),
            EngineEvent::OrderRejected { order_id, reason } => {
                format!("REJECT:{order_id}:{reason}")
            }
        })
        .collect()
}

#[test]
fn differential_test_matches_reference_book_across_2500_random_ops() {
    let mut engine: MatchEngine = MatchEngine::new(EngineConfig {
        self_trade_action: SelfTradeAction::Skip,
        ..EngineConfig::default()
    });
    let mut reference = NaiveBook::new();
    let mut active_cids: Vec<ClientOrderId> = Vec::new();
    let mut seed: u64 = 0xDEADBEEF_CAFEBABE;

    let mut next_u64 = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        seed
    };

    for step in 1u128..=2500 {
        let roll = ((next_u64() >> 16) % 100) as usize;
        if roll < 30 && !active_cids.is_empty() {
            let pick = ((next_u64() >> 16) as usize) % active_cids.len();
            let target = active_cids.swap_remove(pick);
            let actual = engine.cancel_order(target);
            let expected = reference.cancel_order(target);
            assert_eq!(
                actual.as_ref().map(|e| events_signature(std::slice::from_ref(e))),
                expected.as_ref().map(|e| events_signature(std::slice::from_ref(e))),
                "cancel mismatch at step {step} for {target}"
            );
            continue;
        }

        let side = if (next_u64() >> 16) % 2 == 0 {
            OrderSide::Buy
        } else {
            OrderSide::Sell
        };
        let uid = ((next_u64() >> 16) % 6) + 1; // Only 6 users -> frequent STP Skip interactions
        let cents = 9_985 + (((next_u64() >> 16) % 30) as i64);
        let amt = (((next_u64() >> 16) % 12) + 1) as u128 * 1_000_000;

        let order_type = if roll < 40 {
            OrderType::Market
        } else {
            let tif = match (next_u64() >> 16) % 5 {
                0 => TimeInForce::IOC,
                1 => TimeInForce::FOK,
                _ => TimeInForce::GTC,
            };
            let post_only = matches!(tif, TimeInForce::GTC) && ((next_u64() >> 16) % 4 == 0);
            OrderType::Limit {
                post_only,
                price: Price(Decimal::new(cents, 2)),
                tif,
            }
        };

        let order = IncomingOrder {
            client_order_id: cid(step),
            user_id: user(uid as u128),
            side,
            amount: Amount(amt),
            order_type,
        };

        let actual_ev = engine.process(order.clone());
        let expected_ev = reference.process(order);

        assert_eq!(
            events_signature(&actual_ev),
            events_signature(&expected_ev),
            "process mismatch at step {step}"
        );

        for ev in &actual_ev {
            if let EngineEvent::OrderPlaced { order_id, .. } = ev {
                active_cids.push(*order_id);
            }
        }
    }

    // Drain everything via cancel_order and verify final parity
    for target in active_cids {
        let actual = engine.cancel_order(target);
        let expected = reference.cancel_order(target);
        assert_eq!(
            actual.as_ref().map(|e| events_signature(std::slice::from_ref(e))),
            expected.as_ref().map(|e| events_signature(std::slice::from_ref(e))),
        );
    }
    assert!(reference.orders.is_empty());
}
