use match_engine::{
    Amount, CancelReason, ClientOrderId, EngineConfig, EngineEvent, IncomingOrder, MatchEngine,
    OrderSide, OrderType, Price, SelfTradeAction, TimeInForce,
};
use rust_decimal::Decimal;
use uuid::Uuid;

fn cid(id: u128) -> ClientOrderId {
    Uuid::from_u128(0x3000_0000 + id)
}

fn user(id: u128) -> Uuid {
    Uuid::from_u128(0x4000_0000 + id)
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
fn price_time_priority_on_both_sides_and_buyer_seller_roles() {
    let mut engine = MatchEngine::default();

    // Asks: user 1 @ 100.20 (first), user 2 @ 100.20 (second), user 3 @ 100.10 (best price)
    engine.process(limit(1, 1, OrderSide::Sell, 10, "100.20", TimeInForce::GTC));
    engine.process(limit(2, 2, OrderSide::Sell, 10, "100.20", TimeInForce::GTC));
    engine.process(limit(3, 3, OrderSide::Sell, 5, "100.10", TimeInForce::GTC));

    let buy_events = engine.process(limit(4, 9, OrderSide::Buy, 18, "100.20", TimeInForce::GTC));
    assert_eq!(buy_events.len(), 3);

    match &buy_events[0] {
        EngineEvent::TradeExecuted(t) => {
            assert_eq!(t.trade_id.seq, 0);
            assert_eq!(t.maker_order_id, cid(3));
            assert_eq!(t.taker_order_id, cid(4));
            assert_eq!(t.buyer_id, user(9));
            assert_eq!(t.seller_id, user(3));
            assert_eq!(t.price, price("100.10"));
            assert_eq!(t.amount, Amount(5));
        }
        other => panic!("expected trade 0, got {other:?}"),
    }
    match &buy_events[1] {
        EngineEvent::TradeExecuted(t) => {
            assert_eq!(t.trade_id.seq, 1);
            assert_eq!(t.maker_order_id, cid(1));
            assert_eq!(t.amount, Amount(10));
            assert_eq!(t.price, price("100.20"));
        }
        other => panic!("expected trade 1, got {other:?}"),
    }
    match &buy_events[2] {
        EngineEvent::TradeExecuted(t) => {
            assert_eq!(t.trade_id.seq, 2);
            assert_eq!(t.maker_order_id, cid(2));
            assert_eq!(t.amount, Amount(3));
            assert_eq!(t.price, price("100.20"));
        }
        other => panic!("expected trade 2, got {other:?}"),
    }

    // Now test Bids FIFO & Sell aggressor roles
    engine.process(limit(5, 4, OrderSide::Buy, 6, "99.50", TimeInForce::GTC));
    engine.process(limit(6, 5, OrderSide::Buy, 6, "99.50", TimeInForce::GTC));
    engine.process(limit(7, 6, OrderSide::Buy, 4, "99.80", TimeInForce::GTC));

    let sell_events = engine.process(market(8, 10, OrderSide::Sell, 12));
    assert_eq!(sell_events.len(), 3);
    match &sell_events[0] {
        EngineEvent::TradeExecuted(t) => {
            assert_eq!(t.maker_order_id, cid(7));
            assert_eq!(t.buyer_id, user(6));
            assert_eq!(t.seller_id, user(10));
            assert_eq!(t.price, price("99.80"));
            assert_eq!(t.amount, Amount(4));
        }
        other => panic!("expected sell trade 0, got {other:?}"),
    }
    match &sell_events[1] {
        EngineEvent::TradeExecuted(t) => {
            assert_eq!(t.maker_order_id, cid(5));
            assert_eq!(t.amount, Amount(6));
        }
        other => panic!("expected sell trade 1, got {other:?}"),
    }
    match &sell_events[2] {
        EngineEvent::TradeExecuted(t) => {
            assert_eq!(t.maker_order_id, cid(6));
            assert_eq!(t.amount, Amount(2));
        }
        other => panic!("expected sell trade 2, got {other:?}"),
    }
}

#[test]
fn market_sell_partial_and_empty_book() {
    let mut engine = MatchEngine::default();

    let empty = engine.process(market(1, 1, OrderSide::Sell, 10));
    assert!(matches!(
        empty.as_slice(),
        [EngineEvent::OrderCancelled {
            order_id,
            remaining_amount,
            reason: CancelReason::IocExpired
        }] if *order_id == cid(1) && *remaining_amount == Amount(10)
    ));

    engine.process(limit(2, 2, OrderSide::Buy, 7, "50.00", TimeInForce::GTC));
    let partial = engine.process(market(3, 1, OrderSide::Sell, 10));
    assert_eq!(partial.len(), 2);
    assert!(matches!(
        &partial[0],
        EngineEvent::TradeExecuted(t) if t.amount == Amount(7) && t.price == price("50.00")
    ));
    assert!(matches!(
        &partial[1],
        EngineEvent::OrderCancelled {
            order_id,
            remaining_amount,
            reason: CancelReason::IocExpired
        } if *order_id == cid(3) && *remaining_amount == Amount(3)
    ));
}

#[test]
fn crossing_gtc_places_remainder_at_aggressor_price() {
    let mut engine = MatchEngine::default();
    engine.process(limit(1, 1, OrderSide::Sell, 4, "100.00", TimeInForce::GTC));

    let ev = engine.process(limit(2, 2, OrderSide::Buy, 10, "101.00", TimeInForce::GTC));
    assert_eq!(ev.len(), 2);
    assert!(matches!(
        &ev[0],
        EngineEvent::TradeExecuted(t) if t.amount == Amount(4) && t.price == price("100.00")
    ));
    assert!(matches!(
        &ev[1],
        EngineEvent::OrderPlaced {
            order_id,
            amount,
            price: p,
            side: OrderSide::Buy
        } if *order_id == cid(2) && *amount == Amount(6) && *p == price("101.00")
    ));

    // Confirm the remaining 6 units rest at 101.00
    let hit = engine.process(market(3, 3, OrderSide::Sell, 6));
    assert!(matches!(
        hit.as_slice(),
        [EngineEvent::TradeExecuted(t)] if t.maker_order_id == cid(2) && t.price == price("101.00") && t.amount == Amount(6)
    ));
}

#[test]
fn fok_multi_level_fill_and_atomic_shortage_preservation() {
    let mut engine: MatchEngine = MatchEngine::new(EngineConfig {
        self_trade_action: SelfTradeAction::Skip,
        ..EngineConfig::default()
    });

    engine.process(limit(1, 1, OrderSide::Sell, 5, "100.00", TimeInForce::GTC));
    engine.process(limit(2, 2, OrderSide::Sell, 7, "100.50", TimeInForce::GTC));
    engine.process(limit(3, 3, OrderSide::Sell, 10, "101.00", TimeInForce::GTC));

    // Limit 100.50 covers 12 units (5 + 7); asking 13 must leave book untouched.
    let miss_by_one = engine.process(limit(4, 9, OrderSide::Buy, 13, "100.50", TimeInForce::FOK));
    assert!(matches!(
        miss_by_one.as_slice(),
        [EngineEvent::OrderCancelled {
            order_id,
            remaining_amount,
            reason: CancelReason::FokLiquidityShortage
        }] if *order_id == cid(4) && *remaining_amount == Amount(13)
    ));

    // Exact 12 @ 100.50 must fill across both levels atomically.
    let exact_hit = engine.process(limit(5, 9, OrderSide::Buy, 12, "100.50", TimeInForce::FOK));
    assert_eq!(exact_hit.len(), 2);
    assert!(matches!(
        &exact_hit[0],
        EngineEvent::TradeExecuted(t) if t.maker_order_id == cid(1) && t.amount == Amount(5)
    ));
    assert!(matches!(
        &exact_hit[1],
        EngineEvent::TradeExecuted(t) if t.maker_order_id == cid(2) && t.amount == Amount(7)
    ));

    // Remaining ask @ 101.00 is untouched.
    assert!(engine.cancel_order(cid(3)).is_some());
}
