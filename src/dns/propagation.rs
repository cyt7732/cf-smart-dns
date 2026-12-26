use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::db::{Database, DnsPropagationRecord, NewDnsPropagationRecord};
use crate::dns::normalize_domain;
use crate::strategy::{median, percentile};

type CancelMap = Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>;

/// Tracks end-to-end DNS propagation latency (from API write completion to local resolver visibility).
#[derive(Clone)]
pub struct PropagationTracker {
    db: Database,
    active: CancelMap,
}

impl PropagationTracker {
    pub fn new(db: Database) -> Self {
        Self {
            db,
            active: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Start tracking propagation for `domain -> target_ip`.
    /// If an earlier tracker for the same domain is still running, it is marked `superseded`.
    pub fn notify_updated(
        &self,
        provider: String,
        domain: String,
        target_ip: IpAddr,
        ttl: u32,
        poll_interval: Duration,
        max_wait: Duration,
    ) {
        self.notify_with_resolver(
            provider,
            domain,
            target_ip,
            ttl,
            poll_interval,
            max_wait,
            Arc::new(system_resolve_ipv4),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn notify_with_resolver<F, Fut>(
        &self,
        provider: String,
        domain: String,
        target_ip: IpAddr,
        ttl: u32,
        poll_interval: Duration,
        max_wait: Duration,
        resolver: Arc<F>,
    ) where
        F: Fn(String) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Vec<IpAddr>> + Send + 'static,
    {
        let key = normalize_domain(&domain);
        let (tx, mut rx) = oneshot::channel::<()>();

        {
            let mut guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(prev_cancel) = guard.insert(key.clone(), tx) {
                let _ = prev_cancel.send(());
            }
        }

        let db = self.db.clone();
        let active = Arc::clone(&self.active);
        let target_str = target_ip.to_string();

        tokio::spawn(async move {
            let started = Instant::now();
            let ts = Utc::now().timestamp();
            tracing::info!(
                domain = %key,
                target_ip = %target_str,
                ttl,
                "DNS 传播追踪开始"
            );

            let (status, delay_ms) = loop {
                if rx.try_recv().is_ok() {
                    break ("superseded", None);
                }

                let resolved = resolver(key.clone()).await;
                if resolved.contains(&target_ip) {
                    let ms = started.elapsed().as_millis() as i64;
                    tracing::info!(
                        domain = %key,
                        target_ip = %target_str,
                        delay_ms = ms,
                        "DNS 传播本机已生效"
                    );
                    break ("success", Some(ms));
                }

                if started.elapsed() >= max_wait {
                    tracing::warn!(
                        domain = %key,
                        target_ip = %target_str,
                        wait_secs = max_wait.as_secs(),
                        "DNS 传播等待超时"
                    );
                    break ("timeout", None);
                }

                tokio::select! {
                    _ = &mut rx => {
                        break ("superseded", None);
                    }
                    _ = tokio::time::sleep(poll_interval) => {}
                }
            };

            let _ = db.insert_dns_propagation(&NewDnsPropagationRecord {
                ts,
                provider,
                domain: key.clone(),
                target_ip: target_str,
                ttl,
                delay_ms,
                status: status.to_string(),
            });

            if status != "superseded" {
                let mut guard = active.lock().unwrap_or_else(|p| p.into_inner());
                guard.remove(&key);
            }
        });
    }
}

async fn system_resolve_ipv4(domain: String) -> Vec<IpAddr> {
    match tokio::net::lookup_host((domain.as_str(), 0)).await {
        Ok(addrs) => addrs.map(|s| s.ip()).filter(|ip| ip.is_ipv4()).collect(),
        Err(_) => Vec::new(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DomainPropagationStats {
    pub domain: String,
    pub total: usize,
    pub success: usize,
    pub timeout: usize,
    pub superseded: usize,
    pub min_ms: Option<f64>,
    pub median_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub max_ms: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PropagationSummary {
    pub overall: DomainPropagationStats,
    pub by_domain: Vec<DomainPropagationStats>,
}

pub fn compute_propagation_summary(records: &[DnsPropagationRecord]) -> PropagationSummary {
    let overall = build_domain_stats("全部", records);

    let mut grouped: HashMap<String, Vec<DnsPropagationRecord>> = HashMap::new();
    for r in records {
        grouped
            .entry(r.domain.to_ascii_lowercase())
            .or_default()
            .push(r.clone());
    }

    let mut by_domain: Vec<DomainPropagationStats> = grouped
        .into_iter()
        .map(|(dom, list)| build_domain_stats(&dom, &list))
        .collect();
    by_domain.sort_by(|a, b| a.domain.cmp(&b.domain));

    PropagationSummary { overall, by_domain }
}

fn build_domain_stats(label: &str, list: &[DnsPropagationRecord]) -> DomainPropagationStats {
    let mut delays: Vec<f64> = list
        .iter()
        .filter(|r| r.status == "success")
        .filter_map(|r| r.delay_ms.map(|v| v as f64))
        .collect();
    delays.sort_by(|a, b| a.total_cmp(b));

    let success = list.iter().filter(|r| r.status == "success").count();
    let timeout = list.iter().filter(|r| r.status == "timeout").count();
    let superseded = list.iter().filter(|r| r.status == "superseded").count();

    DomainPropagationStats {
        domain: label.to_string(),
        total: list.len(),
        success,
        timeout,
        superseded,
        min_ms: delays.first().copied(),
        median_ms: median(&delays),
        p95_ms: percentile(&delays, 0.95),
        max_ms: delays.last().copied(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn tracks_success_and_superseded_records_in_sqlite() {
        let db = Database::open_in_memory().unwrap();
        let tracker = PropagationTracker::new(db.clone());
        let ip1 = IpAddr::V4(Ipv4Addr::new(104, 16, 1, 1));
        let ip2 = IpAddr::V4(Ipv4Addr::new(104, 16, 1, 2));

        // 1st update never resolves before being superseded
        tracker.notify_with_resolver(
            "Cloudflare".into(),
            "site.example.com".into(),
            ip1,
            60,
            Duration::from_millis(20),
            Duration::from_secs(5),
            Arc::new(move |_| async move { vec![] }),
        );
        tokio::time::sleep(Duration::from_millis(30)).await;

        // 2nd update supersedes 1st and succeeds on 2nd poll
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_bg = Arc::clone(&attempts);
        tracker.notify_with_resolver(
            "Cloudflare".into(),
            "site.example.com".into(),
            ip2,
            60,
            Duration::from_millis(20),
            Duration::from_secs(5),
            Arc::new(move |_| {
                let c = attempts_bg.fetch_add(1, Ordering::SeqCst);
                async move {
                    if c >= 1 { vec![ip2] } else { vec![ip1] }
                }
            }),
        );

        tokio::time::sleep(Duration::from_millis(120)).await;
        let rows = db.list_dns_propagations(10).unwrap();
        assert_eq!(rows.len(), 2);
        let statuses: Vec<&str> = rows.iter().map(|r| r.status.as_str()).collect();
        assert!(statuses.contains(&"superseded"));
        assert!(statuses.contains(&"success"));

        let summary = compute_propagation_summary(&rows);
        assert_eq!(summary.overall.success, 1);
        assert_eq!(summary.overall.superseded, 1);
        assert!(summary.overall.median_ms.is_some());
    }
}
