use std::time::Duration;

use clock::SimClock;
use exchange::{Asset, Exchange, FeeSchedule, MarketPayload, MarketSpec, SpotExchange, Symbol};
use gateway::{
    BotAccountConfig, BotCommand, BotEvent, Gateway, SyncBot, ThinkPolicy, TickConfig, TickInput,
};
use match_engine::{
    Amount, ClientOrderId, OrderSide, OrderType, Price, SelfTradeAction, TimeInForce,
};
use rust_decimal::Decimal;
use uuid::Uuid;

const ONE_BTC: u128 = 1_000_000;
const MS: u64 = 1_000_000;
const US: u64 = 1_000;

fn btc_price(cents: i64) -> Price {
    let snapped = (cents / 50) * 50;
    Price(Decimal::new(snapped, 2))
}

fn fair_price_cents(ts_ns: u64) -> i64 {
    let t_ms = (ts_ns / MS) as i64;
    let wave = ((t_ms % 40) - 20).abs() * 15;
    let step_jump = ((t_ms / 50) % 5) * 80;
    10_000_000 + wave + step_jump
}

#[derive(Clone, Copy)]
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }

    fn range(&mut self, upper: usize) -> usize {
        ((self.next_u64() >> 16) as usize) % upper
    }
}

struct MarketMakerBot {
    symbol: Symbol,
    every_n_ticks: u64,
    half_spread_cents: i64,
    quote_amount: Amount,
    next_cid: u128,
    cid_prefix: u128,
    active_bid: Option<ClientOrderId>,
    active_ask: Option<ClientOrderId>,
}

impl MarketMakerBot {
    fn new(
        symbol: Symbol,
        cid_prefix: u128,
        every_n_ticks: u64,
        half_spread_cents: i64,
        quote_amount: Amount,
    ) -> Self {
        Self {
            symbol,
            every_n_ticks,
            half_spread_cents,
            quote_amount,
            next_cid: 1,
            cid_prefix,
            active_bid: None,
            active_ask: None,
        }
    }

    fn alloc_cid(&mut self) -> ClientOrderId {
        let id = self.next_cid;
        self.next_cid += 1;
        Uuid::from_u128(self.cid_prefix + id)
    }
}

impl SyncBot for MarketMakerBot {
    fn on_tick(&mut self, input: &TickInput) -> Vec<BotCommand> {
        if input.tick % self.every_n_ticks != 0 {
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

        let fair = fair_price_cents(input.ts_ns);
        let bid_px = btc_price(fair - self.half_spread_cents);
        let ask_px = btc_price(fair + self.half_spread_cents);

        let bid_cid = self.alloc_cid();
        let ask_cid = self.alloc_cid();
        self.active_bid = Some(bid_cid);
        self.active_ask = Some(ask_cid);

        cmds.push(BotCommand::PlaceOrder {
            symbol: self.symbol.clone(),
            client_order_id: bid_cid,
            side: OrderSide::Buy,
            amount: self.quote_amount,
            order_type: OrderType::Limit {
                post_only: true,
                price: bid_px,
                tif: TimeInForce::GTC,
            },
        });
        cmds.push(BotCommand::PlaceOrder {
            symbol: self.symbol.clone(),
            client_order_id: ask_cid,
            side: OrderSide::Sell,
            amount: self.quote_amount,
            order_type: OrderType::Limit {
                post_only: true,
                price: ask_px,
                tif: TimeInForce::GTC,
            },
        });

        cmds
    }
}

struct ArbitrageBot {
    symbol: Symbol,
    cid_prefix: u128,
    next_cid: u128,
    trade_amount: Amount,
}

impl ArbitrageBot {
    fn new(symbol: Symbol, cid_prefix: u128, trade_amount: Amount) -> Self {
        Self {
            symbol,
            cid_prefix,
            next_cid: 1,
            trade_amount,
        }
    }

    fn alloc_cid(&mut self) -> ClientOrderId {
        let id = self.next_cid;
        self.next_cid += 1;
        Uuid::from_u128(self.cid_prefix + id)
    }
}

impl SyncBot for ArbitrageBot {
    fn on_tick(&mut self, input: &TickInput) -> Vec<BotCommand> {
        let Some(bbo) = input
            .snapshot
            .as_ref()
            .and_then(|s| s.bbo.get(&self.symbol))
        else {
            return Vec::new();
        };

        let fair = btc_price(fair_price_cents(input.ts_ns));
        let mut cmds = Vec::new();

        if let Some(ask) = bbo.ask
            && ask.price < fair
        {
            cmds.push(BotCommand::PlaceOrder {
                symbol: self.symbol.clone(),
                client_order_id: self.alloc_cid(),
                side: OrderSide::Buy,
                amount: self.trade_amount,
                order_type: OrderType::Limit {
                    post_only: false,
                    price: ask.price,
                    tif: TimeInForce::IOC,
                },
            });
        }

        if let Some(bid) = bbo.bid
            && bid.price > fair
        {
            cmds.push(BotCommand::PlaceOrder {
                symbol: self.symbol.clone(),
                client_order_id: self.alloc_cid(),
                side: OrderSide::Sell,
                amount: self.trade_amount,
                order_type: OrderType::Limit {
                    post_only: false,
                    price: bid.price,
                    tif: TimeInForce::IOC,
                },
            });
        }

        cmds
    }
}

struct NoiseTakerBot {
    symbol: Symbol,
    every_n_ticks: u64,
    cid_prefix: u128,
    next_cid: u128,
    rng: Rng,
}

impl NoiseTakerBot {
    fn new(symbol: Symbol, cid_prefix: u128, every_n_ticks: u64, seed: u64) -> Self {
        Self {
            symbol,
            every_n_ticks,
            cid_prefix,
            next_cid: 1,
            rng: Rng(seed),
        }
    }

