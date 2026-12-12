use std::fmt::Write;

use smallvec::SmallVec;
use uuid::Uuid;

use crate::{
    adapter::{
        MatchEngine,
        external::{
            ClientOrderId, DEFAULT_PRICE_SCALE, EngineEvent, IncomingOrder, OrderType, Price, Trade,
            core_price_to_decimal,
        },
    },
    core::{
        CoreEngine,
        contract::Core,
        matcher::Matcher,
        policies::PolicyChecker,
        sequential::TradeId,
        storage::BookSide,
        types::{Amount, BookOrder, OrderSide, Price as CorePrice, PriceKey},
    },
};

const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const BLUE: &str = "\x1b[34m";
const MAGENTA: &str = "\x1b[35m";
const CYAN: &str = "\x1b[36m";
const BRIGHT_GREEN: &str = "\x1b[92m";
const BRIGHT_RED: &str = "\x1b[91m";
const BRIGHT_CYAN: &str = "\x1b[96m";

pub trait Logger {
    fn log_to(&self, out: &mut String);

    fn to_log(&self) -> String {
        let mut out = String::new();
        self.log_to(&mut out);
        out
    }
}

fn short_uuid(id: Uuid) -> String {
    id.to_string()[..8].to_string()
}

fn short_cid(cid: ClientOrderId) -> String {
    short_uuid(cid)
}

fn fmt_trade_id(trade_id: TradeId) -> String {
    if trade_id.epoch == 0 {
        format!("#{}", trade_id.seq)
    } else {
        format!("#{}:{}", trade_id.epoch, trade_id.seq)
    }
}

fn fmt_amount(amount: Amount) -> String {
    let raw = amount.raw();
    let whole = raw / 1_000_000;
    let frac = raw % 1_000_000;
    if frac == 0 {
        whole.to_string()
    } else {
        format!("{whole}.{frac:06}")
            .trim_end_matches('0')
            .to_string()
    }
}

fn fmt_price(price: Price) -> String {
    let norm = price.0.normalize();
    if norm.scale() < 2 && !norm.is_zero() {
        format!("{norm:.2}")
    } else {
        norm.to_string()
    }
}

fn fmt_core_price(price: CorePrice, price_scale: u32) -> String {
    fmt_price(core_price_to_decimal(price, price_scale))
}

fn fmt_side(side: OrderSide) -> &'static str {
    match side {
        OrderSide::Buy => "BUY ",
        OrderSide::Sell => "SELL",
    }
}

fn fmt_order_type(order_type: &OrderType) -> String {
    match order_type {
        OrderType::Market => "MARKET".to_string(),
        OrderType::Limit {
            post_only,
            price,
            tif,
        } => {
            let po = if *post_only { " [POST_ONLY]" } else { "" };
            format!("LIMIT {} {:?}{po}", fmt_price(*price), tif)
        }
    }
}

impl Logger for IncomingOrder {
    fn log_to(&self, out: &mut String) {
        let _ = writeln!(
            out,
            "[cid:{}] [{}] {} {:<8} {}",
            short_cid(self.client_order_id),
            short_uuid(self.user_id),
            fmt_side(self.side),
            fmt_amount(self.amount),
            fmt_order_type(&self.order_type)
        );
    }
}

impl Logger for BookOrder {
    fn log_to(&self, out: &mut String) {
        let _ = writeln!(
            out,
            "     · {}:{} [{}] {} @ {}",
            self.order_id.epoch,
            self.order_id.seq,
            short_uuid(self.user_id),
            fmt_amount(self.amount),
            fmt_core_price(self.price, DEFAULT_PRICE_SCALE)
        );
    }
}

impl Logger for Trade {
    fn log_to(&self, out: &mut String) {
        let _ = writeln!(
            out,
            "     * TRADE {:<3}: {} @ {}  (maker cid:{} <- taker cid:{}, buyer [{}], seller [{}])",
            fmt_trade_id(self.trade_id),
            fmt_amount(self.amount),
            fmt_price(self.price),
            short_cid(self.maker_order_id),
            short_cid(self.taker_order_id),
            short_uuid(self.buyer_id),
            short_uuid(self.seller_id)
        );
    }
}

