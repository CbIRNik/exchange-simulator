# Руководство: написание торговых ботов на Rust и подключение библиотеки по Git

Документация описывает, как подключить симулятор биржи как библиотеку в сторонний Rust-проект через Cargo (`git`-зависимость) и реализовать собственных торговых ботов на базе крейта `gateway`.

---

## 1. Подключение проекта в `Cargo.toml` (по Git)

Репозиторий представляет собой Cargo workspace с четырьмя основными библиотечными крейтами:

| Крейт | Назначение |
| --- | --- |
| `gateway` | Симуляция сетевых задержек (`tx`/`rx`), синхронизация тиков, интерфейсы ботов (`SyncBot`, `Bot`, `ThreadedBot`, `ProcessBot`) |
| `exchange` | Биржа `SpotExchange`, аккаунты и балансы (`Accounts`), комиссии (`FeeSchedule`), `Oms`, `Journal`, спецификации рынков (`MarketSpec`) |
| `clock` | Виртуальные детерминированные часы `SimClock` и реальные `SystemClock` |
| `match-engine` | Типы ордеров и стакана (`Amount`, `Price`, `OrderSide`, `OrderType`, `TimeInForce`, `Bbo`, `SelfTradeAction`) |

Внешний проект (например, `my-trading-bots`) подключает нужные пакеты из одного Git-репозитория — Cargo автоматически найдёт пакет с соответствующим именем внутри workspace.

### `Cargo.toml` вашего проекта

```toml
[package]
name = "my-trading-bots"
version = "0.1.0"
edition = "2024"

[dependencies]
gateway = { git = "https://github.com/CbIRNik/exchange-simulator.git" }
exchange = { git = "https://github.com/CbIRNik/exchange-simulator.git" }
clock = { git = "https://github.com/CbIRNik/exchange-simulator.git" }
match-engine = { git = "https://github.com/CbIRNik/match-engine.git" }

rust_decimal = "1.43.0"
uuid = { version = "1.29.3", features = ["v4"] }
```

### Варианты фиксации версии Git

Для воспроизводимости сборок используйте `branch`, `tag` или `rev`:

```toml
# По ветке
gateway = { git = "https://github.com/CbIRNik/exchange-simulator.git", branch = "main" }

# По конкретному коммиту (рекомендуется для продакшена/исследований)
gateway = { git = "https://github.com/CbIRNik/exchange-simulator.git", rev = "<commit-sha>" }

# По SSH (если репозиторий приватный и настроен SSH-ключ)
gateway = { git = "ssh://git@github.com/CbIRNik/exchange-simulator.git" }
```

### Важные замечания по зависимостям

- **Edition 2024**: убедитесь, что установлен актуальный Rust toolchain (`rustc` с поддержкой `edition = "2024"`).
- **Отдельный репозиторий `match-engine`**: движок сведения ордеров подключается из собственного Git-репозитория (`https://github.com/CbIRNik/match-engine.git`).
- **Локальное тестирование правок до `git push`**:

```toml
[patch."https://github.com/CbIRNik/exchange-simulator.git"]
gateway = { path = "../exchange-simulator/gateway" }
exchange = { path = "../exchange-simulator/exchange" }
clock = { path = "../exchange-simulator/crates/clock" }

[patch."https://github.com/CbIRNik/match-engine.git"]
match-engine = { path = "../match-engine" }
```

---

## 2. Как устроена симуляция

Цепочка компонентов:

```text
Bot (SyncBot / ThreadedBot / impl Bot)
  ▲  TickInput  (events + optional snapshot)
  ▼  BotCommand (PlaceOrder / CancelOrder)
Gateway<SpotExchange, SimClock>
  ▲  сетевые задержки tx_latency_ns / rx_latency_ns, тиковый барьер
  ▼
SpotExchange<SimClock, MatchEngine>
     OMS (идемпотентность, лоты) -> Accounts (резервы, комиссии) -> MatchEngine -> Journal
```

На каждом тике (`Gateway::step_tick`):
1. `SimClock` переводится на время тика (`ts_ns`), и исполняются все отложенные команды/события с временем доставки `<= ts_ns`.
2. **Fan-out (неблокирующий ввод)**: каждому боту через `push_tick(&input)` передаются все доставленные к этому моменту события (`ExecutionReport` и `MarketEvent`) и, если включено, снимок (`Bbo` и `Balance`).
3. **Fan-in (сбор решений)**: у каждого бота вызывается `poll_decision(deadline)` с учётом `TickConfig::max_tick_wall_time` и `ThinkPolicy` этого бота.
4. Команды ботов со статусом `TickDecision::Ready(cmds)` планируются в очередь с задержкой `tx_latency_ns`. Боты, вернувшие `TickDecision::NotReady`, пропускают отправку заявок на текущем тике, **не блокируя тик и продолжая получать свежие рыночные данные на следующем тике**.

