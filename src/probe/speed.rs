use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ::http::{Response, StatusCode};
use anyhow::{Context, Result, anyhow};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::client::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::ClientConfig;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use url::Url;

use crate::probe::{
    build_get_request, default_tls_config, extract_target_parts, parse_cf_ray,
};

pub const DEFAULT_SPEEDTEST_MAX_BYTES: usize = 4 * 1024 * 1024;
pub const MIN_VALID_SPEEDTEST_BYTES: usize = 64 * 1024;
pub const SPEEDTEST_WARMUP_BYTES: usize = 128 * 1024;
pub const MIN_STEADY_WINDOW_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub enum SpeedTestOutcome {
    Success {
        mbps: f64,
        bytes_read: usize,
        duration: Duration,
        colo: Option<String>,
    },
    /// 404, SPA `text/html` fallback page, or payload < 64 KiB — indicates missing speedtest asset.
    Missing { reason: String },
    /// Network timeout, idle stall, non-200 status, or TLS/TCP error.
    Failed {
        reason: String,
        should_backoff: bool,
    },
}

#[derive(Clone)]
pub struct SpeedTester {
    speedtest_url: Url,
    port_override: Option<u16>,
    total_timeout: Duration,
    idle_timeout: Duration,
    max_bytes: usize,
    extra_headers: Vec<(String, String)>,
    tls_config: Arc<ClientConfig>,
}

impl SpeedTester {
    pub fn new(
        speedtest_url: Url,
        total_timeout: Duration,
        idle_timeout: Duration,
        extra_headers: Vec<(String, String)>,
    ) -> Result<Self> {
        Ok(Self {
            speedtest_url,
            port_override: None,
            total_timeout,
            idle_timeout,
            max_bytes: DEFAULT_SPEEDTEST_MAX_BYTES,
            extra_headers,
            tls_config: default_tls_config()?,
        })
    }

    pub fn with_tls_config(mut self, tls_config: Arc<ClientConfig>) -> Self {
        self.tls_config = tls_config;
        self
    }

    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    pub fn with_port_override(mut self, port: u16) -> Self {
        self.port_override = Some(port);
        self
    }

    pub fn speedtest_url(&self) -> &Url {
        &self.speedtest_url
    }

    pub async fn run(&self, ip: IpAddr) -> SpeedTestOutcome {
        let deadline = Instant::now() + self.total_timeout;

        let resp = match self.send_request(ip, deadline).await {
            Ok(r) => r,
            Err(e) => {
                return SpeedTestOutcome::Failed {
                    reason: e.to_string(),
                    should_backoff: false,
                };
            }
        };

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return SpeedTestOutcome::Missing {
                reason: "HTTP 404 Not Found".to_string(),
            };
        }
        if status != StatusCode::OK {
            let should_backoff =
                status == StatusCode::FORBIDDEN || status == StatusCode::TOO_MANY_REQUESTS;
            return SpeedTestOutcome::Failed {
                reason: format!(
                    "HTTP {} {}",
                    status.as_u16(),
                    status.canonical_reason().unwrap_or("")
                )
                .trim()
                .to_string(),
                should_backoff,
            };
        }

        let colo = resp
            .headers()
            .get("cf-ray")
            .and_then(|v| v.to_str().ok())
            .and_then(parse_cf_ray);

        // SPA fallback detection: if URL doesn't expect HTML, `text/html` means missing payload
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if is_spa_html_fallback(self.speedtest_url.path(), content_type) {
            return SpeedTestOutcome::Missing {
                reason: format!(
                    "响应类型为 text/html，疑似 SPA 回退页或测速文件缺失（{}）",
                    self.speedtest_url.path()
                ),
            };
        }

        let mut body = resp.into_body();
        let mut bytes_read = 0usize;
        let dl_start = Instant::now();
        let mut warmup_anchor: Option<(usize, Instant)> = None;