impl Logger for EngineEvent {
    fn log_to(&self, out: &mut String) {
        match self {
            EngineEvent::OrderPlaced {
                order_id,
                amount,
                price,
                side,
            } => {
                let _ = writeln!(
                    out,
                    "     + PLACED {} {} @ {} (cid:{})",
                    fmt_side(*side).trim(),
                    fmt_amount(*amount),
                    fmt_price(*price),
                    short_cid(*order_id)
                );
            }
            EngineEvent::TradeExecuted(trade) => trade.log_to(out),
            EngineEvent::OrderCancelled {
                remaining_amount,
                reason,
                ..
            } => {
                let _ = writeln!(
                    out,
                    "     x CANCELLED ({reason}, left={})",
                    fmt_amount(*remaining_amount)
                );
            }
            EngineEvent::OrderRejected { reason, .. } => {
                let _ = writeln!(out, "     ! REJECTED ({reason})");
            }
        }
    }
}

impl Logger for [EngineEvent] {
    fn log_to(&self, out: &mut String) {
        if self.is_empty() {
            let _ = writeln!(out, "     - NO_EVENTS");
            return;
        }
        for event in self {
            event.log_to(out);
        }
    }
}

impl<K: PriceKey> Logger for BookSide<K> {
    fn log_to(&self, out: &mut String) {
        let best = self
            .best_price()
            .map(|p| fmt_core_price(p, DEFAULT_PRICE_SCALE))
            .unwrap_or_else(|| "-".to_string());
        let _ = writeln!(out, "  BOOK_SIDE best={best}");
        for order in self.iter() {
            order.log_to(out);
        }
    }
}

impl Logger for PolicyChecker {
    fn log_to(&self, out: &mut String) {
        let _ = writeln!(
            out,
            "[POLICY] amount | price | post_only(market/limit+BBO) | liquidity(FOK) | price_match | self_trade"
        );
    }
}

impl Logger for Matcher {
    fn log_to(&self, out: &mut String) {
        let _ = writeln!(out, "[MATCHER] hard_match FIFO (price-time priority)");
    }
}

impl Logger for CoreEngine {
    fn log_to(&self, out: &mut String) {
        let _ = writeln!(
            out,
            "[CORE] CoreEngine initialized (self_trade={:?})",
            self.config.self_trade_action
        );
        let policy = PolicyChecker::new(self.config);
        policy.log_to(out);
        Matcher::new(policy).log_to(out);
    }
}

impl<C: Core + Logger> Logger for MatchEngine<C> {
    fn log_to(&self, out: &mut String) {
        self.core().log_to(out);
    }
}

impl<C: Core> MatchEngine<C> {
    fn log_book_side_orders<'a>(
        &self,
        label: &str,
        best: Option<CorePrice>,
        orders: impl Iterator<Item = &'a BookOrder>,
        out: &mut String,
    ) {
        let scale = self.config.price_scale;
        let best = best
            .map(|p| fmt_core_price(p, scale))
            .unwrap_or_else(|| "-".to_string());
        let _ = writeln!(out, "{label}:  BOOK_SIDE best={best}");
        for order in orders {
            let cid = self
                .id_map()
                .get(order.order_id)
                .map(short_cid)
                .unwrap_or_else(|| "--------".to_string());
            let _ = writeln!(
                out,
                "     · {}:{} [cid:{}] [{}] {} @ {}",
                order.order_id.epoch,
                order.order_id.seq,
                cid,
                short_uuid(order.user_id),
                fmt_amount(order.amount),
                fmt_core_price(order.price, scale)
            );
        }
    }

    pub fn log_book(&self, out: &mut String) {
        let _ = writeln!(out, "\n[FINAL BOOK]");
        self.log_book_side_orders(
            "BIDS",
            self.core().best_bid(),
            self.core().bid_orders(),
            out,
        );
        self.log_book_side_orders(
            "ASKS",
            self.core().best_ask(),
            self.core().ask_orders(),
            out,
        );
    }

    pub fn process_logged(
        &mut self,
        seq: u64,
        order: IncomingOrder,
        out: &mut String,
    ) -> SmallVec<[EngineEvent; 16]> {
        let _ = write!(out, "\n#{:<3} ", seq);
        order.log_to(out);

        let events = self.process(order);
        events.as_slice().log_to(out);

        let scale = self.config.price_scale;
        let best_bid = self
            .core()
            .best_bid()
            .map(|p| fmt_core_price(p, scale))
            .unwrap_or_else(|| "-".to_string());
        let best_ask = self
            .core()
            .best_ask()
            .map(|p| fmt_core_price(p, scale))
            .unwrap_or_else(|| "-".to_string());
        let _ = writeln!(out, "     BBO: {best_bid} x {best_ask}");

        events
    }
}

