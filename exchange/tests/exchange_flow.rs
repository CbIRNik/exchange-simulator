use clock::SimClock;
use exchange::{
    Asset, Balance, CancelOrderCmd, Exchange, ExchangeRejectReason, ExecEvent, FeeSchedule,
    MarketSpec, OrderRole, PlaceOrderCmd, SpotExchange, Symbol,
};
use match_engine::{
    Amount, CancelReason, ClientOrderId, OrderSide, OrderType, Price, SelfTradeAction, TimeInForce,
};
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

fn cid(id: u128) -> ClientOrderId {
    Uuid::from_u128(0x1000_0000 + id)
}

fn user(id: u128) -> Uuid {
    Uuid::from_u128(0x2000_0000 + id)
}

fn px(s: &str) -> Price {
    Price(s.parse::<Decimal>().unwrap())
}

fn dec(s: &str) -> Decimal {
    s.parse::<Decimal>().unwrap().normalize()
}

fn setup_exchange(fee: FeeSchedule) -> (SpotExchange<SimClock>, SimClock) {
    let clock = SimClock::new(1_000);
    let mut ex = SpotExchange::with_default_fee(clock.clone(), fee);
    let mut spec = MarketSpec::new(sym(), btc(), usdt());
    spec.price_scale = 2;
    spec.amount_scale = 6;
    spec.tick_size = Some(px("0.50"));
    spec.lot_size = 100_000; // 0.1 BTC step
    spec.self_trade_action = SelfTradeAction::Skip;
    ex.add_spot_market(spec).unwrap();
    (ex, clock)
}

#[test]
fn oms_enforces_idempotency_lot_size_and_cancel_permissions() {
    let (mut ex, _) = setup_exchange(FeeSchedule::default());
    ex.deposit(user(1), usdt(), dec("10000"));
    ex.deposit(user(2), btc(), dec("10"));

    // Invalid lot_size (0.05 BTC < 0.1 lot_size)
    let bad_lot = ex.place_order(PlaceOrderCmd {
        symbol: sym(),
        client_order_id: cid(1),
        user_id: user(1),
        side: OrderSide::Buy,
        amount: Amount(50_000),
        order_type: OrderType::Limit {
            post_only: false,
            price: px("100.00"),
            tif: TimeInForce::GTC,
        },
    });
    assert!(matches!(
        bad_lot.reports[0].event,
        ExecEvent::Rejected {
            reason: ExchangeRejectReason::InvalidLotSize,
            ..
        }
    ));
    // Balance untouched
    assert_eq!(
        ex.balance(user(1), &usdt()),
        Some(Balance {
            available: dec("10000"),
            locked: Decimal::ZERO
        })
    );

    // Retry with same ClientOrderId after rejection must be rejected idempotently
    let dup_after_rej = ex.place_order(PlaceOrderCmd {
        symbol: sym(),
        client_order_id: cid(1),
        user_id: user(1),
        side: OrderSide::Buy,
        amount: Amount(UNIT),
        order_type: OrderType::Limit {
            post_only: false,
            price: px("100.00"),
            tif: TimeInForce::GTC,
        },
    });
    assert!(matches!(
        dup_after_rej.reports[0].event,
        ExecEvent::Rejected {
            reason: ExchangeRejectReason::DuplicateClientOrderId,
            ..
        }
    ));

    // Place valid order cid(2)
    let placed = ex.place_order(PlaceOrderCmd {
        symbol: sym(),
        client_order_id: cid(2),
        user_id: user(1),
        side: OrderSide::Buy,
        amount: Amount(2 * UNIT),
        order_type: OrderType::Limit {
            post_only: false,
            price: px("100.00"),
            tif: TimeInForce::GTC,
        },
    });
    assert!(matches!(placed.reports[0].event, ExecEvent::Placed { .. }));
    assert_eq!(
        ex.balance(user(1), &usdt()),
        Some(Balance {
            available: dec("9800"),
            locked: dec("200")
        })
    );

    // Duplicate active ClientOrderId must be rejected without mutating balances or book
    let dup_active = ex.place_order(PlaceOrderCmd {
        symbol: sym(),
        client_order_id: cid(2),
        user_id: user(1),
        side: OrderSide::Buy,
        amount: Amount(5 * UNIT),
        order_type: OrderType::Limit {
            post_only: false,
            price: px("100.00"),
            tif: TimeInForce::GTC,
        },
    });
    assert!(matches!(
        dup_active.reports[0].event,
        ExecEvent::Rejected {
            reason: ExchangeRejectReason::DuplicateClientOrderId,
            ..
        }
    ));

    // Unauthorized user 2 cannot cancel user 1's order
    let unauth = ex.cancel_order(CancelOrderCmd {
        symbol: sym(),
        client_order_id: cid(2),
        user_id: user(2),
    });
    assert!(matches!(
        unauth.reports[0].event,
        ExecEvent::Rejected {
            reason: ExchangeRejectReason::Unauthorized,
            ..
        }
    ));

    // Owner cancels -> funds unlocked
    let ok_cancel = ex.cancel_order(CancelOrderCmd {
        symbol: sym(),
        client_order_id: cid(2),
        user_id: user(1),
    });
    assert!(matches!(
        ok_cancel.reports[0].event,
        ExecEvent::Cancelled {
            reason: CancelReason::UserRequest,
            remaining_amount,
            ..
        } if remaining_amount == Amount(2 * UNIT)
    ));
    assert_eq!(
        ex.balance(user(1), &usdt()),
        Some(Balance {
            available: dec("10000"),
            locked: Decimal::ZERO
        })
    );

    // Second cancel -> OrderAlreadyClosed
    let closed_cancel = ex.cancel_order(CancelOrderCmd {
        symbol: sym(),
        client_order_id: cid(2),
        user_id: user(1),
    });
    assert!(matches!(
        closed_cancel.reports[0].event,
        ExecEvent::Rejected {
            reason: ExchangeRejectReason::OrderAlreadyClosed,
            ..
        }
    ));
}

