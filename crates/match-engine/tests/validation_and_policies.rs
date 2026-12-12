use match_engine::{
    Amount, CancelReason, ClientOrderId, EngineConfig, EngineConfigError, EngineEvent,
    IncomingOrder, MAX_PRICE_SCALE, MatchEngine, OrderSide, OrderType, Price, RejectReason,
    SelfTradeAction, TimeInForce,
};
use rust_decimal::Decimal;
use uuid::Uuid;

fn cid(id: u128) -> ClientOrderId {
    Uuid::from_u128(0x1000_0000 + id)
}

fn user(id: u128) -> Uuid {
    Uuid::from_u128(0x2000_0000 + id)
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

fn market(id: u128, uid: u128, side: OrderSide, amount: u128) -> IncomingOrder {
    IncomingOrder {
        client_order_id: cid(id),
        user_id: user(uid),
        side,
        amount: Amount(amount),
        order_type: OrderType::Market,
    }
}

#[test]
fn rejects_zero_and_over_max_amounts() {
    let mut engine = MatchEngine::default();

    for (idx, order) in [
        limit(1, 1, OrderSide::Buy, 0, "100.00", TimeInForce::GTC, false),
        limit(2, 1, OrderSide::Sell, 0, "100.00", TimeInForce::GTC, false),
        market(3, 1, OrderSide::Buy, 0),
        market(4, 1, OrderSide::Sell, 0),
        limit(
            5,
            1,
            OrderSide::Buy,
            u128::from(u64::MAX) + 1,
            "100.00",
            TimeInForce::GTC,
            false,
        ),
        market(6, 1, OrderSide::Sell, u128::MAX),
    ]
    .into_iter()
    .enumerate()
    {
        let expected_cid = cid((idx + 1) as u128);
        let events = engine.process(order);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            EngineEvent::OrderRejected {
                order_id,
                reason: RejectReason::InvalidAmount
            } if order_id == expected_cid
        ));
    }
}

#[test]
fn accepts_boundary_max_u64_and_min_positive_amounts() {
    let mut engine = MatchEngine::default();

    let ev_min = engine.process(limit(
        1,
        1,
        OrderSide::Sell,
        1,
        "100.00",
        TimeInForce::GTC,
        false,
    ));
    assert!(matches!(
        ev_min.as_slice(),
        [EngineEvent::OrderPlaced { amount, .. }] if *amount == Amount(1)
    ));

    let max_order = u128::from(u64::MAX);
    let ev_max = engine.process(limit(
        2,
        2,
        OrderSide::Sell,
        max_order,
        "101.00",
        TimeInForce::GTC,
        false,
    ));
    assert!(matches!(
        ev_max.as_slice(),
        [EngineEvent::OrderPlaced { amount, .. }] if *amount == Amount(max_order)
    ));
}

#[test]
fn amount_validation_has_precedence_over_price_validation() {
    let mut engine = MatchEngine::default();
    let ev = engine.process(limit(
        1,
        1,
        OrderSide::Buy,
        0,
        "-10.00",
        TimeInForce::GTC,
        false,
    ));
    assert!(matches!(
        ev.as_slice(),
        [EngineEvent::OrderRejected {
            reason: RejectReason::InvalidAmount,
            ..
        }]
    ));
}