pub struct LogDiff<'a> {
    pub expected: &'a str,
    pub actual: &'a str,
}

#[derive(Default)]
struct ParsedLog {
    steps: Vec<(String, Vec<String>)>,
    final_book: Vec<String>,
}

struct DiffItem {
    header: String,
    expected_lines: Vec<String>,
    actual_lines: Vec<String>,
}

struct DiffResult {
    total_steps: usize,
    matched: usize,
    mismatched: usize,
    book_diff: bool,
    step_passed: Vec<(String, bool)>,
    items: Vec<DiffItem>,
    expected_book: Vec<String>,
    actual_book: Vec<String>,
}

fn parse_log(input: &str) -> ParsedLog {
    let mut parsed = ParsedLog::default();
    let mut current_step: Option<(String, Vec<String>)> = None;
    let mut in_final_book = false;

    for raw_line in input.lines() {
        let line = raw_line.trim_end();
        if line.is_empty() || line.starts_with("# ") || line == "#" {
            continue;
        }
        if line == "[FINAL BOOK]" {
            if let Some(step) = current_step.take() {
                parsed.steps.push(step);
            }
            in_final_book = true;
            continue;
        }
        if in_final_book {
            parsed.final_book.push(line.to_string());
            continue;
        }
        if line.starts_with('#') {
            if let Some(step) = current_step.take() {
                parsed.steps.push(step);
            }
            current_step = Some((line.to_string(), Vec::new()));
        } else if let Some((_, lines)) = &mut current_step {
            lines.push(line.to_string());
        }
    }

    if let Some(step) = current_step.take() {
        parsed.steps.push(step);
    }

    parsed
}

fn compute_diff(expected: &str, actual: &str) -> DiffResult {
    let exp = parse_log(expected);
    let act = parse_log(actual);

    let total_steps = exp.steps.len().max(act.steps.len());
    let mut matched = 0usize;
    let mut step_passed = Vec::with_capacity(total_steps);
    let mut items = Vec::new();

    for i in 0..total_steps {
        let exp_step = exp.steps.get(i);
        let act_step = act.steps.get(i);

        let header = act_step
            .or(exp_step)
            .map(|(h, _)| h.clone())
            .unwrap_or_else(|| format!("#{}", i + 1));

        match (exp_step, act_step) {
            (Some((eh, el)), Some((ah, al))) if eh == ah && el == al => {
                matched += 1;
                step_passed.push((header, true));
            }
            _ => {
                step_passed.push((header.clone(), false));

                let mut expected_lines = Vec::new();
                if let Some((eh, el)) = exp_step {
                    if Some(eh) != act_step.map(|(ah, _)| ah) {
                        expected_lines.push(eh.clone());
                    }
                    expected_lines.extend(el.iter().cloned());
                } else {
                    expected_lines.push("<none>".to_string());
                }

                let mut actual_lines = Vec::new();
                if let Some((ah, al)) = act_step {
                    if Some(ah) != exp_step.map(|(eh, _)| eh) {
                        actual_lines.push(ah.clone());
                    }
                    actual_lines.extend(al.iter().cloned());
                } else {
                    actual_lines.push("<none>".to_string());
                }

                items.push(DiffItem {
                    header,
                    expected_lines,
                    actual_lines,
                });
            }
        }
    }

    let book_diff = !exp.final_book.is_empty() && exp.final_book != act.final_book;
    let mismatched = total_steps - matched;

    DiffResult {
        total_steps,
        matched,
        mismatched,
        book_diff,
        step_passed,
        items,
        expected_book: exp.final_book,
        actual_book: act.final_book,
    }
}

