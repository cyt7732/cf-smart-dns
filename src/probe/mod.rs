pub mod http;
pub mod speed;
pub mod tcp;

use std::sync::Arc;
use std::time::Duration;

use ::http::header::{HeaderName, HeaderValue};
use ::http::{Method, Request, Uri};
use anyhow::{Context, Result, anyhow};
use bytes::Bytes;
use http_body_util::Empty;
use rustls::ClientConfig;
use rustls_pki_types::ServerName;
use url::Url;

pub use http::{CoarseProbeResult, ColdProbeOutcome, HttpProber, ProbeStats};
pub use speed::{MIN_VALID_SPEEDTEST_BYTES, SpeedTestOutcome, SpeedTester};
pub use tcp::{TcpPingConfig, TcpPingResult, TcpScreenOutcome, run_tcp_screen};

pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36";

/// Filter for Cloudflare `CF-RAY` airport/colo codes (e.g., `HKG`, `NRT`, `SIN`).
#[derive(Debug, Clone, Default)]
pub struct ColoFilter {
    pub allow: Vec<String>,
    pub block: Vec<String>,
}

impl ColoFilter {
    pub fn new(allow: Vec<String>, block: Vec<String>) -> Self {
        Self {
            allow: allow
                .into_iter()
                .map(|s| s.trim().to_ascii_uppercase())
                .filter(|s| !s.is_empty())
                .collect(),
            block: block
                .into_iter()
                .map(|s| s.trim().to_ascii_uppercase())
                .filter(|s| !s.is_empty())
                .collect(),
        }
    }

    pub fn is_active(&self) -> bool {
        !self.allow.is_empty() || !self.block.is_empty()
    }

    /// Returns `Ok(())` if the colo passes allow/block rules, or `Err(reason)` if rejected.
    pub fn check(&self, colo: Option<&str>) -> Result<(), String> {
        let norm = colo.map(|c| c.trim().to_ascii_uppercase());

        if !self.allow.is_empty() {
            match norm.as_deref() {
                Some(c) if self.allow.iter().any(|a| a == c) => {}
                Some(c) => return Err(format!("机房 {c} 不在白名单")),
                None => return Err("未返回 CF-RAY 机房码，不满足机房白名单".to_string()),
            }
        }

        if let Some(c) = norm.as_deref()
            && self.block.iter().any(|b| b == c)
        {
            return Err(format!("机房 {c} 命中黑名单"));
        }

        Ok(())
    }
}

/// Extract Cloudflare 3-letter colo code from a `CF-RAY` response header (e.g. `8f3a1b2c-HKG` -> `Some("HKG")`).
pub fn parse_cf_ray(header_value: &str) -> Option<String> {
    let (_, suffix) = header_value.trim().rsplit_once('-')?;
    let colo = suffix.trim();
    if (3..=5).contains(&colo.len()) && colo.bytes().all(|b| b.is_ascii_alphabetic()) {
        Some(colo.to_ascii_uppercase())
    } else {
        None
    }
}

/// Shared ring CryptoProvider (zero external CMake/NASM build deps across Windows MSVC & Linux musl).
#[allow(deprecated)]
pub fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Build the default rustls `ClientConfig` using embedded `webpki-roots` and ring crypto provider.
/// Works identically on Windows and scratch/distroless Linux containers without system CA files.
pub fn default_tls_config() -> Result<Arc<ClientConfig>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

    let mut config = ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .context("初始化 TLS 协议版本失败")?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

pub(crate) fn extract_target_parts(url: &Url) -> Result<(bool, String, u16, ServerName<'static>)> {
    let is_https = match url.scheme() {
        "https" => true,
        "http" => false,
        other => return Err(anyhow!("不支持的协议: {other}")),
    };
    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("URL 缺少主机名: {url}"))?
        .to_string();
    let port = url
        .port_or_known_default()
        .ok_or_else(|| anyhow!("无法确定端口: {url}"))?;
    let server_name = ServerName::try_from(host.clone())
        .map_err(|_| anyhow!("无效的 TLS SNI 主机名: {host}"))?;
    Ok((is_https, host, port, server_name))
}

pub(crate) fn build_get_request(
    url: &Url,
    is_h2: bool,
    extra_headers: &[(String, String)],
) -> Result<Request<Empty<Bytes>>> {
    let host = url.host_str().ok_or_else(|| anyhow!("URL 缺少主机名"))?;
    let authority = match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    };

    let path_and_query = match url.query() {
        Some(q) => format!("{}?{}", url.path(), q),
        None => url.path().to_string(),
    };

    let uri: Uri = if is_h2 {
        format!("{}://{}{}", url.scheme(), authority, path_and_query)
            .parse()
            .context("构造 HTTP/2 URI 失败")?
    } else {
        path_and_query.parse().context("构造 HTTP/1.1 URI 失败")?
    };

    let mut builder = Request::builder().method(Method::GET).uri(uri);

    if !is_h2 {
        builder = builder.header("host", &authority);
    }

    builder = builder
        .header("user-agent", DEFAULT_USER_AGENT)
        .header(
            "accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8",
        )
        .header("accept-language", "zh-CN,zh;q=0.9,en;q=0.8")
        .header("accept-encoding", "gzip, deflate, br")
        .header("upgrade-insecure-requests", "1")
        .header("sec-fetch-dest", "document")
        .header("sec-fetch-mode", "navigate")
        .header("sec-fetch-site", "none")
        .header("sec-fetch-user", "?1")
        .header(
            "sec-ch-ua",
            "\"Google Chrome\";v=\"141\", \"Chromium\";v=\"141\", \"Not_A Brand\";v=\"24\"",
        )
        .header("sec-ch-ua-mobile", "?0")
        .header("sec-ch-ua-platform", "\"Windows\"")
        .header("priority", "u=0, i");

    let mut req = builder
        .body(Empty::<Bytes>::new())
        .context("构造 HTTP 请求失败")?;

    for (name, val) in extra_headers {
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(name.trim().as_bytes()),
            HeaderValue::from_str(val.trim()),
        ) {
            req.headers_mut().insert(hn, hv);
        }
    }

    Ok(req)
}

pub(crate) fn duration_to_ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cf_ray_codes() {
        assert_eq!(parse_cf_ray("8f3a1b2c3d4e5f6a-HKG").as_deref(), Some("HKG"));
        assert_eq!(parse_cf_ray("abc123-nrt ").as_deref(), Some("NRT"));
        assert_eq!(parse_cf_ray("nodash"), None);
        assert_eq!(parse_cf_ray("abc-12"), None);
        assert_eq!(parse_cf_ray("abc-123"), None);
    }

    #[test]
    fn colo_filter_enforces_allow_and_block() {
        let allow_only = ColoFilter::new(vec!["hkg".into(), "nrt".into()], vec![]);
        assert!(allow_only.check(Some("HKG")).is_ok());
        assert!(allow_only.check(Some("SJC")).is_err());
        assert!(allow_only.check(None).is_err());

        let block_only = ColoFilter::new(vec![], vec!["sjc".into(), "lax".into()]);
        assert!(block_only.check(Some("HKG")).is_ok());
        assert!(block_only.check(None).is_ok());
        assert!(block_only.check(Some("SJC")).is_err());
    }
}
