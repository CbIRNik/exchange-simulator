use std::time::Duration;

use exchange::{Asset, Balance, ExecutionReport, MarketEvent, Symbol, TrackedOrder};
use match_engine::{Amount, Bbo, ClientOrderId, OrderBookSnapshot, OrderSide, OrderType, Price};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BotCommand {
    PlaceOrder {
        symbol: Symbol,
        client_order_id: ClientOrderId,
        side: OrderSide,
        amount: Amount,
        order_type: OrderType,
    },
    CancelOrder {
        symbol: Symbol,
        client_order_id: ClientOrderId,
    },
    AmendOrder {
        symbol: Symbol,
        client_order_id: ClientOrderId,
        #[serde(default)]
        new_amount: Option<Amount>,
        #[serde(default)]
        new_price: Option<Price>,
        #[serde(default)]
        post_only: bool,
    },
    CancelAll {
        #[serde(default)]
        symbol: Option<Symbol>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BotEvent {
    Execution(ExecutionReport),
    Market(MarketEvent),
}

impl BotEvent {
    pub fn ts_ns(&self) -> u64 {
        match self {
            Self::Execution(r) => r.ts_ns,
            Self::Market(m) => m.ts_ns,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BotSnapshot {
    pub bbo: FxHashMap<Symbol, Bbo>,
    pub balances: FxHashMap<Asset, Balance>,
    #[serde(default, skip_serializing_if = "FxHashMap::is_empty")]
    pub depth: FxHashMap<Symbol, OrderBookSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_orders: Vec<TrackedOrder>,
}

/// Input pushed to a bot on every tick (non-blocking, independent of previous decision readiness).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TickInput {
    pub tick: u64,
    pub ts_ns: u64,
    pub tick_step_ns: u64,
    pub events: Vec<BotEvent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<BotSnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TickStatus {
    Ready,
    NotReady,
}

/// JSON-serializable output returned by external or Rust bots.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TickOutput {
    pub tick: u64,
    pub status: TickStatus,
    #[serde(default)]
    pub commands: Vec<BotCommand>,
}

impl TickOutput {
    pub fn ready(tick: u64, commands: Vec<BotCommand>) -> Self {
        Self {
            tick,
            status: TickStatus::Ready,
            commands,
        }
    }

    pub fn idle(tick: u64) -> Self {
        Self::ready(tick, Vec::new())
    }

    pub fn not_ready(tick: u64) -> Self {
        Self {
            tick,
            status: TickStatus::NotReady,
            commands: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum TickDecision {
    Ready(Vec<BotCommand>),
    NotReady,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThinkPolicy {
    /// Wait up to the global tick wall-time cap (or indefinitely if global cap is `None`).
    #[default]
    Blocking,
    /// Wait at most `Duration` for this bot's decision before marking the tick `NotReady`.
    Budget(Duration),
}

#[derive(Debug, Clone, Copy)]
pub struct TickConfig {
    pub tick_step_ns: u64,
    /// Hard upper bound on wall-clock duration spent waiting for all bots on a single tick.
    pub max_tick_wall_time: Option<Duration>,
}

impl Default for TickConfig {
    fn default() -> Self {
        Self {
            tick_step_ns: 1_000_000, // 1 ms
            max_tick_wall_time: Some(Duration::from_millis(50)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct BotAccountConfig {
    pub user_id: Uuid,
    pub tx_latency_ns: u64,
    pub rx_latency_ns: u64,
    pub tx_jitter_ns: u64,
    pub rx_jitter_ns: u64,
    pub subscriptions: Vec<Symbol>,
    pub snapshot_assets: Vec<Asset>,
    pub snapshot_depth_limit: Option<usize>,
    pub include_open_orders: bool,
    pub include_snapshot: bool,
    pub think_policy: ThinkPolicy,
}

impl BotAccountConfig {
    pub fn new(user_id: Uuid, tx_latency_ns: u64, rx_latency_ns: u64) -> Self {
        Self {
            user_id,
            tx_latency_ns,
            rx_latency_ns,
            tx_jitter_ns: 0,
            rx_jitter_ns: 0,
            subscriptions: Vec::new(),
            snapshot_assets: Vec::new(),
            snapshot_depth_limit: None,
            include_open_orders: false,
            include_snapshot: false,
            think_policy: ThinkPolicy::default(),
        }
    }

    pub fn with_jitter_ns(mut self, tx_jitter_ns: u64, rx_jitter_ns: u64) -> Self {
        self.tx_jitter_ns = tx_jitter_ns;
        self.rx_jitter_ns = rx_jitter_ns;
        self
    }

    pub fn with_subscriptions(mut self, symbols: Vec<Symbol>) -> Self {
        self.subscriptions = symbols;
        self
    }

    pub fn with_snapshot_assets(mut self, assets: Vec<Asset>) -> Self {
        self.snapshot_assets = assets;
        self.include_snapshot = true;
        self
    }

    pub fn with_snapshot_depth(mut self, limit: usize) -> Self {
        self.snapshot_depth_limit = Some(limit);
        self.include_snapshot = true;
        self
    }

    pub fn with_snapshot_open_orders(mut self, enabled: bool) -> Self {
        self.include_open_orders = enabled;
        if enabled {
            self.include_snapshot = true;
        }
        self
    }

    pub fn with_snapshot(mut self, enabled: bool) -> Self {
        self.include_snapshot = enabled;
        self
    }

    pub fn with_think_policy(mut self, policy: ThinkPolicy) -> Self {
        self.think_policy = policy;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayError {
    AccountNotRegistered,
}

impl std::fmt::Display for GatewayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AccountNotRegistered => write!(f, "bot account is not registered in gateway"),
        }
    }
}

impl std::error::Error for GatewayError {}