impl Logger for LogDiff<'_> {
    fn log_to(&self, out: &mut String) {
        let diff = compute_diff(self.expected, self.actual);
        let _ = writeln!(
            out,
            "[DIFF SUMMARY] total_steps={} matched={} mismatched={} book_diff={}",
            diff.total_steps, diff.matched, diff.mismatched, diff.book_diff
        );

        if diff.items.is_empty() && !diff.book_diff {
            let _ = writeln!(out, "OK: no differences found.");
            return;
        }

        for item in &diff.items {
            let _ = writeln!(out, "\n[DIFF] {}", item.header);
            let _ = writeln!(out, "  - expected:");
            for line in &item.expected_lines {
                let _ = writeln!(out, "    {line}");
            }
            let _ = writeln!(out, "  + actual:");
            for line in &item.actual_lines {
                let _ = writeln!(out, "    {line}");
            }
        }

        if diff.book_diff {
            let _ = writeln!(out, "\n[DIFF] [FINAL BOOK]");
            let _ = writeln!(out, "  - expected:");
            for line in &diff.expected_book {
                let _ = writeln!(out, "    {line}");
            }
            let _ = writeln!(out, "  + actual:");
            for line in &diff.actual_book {
                let _ = writeln!(out, "    {line}");
            }
        }
    }
}

pub struct TestReport<'a> {
    pub orders_count: usize,
    pub trades_count: usize,
    pub placed_count: usize,
    pub cancelled_count: usize,
    pub rejected_count: usize,
    pub expected: &'a str,
    pub actual: &'a str,
}

impl<'a> TestReport<'a> {
    pub fn from_results(
        results: &[Vec<EngineEvent>],
        expected: &'a str,
        actual: &'a str,
    ) -> Self {
        let mut trades_count = 0;
        let mut placed_count = 0;
        let mut cancelled_count = 0;
        let mut rejected_count = 0;

        for events in results {
            for event in events {
                match event {
                    EngineEvent::TradeExecuted(_) => trades_count += 1,
                    EngineEvent::OrderPlaced { .. } => placed_count += 1,
                    EngineEvent::OrderCancelled { .. } => cancelled_count += 1,
                    EngineEvent::OrderRejected { .. } => rejected_count += 1,
                }
            }
        }

        Self {
            orders_count: results.len(),
            trades_count,
            placed_count,
            cancelled_count,
            rejected_count,
            expected,
            actual,
        }
    }

