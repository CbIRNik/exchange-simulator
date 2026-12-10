use std::fs;

use anyhow::Result;
use match_engine::{IncomingOrder, LogDiff, Logger, MatchEngine, TestReport};

const ORDERS_PATH: &str = "data/test_orders.json";
const RESULTS_PATH: &str = "data/results.json";
const LOGS_PATH: &str = "data/engine_logs.txt";
const EXPECTED_PATH: &str = "data/expected_results_and_logs.txt";
const DIFF_PATH: &str = "data/diff.txt";
const REPORT_PATH: &str = "data/report.txt";

fn main() -> Result<()> {
    let raw = fs::read_to_string(ORDERS_PATH)?;
    let orders: Vec<IncomingOrder> = serde_json::from_str(&raw)?;

    let mut engine = MatchEngine::default();
    let mut results = Vec::with_capacity(orders.len());
    let mut logs = String::new();

    engine.log_to(&mut logs);

    for (i, order) in orders.into_iter().enumerate() {
        let events = engine.process_logged((i + 1) as u64, order, &mut logs);
        results.push(events.into_vec());
    }

    engine.log_book(&mut logs);

    let expected = fs::read_to_string(EXPECTED_PATH)?;
    let diff = LogDiff {
        expected: &expected,
        actual: &logs,
    }
    .to_log();
    let report = TestReport::from_results(&results, &expected, &logs);

    fs::write(RESULTS_PATH, serde_json::to_string_pretty(&results)?)?;
    fs::write(LOGS_PATH, &logs)?;
    fs::write(DIFF_PATH, &diff)?;
    fs::write(REPORT_PATH, report.to_log())?;

    report.print_colored();
    Ok(())
}
