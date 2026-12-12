use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

/// Source of monotonic wall-clock or virtual simulation timestamps in nanoseconds.
pub trait Clock {
    fn now_ns(&self) -> u64;
}

impl<T: Clock + ?Sized> Clock for Arc<T> {
    fn now_ns(&self) -> u64 {
        (**self).now_ns()
    }
}

/// Real wall-clock backed by `SystemTime` since Unix epoch.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ns(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
            .unwrap_or(0)
    }
}

/// Shared deterministic virtual clock for discrete-event simulations.
/// Cloning a `SimClock` shares the same underlying nanosecond counter.
#[derive(Debug, Clone, Default)]
pub struct SimClock {
    now_ns: Arc<AtomicU64>,
}

impl SimClock {
    pub fn new(initial_ns: u64) -> Self {
        Self {
            now_ns: Arc::new(AtomicU64::new(initial_ns)),
        }
    }

    pub fn set(&self, ts_ns: u64) {
        self.now_ns.store(ts_ns, Ordering::Relaxed);
    }

    /// Advances virtual time monotonically to `ts_ns` if it is in the future.
    pub fn advance_to(&self, ts_ns: u64) {
        self.now_ns.fetch_max(ts_ns, Ordering::Relaxed);
    }

    pub fn now_ns(&self) -> u64 {
        self.now_ns.load(Ordering::Relaxed)
    }
}

impl Clock for SimClock {
    fn now_ns(&self) -> u64 {
        SimClock::now_ns(self)
    }
}