---

## 3. Единицы измерения: `Price`, `Amount` и `MarketSpec`

Перед отправкой ордеров важно учитывать масштабы инструмента из `MarketSpec`:

- **`Price(u128)`**: цена задаётся в **целых минимальных единицах (тиках)** (`10^price_scale`).
  - Например, при `price_scale = 2`: `100_000.00` = `Price(10_000_000)`, `0.50` = `Price(50)`.
  - Цена должна быть `> 0`, не больше `Price::MAX_ORDER` (`u64::MAX`), и кратна `tick_size` (если задан), иначе движок отклонит ордер (`InvalidPrice` или `InvalidTickSize`).
- **`Amount(u128)`**: объём базового актива задаётся в **целых минимальных единицах (лотах)** (`10^amount_scale`).
  - Например, при `amount_scale = 6`:
    - `1.0 BTC` = `Amount(1_000_000)`
    - `0.25 BTC` = `Amount(250_000)`
  - Объём должен быть `> 0`, не больше `Amount::MAX_ORDER` (`u64::MAX`), и кратен `lot_size` (если задан), иначе движок вернёт `InvalidAmount` или `InvalidLotSize`.
- **`client_order_id: Uuid`**: уникальный идентификатор ордера на стороне клиента. Повторный `ClientOrderId` приведёт к отклонению `DuplicateClientOrderId`.

---

## 4. Способы реализовать бота на Rust

### Вариант A: `SyncBot` (для быстрых стратегий)

Подходит, если логика решения укладывается в рамки тика и не требует многопоточности. Реализуйте трейт `gateway::SyncBot`:

```rust
use gateway::{BotCommand, SyncBot, TickInput};

struct MyStrategy;

impl SyncBot for MyStrategy {
    fn on_tick(&mut self, input: &TickInput) -> Vec<BotCommand> {
        // Анализируем input.events и input.snapshot, возвращаем команды
        Vec::new()
    }
}
```

Регистрация в `Gateway`:

```rust
gateway.register_sync_bot(config, MyStrategy);
```

### Вариант B: `ThreadedBot` (тяжёлые расчёты и `NotReady` по бюджету времени)

Если стратегия может думать дольше одного тика (например, оптимизация, нейросеть, пересчёт матрицы), оберните `SyncBot` в `ThreadedBot::spawn` и задайте `ThinkPolicy::Budget(Duration)`:

```rust
use std::time::Duration;
use gateway::{BotAccountConfig, ThinkPolicy, ThreadedBot};

let cfg = BotAccountConfig::new(bot_id, 200_000, 200_000)
    .with_subscriptions(vec![symbol.clone()])
    .with_think_policy(ThinkPolicy::Budget(Duration::from_millis(2)));

gateway.register_bot(cfg, ThreadedBot::spawn(HeavyBot::new()));
```

- `ThreadedBot` выполняет `on_tick` в отдельном потоке и читает `TickInput` из канала без блокировки основного потока симуляции.
- Если бот не успел ответить за `min(budget, max_tick_wall_time)`, `Gateway` зафиксирует `TickDecision::NotReady` и пойдёт дальше. Готовые команды попадут на один из следующих тиков, при этом все промежуточные тики будут доставлены боту.

### Вариант C: Прямая реализация трейта `Bot` (полный контроль над Split I/O)

Если нужно явно управлять очередью входящих тиков и самостоятельно возвращать `TickDecision::NotReady` (например, пропуская ровно N тиков на «обдумывание» без `sleep`), реализуйте трейт `gateway::Bot`:

```rust
use std::time::Instant;
use gateway::{Bot, BotCommand, TickDecision, TickInput};

struct MultiTickBot {
    pending_until_tick: Option<u64>,
    current_tick: u64,
}

impl Bot for MultiTickBot {
    fn push_tick(&mut self, input: &TickInput) {
        // Всегда получаем свежий тик и маркет-данные, даже если прошлое решение ещё не готово
        self.current_tick = input.tick;
        if input.tick == 2 && self.pending_until_tick.is_none() {
            self.pending_until_tick = Some(4);
        }
    }

    fn poll_decision(&mut self, _deadline: Option<Instant>) -> TickDecision {
        if let Some(target) = self.pending_until_tick {
            if self.current_tick < target {
                return TickDecision::NotReady;
            }
            self.pending_until_tick = None;
            return TickDecision::Ready(vec![/* BotCommand::PlaceOrder { ... } */]);
        }
        TickDecision::Ready(Vec::new())
    }
}
```