    fn alloc_cid(&mut self) -> ClientOrderId {
        let id = self.next_cid;
        self.next_cid += 1;
        Uuid::from_u128(self.cid_prefix + id)
    }
}

impl SyncBot for NoiseTakerBot {
    fn on_tick(&mut self, input: &TickInput) -> Vec<BotCommand> {
        if input.tick == 0 || input.tick % self.every_n_ticks != 0 {
            return Vec::new();
        }
        let side = if self.rng.range(2) == 0 {
            OrderSide::Buy
        } else {
            OrderSide::Sell
        };
        let qty_units = (1 + self.rng.range(4)) as u128 * 100_000;
        let cid = self.alloc_cid();

        let order_type = if self.rng.range(3) == 0 {
            OrderType::Market
        } else {
            let fair = fair_price_cents(input.ts_ns);
            let offset = (self.rng.range(5) as i64) * 50;
            let px = match side {
                OrderSide::Buy => btc_price(fair + offset),
                OrderSide::Sell => btc_price(fair - offset),
            };
            OrderType::Limit {
                post_only: false,
                price: px,
                tif: TimeInForce::IOC,
            }
        };

        vec![BotCommand::PlaceOrder {
            symbol: self.symbol.clone(),
            client_order_id: cid,
            side,
            amount: Amount(qty_units),
            order_type,
        }]
    }
}

fn main() {
    let symbol = Symbol::from("BTC/USDT");
    let btc = Asset::from("BTC");
    let usdt = Asset::from("USDT");

    let clock = SimClock::new(0);
    let mut exchange = SpotExchange::with_default_fee(
        clock.clone(),
        FeeSchedule {
            maker_rate: Decimal::new(1, 4),
            taker_rate: Decimal::new(5, 4),
        },
    );

    let mut spec = MarketSpec::new(symbol.clone(), btc.clone(), usdt.clone());
    spec.price_scale = 2;
    spec.amount_scale = 6;
    spec.tick_size = Some(Price(Decimal::new(50, 2)));
    spec.lot_size = 1_000;
    spec.self_trade_action = SelfTradeAction::Skip;
    exchange.add_spot_market(spec).unwrap();

    let fast_mm_id = Uuid::from_u128(1);
    let slow_mm_id = Uuid::from_u128(2);
    let arb_id = Uuid::from_u128(3);
    let noise_id = Uuid::from_u128(4);

    for uid in [fast_mm_id, slow_mm_id, arb_id, noise_id] {
        exchange.deposit(uid, btc.clone(), Decimal::new(20, 0));
        exchange.deposit(uid, usdt.clone(), Decimal::new(2_500_000, 0));
    }

    let initial_btc = exchange.accounts().total_supply(&btc);
    let initial_usdt = exchange.accounts().total_supply(&usdt);

    let mut gateway = Gateway::new(exchange, clock.clone());

    gateway.register_sync_bot(
        BotAccountConfig::new(fast_mm_id, 150 * US, 150 * US)
            .with_think_policy(ThinkPolicy::Blocking),
        MarketMakerBot::new(symbol.clone(), 0x1000_0000, 2, 100, Amount(ONE_BTC / 2)),
    );
    gateway.register_sync_bot(
        BotAccountConfig::new(slow_mm_id, 3 * MS, 3 * MS),
        MarketMakerBot::new(symbol.clone(), 0x2000_0000, 10, 150, Amount(ONE_BTC)),
    );
    gateway.register_sync_bot(
        BotAccountConfig::new(arb_id, 80 * US, 80 * US)
            .with_subscriptions(vec![symbol.clone()])
            .with_snapshot(true),
        ArbitrageBot::new(symbol.clone(), 0x3000_0000, Amount(ONE_BTC / 4)),
    );
    gateway.register_sync_bot(
        BotAccountConfig::new(noise_id, 500 * US, 500 * US),
        NoiseTakerBot::new(symbol.clone(), 0x4000_0000, 3, 20261211),
    );

    let _ = BotEvent::Market;
    gateway.run_ticks(
        500,
        TickConfig {
            tick_step_ns: 1 * MS,
            max_tick_wall_time: Some(Duration::from_millis(50)),
        },
    );

    let ex = gateway.exchange();
    let final_btc = ex.accounts().total_supply(&btc);
    let final_usdt = ex.accounts().total_supply(&usdt);
    assert_eq!(initial_btc, final_btc, "BTC conservation violated!");
    assert_eq!(initial_usdt, final_usdt, "USDT conservation violated!");

    let trades_count = ex
        .journal()
        .records()
        .iter()
        .flat_map(|r| &r.market_events)
        .filter(|m| matches!(m.payload, MarketPayload::Trade(_)))
        .count();

    println!("=== Exchange Tick Simulation Summary ===");
    println!("Ticks           : {}", gateway.current_tick());
    println!("Sim time        : {} ms", clock.now_ns() / MS);
    println!("Journal entries : {}", ex.journal().len());
    println!("Trades executed : {trades_count}");
    println!("BBO             : {:?}", ex.bbo(&symbol));
    println!(
        "Fee vault       : BTC={}, USDT={}",
        ex.accounts().fee_vault(&btc),
        ex.accounts().fee_vault(&usdt)
    );
    println!("Conservation    : BTC={final_btc} (OK), USDT={final_usdt} (OK)");
}
