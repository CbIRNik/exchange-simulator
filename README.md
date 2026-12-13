# Exchange Simulator

Детерминированный симулятор спотовой биржи и торговых ботов на Rust: учёт балансов/комиссий и OMS (`exchange`), симулятор сетевых задержек и тикового барьера (`gateway`), интеграция с движком сведения ордеров (`match-engine`), а также API для подключения ботов на Rust и внешних языках (через NDJSON).

> **Примечание:** Движок сведения ордеров `match-engine` вынесен в отдельный репозиторий (`https://github.com/CbIRNik/match-engine.git`). Для локальной разработки без пуша в корневом `Cargo.toml` можно временно использовать секцию `[patch."https://github.com/CbIRNik/match-engine.git"]`.

---

## Структура workspace

| Модуль / крейт | Путь | Назначение |
| --- | --- | --- |
| `clock` | `crates/clock` | Источник времени в наносекундах: детерминированный `SimClock` и системный `SystemClock` |
| `exchange` | `exchange` | Спотовая биржа `SpotExchange`: `Oms` (идемпотентность `ClientOrderId`, `lot_size`, проверка прав отмены), `Accounts` (резервирование средств, расчёт с улучшением цены, комиссии `FeeSchedule`), `Journal` |
| `gateway` | `gateway` | Очередь задержек (`tx_latency_ns` / `rx_latency_ns`), синхронизация тиков (`TickConfig`, `ThinkPolicy`), разделённый Input/Output (`Bot`, `SyncBot`, `ThreadedBot`, `ProcessBot`) и режим без задержек (`with_delays(false)`) |
| `bot` | `bot` | Пример многоагентной симуляции на `BTC/USDT` (быстрый и медленный маркет-мейкеры, арбитражник и noise-тейкер) |
| `backtest` | `.` (`src/main.rs`) | Прогон сценариев тестирования `match-engine` по истории ордеров |
| `match-engine` | внешняя git-зависимость | Стакан ордеров и матчинг (отдельный репозиторий `CbIRNik/match-engine`; бенчмарки также перенесены туда) |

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

### Прогон тестовых ордеров движка

```bash
cargo run -p backtest
```

---

## Подключение как библиотеки (Cargo Git)

Чтобы писать ботов в отдельном Rust-проекте, добавьте нужные крейты в свой `Cargo.toml`:

```toml
[dependencies]
gateway = { git = "https://github.com/CbIRNik/exchange-simulator.git" }
exchange = { git = "https://github.com/CbIRNik/exchange-simulator.git" }
clock = { git = "https://github.com/CbIRNik/exchange-simulator.git" }
match-engine = { git = "https://github.com/CbIRNik/match-engine.git" }
```

Подробное руководство с описанием `SyncBot`, `ThreadedBot`, `Bot` (`NotReady`), шкал `Price`/`Amount`, событий, команд и готовым `main.rs` см. в [docs/rust_bots_guide.md](docs/rust_bots_guide.md).

---

## Документация

- [docs/rust_bots_guide.md](docs/rust_bots_guide.md) — руководство по написанию торговых ботов на Rust и подключению проекта как библиотеки по Git.
- [docs/test_order_history.md](docs/test_order_history.md) — спецификация тестовых сценариев для `match-engine`.