#[test]
fn rejects_zero_negative_overscaled_and_huge_prices() {
    let mut engine = MatchEngine::default();

    for (idx, p) in ["0", "0.000", "-0.01", "-100", "100.123456789", "0.000000001"]
        .into_iter()
        .enumerate()
    {
        let ev = engine.process(limit(
            (idx + 1) as u128,
            1,
            OrderSide::Buy,
            10,
            p,
            TimeInForce::GTC,
            false,
        ));
        assert!(
            matches!(
                ev.as_slice(),
                [EngineEvent::OrderRejected {
                    reason: RejectReason::InvalidPrice,
                    ..
                }]
            ),
            "expected InvalidPrice for {p}, got {ev:?}"
        );
    }

    // Decimal::MAX overflows scale 8 mantissa check and must return InvalidPrice, not panic.
    let huge = engine.process(IncomingOrder {
        client_order_id: cid(99),
        user_id: user(1),
        side: OrderSide::Sell,
        amount: Amount(10),
        order_type: OrderType::Limit {
            post_only: false,
            price: Price(Decimal::MAX),
            tif: TimeInForce::GTC,
        },
    });
    assert!(matches!(
        huge.as_slice(),
        [EngineEvent::OrderRejected {
            reason: RejectReason::InvalidPrice,
            ..
        }]
    ));
}

#[test]
fn accepts_max_scale_8_and_normalizes_trailing_zeros() {
    let mut engine = MatchEngine::default();

    let ev1 = engine.process(limit(
        1,
        1,
        OrderSide::Sell,
        10,
        "100.1234567800",
        TimeInForce::GTC,
        false,
    ));
    assert!(matches!(
        ev1.as_slice(),
        [EngineEvent::OrderPlaced { price: p, .. }] if *p == price("100.12345678")
    ));

    let ev2 = engine.process(limit(
        2,
        1,
        OrderSide::Buy,
        5,
        "0.00000001",
        TimeInForce::GTC,
        false,
    ));
    assert!(matches!(
        ev2.as_slice(),
        [EngineEvent::OrderPlaced { price: p, .. }] if *p == price("0.00000001")
    ));
}

#[test]
fn post_only_rules_on_both_sides_and_non_gtc_tifs() {
    let mut engine: MatchEngine = MatchEngine::new(EngineConfig {
        self_trade_action: SelfTradeAction::Skip,
        ..EngineConfig::default()
    });

    // PostOnly on Market (both sides) and IOC/FOK Limit -> PostOnlyViolation.
    for (idx, order) in [
        IncomingOrder {
            client_order_id: cid(1),
            user_id: user(1),
            side: OrderSide::Buy,
            amount: Amount(10),
            order_type: OrderType::Limit {
                post_only: true,
                price: price("100.00"),
                tif: TimeInForce::IOC,
            },
        },
        IncomingOrder {
            client_order_id: cid(2),
            user_id: user(1),
            side: OrderSide::Sell,
            amount: Amount(10),
            order_type: OrderType::Limit {
                post_only: true,
                price: price("100.00"),
                tif: TimeInForce::FOK,
            },
        },
    ]
    .into_iter()
    .enumerate()
    {
        let ev = engine.process(order);
        assert!(
            matches!(
                ev.as_slice(),
                [EngineEvent::OrderRejected {
                    reason: RejectReason::PostOnlyViolation,
                    ..
                }]
            ),
            "case {idx} failed: {ev:?}"
        );
    }

    // Seed BBO: best bid 99.50, best ask 100.50
    engine.process(limit(10, 1, OrderSide::Buy, 10, "99.50", TimeInForce::GTC, true));
    engine.process(limit(11, 2, OrderSide::Sell, 10, "100.50", TimeInForce::GTC, true));

    // Crossing or equal to BBO must be rejected for PostOnly.
    for (id, side, p) in [
        (12, OrderSide::Buy, "100.50"),
        (13, OrderSide::Buy, "100.60"),
        (14, OrderSide::Sell, "99.50"),
        (15, OrderSide::Sell, "99.40"),
    ] {
        let ev = engine.process(limit(id, 3, side, 5, p, TimeInForce::GTC, true));
        assert!(matches!(
            ev.as_slice(),
            [EngineEvent::OrderRejected {
                reason: RejectReason::PostOnlyViolation,
                ..
            }]
        ));
    }

    // Strictly inside spread must succeed.
    let ev_bid = engine.process(limit(16, 3, OrderSide::Buy, 5, "100.49", TimeInForce::GTC, true));
    let ev_ask = engine.process(limit(17, 3, OrderSide::Sell, 5, "100.50", TimeInForce::GTC, true));
    assert!(matches!(ev_bid.as_slice(), [EngineEvent::OrderPlaced { .. }]));
    assert!(matches!(ev_ask.as_slice(), [EngineEvent::OrderPlaced { .. }]));

    // Ensure non-post-only IOC on empty side still cancels rather than rejects.
    let ev_ioc = engine.process(limit(18, 3, OrderSide::Buy, 5, "90.00", TimeInForce::IOC, false));
    assert!(matches!(
        ev_ioc.as_slice(),
        [EngineEvent::OrderCancelled {
            reason: CancelReason::IocExpired,
            ..
        }]
    ));
}

