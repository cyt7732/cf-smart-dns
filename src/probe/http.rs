use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ::http::{Response, StatusCode};
use anyhow::{Context, Result, anyhow};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::body::Incoming;
use hyper::client::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rand::Rng;
use rustls::ClientConfig;
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use url::Url;

use crate::probe::{
    ColoFilter, build_get_request, default_tls_config, duration_to_ms, extract_target_parts,
    parse_cf_ray,
};
use crate::strategy::score::ProbeScore;

const MAX_DRAIN_BYTES_HTTP1: usize = 512 * 1024;

#[derive(Debug, Clone)]
pub struct ProbeStats {
    pub success: usize,
    pub total: usize,
    pub cold_succeeded: bool,
    pub cold_ms: f64,
    pub tcp_ms: Option<f64>,
    pub tls_ms: Option<f64>,
    pub ttfb_ms: Option<f64>,
    pub warm_ms: Vec<f64>,
    pub colo: Option<String>,
    pub error: Option<String>,
    pub skip_node: bool,
    pub should_backoff: bool,
}

impl ProbeStats {
    pub fn failed(total: usize, error: impl Into<String>, skip_node: bool, should_backoff: bool) -> Self {
        Self {
            success: 0,
            total,
            cold_succeeded: false,
            cold_ms: 0.0,
            tcp_ms: None,
            tls_ms: None,
            ttfb_ms: None,
            warm_ms: Vec::new(),
            colo: None,
            error: Some(error.into()),
            skip_node,
            should_backoff,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CoarseProbeResult {
    pub ip: IpAddr,
    pub colo: Option<String>,
    pub warm_score: f64,
    pub warm_ms: f64,
    pub cold_ms: f64,
    pub tcp_ms: Option<f64>,
    pub tls_ms: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct ColdProbeOutcome {
    pub samples_ms: Vec<f64>,
    pub colo: Option<String>,
    pub skip_node: bool,
}

enum ConnSender {
    Http1(http1::SendRequest<Empty<Bytes>>),
    Http2(http2::SendRequest<Empty<Bytes>>),
}

impl ConnSender {
    fn is_h2(&self) -> bool {
        matches!(self, Self::Http2(_))
    }

    fn is_closed(&self) -> bool {
        match self {
            Self::Http1(s) => s.is_closed(),
            Self::Http2(s) => s.is_closed(),
        }
    }

    async fn send(&mut self, req: ::http::Request<Empty<Bytes>>) -> Result<Response<Incoming>> {
        match self {
            Self::Http1(s) => {
                s.ready().await.context("HTTP/1.1 连接未就绪")?;
                s.send_request(req).await.context("发送 HTTP/1.1 请求失败")
            }
            Self::Http2(s) => {
                s.ready().await.context("HTTP/2 连接未就绪")?;
                s.send_request(req).await.context("发送 HTTP/2 请求失败")
            }
        }
    }
}

struct EstablishedConn {
    sender: ConnSender,
    tcp_ms: f64,
    tls_ms: Option<f64>,
}

#[derive(Clone)]
pub struct HttpProber {
    probe_url: Url,
    port_override: Option<u16>,
    timeout: Duration,
    extra_headers: Vec<(String, String)>,
    colo_filter: ColoFilter,
    tls_config: Arc<ClientConfig>,
}

impl HttpProber {
    pub fn new(
        probe_url: Url,
        timeout: Duration,
        extra_headers: Vec<(String, String)>,
        colo_filter: ColoFilter,
    ) -> Result<Self> {
        Ok(Self::with_shared_tls(
            probe_url,
            timeout,
            extra_headers,
            colo_filter,
            default_tls_config()?,
        ))
    }

    pub fn with_shared_tls(
        probe_url: Url,
        timeout: Duration,
        extra_headers: Vec<(String, String)>,
        colo_filter: ColoFilter,
        tls_config: Arc<ClientConfig>,
    ) -> Self {
        Self {
            probe_url,
            port_override: None,
            timeout,
            extra_headers,
            colo_filter,
            tls_config,
        }
    }

    pub fn with_tls_config(mut self, tls_config: Arc<ClientConfig>) -> Self {
        self.tls_config = tls_config;
        self
    }

    pub fn with_port_override(mut self, port: u16) -> Self {
        self.port_override = Some(port);
        self
    }

    pub fn probe_url(&self) -> &Url {
        &self.probe_url
    }

    /// Single-connection probe: 1 cold request (explicit TCP + TLS + TTFB + CF-RAY)
    /// followed by `ping_count - 1` warm requests over the SAME kept-alive connection.
    pub async fn probe_connection(
        &self,
        ip: IpAddr,
        ping_count: usize,
        min_interval: Duration,
        max_interval: Duration,
        min_required_success: usize,
    ) -> ProbeStats {
        let total = ping_count.max(1);
        let mut success = 0usize;
        let mut cold_succeeded = false;
        let mut cold_ms = 0.0f64;
        let mut tcp_ms = None;
        let mut tls_ms = None;
        let mut ttfb_ms = None;
        let mut warm_ms = Vec::with_capacity(total.saturating_sub(1));
        let mut colo: Option<String> = None;
        let mut last_error: Option<String> = None;
        let mut skip_node = false;
        let mut should_backoff = false;

        let mut conn_opt: Option<EstablishedConn> = None;

        for i in 0..total {
            let need_connect = conn_opt
                .as_ref()
                .is_none_or(|c| c.sender.is_closed());

            if need_connect {
                let t_conn_start = Instant::now();
                match self.connect(ip).await {
                    Ok(conn) => {
                        if tcp_ms.is_none() {
                            tcp_ms = Some(conn.tcp_ms);
                            tls_ms = conn.tls_ms;
                        }
                        conn_opt = Some(conn);
                        let _ = t_conn_start;
                    }
                    Err(e) => {
                        last_error = Some(e.to_string());
                        conn_opt = None;
                        let remaining = total - 1 - i;
                        if min_required_success > 0 && success + remaining < min_required_success {
                            break;
                        }
                        if i < total - 1 {
                            sleep_jitter(min_interval, max_interval).await;
                        }
                        continue;
                    }
                }
            }

            let conn = conn_opt.as_mut().expect("connection established");
            let is_h2 = conn.sender.is_h2();
            let req = match build_get_request(&self.probe_url, is_h2, &self.extra_headers) {
                Ok(r) => r,
                Err(e) => {
                    return ProbeStats::failed(total, e.to_string(), false, false);
                }
            };

            let t_req = Instant::now();
            let send_res = timeout(self.timeout, conn.sender.send(req)).await;
            match send_res {
                Ok(Ok(resp)) => {
                    let req_elapsed_ms = duration_to_ms(t_req.elapsed());
                    let status = resp.status();

                    if colo.is_none() {
                        colo = resp
                            .headers()
                            .get("cf-ray")
                            .and_then(|v| v.to_str().ok())
                            .and_then(parse_cf_ray);
                    }

                    // Drain HTTP/1.1 body so keep-alive connection stays reusable for warm probes
                    if !is_h2 {
                        let keep_open = drain_http1_body(resp, self.timeout).await;
                        if !keep_open {
                            conn_opt = None;
                        }
                    } else {
                        drop(resp);
                    }

                    if is_valid_status(status) {
                        if i == 0
                            && self.colo_filter.is_active()
                            && let Err(reason) = self.colo_filter.check(colo.as_deref())
                        {
                            return ProbeStats {
                                success,
                                total,
                                cold_succeeded: false,
                                cold_ms: 0.0,
                                tcp_ms,
                                tls_ms,
                                ttfb_ms: Some(req_elapsed_ms),
                                warm_ms,
                                colo,
                                error: Some(reason),
                                skip_node: true,
                                should_backoff: false,
                            };
                        }

                        success += 1;
                        if i == 0 {
                            ttfb_ms = Some(req_elapsed_ms);
                            cold_ms = tcp_ms.unwrap_or(0.0)
                                + tls_ms.unwrap_or(0.0)
                                + req_elapsed_ms;
                            cold_succeeded = true;
                        } else {
                            warm_ms.push(req_elapsed_ms);
                        }
                    } else {
                        let err_msg = format!("HTTP {} {}", status.as_u16(), status.canonical_reason().unwrap_or(""));
                        last_error = Some(err_msg.trim().to_string());
                        if status == StatusCode::FORBIDDEN {
                            skip_node = true;
                            break;
                        }
                        if status == StatusCode::TOO_MANY_REQUESTS {
                            should_backoff = true;
                            break;
                        }
                    }
                }
                Ok(Err(e)) => {
                    last_error = Some(e.to_string());
                    conn_opt = None;
                }
                Err(_) => {
                    last_error = Some(format!("HTTP 探测超时 (>{}ms)", self.timeout.as_millis()));
                    conn_opt = None;
                }
            }

            let remaining = total - 1 - i;
            if min_required_success > 0 && success + remaining < min_required_success {
                break;
            }

            if i < total - 1 {
                sleep_jitter(min_interval, max_interval).await;
            }
        }

        ProbeStats {
            success,
            total,
            cold_succeeded,
            cold_ms,
            tcp_ms,
            tls_ms,
            ttfb_ms,
            warm_ms,
            colo,
            error: last_error,
            skip_node,
            should_backoff,
        }
    }

    /// Independent fresh-connection cold probes (for optional extra cold-start observation).
    pub async fn cold_probe(
        &self,
        ip: IpAddr,
        count: usize,
        interval: Duration,
    ) -> ColdProbeOutcome {
        let mut samples_ms = Vec::with_capacity(count);
        let mut colo = None;
        let mut skip_node = false;

        for i in 0..count {
            let stats = self
                .probe_connection(ip, 1, Duration::ZERO, Duration::ZERO, 1)
                .await;
            if colo.is_none() {
                colo = stats.colo;
            }
            if stats.cold_succeeded && stats.cold_ms > 0.0 {
                samples_ms.push(stats.cold_ms);
            } else if stats.skip_node {
                skip_node = true;
                break;
            }
            if i + 1 < count && !interval.is_zero() {
                tokio::time::sleep(interval).await;
            }
        }

        ColdProbeOutcome {
            samples_ms,
            colo,
            skip_node,
        }
    }

    /// Concurrent coarse screening (Spec §3.4):
    /// 6-way concurrent, 1 cold + 1 warm, **purely sorted by WarmScore ascending** (no cold tiering).
    pub async fn coarse_screen(
        &self,
        candidates: &[IpAddr],
        concurrency: usize,
        probe_interval: Duration,
    ) -> Vec<CoarseProbeResult> {
        let sem = Arc::new(Semaphore::new(concurrency.max(1)));
        let mut handles = Vec::with_capacity(candidates.len());

        for &ip in candidates {
            let prober = self.clone();
            let permit_sem = Arc::clone(&sem);
            handles.push(tokio::spawn(async move {
                let _permit = permit_sem.acquire_owned().await.ok()?;
                let stats = prober
                    .probe_connection(ip, 2, probe_interval, probe_interval, 2)
                    .await;
                if stats.skip_node || stats.should_backoff || stats.success < 2 {
                    return None;
                }
                let scored = ProbeScore::compute(&stats);
                if !scored.valid {
                    return None;
                }
                Some(CoarseProbeResult {
                    ip,
                    colo: stats.colo,
                    warm_score: scored.score,
                    warm_ms: scored.warm_ms,
                    cold_ms: scored.cold_ms,
                    tcp_ms: stats.tcp_ms,
                    tls_ms: stats.tls_ms,
                })
            }));
        }

        let mut passed = Vec::new();
        for handle in handles {
            if let Ok(Some(item)) = handle.await {
                passed.push(item);
            }
        }

        rank_coarse_pure_warm(&mut passed);
        passed
    }

    async fn connect(&self, ip: IpAddr) -> Result<EstablishedConn> {
        let (is_https, _host, default_port, server_name) = extract_target_parts(&self.probe_url)?;
        let port = self.port_override.unwrap_or(default_port);
        let addr = SocketAddr::new(ip, port);

        let t_tcp = Instant::now();
        let tcp = timeout(self.timeout, TcpStream::connect(addr))
            .await
            .map_err(|_| anyhow!("TCP 连接超时 (>{}ms)", self.timeout.as_millis()))?
            .with_context(|| format!("TCP 连接失败: {addr}"))?;
        let _ = tcp.set_nodelay(true);
        let tcp_ms = duration_to_ms(t_tcp.elapsed());

        if !is_https {
            let io = TokioIo::new(tcp);
            let (sender, conn) = timeout(self.timeout, http1::handshake(io))
                .await
                .map_err(|_| anyhow!("HTTP/1.1 握手超时"))?
                .context("HTTP/1.1 握手失败")?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            return Ok(EstablishedConn {
                sender: ConnSender::Http1(sender),
                tcp_ms,
                tls_ms: None,
            });
        }

        let t_tls = Instant::now();
        let connector = TlsConnector::from(Arc::clone(&self.tls_config));
        let tls_stream = timeout(self.timeout, connector.connect(server_name, tcp))
            .await
            .map_err(|_| anyhow!("TLS 握手超时 (>{}ms)", self.timeout.as_millis()))?
            .context("TLS 握手失败")?;
        let tls_ms = duration_to_ms(t_tls.elapsed());

        let is_h2 = tls_stream.get_ref().1.alpn_protocol() == Some(b"h2");
        let io = TokioIo::new(tls_stream);

        let sender = if is_h2 {
            let (sender, conn) = timeout(
                self.timeout,
                http2::handshake(TokioExecutor::new(), io),
            )
            .await
            .map_err(|_| anyhow!("HTTP/2 握手超时"))?
            .context("HTTP/2 握手失败")?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            ConnSender::Http2(sender)
        } else {
            let (sender, conn) = timeout(self.timeout, http1::handshake(io))
                .await
                .map_err(|_| anyhow!("HTTP/1.1 握手超时"))?
                .context("HTTP/1.1 握手失败")?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            ConnSender::Http1(sender)
        };

        Ok(EstablishedConn {
            sender,
            tcp_ms,
            tls_ms: Some(tls_ms),
        })
    }
}

/// Spec §3.4: Coarse ranking purely sorts by `warm_score` ascending (zero cold-start tier bias).
pub fn rank_coarse_pure_warm(items: &mut [CoarseProbeResult]) {
    items.sort_by(|a, b| a.warm_score.total_cmp(&b.warm_score));
}

fn is_valid_status(status: StatusCode) -> bool {
    let code = status.as_u16();
    (200..400).contains(&code)
}

async fn drain_http1_body(resp: Response<Incoming>, max_wait: Duration) -> bool {
    let mut body = resp.into_body();
    let mut read = 0usize;
    let deadline = Instant::now() + max_wait;

    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return false;
        }
        match timeout(rem, body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    read += data.len();
                    if read > MAX_DRAIN_BYTES_HTTP1 {
                        return false;
                    }
                }
            }
            Ok(Some(Err(_))) => return false,
            Ok(None) => return true,
            Err(_) => return false,
        }
    }
}