    pub fn render(&self, colored: bool) -> String {
        let mut out = String::new();
        let diff = compute_diff(self.expected, self.actual);
        let parsed_actual = parse_log(self.actual);

        let c = |code: &'static str| -> &'static str {
            if colored { code } else { "" }
        };

        let _ = writeln!(
            out,
            "{}{}╔══════════════════════════════════════════════════════════════════════════╗{}",
            c(BOLD),
            c(BRIGHT_CYAN),
            c(RESET)
        );
        let _ = writeln!(
            out,
            "{}{}║                     MATCH ENGINE — TEST RUN REPORT                       ║{}",
            c(BOLD),
            c(BRIGHT_CYAN),
            c(RESET)
        );
        let _ = writeln!(
            out,
            "{}{}╚══════════════════════════════════════════════════════════════════════════╝{}",
            c(BOLD),
            c(BRIGHT_CYAN),
            c(RESET)
        );

        let _ = writeln!(
            out,
            "\n{}Orders:{} {}  |  {}Trades:{} {}  |  {}Placed:{} {}  |  {}Cancelled:{} {}  |  {}Rejected:{} {}",
            c(BOLD),
            c(RESET),
            self.orders_count,
            c(BRIGHT_GREEN),
            c(RESET),
            self.trades_count,
            c(BLUE),
            c(RESET),
            self.placed_count,
            c(YELLOW),
            c(RESET),
            self.cancelled_count,
            c(BRIGHT_RED),
            c(RESET),
            self.rejected_count,
        );

        let all_ok = diff.mismatched == 0 && !diff.book_diff;
        let status_badge = if all_ok {
            format!("{}{} PASS {}", c(BOLD), c(BRIGHT_GREEN), c(RESET))
        } else {
            format!("{}{} FAIL {}", c(BOLD), c(BRIGHT_RED), c(RESET))
        };
        let _ = writeln!(
            out,
            "{}Result:{} [{}]  {}/{} steps matched, {} mismatched, final_book={}\n",
            c(BOLD),
            c(RESET),
            status_badge,
            diff.matched,
            diff.total_steps,
            diff.mismatched,
            if diff.book_diff {
                format!("{}DIFF{}", c(BRIGHT_RED), c(RESET))
            } else {
                format!("{}OK{}", c(BRIGHT_GREEN), c(RESET))
            }
        );

        let _ = writeln!(out, "{}── Steps ─────────────────────────────────────────────────────────────────{}", c(DIM), c(RESET));
        for (idx, (header, lines)) in parsed_actual.steps.iter().enumerate() {
            let passed = diff.step_passed.get(idx).map(|(_, p)| *p).unwrap_or(false);
            let badge = if passed {
                format!("{}[PASS]{}", c(GREEN), c(RESET))
            } else {
                format!("{}[FAIL]{}", c(BRIGHT_RED), c(RESET))
            };
            let colored_header = colorize_header(header, colored);
            let _ = writeln!(out, "{badge} {colored_header}");
            for line in lines {
                let _ = writeln!(out, "       {}", colorize_event_line(line, colored));
            }
        }

        if !parsed_actual.final_book.is_empty() {
            let _ = writeln!(
                out,
                "\n{}── Final Book ────────────────────────────────────────────────────────────{}",
                c(DIM),
                c(RESET)
            );
            for line in &parsed_actual.final_book {
                if line.starts_with("BIDS:") {
                    let _ = writeln!(out, "{}{}{}", c(GREEN), line, c(RESET));
                } else if line.starts_with("ASKS:") {
                    let _ = writeln!(out, "{}{}{}", c(MAGENTA), line, c(RESET));
                } else {
                    let _ = writeln!(out, "{}{}{}", c(DIM), line, c(RESET));
                }
            }
        }

        if !diff.items.is_empty() || diff.book_diff {
            let _ = writeln!(
                out,
                "\n{}── Diff Details ──────────────────────────────────────────────────────────{}",
                c(BOLD),
                c(RESET)
            );
            for item in &diff.items {
                let _ = writeln!(out, "{}{}[DIFF]{} {}", c(BOLD), c(BRIGHT_RED), c(RESET), item.header);
                for line in &item.expected_lines {
                    let _ = writeln!(out, "  {}- {}{}", c(RED), line, c(RESET));
                }
                for line in &item.actual_lines {
                    let _ = writeln!(out, "  {}+ {}{}", c(GREEN), line, c(RESET));
                }
            }
            if diff.book_diff {
                let _ = writeln!(out, "{}{}[DIFF]{} [FINAL BOOK]", c(BOLD), c(BRIGHT_RED), c(RESET));
                for line in &diff.expected_book {
                    let _ = writeln!(out, "  {}- {}{}", c(RED), line, c(RESET));
                }
                for line in &diff.actual_book {
                    let _ = writeln!(out, "  {}+ {}{}", c(GREEN), line, c(RESET));
                }
            }
        }

        out
    }

    pub fn print_colored(&self) {
        print!("{}", self.render(true));
    }
}

impl Logger for TestReport<'_> {
    fn log_to(&self, out: &mut String) {
        out.push_str(&self.render(false));
    }
}

fn colorize_header(line: &str, colored: bool) -> String {
    if !colored {
        return line.to_string();
    }
    if line.contains(" BUY  ") {
        line.replacen(" BUY  ", &format!(" {GREEN}{BOLD}BUY {RESET} "), 1)
    } else if line.contains(" SELL ") {
        line.replacen(" SELL ", &format!(" {MAGENTA}{BOLD}SELL{RESET} "), 1)
    } else {
        line.to_string()
    }
}

fn colorize_event_line(line: &str, colored: bool) -> String {
    let trimmed = line.trim_start();
    if !colored {
        return trimmed.to_string();
    }
    if trimmed.starts_with('*') {
        format!("{BRIGHT_GREEN}{trimmed}{RESET}")
    } else if trimmed.starts_with('+') {
        format!("{CYAN}{trimmed}{RESET}")
    } else if trimmed.starts_with('x') {
        format!("{YELLOW}{trimmed}{RESET}")
    } else if trimmed.starts_with('!') {
        format!("{BRIGHT_RED}{trimmed}{RESET}")
    } else if trimmed.starts_with("BBO:") || trimmed.starts_with('-') {
        format!("{DIM}{trimmed}{RESET}")
    } else {
        trimmed.to_string()
    }
}

pub struct Log;

#[allow(dead_code)]
impl Log {
    pub fn order(count: u64, order: &IncomingOrder) {
        print!("#{:<3} ", count);
        print!("{}", order.to_log());
    }

    pub fn events(events: &[EngineEvent]) {
        print!("{}", events.to_log());
    }
}