#[test]
fn settlement_handles_price_improvement_and_received_asset_fees() {
    let fee = FeeSchedule {
        maker_rate: dec("0.001"), // 0.1%
        taker_rate: dec("0.002"), // 0.2%
    };
    let (mut ex, clock) = setup_exchange(fee);
    ex.deposit(user(1), btc(), dec("10"));
    ex.deposit(user(2), usdt(), dec("2000"));

    // Maker sells 2 BTC @ 100.00
    clock.set(1_001);
    ex.place_order(PlaceOrderCmd {
        symbol: sym(),
        client_order_id: cid(1),
        user_id: user(1),
        side: OrderSide::Sell,
        amount: Amount(2 * UNIT),
        order_type: OrderType::Limit {
            post_only: false,
            price: px("100.00"),
            tif: TimeInForce::GTC,
        },
    });

    // Taker buys 2 BTC with limit 150.00 (locks 300 USDT, executes @ 100.00 -> 100 USDT price improvement)
    clock.set(1_002);
    let out = ex.place_order(PlaceOrderCmd {
        symbol: sym(),
        client_order_id: cid(2),
        user_id: user(2),
        side: OrderSide::Buy,
        amount: Amount(2 * UNIT),
        order_type: OrderType::Limit {
            post_only: false,
            price: px("150.00"),
            tif: TimeInForce::GTC,
        },
    });

    assert_eq!(out.ts_ns, 1_002);
    assert_eq!(out.reports.len(), 2);

    // Maker received 200 USDT - 0.1% (0.2 USDT) = 199.8 USDT
    assert!(matches!(
        &out.reports[0].event,
        ExecEvent::Trade { role: OrderRole::Maker, fee, fee_asset, .. }
            if *fee == dec("0.2") && *fee_asset == usdt()
    ));
    // Taker received 2 BTC - 0.2% (0.004 BTC) = 1.996 BTC
    assert!(matches!(
        &out.reports[1].event,
        ExecEvent::Trade { role: OrderRole::Taker, fee, fee_asset, .. }
            if *fee == dec("0.004") && *fee_asset == btc()
    ));

    assert_eq!(
        ex.balance(user(1), &btc()),
        Some(Balance {
            available: dec("8"),
            locked: Decimal::ZERO
        })
    );
    assert_eq!(
        ex.balance(user(1), &usdt()),
        Some(Balance {
            available: dec("199.8"),
            locked: Decimal::ZERO
        })
    );
    assert_eq!(
        ex.balance(user(2), &usdt()),
        Some(Balance {
            available: dec("1800"),
            locked: Decimal::ZERO
        })
    );
    assert_eq!(
        ex.balance(user(2), &btc()),
        Some(Balance {
            available: dec("1.996"),
            locked: Decimal::ZERO
        })
    );

    assert_eq!(ex.accounts().total_supply(&btc()), dec("10"));
    assert_eq!(ex.accounts().total_supply(&usdt()), dec("2000"));
    assert_eq!(ex.accounts().fee_vault(&btc()), dec("0.004"));
    assert_eq!(ex.accounts().fee_vault(&usdt()), dec("0.2"));
}

