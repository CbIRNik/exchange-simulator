use clock::SimClock;
use exchange::{
    AmendOrderCmd, Asset, Balance, CancelAllCmd, CancelOrderCmd, Exchange, ExchangeAnalytics,
    ExchangeRejectReason, ExecEvent, FeeSchedule, MarketSpec, OrderRole, OrderStatus,
    PlaceOrderCmd, SpotExchange, Symbol,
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
    let val = (s.parse::<Decimal>().unwrap() * Decimal::from(100))
        .round()
        .mantissa();
    Price(u128::try_from(val).unwrap())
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
    spec.lot_size = Some(Amount(100_000)); // 0.1 BTC step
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
            reason: ExchangeRejectReason::Engine(match_engine::RejectReason::InvalidLotSize),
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
            let ticks = 190 + ((next_u64() >> 16) % 20) as u128; // 95.00 .. 104.50
            let price = Price(ticks * 50);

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

#[test]
fn live_limits_rotate_journal_and_oms_and_accounts_compute_valuation() {
    let clock = SimClock::new(0);
    let mut ex = SpotExchange::with_default_fee(
        clock,
        FeeSchedule {
            maker_rate: Decimal::ZERO,
            taker_rate: Decimal::ZERO,
        },
    )
    .with_max_journal_records(3)
    .with_max_closed_orders(2);

    let mut spec = MarketSpec::new(sym(), btc(), usdt());
    spec.price_scale = 2;
    spec.amount_scale = 6;
    spec.lot_size = Some(Amount(100_000));
    ex.add_spot_market(spec).unwrap();

    ex.deposit(user(1), usdt(), dec("10000"));
    ex.deposit(user(2), btc(), dec("10"));

    // Place 4 maker sell orders -> then match 3 of them via IOC buys so 3 orders close.
    for i in 1..=4u128 {
        ex.place_order(PlaceOrderCmd {
            symbol: sym(),
            client_order_id: cid(i),
            user_id: user(2),
            side: OrderSide::Sell,
            amount: Amount(UNIT),
            order_type: OrderType::Limit {
                post_only: false,
                price: px("100.00"),
                tif: TimeInForce::GTC,
            },
        });
    }
    assert_eq!(ex.open_orders(user(2), Some(&sym())).len(), 4);

    for i in 10..=12u128 {
        ex.place_order(PlaceOrderCmd {
            symbol: sym(),
            client_order_id: cid(i),
            user_id: user(1),
            side: OrderSide::Buy,
            amount: Amount(UNIT),
            order_type: OrderType::Limit {
                post_only: false,
                price: px("100.00"),
                tif: TimeInForce::IOC,
            },
        });
    }

    // Only 1 active order remains for user(2), and closed history in OMS is capped at 2.
    let open = ex.open_orders(user(2), None);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].client_order_id, cid(4));
    assert_eq!(ex.oms().active_count(), 1);
    assert_eq!(ex.oms().closed_count(), 2);

    // Journal ring buffer kept only last 3 records while total_emitted == 7.
    assert_eq!(ex.journal().len(), 3);
    assert_eq!(ex.journal().total_emitted(), 7);
    let since: Vec<_> = ex.journal().records_since(Some(4)).collect();
    assert_eq!(since.len(), 2);
    assert_eq!(since[0].seq, 5);
    assert_eq!(since[1].seq, 6);

    // Accounts valuation & user list
    assert_eq!(ex.accounts().users(), vec![user(1), user(2)]);
    let val1 = ex.user_valuation(user(1), &usdt());
    assert_eq!(val1.deposited_value, dec("10000"));
    assert_eq!(val1.equity, dec("10000")); // 7000 USDT + 3 BTC * 100.00? Wait: 3*100 = 300 -> 9700 + 300 = 10000
    assert_eq!(val1.pnl, Decimal::ZERO);
}

