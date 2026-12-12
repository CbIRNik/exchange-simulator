use std::{
    io::{self, BufRead, BufReader, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread::{self, JoinHandle},
    time::Instant,
};

use crate::protocol::{BotCommand, TickDecision, TickInput, TickOutput, TickStatus};

/// Split Input/Output bot contract.
///
/// - `push_tick`: delivers new events and market data to the bot on every tick without blocking.
/// - `poll_decision`: collects the bot's decision within the tick deadline (`NotReady` if still thinking).
pub trait Bot {
    fn push_tick(&mut self, input: &TickInput);
    fn poll_decision(&mut self, deadline: Option<Instant>) -> TickDecision;
}

/// Simple synchronous Rust bot interface: receives `TickInput` and immediately returns commands.
pub trait SyncBot {
    fn on_tick(&mut self, input: &TickInput) -> Vec<BotCommand>;
}

pub struct SyncBotAdapter<B> {
    inner: B,
    pending: Vec<BotCommand>,
}

impl<B> SyncBotAdapter<B> {
    pub fn new(inner: B) -> Self {
        Self {
            inner,
            pending: Vec::new(),
        }
    }
}

impl<B: SyncBot> Bot for SyncBotAdapter<B> {
    fn push_tick(&mut self, input: &TickInput) {
        self.pending = self.inner.on_tick(input);
    }

    fn poll_decision(&mut self, _deadline: Option<Instant>) -> TickDecision {
        TickDecision::Ready(std::mem::take(&mut self.pending))
    }
}

/// Runs a `SyncBot` on a dedicated background thread so heavy computations can take
/// multiple ticks (`TickDecision::NotReady`) while still receiving fresh ticks on input.
pub struct ThreadedBot {
    tx_in: Sender<TickInput>,
    rx_out: Receiver<TickOutput>,
    handle: Option<JoinHandle<()>>,
}

impl ThreadedBot {
    pub fn spawn<B>(mut bot: B) -> Self
    where
        B: SyncBot + Send + 'static,
    {
        let (tx_in, rx_in) = mpsc::channel::<TickInput>();
        let (tx_out, rx_out) = mpsc::channel::<TickOutput>();

        let handle = thread::spawn(move || {
            while let Ok(input) = rx_in.recv() {
                let tick = input.tick;
                let commands = bot.on_tick(&input);
                if tx_out.send(TickOutput::ready(tick, commands)).is_err() {
                    break;
                }
            }
        });

        Self {
            tx_in,
            rx_out,
            handle: Some(handle),
        }
    }
}

impl Bot for ThreadedBot {
    fn push_tick(&mut self, input: &TickInput) {
        let _ = self.tx_in.send(input.clone());
    }

    fn poll_decision(&mut self, deadline: Option<Instant>) -> TickDecision {
        collect_from_channel(&self.rx_out, deadline)
    }
}

impl Drop for ThreadedBot {
    fn drop(&mut self) {
        // Close sender so worker exits cleanly.
        let (dummy_tx, _) = mpsc::channel();
        self.tx_in = dummy_tx;
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Out-of-process bot communicating via NDJSON (`TickInput` -> `TickOutput`) over stdin/stdout.
/// Designed for bots written in Python, Go, TS, C++, etc.
pub struct ProcessBot {
    child: Child,
    tx_in: Sender<String>,
    rx_out: Receiver<TickOutput>,
    writer_handle: Option<JoinHandle<()>>,
    reader_handle: Option<JoinHandle<()>>,
}

impl ProcessBot {
    pub fn spawn(mut command: Command) -> io::Result<Self> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("missing child stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing child stdout"))?;

        let (tx_in, rx_in) = mpsc::channel::<String>();
        let (tx_out, rx_out) = mpsc::channel::<TickOutput>();

        let writer_handle = thread::spawn(move || {
            let mut writer = io::BufWriter::new(stdin);
            while let Ok(line) = rx_in.recv() {
                if writer.write_all(line.as_bytes()).is_err()
                    || writer.write_all(b"\n").is_err()
                    || writer.flush().is_err()
                {
                    break;
                }
            }
        });

        let reader_handle = thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else {
                    break;
                };
                if line.trim().is_empty() {
                    continue;
                }
                if let Ok(output) = serde_json::from_str::<TickOutput>(&line)
                    && tx_out.send(output).is_err()
                {
                    break;
                }
            }
        });

        Ok(Self {
            child,
            tx_in,
            rx_out,
            writer_handle: Some(writer_handle),
            reader_handle: Some(reader_handle),
        })
    }
}

impl Bot for ProcessBot {
    fn push_tick(&mut self, input: &TickInput) {
        if let Ok(line) = serde_json::to_string(input) {
            let _ = self.tx_in.send(line);
        }
    }

    fn poll_decision(&mut self, deadline: Option<Instant>) -> TickDecision {
        collect_from_channel(&self.rx_out, deadline)
    }
}

impl Drop for ProcessBot {
    fn drop(&mut self) {
        let (dummy_tx, _) = mpsc::channel();
        self.tx_in = dummy_tx;
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(h) = self.writer_handle.take() {
            let _ = h.join();
        }
        if let Some(h) = self.reader_handle.take() {
            let _ = h.join();
        }
    }
}

fn collect_from_channel(rx: &Receiver<TickOutput>, deadline: Option<Instant>) -> TickDecision {
    let mut ready_cmds = Vec::new();
    let mut saw_ready = false;

    // Drain everything already available without waiting.
    while let Ok(msg) = rx.try_recv() {
        if matches!(msg.status, TickStatus::Ready) {
            saw_ready = true;
            ready_cmds.extend(msg.commands);
        }
    }
    if saw_ready {
        return TickDecision::Ready(ready_cmds);
    }

    loop {
        let msg = match deadline {
            None => match rx.recv() {
                Ok(m) => m,
                Err(_) => return TickDecision::Ready(ready_cmds),
            },
            Some(dl) => {
                let now = Instant::now();
                if now >= dl {
                    return TickDecision::NotReady;
                }
                match rx.recv_timeout(dl.saturating_duration_since(now)) {
                    Ok(m) => m,
                    Err(RecvTimeoutError::Timeout) => return TickDecision::NotReady,
                    Err(RecvTimeoutError::Disconnected) => return TickDecision::Ready(ready_cmds),
                }
            }
        };

        match msg.status {
            TickStatus::Ready => {
                ready_cmds.extend(msg.commands);
                while let Ok(extra) = rx.try_recv() {
                    if matches!(extra.status, TickStatus::Ready) {
                        ready_cmds.extend(extra.commands);
                    }
                }
                return TickDecision::Ready(ready_cmds);
            }
            TickStatus::NotReady => {
                // Explicit `NotReady` lets the tick proceed immediately without burning budget.
                return TickDecision::NotReady;
            }
        }
    }
}