#[test]
fn market_buy_respects_self_trade_skip_and_never_overdraws() {
    let (mut ex, _) = setup_exchange(FeeSchedule::default());
    ex.deposit(user(1), btc(), dec("5"));
    ex.deposit(user(1), usdt(), dec("600"));
    ex.deposit(user(2), btc(), dec("5"));

    // User 1 places own cheap ask: 5 BTC @ 100.00
    ex.place_order(PlaceOrderCmd {
        symbol: sym(),
        client_order_id: cid(1),
        user_id: user(1),
        side: OrderSide::Sell,
        amount: Amount(5 * UNIT),
        order_type: OrderType::Limit {
            post_only: false,
            price: px("100.00"),
            tif: TimeInForce::GTC,
        },
    });
    // User 2 places expensive ask: 5 BTC @ 500.00
    ex.place_order(PlaceOrderCmd {
        symbol: sym(),
        client_order_id: cid(2),
        user_id: user(2),
        side: OrderSide::Sell,
        amount: Amount(5 * UNIT),
        order_type: OrderType::Limit {
            post_only: false,
            price: px("500.00"),
            tif: TimeInForce::GTC,
        },
    });

    // User 1 has 600 USDT, so in Skip mode buying 5 BTC would skip own 100 and hit 500 (= 2500 > 600).
    let rejected = ex.place_order(PlaceOrderCmd {
        symbol: sym(),
        client_order_id: cid(3),
        user_id: user(1),
        side: OrderSide::Buy,
        amount: Amount(5 * UNIT),
        order_type: OrderType::Market,
    });
    assert!(matches!(
        rejected.reports[0].event,
        ExecEvent::Rejected {
            reason: ExchangeRejectReason::InsufficientBalance,
            ..
        }
    ));
    assert_eq!(ex.accounts().total_supply(&usdt()), dec("600"));
}

#[test]
fn random_1000_ops_preserve_exact_balance_conservation_and_zero_locked_after_drain() {
    let (mut ex, clock) = setup_exchange(FeeSchedule {
        maker_rate: dec("0.0002"),
        taker_rate: dec("0.0007"),
    });

    let users: Vec<Uuid> = (1..=8).map(user).collect();
    for &u in &users {
        ex.deposit(u, btc(), dec("100"));
        ex.deposit(u, usdt(), dec("20000"));
    }

    let initial_btc = ex.accounts().total_supply(&btc());
    let initial_usdt = ex.accounts().total_supply(&usdt());
    assert_eq!(initial_btc, dec("800"));
    assert_eq!(initial_usdt, dec("160000"));

    let mut active_orders: Vec<(ClientOrderId, Uuid)> = Vec::new();
    let mut seed = 0xCAFE_BABE_1234_5678u64;
    let mut next_u64 = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        seed
    };

    for step in 1u128..=1000 {
        clock.set(1_000 + step as u64);
        let roll = (next_u64() >> 16) % 100;

        if roll < 30 && !active_orders.is_empty() {
            let idx = ((next_u64() >> 16) as usize) % active_orders.len();
            let (order_id, owner) = active_orders.swap_remove(idx);
            ex.cancel_order(CancelOrderCmd {
                symbol: sym(),
                client_order_id: order_id,
                user_id: owner,
            });
        } else {
            let u = users[((next_u64() >> 16) as usize) % users.len()];
            let side = if (next_u64() >> 16) % 2 == 0 {
                OrderSide::Buy
            } else {
                OrderSide::Sell
            };
            let lots = ((next_u64() >> 16) % 10) + 1;
            let amt = Amount(lots as u128 * 100_000);
            let ticks = 190 + ((next_u64() >> 16) % 20) as i64; // 95.00 .. 104.50
            let price = Price(Decimal::new(ticks * 50, 2));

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
                    price,
                    tif,
                }
            };

            let out = ex.place_order(PlaceOrderCmd {
                symbol: sym(),
                client_order_id: cid(step),
                user_id: u,
                side,
                amount: amt,
                order_type,
            });

            for rep in &out.reports {
                if let ExecEvent::Placed { order_id, .. } = rep.event {
                    active_orders.push((order_id, rep.user_id));
                }
            }
        }

        // Strict conservation on every single step
        assert_eq!(ex.accounts().total_supply(&btc()), initial_btc);
        assert_eq!(ex.accounts().total_supply(&usdt()), initial_usdt);
        for &u in &users {
            for a in [btc(), usdt()] {
                if let Some(b) = ex.balance(u, &a) {
                    assert!(b.available >= Decimal::ZERO);
                    assert!(b.locked >= Decimal::ZERO);
                }
            }
        }
    }

    // Drain every remaining active order and verify zero locked balances
    for (order_id, owner) in active_orders {
        ex.cancel_order(CancelOrderCmd {
            symbol: sym(),
            client_order_id: order_id,
            user_id: owner,
        });
    }

    assert_eq!(ex.accounts().total_locked(&btc()), Decimal::ZERO);
    assert_eq!(ex.accounts().total_locked(&usdt()), Decimal::ZERO);
    assert_eq!(ex.accounts().total_supply(&btc()), initial_btc);
    assert_eq!(ex.accounts().total_supply(&usdt()), initial_usdt);
}
