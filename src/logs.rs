use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{Local, SecondsFormat};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;

pub const LOG_HISTORY_CAPACITY: usize = 500;
pub const LOG_BROADCAST_CAPACITY: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: u64,
    pub ts: String,
    pub level: String,
    pub target: String,
    pub message: String,
}

/// In-memory ring buffer + broadcast channel feeding `/api/logs/stream` SSE.
#[derive(Clone)]
pub struct LogHub {
    history: Arc<Mutex<VecDeque<LogEntry>>>,
    tx: broadcast::Sender<LogEntry>,
    seq: Arc<AtomicU64>,
}

impl Default for LogHub {
    fn default() -> Self {
        Self::new()
    }
}

impl LogHub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(LOG_BROADCAST_CAPACITY);
        Self {
            history: Arc::new(Mutex::new(VecDeque::with_capacity(LOG_HISTORY_CAPACITY))),
            tx,
            seq: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn push(&self, level: &str, target: &str, message: String) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let entry = LogEntry {
            seq,
            ts: Local::now().to_rfc3339_opts(SecondsFormat::Secs, false),
            level: level.to_ascii_lowercase(),
            target: target.to_string(),
            message,
        };

        {
            let mut guard = self.history.lock().unwrap_or_else(|p| p.into_inner());
            if guard.len() >= LOG_HISTORY_CAPACITY {
                guard.pop_front();
            }
            guard.push_back(entry.clone());
        }

        let _ = self.tx.send(entry);
    }

    /// Snapshot the most recent `limit` log entries (default 300 for SSE initial replay).
    pub fn recent(&self, limit: usize) -> Vec<LogEntry> {
        let guard = self.history.lock().unwrap_or_else(|p| p.into_inner());
        let skip = guard.len().saturating_sub(limit);
        guard.iter().skip(skip).cloned().collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LogEntry> {
        self.tx.subscribe()
    }

    pub fn layer(&self) -> LogHubLayer {
        LogHubLayer { hub: self.clone() }
    }
}

pub struct LogHubLayer {
    hub: LogHub,
}

struct MessageVisitor {
    message: Option<String>,
    fields: String,
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = Some(format!("{value:?}"));
        } else {
            if !self.fields.is_empty() {
                self.fields.push(' ');
            }
            let _ = write!(self.fields, "{}={value:?}", field.name());
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            if !self.fields.is_empty() {
                self.fields.push(' ');
            }
            let _ = write!(self.fields, "{}={value}", field.name());
        }
    }
}

impl<S: Subscriber> Layer<S> for LogHubLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        // Filter out noisy hyper/rustls/h2 internal traces from user log stream
        let target = meta.target();
        if !target.starts_with("cf_smart_dns") && *meta.level() > tracing::Level::WARN {
            return;
        }

        let mut visitor = MessageVisitor {
            message: None,
            fields: String::new(),
        };
        event.record(&mut visitor);

        let text = match (visitor.message, visitor.fields.is_empty()) {
            (Some(msg), true) => msg,
            (Some(msg), false) => format!("{msg} ({})", visitor.fields),
            (None, false) => visitor.fields,
            (None, true) => return,
        };

        self.hub.push(meta.level().as_str(), target, text);
    }
}