#[test]
fn amend_order_adjusts_reservations_and_reject_restores_balance() {
    let (mut ex, _) = setup_exchange(FeeSchedule {
        maker_rate: Decimal::ZERO,
        taker_rate: Decimal::ZERO,
    });
    ex.deposit(user(1), usdt(), dec("1000"));
    ex.deposit(user(2), btc(), dec("10"));

    let init_usdt = ex.accounts().total_supply(&usdt());
    let init_btc = ex.accounts().total_supply(&btc());

    // Maker sell at 105.00
    ex.place_order(PlaceOrderCmd {
        symbol: sym(),
        client_order_id: cid(1),
        user_id: user(2),
        side: OrderSide::Sell,
        amount: Amount(2 * UNIT),
        order_type: OrderType::Limit {
            post_only: false,
            price: px("105.00"),
            tif: TimeInForce::GTC,
        },
    });

    // User 1 places buy 2 @ 100.00 -> locks 200 USDT
    ex.place_order(PlaceOrderCmd {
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
    assert_eq!(
        ex.balance(user(1), &usdt()),
        Some(Balance {
            available: dec("800"),
            locked: dec("200")
        })
    );

    // 1) Reduce amount to 1 @ 100.00 -> refunds 100 USDT
    let red = ex.amend_order(AmendOrderCmd {
        symbol: sym(),
        client_order_id: cid(2),
        user_id: user(1),
        new_amount: Some(Amount(UNIT)),
        new_price: None,
        post_only: false,
    });
    assert!(matches!(
        red.reports.as_slice(),
        [rep] if matches!(rep.event, ExecEvent::Amended { amount, .. } if amount == Amount(UNIT))
    ));
    assert_eq!(
        ex.balance(user(1), &usdt()),
        Some(Balance {
            available: dec("900"),
            locked: dec("100")
        })
    );

    // 2) Failed amend (post_only violation @ 105.00) must restore reservation to 100 USDT locked
    let bad = ex.amend_order(AmendOrderCmd {
        symbol: sym(),
        client_order_id: cid(2),
        user_id: user(1),
        new_amount: Some(Amount(2 * UNIT)),
        new_price: Some(px("105.00")),
        post_only: true,
    });
    assert!(matches!(
        bad.reports.as_slice(),
        [rep] if matches!(rep.event, ExecEvent::Rejected { .. })
    ));
    assert_eq!(
        ex.balance(user(1), &usdt()),
        Some(Balance {
            available: dec("900"),
            locked: dec("100")
        })
    );
    assert_eq!(ex.oms().get(cid(2)).unwrap().remaining_amount, Amount(UNIT));

    // 3) Reprice to 105.00 with post_only=false -> crosses ask and settles completely
    let fill = ex.amend_order(AmendOrderCmd {
        symbol: sym(),
        client_order_id: cid(2),
        user_id: user(1),
        new_amount: None,
        new_price: Some(px("105.00")),
        post_only: false,
    });
    assert!(fill.reports.iter().any(|r| matches!(r.event, ExecEvent::Trade { .. })));
    assert_eq!(ex.oms().get(cid(2)).unwrap().status, OrderStatus::Filled);
    assert_eq!(
        ex.balance(user(1), &usdt()),
        Some(Balance {
            available: dec("895"),
            locked: Decimal::ZERO
        })
    );
    assert_eq!(
        ex.balance(user(1), &btc()),
        Some(Balance {
            available: dec("1"),
            locked: Decimal::ZERO
        })
    );
    assert_eq!(ex.accounts().total_supply(&usdt()), init_usdt);
    assert_eq!(ex.accounts().total_supply(&btc()), init_btc);
}

#[test]
fn cancel_all_cancels_only_target_user_and_symbol_and_unlocks_funds() {
    let clock = SimClock::new(0);
    let mut ex = SpotExchange::new(clock);
    for (s, base, quote) in [(sym(), btc(), usdt()), (Symbol::from("ETH/USDT"), Asset::from("ETH"), usdt())] {
        let mut spec = MarketSpec::new(s, base, quote);
        spec.price_scale = 2;
        spec.amount_scale = 6;
        ex.add_spot_market(spec).unwrap();
    }

    ex.deposit(user(1), usdt(), dec("10000"));
    ex.deposit(user(2), usdt(), dec("10000"));

    ex.place_order(PlaceOrderCmd {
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
    ex.place_order(PlaceOrderCmd {
        symbol: Symbol::from("ETH/USDT"),
        client_order_id: cid(2),
        user_id: user(1),
        side: OrderSide::Buy,
        amount: Amount(UNIT),
        order_type: OrderType::Limit {
            post_only: false,
            price: px("50.00"),
            tif: TimeInForce::GTC,
        },
    });
    ex.place_order(PlaceOrderCmd {
        symbol: sym(),
        client_order_id: cid(3),
        user_id: user(2),
        side: OrderSide::Buy,
        amount: Amount(UNIT),
        order_type: OrderType::Limit {
            post_only: false,
            price: px("100.00"),
            tif: TimeInForce::GTC,
        },
    });

    // CancelAll only BTC/USDT for user(1) -> ETH/USDT order and user(2) stay open
    let out1 = ex.cancel_all(CancelAllCmd {
        user_id: user(1),
        symbol: Some(sym()),
    });
    assert_eq!(out1.reports.len(), 1);
    assert_eq!(ex.open_orders(user(1), None).len(), 1);
    assert_eq!(ex.open_orders(user(2), None).len(), 1);
    assert_eq!(
        ex.balance(user(1), &usdt()),
        Some(Balance {
            available: dec("9950"),
            locked: dec("50")
        })
    );

    // CancelAll across all symbols for user(1)
    let out2 = ex.cancel_all(CancelAllCmd {
        user_id: user(1),
        symbol: None,
    });
    assert_eq!(out2.reports.len(), 1);
    assert!(ex.open_orders(user(1), None).is_empty());
    assert_eq!(
        ex.balance(user(1), &usdt()),
        Some(Balance {
            available: dec("10000"),
            locked: Decimal::ZERO
        })
    );
    assert_eq!(ex.open_orders(user(2), None).len(), 1);
}

#[test]
fn analytics_aggregates_ohlcv_candles_spread_and_bot_metrics() {
    let (mut ex, clock) = setup_exchange(FeeSchedule {
        maker_rate: Decimal::new(1, 3), // 0.1%
        taker_rate: Decimal::new(2, 3), // 0.2%
    });
    ex.deposit(user(1), usdt(), dec("10000"));
    ex.deposit(user(2), btc(), dec("10"));

    // Resting bid & ask for spread + two asks at different prices for OHLCV
    ex.place_order(PlaceOrderCmd {
        symbol: sym(),
        client_order_id: cid(1),
        user_id: user(1),
        side: OrderSide::Buy,
        amount: Amount(UNIT),
        order_type: OrderType::Limit {
            post_only: false,
            price: px("99.00"),
            tif: TimeInForce::GTC,
        },
    });
    ex.place_order(PlaceOrderCmd {
        symbol: sym(),
        client_order_id: cid(2),
        user_id: user(2),
        side: OrderSide::Sell,
        amount: Amount(UNIT),
        order_type: OrderType::Limit {
            post_only: false,
            price: px("100.00"),
            tif: TimeInForce::GTC,
        },
    });
    ex.place_order(PlaceOrderCmd {
        symbol: sym(),
        client_order_id: cid(3),
        user_id: user(2),
        side: OrderSide::Sell,
        amount: Amount(UNIT),
        order_type: OrderType::Limit {
            post_only: false,
            price: px("105.00"),
            tif: TimeInForce::GTC,
        },
    });

    // Window 0 [1000..2000): 2 trades at 100.00 and 105.00
    clock.set(1_200);
    ex.place_order(PlaceOrderCmd {
        symbol: sym(),
        client_order_id: cid(4),
        user_id: user(1),
        side: OrderSide::Buy,
        amount: Amount(2 * UNIT),
        order_type: OrderType::Market,
    });

    // Window 1 [2000..3000): trade at 99.00
    clock.set(2_500);
    ex.place_order(PlaceOrderCmd {
        symbol: sym(),
        client_order_id: cid(5),
        user_id: user(2),
        side: OrderSide::Sell,
        amount: Amount(UNIT / 2),
        order_type: OrderType::Market,
    });

    let mut analytics = ExchangeAnalytics::new(1_000, 10);
    ex.sync_analytics(&mut analytics);

    let candles = analytics.candles(&sym()).unwrap();
    assert_eq!(candles.len(), 2);
    assert_eq!(candles[0].open, dec("100"));
    assert_eq!(candles[0].high, dec("105"));
    assert_eq!(candles[0].low, dec("100"));
    assert_eq!(candles[0].close, dec("105"));
    assert_eq!(candles[0].volume_base, dec("2"));
    assert_eq!(candles[0].volume_quote, dec("205"));
    assert_eq!(candles[0].trade_count, 2);

    assert_eq!(candles[1].open, dec("99"));
    assert_eq!(candles[1].close, dec("99"));
    assert_eq!(candles[1].volume_base, dec("0.5"));

    let stats = analytics.market_stats(&sym()).unwrap();
    assert_eq!(stats.last_price, Some(dec("99")));
    assert_eq!(stats.trade_count, 3);
    assert_eq!(stats.total_volume_base, dec("2.5"));
    assert_eq!(stats.best_bid, Some(dec("99")));
    assert_eq!(stats.best_ask, None);

    let m1 = analytics.bot_metrics(user(1)).unwrap();
    assert_eq!(m1.taker_trades, 2);
    assert_eq!(m1.maker_trades, 1);
    assert_eq!(m1.taker_volume_base, dec("2"));
    assert_eq!(m1.maker_volume_base, dec("0.5"));
    assert!(!m1.fees_paid.is_empty());
}
