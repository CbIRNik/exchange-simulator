use match_engine::{
    Amount, CancelReason, ClientOrderId, EngineConfig, EngineEvent, IncomingOrder, MatchEngine,
    OrderSide, OrderType, Price, SelfTradeAction, TimeInForce,
};
use rust_decimal::Decimal;
use uuid::Uuid;

fn cid(id: u128) -> ClientOrderId {
    Uuid::from_u128(0x7000_0000 + id)
}

fn user(id: u128) -> Uuid {
    Uuid::from_u128(0x8000_0000 + id)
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
) -> IncomingOrder {
    IncomingOrder {
        client_order_id: cid(id),
        user_id: user(uid),
        side,
        amount: Amount(amount),
        order_type: OrderType::Limit {
            post_only: false,
            price: price(p),
            tif,
        },
    }
}

#[test]
fn stp_skip_skips_entire_self_level_matches_deeper_and_rests_remainder() {
    let mut engine: MatchEngine = MatchEngine::new(EngineConfig {
        self_trade_action: SelfTradeAction::Skip,
        ..EngineConfig::default()
    });

    // User 1 places best ask @ 100.00 (entire level is self-only)
    engine.process(limit(1, 1, OrderSide::Sell, 10, "100.00", TimeInForce::GTC));
    // User 2 places deeper ask @ 100.20
    engine.process(limit(2, 2, OrderSide::Sell, 4, "100.20", TimeInForce::GTC));

    // User 1 sends Buy GTC 10 @ 100.30: skips own 100.00, matches 4 @ 100.20, places remaining 6 @ 100.30
    let ev = engine.process(limit(3, 1, OrderSide::Buy, 10, "100.30", TimeInForce::GTC));
    assert_eq!(ev.len(), 2);
    assert!(matches!(
        &ev[0],
        EngineEvent::TradeExecuted(t)
            if t.maker_order_id == cid(2) && t.price == price("100.20") && t.amount == Amount(4)
    ));
    assert!(matches!(
        &ev[1],
        EngineEvent::OrderPlaced {
            order_id,
            amount,
            price: p,
            side: OrderSide::Buy
        } if *order_id == cid(3) && *amount == Amount(6) && *p == price("100.30")
    ));

    // Own order cid(1) was untouched and can still be matched by user 3
    let third = engine.process(limit(4, 3, OrderSide::Buy, 10, "100.00", TimeInForce::IOC));
    assert!(matches!(
        third.as_slice(),
        [EngineEvent::TradeExecuted(t)] if t.maker_order_id == cid(1) && t.amount == Amount(10)
    ));
}

#[test]
fn stp_skip_same_level_mixed_self_and_other_orders_and_fok_interaction() {
    let mut engine: MatchEngine = MatchEngine::new(EngineConfig {
        self_trade_action: SelfTradeAction::Skip,
        ..EngineConfig::default()
    });

    // Level 100.00: [self(5), other(5), self(5), other(5)]
    engine.process(limit(1, 1, OrderSide::Sell, 5, "100.00", TimeInForce::GTC));
    engine.process(limit(2, 2, OrderSide::Sell, 5, "100.00", TimeInForce::GTC));
    engine.process(limit(3, 1, OrderSide::Sell, 5, "100.00", TimeInForce::GTC));
    engine.process(limit(4, 3, OrderSide::Sell, 5, "100.00", TimeInForce::GTC));

    // Only 10 non-self liquidity available for user 1
    let fok_miss = engine.process(limit(5, 1, OrderSide::Buy, 11, "100.00", TimeInForce::FOK));
    assert!(matches!(
        fok_miss.as_slice(),
        [EngineEvent::OrderCancelled {
            reason: CancelReason::FokLiquidityShortage,
            ..
        }]
    ));

    let fok_hit = engine.process(limit(6, 1, OrderSide::Buy, 10, "100.00", TimeInForce::FOK));
    assert_eq!(fok_hit.len(), 2);
    assert!(matches!(
        &fok_hit[0],
        EngineEvent::TradeExecuted(t) if t.maker_order_id == cid(2) && t.amount == Amount(5)
    ));
    assert!(matches!(
        &fok_hit[1],
        EngineEvent::TradeExecuted(t) if t.maker_order_id == cid(4) && t.amount == Amount(5)
    ));

    // Both skipped self orders (1 and 3) remain in FIFO order for user 4
    let cleanup = engine.process(limit(7, 4, OrderSide::Buy, 10, "100.00", TimeInForce::IOC));
    assert_eq!(cleanup.len(), 2);
    assert!(matches!(
        &cleanup[0],
        EngineEvent::TradeExecuted(t) if t.maker_order_id == cid(1) && t.amount == Amount(5)
    ));
    assert!(matches!(
        &cleanup[1],
        EngineEvent::TradeExecuted(t) if t.maker_order_id == cid(3) && t.amount == Amount(5)
    ));
}