Регистрация: `gateway.register_bot(config, MultiTickBot { ... })`.

---

## 5. Входные данные (`TickInput`) и команды (`BotCommand`)

### Что приходит боту в `TickInput`

```rust
pub struct TickInput {
    pub tick: u64,                     // номер тика (0, 1, 2, ...)
    pub ts_ns: u64,                    // виртуальное время тика в наносекундах
    pub tick_step_ns: u64,             // шаг тика в наносекундах
    pub events: Vec<BotEvent>,         // события, дошедшие с учётом rx_latency_ns
    pub snapshot: Option<BotSnapshot>, // срез BBO и балансов, если включён в BotAccountConfig
}
```

Обработка событий:

```rust
use exchange::{ExecEvent, MarketPayload};
use gateway::BotEvent;

for ev in &input.events {
    match ev {
        BotEvent::Market(m) => match &m.payload {
            MarketPayload::Bbo(bbo) => {
                // bbo.bid / bbo.ask -> Option<PriceLevel { price, amount }>
            }
            MarketPayload::Trade(trade) => {
                // trade.price, trade.amount, trade.aggressor_side
            }
        },
        BotEvent::Execution(rep) => match &rep.event {
            ExecEvent::Placed { order_id, side, amount, price } => {}
            ExecEvent::Amended { order_id, side, amount, price } => {}
            ExecEvent::Trade { trade_id, order_id, role, side, price, amount, fee, fee_asset } => {}
            ExecEvent::Cancelled { order_id, remaining_amount, reason } => {}
            ExecEvent::Rejected { order_id, reason } => {}
        },
    }
}
```

Доступ к снапшоту (если в `BotAccountConfig` включены нужные опции):

```rust
if let Some(snap) = &input.snapshot {
    let bbo = snap.bbo.get(&symbol);              // Option<&Bbo>
    let usdt_bal = snap.balances.get(&usdt);      // Option<&Balance { available, locked }>
    let depth = snap.depth.get(&symbol);          // Option<&OrderBookSnapshot> (при with_snapshot_depth)
    let open = &snap.open_orders;                 // &[TrackedOrder] (при with_snapshot_open_orders(true))
}
```

### Какие команды можно отправлять (`BotCommand`)

- **Лимитный ордер**:
```rust
BotCommand::PlaceOrder {
    symbol: symbol.clone(),
    client_order_id: Uuid::new_v4(),
    side: OrderSide::Buy,
    amount: Amount(500_000), // 0.5 BTC при amount_scale = 6
    order_type: OrderType::Limit {
        post_only: true,
        price: Price(10_000_000), // 100_000.00 при price_scale = 2
        tif: TimeInForce::GTC, // GTC | IOC | FOK
    },
}
```

- **Рыночный ордер**:
```rust
BotCommand::PlaceOrder {
    symbol: symbol.clone(),
    client_order_id: Uuid::new_v4(),
    side: OrderSide::Sell,
    amount: Amount(250_000),
    order_type: OrderType::Market,
}
```

- **Отмена ордера / отмена всех ордеров**:
```rust
BotCommand::CancelOrder {
    symbol: symbol.clone(),
    client_order_id: active_order_id,
}

BotCommand::CancelAll {
    symbol: Some(symbol.clone()), // или None для отмены по всем рынкам
}
```

- **Изменение ордера (`AmendOrder`)** *(уменьшение объёма по той же цене сохраняет FIFO-позицию)*:
```rust
BotCommand::AmendOrder {
    symbol: symbol.clone(),
    client_order_id: active_order_id,
    new_amount: Some(Amount(250_000)),
    new_price: None,
    post_only: true,
}
```

---

## 6. Настройка аккаунта бота и параметров тика