async fn sleep_jitter(min: Duration, max: Duration) {
    if min.is_zero() && max.is_zero() {
        return;
    }
    let dur = if max <= min {
        min
    } else {
        let lo = min.as_millis() as u64;
        let hi = max.as_millis() as u64;
        let ms = rand::thread_rng().gen_range(lo..=hi);
        Duration::from_millis(ms)
    };
    if !dur.is_zero() {
        tokio::time::sleep(dur).await;
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::Arc;

    use rcgen::generate_simple_self_signed;
    use rustls::{ClientConfig, RootCertStore, ServerConfig};
    use rustls_pki_types::{CertificateDer, PrivateKeyDer};

    pub fn make_test_tls_pair(
        domain: &str,
        alpn: Vec<Vec<u8>>,
    ) -> (Arc<ServerConfig>, Arc<ClientConfig>) {
        let certified = generate_simple_self_signed(vec![domain.to_string()]).unwrap();
        let cert_der: CertificateDer<'static> = certified.cert.der().clone();
        let key_der = PrivateKeyDer::Pkcs8(certified.key_pair.serialize_der().into());

        let provider = crate::probe::crypto_provider();
        let mut server = ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der.clone()], key_der)
            .unwrap();
        server.alpn_protocols = alpn.clone();

        let mut roots = RootCertStore::empty();
        roots.add(cert_der).unwrap();
        let mut client = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        client.alpn_protocols = alpn;

        (Arc::new(server), Arc::new(client))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use http_body_util::Full;
    use hyper::service::service_fn;
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    async fn spawn_mock_tls_server(
        alpn: Vec<Vec<u8>>,
        colo: &'static str,
        status: StatusCode,
    ) -> (u16, Arc<ClientConfig>, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let (server_cfg, client_cfg) = test_support::make_test_tls_pair("edge.test.local", alpn);
        let acceptor = TlsAcceptor::from(server_cfg);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let conn_count = Arc::new(AtomicUsize::new(0));
        let conn_count_bg = Arc::clone(&conn_count);

        let handle = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    break;
                };
                conn_count_bg.fetch_add(1, Ordering::SeqCst);
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let is_h2 = tls.get_ref().1.alpn_protocol() == Some(b"h2");
                    let io = TokioIo::new(tls);
                    let svc = service_fn(move |_req: hyper::Request<Incoming>| async move {
                        let resp = Response::builder()
                            .status(status)
                            .header("cf-ray", format!("9123456789abcdef-{colo}"))
                            .body(Full::new(Bytes::from_static(b"ok")))
                            .unwrap();
                        Ok::<_, std::convert::Infallible>(resp)
                    });
                    if is_h2 {
                        let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                            .serve_connection(io, svc)
                            .await;
                    } else {
                        let _ = hyper::server::conn::http1::Builder::new()
                            .keep_alive(true)
                            .serve_connection(io, svc)
                            .await;
                    }
                });
            }
        });

        (port, client_cfg, conn_count, handle)
    }

    #[tokio::test]
    async fn single_connection_h2_splits_timings_reuses_conn_and_parses_cfray() {
        let (port, client_cfg, conn_count, server) =
            spawn_mock_tls_server(vec![b"h2".to_vec()], "HKG", StatusCode::OK).await;

        let url = Url::parse(&format!("https://edge.test.local:{port}/")).unwrap();
        let prober = HttpProber::new(url, Duration::from_secs(3), vec![], ColoFilter::default())
            .unwrap()
            .with_tls_config(client_cfg);

        let stats = prober
            .probe_connection(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                5,
                Duration::ZERO,
                Duration::ZERO,
                4,
            )
            .await;

        assert_eq!(stats.success, 5);
        assert!(stats.cold_succeeded);
        assert!(stats.tcp_ms.is_some());
        assert!(stats.tls_ms.is_some());
        assert!(stats.ttfb_ms.is_some());
        assert_eq!(stats.warm_ms.len(), 4);
        assert_eq!(stats.colo.as_deref(), Some("HKG"));
        assert!(!stats.skip_node);
        // Critical invariant: all 5 probes ran over ONE single TCP/TLS connection!
        assert_eq!(conn_count.load(Ordering::SeqCst), 1);

        server.abort();
    }

    #[tokio::test]
    async fn with_shared_tls_reuses_exact_arc_and_probes_https_cleanly() {
        let (port, client_cfg, conn_count, server) =
            spawn_mock_tls_server(vec![b"h2".to_vec()], "SIN", StatusCode::OK).await;

        let url = Url::parse(&format!("https://edge.test.local:{port}/")).unwrap();
        let prober_a = HttpProber::with_shared_tls(
            url.clone(),
            Duration::from_secs(3),
            vec![],
            ColoFilter::default(),
            Arc::clone(&client_cfg),
        );
        let prober_b = HttpProber::with_shared_tls(
            url,
            Duration::from_secs(3),
            vec![],
            ColoFilter::default(),
            Arc::clone(&client_cfg),
        );

        assert!(Arc::ptr_eq(&prober_a.tls_config, &client_cfg));
        assert!(Arc::ptr_eq(&prober_a.tls_config, &prober_b.tls_config));

        for prober in [&prober_a, &prober_b] {
            let stats = prober
                .probe_connection(
                    IpAddr::V4(Ipv4Addr::LOCALHOST),
                    3,
                    Duration::ZERO,
                    Duration::ZERO,
                    2,
                )
                .await;
            assert_eq!(stats.success, 3);
            assert!(stats.cold_succeeded);
            assert!(stats.tcp_ms.is_some());
            assert!(stats.tls_ms.is_some());
            assert!(stats.ttfb_ms.is_some());
            assert_eq!(stats.warm_ms.len(), 2);
            assert_eq!(stats.colo.as_deref(), Some("SIN"));
            assert!(!stats.skip_node);
        }

        assert_eq!(conn_count.load(Ordering::SeqCst), 2);

        server.abort();
    }

    #[tokio::test]
    async fn single_connection_http1_keepalive_reuses_conn() {
        let (port, client_cfg, conn_count, server) =
            spawn_mock_tls_server(vec![b"http/1.1".to_vec()], "NRT", StatusCode::OK).await;

        let url = Url::parse(&format!("https://edge.test.local:{port}/")).unwrap();
        let prober = HttpProber::new(url, Duration::from_secs(3), vec![], ColoFilter::default())
            .unwrap()
            .with_tls_config(client_cfg);

        let stats = prober
            .probe_connection(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                4,
                Duration::ZERO,
                Duration::ZERO,
                3,
            )
            .await;

        assert_eq!(stats.success, 4);
        assert_eq!(stats.warm_ms.len(), 3);
        assert_eq!(stats.colo.as_deref(), Some("NRT"));
        assert_eq!(conn_count.load(Ordering::SeqCst), 1);

        server.abort();
    }

    #[tokio::test]
    async fn colo_blocklist_and_403_skip_node() {
        let (port, client_cfg, _, server) =
            spawn_mock_tls_server(vec![b"h2".to_vec()], "SJC", StatusCode::OK).await;

        let url = Url::parse(&format!("https://edge.test.local:{port}/")).unwrap();
        let prober = HttpProber::new(
            url,
            Duration::from_secs(3),
            vec![],
            ColoFilter::new(vec![], vec!["SJC".into()]),
        )
        .unwrap()
        .with_tls_config(client_cfg);

        let stats = prober
            .probe_connection(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                5,
                Duration::ZERO,
                Duration::ZERO,
                4,
            )
            .await;
        assert!(stats.skip_node);
        assert_eq!(stats.success, 0);
        assert_eq!(stats.colo.as_deref(), Some("SJC"));
        server.abort();

        let (port403, client_cfg403, _, server403) =
            spawn_mock_tls_server(vec![b"h2".to_vec()], "HKG", StatusCode::FORBIDDEN).await;
        let url403 = Url::parse(&format!("https://edge.test.local:{port403}/")).unwrap();
        let prober403 =
            HttpProber::new(url403, Duration::from_secs(3), vec![], ColoFilter::default())
                .unwrap()
                .with_tls_config(client_cfg403);
        let stats403 = prober403
            .probe_connection(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                5,
                Duration::ZERO,
                Duration::ZERO,
                4,
            )
            .await;
        assert!(stats403.skip_node);
        assert!(!stats403.should_backoff);
        server403.abort();
    }

    #[test]
    fn coarse_rank_uses_pure_warm_score_without_cold_tiering() {
        let mut items = vec![
            CoarseProbeResult {
                ip: IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
                colo: Some("HKG".into()),
                warm_score: 120.0,
                warm_ms: 115.0,
                cold_ms: 350.0, // Fast cold, slower warm
                tcp_ms: Some(40.0),
                tls_ms: Some(90.0),
            },
            CoarseProbeResult {
                ip: IpAddr::V4(Ipv4Addr::new(1, 1, 1, 2)),
                colo: Some("NRT".into()),
                warm_score: 85.0,
                warm_ms: 82.0,
                cold_ms: 1400.0, // Slow cold, faster warm — MUST rank #1!
                tcp_ms: Some(42.0),
                tls_ms: Some(1200.0),
            },
        ];
        rank_coarse_pure_warm(&mut items);
        assert_eq!(items[0].ip, IpAddr::V4(Ipv4Addr::new(1, 1, 1, 2)));
    }
}