        while bytes_read < self.max_bytes {
            let remaining_total = deadline.saturating_duration_since(Instant::now());
            if remaining_total.is_zero() {
                // If we already downloaded enough valid bytes before hitting total timeout,
                // compute real throughput instead of discarding good partial download?
                // Wait: match battle-tested legacy behavior: hitting total timeout before EOF/cap is timeout failure
                return SpeedTestOutcome::Failed {
                    reason: format!("下载测速总超时 (>{}ms)", self.total_timeout.as_millis()),
                    should_backoff: false,
                };
            }

            let step_wait = remaining_total.min(self.idle_timeout);
            let is_idle_bound = self.idle_timeout < remaining_total;

            match timeout(step_wait, body.frame()).await {
                Ok(Some(Ok(frame))) => {
                    if let Some(chunk) = frame.data_ref() {
                        bytes_read += chunk.len();
                        if warmup_anchor.is_none() && bytes_read >= SPEEDTEST_WARMUP_BYTES {
                            warmup_anchor = Some((bytes_read, Instant::now()));
                        }
                    }
                }
                Ok(Some(Err(e))) => {
                    return SpeedTestOutcome::Failed {
                        reason: format!("读取测速流失败: {e}"),
                        should_backoff: false,
                    };
                }
                Ok(None) => break,
                Err(_) => {
                    let msg = if is_idle_bound {
                        format!(
                            "下载测速读取空闲超时 (>{}ms)",
                            self.idle_timeout.as_millis()
                        )
                    } else {
                        format!("下载测速总超时 (>{}ms)", self.total_timeout.as_millis())
                    };
                    return SpeedTestOutcome::Failed {
                        reason: msg,
                        should_backoff: false,
                    };
                }
            }
        }

        let dl_end = Instant::now();
        let duration = dl_end.saturating_duration_since(dl_start);
        if bytes_read == 0 || duration.is_zero() {
            return SpeedTestOutcome::Failed {
                reason: format!("未读取到测速数据 (bytes={bytes_read})"),
                should_backoff: false,
            };
        }

        if bytes_read < MIN_VALID_SPEEDTEST_BYTES {
            return SpeedTestOutcome::Missing {
                reason: format!(
                    "测速载荷过小（{}B < {}KB），疑似文件缺失或异常响应",
                    bytes_read,
                    MIN_VALID_SPEEDTEST_BYTES / 1024
                ),
            };
        }

        let steady_window = warmup_anchor.and_then(|(warmup_bytes, warmup_instant)| {
            let steady_bytes = bytes_read.saturating_sub(warmup_bytes);
            let steady_elapsed = dl_end.saturating_duration_since(warmup_instant);
            (steady_bytes >= MIN_STEADY_WINDOW_BYTES
                && steady_elapsed >= Duration::from_millis(20))
            .then_some((steady_bytes, steady_elapsed))
        });
        let mbps = if let Some((steady_bytes, steady_elapsed)) = steady_window {
            (steady_bytes as f64 * 8.0) / steady_elapsed.as_secs_f64() / 1_000_000.0
        } else {
            (bytes_read as f64 * 8.0) / duration.as_secs_f64() / 1_000_000.0
        };
        SpeedTestOutcome::Success {
            mbps,
            bytes_read,
            duration,
            colo,
        }
    }

    async fn send_request(&self, ip: IpAddr, deadline: Instant) -> Result<Response<Incoming>> {
        let (is_https, _host, default_port, server_name) =
            extract_target_parts(&self.speedtest_url)?;
        let port = self.port_override.unwrap_or(default_port);
        let addr = SocketAddr::new(ip, port);

        let rem = || -> Result<Duration> {
            let d = deadline.saturating_duration_since(Instant::now());
            if d.is_zero() {
                Err(anyhow!(
                    "下载测速总超时 (>{}ms)",
                    self.total_timeout.as_millis()
                ))
            } else {
                Ok(d)
            }
        };

        let tcp = timeout(rem()?, TcpStream::connect(addr))
            .await
            .map_err(|_| anyhow!("TCP 连接超时"))?
            .with_context(|| format!("TCP 连接失败: {addr}"))?;
        let _ = tcp.set_nodelay(true);

        if !is_https {
            let io = TokioIo::new(tcp);
            let (mut sender, conn) = timeout(rem()?, http1::handshake(io))
                .await
                .map_err(|_| anyhow!("HTTP/1.1 握手超时"))?
                .context("HTTP/1.1 握手失败")?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            let req = build_get_request(&self.speedtest_url, false, &self.extra_headers)?;
            return timeout(rem()?, sender.send_request(req))
                .await
                .map_err(|_| anyhow!("发送测速请求超时"))?
                .context("发送测速请求失败");
        }

        let connector = TlsConnector::from(Arc::clone(&self.tls_config));
        let tls = timeout(rem()?, connector.connect(server_name, tcp))
            .await
            .map_err(|_| anyhow!("TLS 握手超时"))?
            .context("TLS 握手失败")?;
        let is_h2 = tls.get_ref().1.alpn_protocol() == Some(b"h2");
        let io = TokioIo::new(tls);

        if is_h2 {
            let (mut sender, conn) =
                timeout(rem()?, http2::handshake(TokioExecutor::new(), io))
                    .await
                    .map_err(|_| anyhow!("HTTP/2 握手超时"))?
                    .context("HTTP/2 握手失败")?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            let req = build_get_request(&self.speedtest_url, true, &self.extra_headers)?;
            timeout(rem()?, sender.send_request(req))
                .await
                .map_err(|_| anyhow!("发送测速请求超时"))?
                .context("发送测速请求失败")
        } else {
            let (mut sender, conn) = timeout(rem()?, http1::handshake(io))
                .await
                .map_err(|_| anyhow!("HTTP/1.1 握手超时"))?
                .context("HTTP/1.1 握手失败")?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            let req = build_get_request(&self.speedtest_url, false, &self.extra_headers)?;
            timeout(rem()?, sender.send_request(req))
                .await
                .map_err(|_| anyhow!("发送测速请求超时"))?
                .context("发送测速请求失败")
        }
    }
}