```rust
use std::time::Duration;
use gateway::{BotAccountConfig, ThinkPolicy, TickConfig};

// Настройки аккаунта конкретного бота:
// - tx_latency_ns / rx_latency_ns: базовая сетевая задержка (в нс)
// - with_jitter_ns: детерминированный джиттер задержек (0..=jitter нс)
let account_cfg = BotAccountConfig::new(bot_user_id, 150_000, 150_000)
    .with_jitter_ns(50_000, 50_000)
    .with_subscriptions(vec![symbol.clone()])             // на какие пары получать MarketEvent
    .with_snapshot_assets(vec![btc.clone(), usdt.clone()]) // включает snapshot BBO + балансов
    .with_snapshot_depth(10)                              // добавляет L2-снимок стакана (топ-10 уровней)
    .with_snapshot_open_orders(true)                      // добавляет список активных ордеров бота
    .with_think_policy(ThinkPolicy::Blocking);            // или ThinkPolicy::Budget(Duration::from_millis(5))

// Глобальные параметры тика:
// - tick_step_ns: виртуальный шаг между тиками (1_000_000 нс = 1 мс)
// - max_tick_wall_time: жёсткий потолок реального времени на один тик
let tick_cfg = TickConfig {
    tick_step_ns: 1_000_000,
    max_tick_wall_time: Some(Duration::from_millis(50)),
};
```

Для длительных live-симуляций и аналитики в `SpotExchange` доступны:
- `with_max_journal_records(limit)` и `with_max_closed_orders(limit)` — ограничение истории в памяти;
- `journal().records_since(after_seq)` / `drain_records()` — инкрементальное чтение журнала;
- `user_valuation(user_id, &usdt)` — текущий Mark-to-Market equity и PnL;
- `ExchangeAnalytics::new(timeframe_ns, max_candles)` + `exchange.sync_analytics(&mut analytics)` — OHLCV-свечи, спред и метрики по каждому боту.

> Если требуется режим без симуляции задержек (например, для прямого подключения поверх реальной сети или unit-тестов), используйте `gateway.with_delays(false)` вместе с `gateway.submit(...)` и `gateway.poll_events(...)`.

---

## 7. Полный пример запуска (`src/main.rs`)

Готовый минимальный проект, который можно сразу скопировать в `src/main.rs` после настройки `Cargo.toml` из раздела 1:

```rust
use std::time::Duration;

use clock::SimClock;
use exchange::{Asset, Exchange, FeeSchedule, MarketSpec, SpotExchange, Symbol};
use gateway::{BotAccountConfig, BotCommand, Gateway, SyncBot, TickConfig, TickInput};
use match_engine::{
    Amount, ClientOrderId, OrderSide, OrderType, Price, SelfTradeAction, TimeInForce,
};
use rust_decimal::Decimal;
use uuid::Uuid;

const ONE_BTC: u128 = 1_000_000; // при amount_scale = 6
const MS: u64 = 1_000_000;

struct SimpleMarketMaker {
    symbol: Symbol,
    bid_id: Option<ClientOrderId>,
    ask_id: Option<ClientOrderId>,
}

impl SyncBot for SimpleMarketMaker {
    fn on_tick(&mut self, input: &TickInput) -> Vec<BotCommand> {
        if input.tick % 2 != 0 {
            return Vec::new();
        }

        let mut cmds = Vec::new();
        if let Some(id) = self.bid_id.take() {
            cmds.push(BotCommand::CancelOrder {
                symbol: self.symbol.clone(),
                client_order_id: id,
            });
        }
        if let Some(id) = self.ask_id.take() {
            cmds.push(BotCommand::CancelOrder {
                symbol: self.symbol.clone(),
                client_order_id: id,
            });
        }

        let new_bid = Uuid::new_v4();
        let new_ask = Uuid::new_v4();
        self.bid_id = Some(new_bid);
        self.ask_id = Some(new_ask);

        cmds.push(BotCommand::PlaceOrder {
            symbol: self.symbol.clone(),
            client_order_id: new_bid,
            side: OrderSide::Buy,
            amount: Amount(ONE_BTC),
            order_type: OrderType::Limit {
                post_only: true,
                price: Price(10_000_000), // 100_000.00 при price_scale = 2
                tif: TimeInForce::GTC,
            },
        });
        cmds.push(BotCommand::PlaceOrder {
            symbol: self.symbol.clone(),
            client_order_id: new_ask,
            side: OrderSide::Sell,
            amount: Amount(ONE_BTC),
            order_type: OrderType::Limit {
                post_only: true,
                price: Price(10_005_000), // 100_050.00 при price_scale = 2
                tif: TimeInForce::GTC,
            },
        });
        cmds
    }
}

struct PeriodicTaker {
    symbol: Symbol,
}

impl SyncBot for PeriodicTaker {
    fn on_tick(&mut self, input: &TickInput) -> Vec<BotCommand> {
        if input.tick < 4 || input.tick % 5 != 0 {
            return Vec::new();
        }
        let Some(snap) = &input.snapshot else {
            return Vec::new();
        };
        let Some(bbo) = snap.bbo.get(&self.symbol) else {
            return Vec::new();
        };
        let Some(best_ask) = bbo.ask else {
            return Vec::new();
        };

        vec![BotCommand::PlaceOrder {
            symbol: self.symbol.clone(),
            client_order_id: Uuid::new_v4(),
            side: OrderSide::Buy,
            amount: Amount(ONE_BTC / 4), // 0.25 BTC
            order_type: OrderType::Limit {
                post_only: false,
                price: best_ask.price,
                tif: TimeInForce::IOC,
            },
        }]
    }
}

fn main() {
    let symbol = Symbol::from("BTC/USDT");
    let btc = Asset::from("BTC");
    let usdt = Asset::from("USDT");

    // 1. Виртуальные часы и биржа
    let clock = SimClock::new(0);
    let mut exchange = SpotExchange::with_default_fee(
        clock.clone(),
        FeeSchedule {
            maker_rate: Decimal::new(1, 4), // 0.01% (1 bps)
            taker_rate: Decimal::new(5, 4), // 0.05% (5 bps)
        },
    );

    let mut spec = MarketSpec::new(symbol.clone(), btc.clone(), usdt.clone());
    spec.price_scale = 2;
    spec.amount_scale = 6;
    spec.tick_size = Some(Price(50)); // шаг цены 0.50 при price_scale = 2
    spec.lot_size = Some(Amount(1_000)); // шаг объёма 0.001 BTC при amount_scale = 6
    spec.self_trade_action = SelfTradeAction::Skip;
    exchange.add_spot_market(spec).expect("valid market spec");

    // 2. Пополнение балансов ботов
    let mm_id = Uuid::new_v4();
    let taker_id = Uuid::new_v4();
    exchange.deposit(mm_id, btc.clone(), Decimal::new(10, 0));
    exchange.deposit(mm_id, usdt.clone(), Decimal::new(1_000_000, 0));
    exchange.deposit(taker_id, btc.clone(), Decimal::new(2, 0));
    exchange.deposit(taker_id, usdt.clone(), Decimal::new(500_000, 0));

    let init_btc = exchange.accounts().total_supply(&btc);
    let init_usdt = exchange.accounts().total_supply(&usdt);

    // 3. Регистрация ботов в Gateway
    let mut gateway = Gateway::new(exchange, clock);

    gateway.register_sync_bot(
        BotAccountConfig::new(mm_id, 100_000, 100_000)
            .with_subscriptions(vec![symbol.clone()]),
        SimpleMarketMaker {
            symbol: symbol.clone(),
            bid_id: None,
            ask_id: None,
        },
    );

    gateway.register_sync_bot(
        BotAccountConfig::new(taker_id, 250_000, 250_000)
            .with_subscriptions(vec![symbol.clone()])
            .with_snapshot_assets(vec![btc.clone(), usdt.clone()]),
        PeriodicTaker {
            symbol: symbol.clone(),
        },
    );

    // 4. Запуск тиковой симуляции
    let tick_cfg = TickConfig {
        tick_step_ns: MS,
        max_tick_wall_time: Some(Duration::from_millis(50)),
    };
    gateway.run_ticks(50, tick_cfg);

    // Дожимаем отложенные в пути команды/события после последнего тика
    gateway.flush_until(gateway.exchange().clock().now_ns() + 10 * MS);

    // 5. Анализ результатов и проверка инварианта балансов
    let ex = gateway.exchange();
    assert_eq!(init_btc, ex.accounts().total_supply(&btc));
    assert_eq!(init_usdt, ex.accounts().total_supply(&usdt));

    println!("Journal records: {}", ex.journal().len());
    println!("Final BBO      : {:?}", ex.bbo(&symbol));
    println!(
        "Fee vault      : BTC={}, USDT={}",
        ex.accounts().fee_vault(&btc),
        ex.accounts().fee_vault(&usdt),
    );
}
```

---

## 8. Где смотреть дополнительные примеры в репозитории

- [bot/src/main.rs](../bot/src/main.rs) — полноценная симуляция с маркет-мейкерами (быстрым и медленным), арбитражником и noise-тейкером.
- [gateway/examples/rust_tick_bots.rs](../gateway/examples/rust_tick_bots.rs) — пример с `ThreadedBot` (`ThinkPolicy::Budget`) и прямой реализацией split I/O `Bot` (`NotReady`).
- [gateway/tests/gateway_sim.rs](../gateway/tests/gateway_sim.rs) — тесты детерминизма, гонки по задержкам (`latency_determines_race_winner_across_synchronized_ticks`) и обработки `NotReady`.
