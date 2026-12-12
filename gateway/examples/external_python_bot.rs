use std::process::Command;
use std::time::Duration;

use clock::SimClock;
use exchange::{Asset, FeeSchedule, MarketSpec, SpotExchange, Symbol};
use gateway::{
    BotAccountConfig, BotCommand, Gateway, ProcessBot, SyncBot, TickConfig, TickDecision,
    TickInput,
};
use match_engine::{
    Amount, ClientOrderId, OrderSide, OrderType, Price, SelfTradeAction, TimeInForce,
};
use rust_decimal::Decimal;
use uuid::Uuid;

const ONE_BTC: u128 = 1_000_000;
const MS: u64 = 1_000_000;

struct LiquidityMaker {
    symbol: Symbol,
    next_cid: u128,
    active_bid: Option<ClientOrderId>,
    active_ask: Option<ClientOrderId>,
}

impl LiquidityMaker {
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
        Uuid::from_u128(0xDD00 + id)
    }
}

impl SyncBot for LiquidityMaker {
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

fn main() {
    let symbol: Symbol = "BTC/USDT".into();
    let btc: Asset = "BTC".into();
    let usdt: Asset = "USDT".into();

    let clock = SimClock::new(0);
    let mut exchange = SpotExchange::with_default_fee(
        clock.clone(),
        FeeSchedule {
            maker_rate: Decimal::new(1, 4),
            taker_rate: Decimal::new(5, 4),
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
    let py_id = Uuid::from_u128(2);

    exchange.deposit(mm_id, btc.clone(), Decimal::new(20, 0));
    exchange.deposit(mm_id, usdt.clone(), Decimal::new(2_000_000, 0));
    exchange.deposit(py_id, btc.clone(), Decimal::new(5, 0));
    exchange.deposit(py_id, usdt.clone(), Decimal::new(500_000, 0));

    let init_btc = exchange.accounts().total_supply(&btc);
    let init_usdt = exchange.accounts().total_supply(&usdt);

    let mut gateway = Gateway::new(exchange, clock);

    gateway.register_sync_bot(
        BotAccountConfig::new(mm_id, 100_000, 100_000).with_subscriptions(vec![symbol.clone()]),
        LiquidityMaker::new(symbol.clone()),
    );

    let script_path = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/bots/simple_bot.py");
    let mut cmd = Command::new("python3");
    cmd.arg("-u").arg(script_path);
    let py_bot = ProcessBot::spawn(cmd).expect("failed to spawn python3 bot");

    gateway.register_bot(
        BotAccountConfig::new(py_id, 200_000, 200_000)
            .with_subscriptions(vec![symbol.clone()])
            .with_snapshot_assets(vec![btc.clone(), usdt.clone()]),
        py_bot,
    );

    let tick_cfg = TickConfig {
        tick_step_ns: MS,
        max_tick_wall_time: Some(Duration::from_millis(100)),
    };

    let mut py_not_ready = 0usize;
    let mut py_ready_orders = 0usize;
    for _ in 0..16 {
        for (id, decision) in gateway.step_tick(tick_cfg) {
            if id == py_id {
                match decision {
                    TickDecision::NotReady => py_not_ready += 1,
                    TickDecision::Ready(cmds) => py_ready_orders += cmds.len(),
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
    assert!(
        py_not_ready >= 2,
        "expected Python bot to emit NotReady during slow think ticks"
    );
    assert!(
        py_ready_orders >= 2,
        "expected Python bot to place at least 2 orders"
    );
    assert!(
        !ex.accounts().fee_vault(&btc).is_zero() || !ex.accounts().fee_vault(&usdt).is_zero(),
        "expected trades to settle and generate fees"
    );

    println!("=== External Python Bot Example ===");
    println!("python_bot: not_ready_ticks={py_not_ready}, submitted_orders={py_ready_orders}");
    println!(
        "journal_records={}, fee_vault_btc={}, fee_vault_usdt={}",
        ex.journal().len(),
        ex.accounts().fee_vault(&btc),
        ex.accounts().fee_vault(&usdt),
    );
}
