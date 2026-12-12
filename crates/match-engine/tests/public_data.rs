use match_engine::{
    Amount, Bbo, ClientOrderId, Engine, EngineConfig, EngineEvent, IncomingOrder, MatchEngine,
    OrderBookSnapshot, OrderSide, OrderType, Price, PriceLevel, PublicTrade, TimeInForce,
};
use rust_decimal::Decimal;
use uuid::Uuid;

fn cid(id: u128) -> ClientOrderId {
    Uuid::from_u128(0x9000_0000 + id)
}

fn user(id: u128) -> Uuid {
    Uuid::from_u128(0xA000_0000 + id)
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
fn empty_book_returns_empty_bbo_and_depth() {
    let engine = MatchEngine::default();
    assert_eq!(engine.best_bid(), None);
    assert_eq!(engine.best_ask(), None);
    assert_eq!(engine.bbo(), Bbo::default());
    assert_eq!(engine.depth(10), OrderBookSnapshot::default());
}

#[test]
fn bbo_and_depth_aggregate_levels_and_track_fills_and_cancels() {
    let mut engine: MatchEngine = MatchEngine::new(EngineConfig::default().with_price_scale(2));

    // Bids: two orders at 100.00 (10 + 15 = 25), one at 99.50 (7), one at 98.00 (3)
    engine.process(limit(1, 1, OrderSide::Buy, 10, "100.00", TimeInForce::GTC));
    engine.process(limit(2, 2, OrderSide::Buy, 15, "100.00", TimeInForce::GTC));
    engine.process(limit(3, 3, OrderSide::Buy, 7, "99.50", TimeInForce::GTC));
    engine.process(limit(4, 4, OrderSide::Buy, 3, "98.00", TimeInForce::GTC));

    // Asks: one at 101.00 (5), two at 102.50 (4 + 6 = 10), one at 103.00 (8)
    engine.process(limit(5, 5, OrderSide::Sell, 5, "101.00", TimeInForce::GTC));
    engine.process(limit(6, 6, OrderSide::Sell, 4, "102.50", TimeInForce::GTC));
    engine.process(limit(7, 7, OrderSide::Sell, 6, "102.50", TimeInForce::GTC));
    engine.process(limit(8, 8, OrderSide::Sell, 8, "103.00", TimeInForce::GTC));

    assert_eq!(engine.best_bid(), Some(price("100.00")));
    assert_eq!(engine.best_ask(), Some(price("101.00")));
    assert_eq!(
        engine.bbo(),
        Bbo {
            bid: Some(PriceLevel {
                price: price("100.00"),
                amount: Amount(25),
            }),
            ask: Some(PriceLevel {
                price: price("101.00"),
                amount: Amount(5),
            }),
        }
    );

    assert_eq!(engine.depth(0), OrderBookSnapshot::default());
    assert_eq!(
        engine.depth(2),
        OrderBookSnapshot {
            bids: vec![
                PriceLevel {
                    price: price("100.00"),
                    amount: Amount(25),
                },
                PriceLevel {
                    price: price("99.50"),
                    amount: Amount(7),
                },
            ],
            asks: vec![
                PriceLevel {
                    price: price("101.00"),
                    amount: Amount(5),
                },
                PriceLevel {
                    price: price("102.50"),
                    amount: Amount(10),
                },
            ],
        }
    );

    // Partial fill reduces best bid volume, then cancel shifts BBO to 99.50
    let trade_ev = engine.process(limit(9, 9, OrderSide::Sell, 4, "100.00", TimeInForce::IOC));
    assert_eq!(
        engine.bbo().bid,
        Some(PriceLevel {
            price: price("100.00"),
            amount: Amount(21),
        })
    );
    match &trade_ev[0] {
        EngineEvent::TradeExecuted(t) => {
            let pub_trade = PublicTrade::from_trade(t, OrderSide::Sell);
            assert_eq!(pub_trade.trade_id, t.trade_id);
            assert_eq!(pub_trade.price, price("100.00"));
            assert_eq!(pub_trade.amount, Amount(4));
            assert_eq!(pub_trade.aggressor_side, OrderSide::Sell);
        }
        other => panic!("expected TradeExecuted, got {other:?}"),
    }

    // Cancel remaining part of cid(1) (6 left) and cid(2) (15) -> 100.00 disappears
    engine.cancel_order(cid(1));
    assert_eq!(
        engine.bbo().bid,
        Some(PriceLevel {
            price: price("100.00"),
            amount: Amount(15),
        })
    );
    engine.cancel_order(cid(2));
    assert_eq!(engine.best_bid(), Some(price("99.50")));
    assert_eq!(
        engine.bbo().bid,
        Some(PriceLevel {
            price: price("99.50"),
            amount: Amount(7),
        })
    );
}

#[test]
fn engine_trait_works_with_generic_and_dyn_dispatch() {
    fn place_and_read_bbo(engine: &mut dyn Engine) -> Bbo {
        engine.process(limit(1, 1, OrderSide::Buy, 10, "100.00", TimeInForce::GTC));
        engine.process(limit(2, 2, OrderSide::Sell, 5, "101.00", TimeInForce::GTC));
        assert_eq!(engine.best_bid(), Some(price("100.00")));
        assert_eq!(engine.best_ask(), Some(price("101.00")));
        assert_eq!(engine.depth(1).bids.len(), 1);
        engine.bbo()
    }

    let mut engine = MatchEngine::default();
    let bbo = place_and_read_bbo(&mut engine);
    assert_eq!(
        bbo,
        Bbo {
            bid: Some(PriceLevel {
                price: price("100.00"),
                amount: Amount(10),
            }),
            ask: Some(PriceLevel {
                price: price("101.00"),
                amount: Amount(5),
            }),
        }
    );
    assert!(Engine::cancel_order(&mut engine, cid(1)).is_some());
}
