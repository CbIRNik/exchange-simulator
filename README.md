# Exchange Simulator

Детерминированный симулятор спотовой биржи и торговых ботов на Rust: движок сведения ордеров (`match-engine`), учёт балансов/комиссий и OMS (`exchange`), симулятор сетевых задержек и тикового барьера (`gateway`), а также API для подключения ботов на Rust и внешних языках (через NDJSON).

> **Примечание по зависимостям:** `match-engine` использует внешнюю git-зависимость `arena-allocator` (см. корневой `Cargo.toml`). При сборке в закрытой сети проверьте настройки `.git/config` или переопределите источник через `[patch]` в Cargo.

---

## Структура workspace

| Модуль / крейт | Путь | Назначение |
| --- | --- | --- |
| `match-engine` | `crates/match-engine` | Стакан ордеров и матчинг: Price-Time FIFO, `Market` и `Limit` (`GTC`/`IOC`/`FOK`), `post_only`, `SelfTradeAction::Skip`, `tick_size` и `price_scale`, BBO, глубина стакана и публичные сделки |
| `clock` | `crates/clock` | Источник времени в наносекундах: детерминированный `SimClock` и системный `SystemClock` |
| `exchange` | `exchange` | Спотовая биржа `SpotExchange`: `Oms` (идемпотентность `ClientOrderId`, `lot_size`, проверка прав отмены), `Accounts` (резервирование средств, расчёт с улучшением цены, комиссии `FeeSchedule`), `Journal` |
| `gateway` | `gateway` | Очередь задержек (`tx_latency_ns` / `rx_latency_ns`), синхронизация тиков (`TickConfig`, `ThinkPolicy`), разделённый Input/Output (`Bot`, `SyncBot`, `ThreadedBot`, `ProcessBot`) и режим без задержек (`with_delays(false)`) |
| `bot` | `bot` | Пример многоагентной симуляции на `BTC/USDT` (быстрый и медленный маркет-мейкеры, арбитражник и noise-тейкер) |
| `backtest` | `.` (`src/main.rs`) | Прогон сценариев тестирования `match-engine` по истории ордеров и бенчмарк `benches/match_engine.rs` |

---

## Быстрый старт

### Запуск тестов всего workspace

```bash
cargo test --workspace
```

### Запуск симуляции ботов (`bot`)

```bash
cargo run -p bot
```

### Примеры API `gateway`

- **Rust-боты** (`SyncBot`, `ThreadedBot` с `ThinkPolicy::Budget`, прямой split I/O `Bot` с `NotReady`):
  ```bash
  cargo run -p gateway --example rust_tick_bots
  ```
- **Внешний Python-бот** (`ProcessBot` поверх NDJSON `stdin`/`stdout`, скрипт `gateway/examples/bots/simple_bot.py`):
  ```bash
  cargo run -p gateway --example external_python_bot
  ```

### Прогон тестовых ордеров и бенчмарк движка

```bash
cargo run -p backtest
cargo bench --bench match_engine
```

---

## Подключение как библиотеки (Cargo Git)

Чтобы писать ботов в отдельном Rust-проекте, добавьте нужные крейты в свой `Cargo.toml`:

```toml
[dependencies]
gateway = { git = "https://github.com/CbIRNik/exchange-simulator.git" }
exchange = { git = "https://github.com/CbIRNik/exchange-simulator.git" }
clock = { git = "https://github.com/CbIRNik/exchange-simulator.git" }
match-engine = { git = "https://github.com/CbIRNik/exchange-simulator.git" }
```

Подробное руководство с описанием `SyncBot`, `ThreadedBot`, `Bot` (`NotReady`), шкал `Price`/`Amount`, событий, команд и готовым `main.rs` см. в [docs/rust_bots_guide.md](docs/rust_bots_guide.md).

---

## Документация

- [docs/rust_bots_guide.md](docs/rust_bots_guide.md) — руководство по написанию торговых ботов на Rust и подключению проекта как библиотеки по Git.
- [docs/test_order_history.md](docs/test_order_history.md) — спецификация тестовых сценариев для `match-engine`.
