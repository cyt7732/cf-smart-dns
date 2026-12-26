use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio::time::timeout;

use crate::probe::duration_to_ms;
use crate::strategy::median;

#[derive(Debug, Clone)]
pub struct TcpPingConfig {
    pub port: u16,
    pub ping_count: usize,
    pub concurrency: usize,
    pub connect_timeout: Duration,
    /// If median successful TCP RTT is strictly below this threshold (ms), flag proxy anomaly.
    /// Set to `0.0` to disable proxy anomaly detection.
    pub proxy_anomaly_ms: f64,
}

impl Default for TcpPingConfig {
    fn default() -> Self {
        Self {
            port: 443,
            ping_count: 4,
            concurrency: 32,
            connect_timeout: Duration::from_millis(1000),
            proxy_anomaly_ms: 5.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TcpPingResult {
    pub ip: IpAddr,
    pub sent: usize,
    pub received: usize,
    pub avg_ms: f64,
    pub min_ms: f64,
}

impl TcpPingResult {
    pub fn loss_rate(&self) -> f64 {
        if self.sent == 0 {
            1.0
        } else {
            1.0 - (self.received as f64 / self.sent as f64)
        }
    }
}

#[derive(Debug, Clone)]
pub struct TcpScreenOutcome {
    pub results: Vec<TcpPingResult>,
    pub total_sampled: usize,
    pub responded_count: usize,
    pub median_ms: Option<f64>,
    /// True if median TCP RTT < `proxy_anomaly_ms` (transparent proxy / loopback suspected).
    pub proxy_anomaly: bool,
    pub elapsed: Duration,
}

impl TcpScreenOutcome {
    /// Return results that satisfy minimum received count (typically `ping_count - 1`).
    pub fn passed(&self, min_received: usize) -> Vec<&TcpPingResult> {
        self.results
            .iter()
            .filter(|r| r.received >= min_received)
            .collect()
    }
}

/// Concurrent direct-socket TCP fast screen (completely bypasses proxy env vars).
pub async fn run_tcp_screen(ips: &[IpAddr], cfg: &TcpPingConfig) -> TcpScreenOutcome {
    let started = Instant::now();
    if ips.is_empty() {
        return TcpScreenOutcome {
            results: Vec::new(),
            total_sampled: 0,
            responded_count: 0,
            median_ms: None,
            proxy_anomaly: false,
            elapsed: started.elapsed(),
        };
    }

    let sem = Arc::new(Semaphore::new(cfg.concurrency.max(1)));
    let ping_count = cfg.ping_count.max(1);
    let port = cfg.port;
    let connect_timeout = cfg.connect_timeout;

    let mut handles = Vec::with_capacity(ips.len());
    for &ip in ips {
        let permit_sem = Arc::clone(&sem);
        handles.push(tokio::spawn(async move {
            let _permit = permit_sem.acquire_owned().await.ok()?;
            probe_single_ip_tcp(ip, port, ping_count, connect_timeout).await
        }));
    }

    let mut results = Vec::new();
    for handle in handles {
        if let Ok(Some(res)) = handle.await {
            results.push(res);
        }
    }

    results.sort_by(|a, b| a.avg_ms.total_cmp(&b.avg_ms));

    let avgs: Vec<f64> = results.iter().map(|r| r.avg_ms).collect();
    let median_ms = median(&avgs);
    let responded_count = results.len();
    let proxy_anomaly = cfg.proxy_anomaly_ms > 0.0
        && responded_count > 0
        && median_ms.is_some_and(|m| m < cfg.proxy_anomaly_ms);

    TcpScreenOutcome {
        results,
        total_sampled: ips.len(),
        responded_count,
        median_ms,
        proxy_anomaly,
        elapsed: started.elapsed(),
    }
}

/// Direct single-IP TCP probe helper (also used by `--check`).
pub async fn probe_single_ip_tcp(
    ip: IpAddr,
    port: u16,
    ping_count: usize,
    connect_timeout: Duration,
) -> Option<TcpPingResult> {
    let addr = SocketAddr::new(ip, port);
    let mut received = 0usize;
    let mut sum_ms = 0.0f64;
    let mut min_ms = f64::INFINITY;

    for _ in 0..ping_count {
        let t0 = Instant::now();
        if let Ok(Ok(stream)) = timeout(connect_timeout, TcpStream::connect(addr)).await {
            let _ = stream.set_nodelay(true);
            let ms = duration_to_ms(t0.elapsed());
            received += 1;
            sum_ms += ms;
            if ms < min_ms {
                min_ms = ms;
            }
            drop(stream);
        }
    }

    if received == 0 {
        return None;
    }

    Some(TcpPingResult {
        ip,
        sent: ping_count,
        received,
        avg_ms: sum_ms / received as f64,
        min_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn tcp_screen_measures_local_listener_and_detects_proxy_anomaly() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let accept_task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                drop(stream);
            }
        });

        let cfg = TcpPingConfig {
            port,
            ping_count: 3,
            concurrency: 4,
            connect_timeout: Duration::from_millis(500),
            proxy_anomaly_ms: 5.0,
        };

        let outcome = run_tcp_screen(&[IpAddr::V4(Ipv4Addr::LOCALHOST)], &cfg).await;
        assert_eq!(outcome.total_sampled, 1);
        assert_eq!(outcome.responded_count, 1);
        assert_eq!(outcome.passed(3).len(), 1);
        // Loopback RTT is sub-millisecond (< 5ms), triggering proxy/loopback anomaly guard
        assert!(outcome.proxy_anomaly, "loopback RTT should trigger <5ms proxy guard");

        // Disabling proxy guard clears the flag
        let cfg_no_guard = TcpPingConfig {
            proxy_anomaly_ms: 0.0,
            ..cfg
        };
        let outcome2 = run_tcp_screen(&[IpAddr::V4(Ipv4Addr::LOCALHOST)], &cfg_no_guard).await;
        assert!(!outcome2.proxy_anomaly);

        accept_task.abort();
    }
}