#[test]
fn stp_allow_permits_self_trade_and_counts_own_liquidity_in_fok() {
    let mut engine: MatchEngine = MatchEngine::new(EngineConfig {
        self_trade_action: SelfTradeAction::Allow,
        ..EngineConfig::default()
    });

    engine.process(limit(1, 1, OrderSide::Sell, 10, "100.00", TimeInForce::GTC));
    let ev = engine.process(limit(2, 1, OrderSide::Buy, 10, "100.00", TimeInForce::FOK));
    assert!(matches!(
        ev.as_slice(),
        [EngineEvent::TradeExecuted(t)]
            if t.maker_order_id == cid(1) && t.buyer_id == user(1) && t.seller_id == user(1) && t.amount == Amount(10)
    ));
}

#[ignore = "not implemented: SelfTradeAction::CancelMaker"]
#[test]
fn stp_cancel_maker_cancels_resting_self_order_and_continues() {
    let mut engine: MatchEngine = MatchEngine::new(EngineConfig {
        self_trade_action: SelfTradeAction::CancelMaker,
        ..EngineConfig::default()
    });

    engine.process(limit(1, 1, OrderSide::Sell, 5, "100.00", TimeInForce::GTC));
    engine.process(limit(2, 2, OrderSide::Sell, 5, "100.00", TimeInForce::GTC));

    let ev = engine.process(limit(3, 1, OrderSide::Buy, 5, "100.00", TimeInForce::IOC));
    assert!(ev.iter().any(|e| matches!(
        e,
        EngineEvent::OrderCancelled { order_id, .. } if *order_id == cid(1)
    )));
    assert!(ev.iter().any(|e| matches!(
        e,
        EngineEvent::TradeExecuted(t) if t.maker_order_id == cid(2)
    )));
    assert!(engine.cancel_order(cid(1)).is_none());
}

#[ignore = "not implemented: SelfTradeAction::CancelTaker"]
#[test]
fn stp_cancel_taker_cancels_incoming_order_and_keeps_maker() {
    let mut engine: MatchEngine = MatchEngine::new(EngineConfig {
        self_trade_action: SelfTradeAction::CancelTaker,
        ..EngineConfig::default()
    });

    engine.process(limit(1, 1, OrderSide::Sell, 5, "100.00", TimeInForce::GTC));
    let ev = engine.process(limit(2, 1, OrderSide::Buy, 5, "100.00", TimeInForce::GTC));

    assert!(matches!(
        ev.as_slice(),
        [EngineEvent::OrderCancelled { order_id, .. }] if *order_id == cid(2)
    ));
    assert!(engine.cancel_order(cid(1)).is_some());
}

#[ignore = "not implemented: SelfTradeAction::CancelBoth"]
#[test]
fn stp_cancel_both_cancels_maker_and_taker() {
    let mut engine: MatchEngine = MatchEngine::new(EngineConfig {
        self_trade_action: SelfTradeAction::CancelBoth,
        ..EngineConfig::default()
    });

    engine.process(limit(1, 1, OrderSide::Sell, 5, "100.00", TimeInForce::GTC));
    let ev = engine.process(limit(2, 1, OrderSide::Buy, 5, "100.00", TimeInForce::GTC));

    assert!(ev.iter().any(|e| matches!(
        e,
        EngineEvent::OrderCancelled { order_id, .. } if *order_id == cid(1)
    )));
    assert!(ev.iter().any(|e| matches!(
        e,
        EngineEvent::OrderCancelled { order_id, .. } if *order_id == cid(2)
    )));
    assert!(engine.cancel_order(cid(1)).is_none());
}