#[test]
fn custom_price_scale_and_tick_size_validation_and_matching() {
    let mut engine: MatchEngine = MatchEngine::new(
        EngineConfig::default()
            .with_price_scale(2)
            .with_tick_size(price("0.25")),
    );

    // Too many decimals (> price_scale=2) -> InvalidPrice
    let bad_scale = engine.process(limit(1, 1, OrderSide::Sell, 10, "100.255", TimeInForce::GTC, false));
    assert!(matches!(
        bad_scale.as_slice(),
        [EngineEvent::OrderRejected {
            reason: RejectReason::InvalidPrice,
            ..
        }]
    ));

    // Fits scale=2, but not multiple of tick_size=0.25 -> InvalidTickSize
    let bad_tick = engine.process(limit(2, 1, OrderSide::Sell, 10, "100.10", TimeInForce::GTC, false));
    assert!(matches!(
        bad_tick.as_slice(),
        [EngineEvent::OrderRejected {
            reason: RejectReason::InvalidTickSize,
            ..
        }]
    ));

    // Zero price must still return InvalidPrice (not InvalidTickSize)
    let zero_price = engine.process(limit(20, 1, OrderSide::Sell, 10, "0", TimeInForce::GTC, false));
    assert!(matches!(
        zero_price.as_slice(),
        [EngineEvent::OrderRejected {
            reason: RejectReason::InvalidPrice,
            ..
        }]
    ));

    // Valid tick_size multiple places and matches accurately
    let placed = engine.process(limit(3, 1, OrderSide::Sell, 10, "100.25", TimeInForce::GTC, false));
    assert!(matches!(
        placed.as_slice(),
        [EngineEvent::OrderPlaced { price: p, .. }] if *p == price("100.25")
    ));

    let matched = engine.process(limit(4, 2, OrderSide::Buy, 4, "100.50", TimeInForce::GTC, false));
    assert!(matches!(
        matched.as_slice(),
        [EngineEvent::TradeExecuted(t)] if t.price == price("100.25") && t.amount == Amount(4)
    ));

    // Market order still bypasses price/tick checks
    let mkt = engine.process(market(5, 2, OrderSide::Buy, 6));
    assert!(matches!(
        mkt.as_slice(),
        [EngineEvent::TradeExecuted(t)] if t.price == price("100.25") && t.amount == Amount(6)
    ));
}

#[test]
fn rejects_invalid_engine_configs() {
    let bad_scale: Result<MatchEngine, _> =
        MatchEngine::try_new(EngineConfig::default().with_price_scale(MAX_PRICE_SCALE + 1));
    assert!(matches!(
        bad_scale,
        Err(EngineConfigError::InvalidPriceScale(_))
    ));

    for bad_tick in ["0", "-0.01", "0.001"] {
        let res: Result<MatchEngine, _> = MatchEngine::try_new(
            EngineConfig::default()
                .with_price_scale(2)
                .with_tick_size(price(bad_tick)),
        );
        assert!(
            matches!(res, Err(EngineConfigError::InvalidTickSize)),
            "expected InvalidTickSize for {bad_tick}"
        );
    }
}