pub fn is_spa_html_fallback(path: &str, content_type: &str) -> bool {
    let lower_path = path.to_ascii_lowercase();
    let expects_html =
        lower_path == "/" || lower_path.ends_with(".html") || lower_path.ends_with(".htm");
    if expects_html {
        return false;
    }
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    media_type == "text/html"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use bytes::Bytes;
    use http_body_util::Full;
    use hyper::body::{Body, Frame};
    use hyper::service::service_fn;
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    use crate::probe::http::test_support::make_test_tls_pair;

    struct MpscBody {
        rx: tokio::sync::mpsc::Receiver<Result<Frame<Bytes>, std::io::Error>>,
    }

    impl Body for MpscBody {
        type Data = Bytes;
        type Error = std::io::Error;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
            self.rx.poll_recv(cx)
        }
    }

    async fn spawn_speed_server(
        content_type: &'static str,
        payload_len: usize,
        status: StatusCode,
        stall_ms: Option<u64>,
    ) -> (u16, Arc<ClientConfig>, tokio::task::JoinHandle<()>) {
        let (server_cfg, client_cfg) =
            make_test_tls_pair("speed.test.local", vec![b"http/1.1".to_vec()]);
        let acceptor = TlsAcceptor::from(server_cfg);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let handle = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let io = TokioIo::new(tls);
                    let svc = service_fn(move |_req: hyper::Request<Incoming>| async move {
                        if let Some(delay) = stall_ms {
                            let (tx, rx) = tokio::sync::mpsc::channel::<
                                Result<Frame<Bytes>, std::io::Error>,
                            >(2);
                            tokio::spawn(async move {
                                let _ = tx
                                    .send(Ok(Frame::data(Bytes::from(vec![b'a'; 1024]))))
                                    .await;
                                tokio::time::sleep(Duration::from_millis(delay)).await;
                                let _ = tx
                                    .send(Ok(Frame::data(Bytes::from(vec![b'b'; 1024]))))
                                    .await;
                            });
                            let resp = Response::builder()
                                .status(status)
                                .header("content-type", content_type)
                                .header("cf-ray", "123456-SIN")
                                .body(http_body_util::BodyExt::boxed(MpscBody { rx }))
                                .unwrap();
                            Ok::<_, std::convert::Infallible>(resp)
                        } else {
                            let body = Full::new(Bytes::from(vec![b'x'; payload_len]))
                                .map_err(|never| match never {});
                            let resp = Response::builder()
                                .status(status)
                                .header("content-type", content_type)
                                .header("cf-ray", "123456-HKG")
                                .body(body.boxed())
                                .unwrap();
                            Ok::<_, std::convert::Infallible>(resp)
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(io, svc)
                        .await;
                });
            }
        });

        (port, client_cfg, handle)
    }

    #[tokio::test]
    async fn speedtest_measures_valid_payload_and_respects_max_bytes() {
        let (port, client_cfg, server) = spawn_speed_server(
            "application/octet-stream",
            512 * 1024,
            StatusCode::OK,
            None,
        )
        .await;
        let url = Url::parse(&format!("https://speed.test.local:{port}/speedtest")).unwrap();
        let tester = SpeedTester::new(
            url,
            Duration::from_secs(5),
            Duration::from_secs(2),
            vec![],
        )
        .unwrap()
        .with_tls_config(client_cfg)
        .with_max_bytes(256 * 1024);

        match tester.run(IpAddr::V4(Ipv4Addr::LOCALHOST)).await {
            SpeedTestOutcome::Success {
                mbps,
                bytes_read,
                colo,
                ..
            } => {
                assert!(mbps > 0.0);
                assert!(bytes_read >= 256 * 1024);
                assert_eq!(colo.as_deref(), Some("HKG"));
            }
            other => panic!("expected Success, got {other:?}"),
        }
        server.abort();
    }

    #[tokio::test]
    async fn speedtest_detects_spa_html_and_small_payload_as_missing() {
        // SPA text/html fallback
        let (port, client_cfg, server) = spawn_speed_server(
            "text/html; charset=utf-8",
            128 * 1024,
            StatusCode::OK,
            None,
        )
        .await;
        let url = Url::parse(&format!("https://speed.test.local:{port}/speedtest")).unwrap();
        let tester = SpeedTester::new(url, Duration::from_secs(5), Duration::from_secs(2), vec![])
            .unwrap()
            .with_tls_config(client_cfg);
        assert!(matches!(
            tester.run(IpAddr::V4(Ipv4Addr::LOCALHOST)).await,
            SpeedTestOutcome::Missing { .. }
        ));
        server.abort();

        // Payload < 64KB
        let (port2, client_cfg2, server2) = spawn_speed_server(
            "application/octet-stream",
            16 * 1024,
            StatusCode::OK,
            None,
        )
        .await;
        let url2 = Url::parse(&format!("https://speed.test.local:{port2}/speedtest")).unwrap();
        let tester2 =
            SpeedTester::new(url2, Duration::from_secs(5), Duration::from_secs(2), vec![])
                .unwrap()
                .with_tls_config(client_cfg2);
        assert!(matches!(
            tester2.run(IpAddr::V4(Ipv4Addr::LOCALHOST)).await,
            SpeedTestOutcome::Missing { .. }
        ));
        server2.abort();
    }

    #[tokio::test]
    async fn speedtest_triggers_idle_timeout_on_stalled_stream() {
        let (port, client_cfg, server) = spawn_speed_server(
            "application/octet-stream",
            0,
            StatusCode::OK,
            Some(800),
        )
        .await;
        let url = Url::parse(&format!("https://speed.test.local:{port}/speedtest")).unwrap();
        let tester = SpeedTester::new(
            url,
            Duration::from_secs(5),
            Duration::from_millis(150),
            vec![],
        )
        .unwrap()
        .with_tls_config(client_cfg);

        match tester.run(IpAddr::V4(Ipv4Addr::LOCALHOST)).await {
            SpeedTestOutcome::Failed { reason, .. } => {
                assert!(reason.contains("空闲超时"), "unexpected reason: {reason}");
            }
            other => panic!("expected idle timeout Failed, got {other:?}"),
        }
        server.abort();
    }

    async fn spawn_paced_speed_server(
        chunks: Vec<(usize, u64)>,
    ) -> (u16, Arc<ClientConfig>, tokio::task::JoinHandle<()>) {
        let (server_cfg, client_cfg) =
            make_test_tls_pair("speed.test.local", vec![b"http/1.1".to_vec()]);
        let acceptor = TlsAcceptor::from(server_cfg);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let chunks = Arc::new(chunks);

        let handle = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                let chunks = Arc::clone(&chunks);
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let io = TokioIo::new(tls);
                    let svc = service_fn(move |_req: hyper::Request<Incoming>| {
                        let chunks = Arc::clone(&chunks);
                        async move {
                            let (tx, rx) = tokio::sync::mpsc::channel::<
                                Result<Frame<Bytes>, std::io::Error>,
                            >(8);
                            tokio::spawn(async move {
                                for &(len, delay_ms) in chunks.iter() {
                                    if delay_ms > 0 {
                                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                                    }
                                    if tx
                                        .send(Ok(Frame::data(Bytes::from(vec![b'z'; len]))))
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            });
                            let resp = Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/octet-stream")
                                .header("cf-ray", "789abc-SJC")
                                .body(http_body_util::BodyExt::boxed(MpscBody { rx }))
                                .unwrap();
                            Ok::<_, std::convert::Infallible>(resp)
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(io, svc)
                        .await;
                });
            }
        });

        (port, client_cfg, handle)
    }

    #[tokio::test]
    async fn speedtest_excludes_slow_start_warmup_and_falls_back_on_small_payload() {
        // 1. Payload >= 384 KiB (128 KiB slow-start warmup over ~420ms + 320 KiB steady over ~60ms):
        //    steady-state throughput must exclude the initial 128 KiB slow-start stall.
        let (port, client_cfg, server) = spawn_paced_speed_server(vec![
            (64 * 1024, 0),
            (64 * 1024, 420),
            (80 * 1024, 15),
            (80 * 1024, 15),
            (80 * 1024, 15),
            (80 * 1024, 15),
        ])
        .await;
        let url = Url::parse(&format!("https://speed.test.local:{port}/speedtest")).unwrap();
        let tester = SpeedTester::new(
            url,
            Duration::from_secs(5),
            Duration::from_secs(2),
            vec![],
        )
        .unwrap()
        .with_tls_config(client_cfg);

        match tester.run(IpAddr::V4(Ipv4Addr::LOCALHOST)).await {
            SpeedTestOutcome::Success {
                mbps,
                bytes_read,
                duration,
                colo,
            } => {
                assert_eq!(bytes_read, (128 + 320) * 1024);
                assert_eq!(colo.as_deref(), Some("SJC"));
                assert!(duration >= Duration::from_millis(450));
                let full_transfer_mbps =
                    (bytes_read as f64 * 8.0) / duration.as_secs_f64() / 1_000_000.0;
                assert!(
                    full_transfer_mbps < 10.0,
                    "full-transfer mbps should be dragged down by slow start, got {full_transfer_mbps}"
                );
                assert!(
                    mbps > full_transfer_mbps * 2.0 && mbps > 15.0,
                    "steady-state mbps ({mbps}) should reflect fast post-warmup window rather than full transfer ({full_transfer_mbps})"
                );
            }
            other => panic!("expected Success for 448 KiB paced stream, got {other:?}"),
        }
        server.abort();

        // 2. Smaller payload < 384 KiB (128 KiB warmup + 128 KiB post-warmup < 256 KiB steady window):
        //    must gracefully fall back to the full-transfer formula.
        let (port_small, client_cfg_small, server_small) = spawn_paced_speed_server(vec![
            (64 * 1024, 0),
            (64 * 1024, 300),
            (64 * 1024, 20),
            (64 * 1024, 20),
        ])
        .await;
        let url_small =
            Url::parse(&format!("https://speed.test.local:{port_small}/speedtest")).unwrap();
        let tester_small = SpeedTester::new(
            url_small,
            Duration::from_secs(5),
            Duration::from_secs(2),
            vec![],
        )
        .unwrap()
        .with_tls_config(client_cfg_small);

        match tester_small.run(IpAddr::V4(Ipv4Addr::LOCALHOST)).await {
            SpeedTestOutcome::Success {
                mbps,
                bytes_read,
                duration,
                ..
            } => {
                assert_eq!(bytes_read, 256 * 1024);
                let expected_full_mbps =
                    (bytes_read as f64 * 8.0) / duration.as_secs_f64() / 1_000_000.0;
                assert!(
                    (mbps - expected_full_mbps).abs() < 1e-6,
                    "expected fallback full-transfer mbps {expected_full_mbps}, got {mbps}"
                );
            }
            other => panic!("expected Success for 256 KiB fallback stream, got {other:?}"),
        }
        server_small.abort();
    }
}
