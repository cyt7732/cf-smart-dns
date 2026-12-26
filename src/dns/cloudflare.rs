use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use super::{BoxFuture, DnsProvider, DnsSyncResult, normalize_domain};

pub const DEFAULT_CF_API_BASE: &str = "https://api.cloudflare.com/client/v4";
const API_PAGE_SIZE: usize = 100;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneInfo {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
struct CfEnvelope<T> {
    success: bool,
    result: Option<T>,
    #[serde(default)]
    errors: Vec<CfApiError>,
}

#[derive(Debug, Clone, Deserialize)]
struct CfApiError {
    code: i64,
    message: String,
}

#[derive(Debug, Clone, Deserialize)]
struct CfTokenVerify {
    status: String,
}

#[derive(Debug, Clone, Deserialize)]
struct CfDnsRecord {
    id: String,
    #[allow(dead_code)]
    name: String,
    #[serde(rename = "type")]
    #[allow(dead_code)]
    record_type: String,
    content: String,
    #[serde(default)]
    ttl: u32,
    #[serde(default)]
    proxied: bool,
}

#[derive(Debug, Serialize)]
struct UpsertRecordPayload<'a> {
    #[serde(rename = "type")]
    record_type: &'a str,
    name: &'a str,
    content: &'a str,
    ttl: u32,
    proxied: bool,
}

/// Cloudflare API v4 DNS provider supporting explicit TTL (default 60s) and multi-A record sync.
pub struct CloudflareDnsProvider {
    client: reqwest::Client,
    token: String,
    base_url: String,
    cached_zones: RwLock<Option<Vec<ZoneInfo>>>,
}

impl CloudflareDnsProvider {
    pub fn new(token: impl Into<String>) -> Result<Self> {
        Self::with_base_url(token, DEFAULT_CF_API_BASE)
    }

    pub fn with_base_url(token: impl Into<String>, base_url: impl Into<String>) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .no_proxy()
            .build()
            .context("初始化 Cloudflare HTTP 客户端失败")?;
        Ok(Self {
            client,
            token: token.into().trim().to_string(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            cached_zones: RwLock::new(None),
        })
    }

    /// Verify token validity via `/user/tokens/verify`.
    pub async fn verify_token(&self) -> Result<String> {
        let env: CfEnvelope<CfTokenVerify> = self
            .send_json::<_, ()>(Method::GET, "/user/tokens/verify", None)
            .await?;
        Ok(env
            .result
            .map(|r| r.status)
            .unwrap_or_else(|| "active".to_string()))
    }

    /// Clear cached zone list (e.g., on config reload).
    pub async fn clear_zone_cache(&self) {
        let mut guard = self.cached_zones.write().await;
        *guard = None;
    }

    /// Resolve matching zone for `domain` (longest matching zone suffix).
    pub async fn resolve_zone(&self, domain: &str) -> Result<Option<ZoneInfo>> {
        let norm = normalize_domain(domain);
        let zones = self.list_zones().await?;
        let found = zones
            .into_iter()
            .filter(|z| norm == z.name || norm.ends_with(&format!(".{}", z.name)))
            .max_by_key(|z| z.name.len());
        Ok(found)
    }

    async fn list_zones(&self) -> Result<Vec<ZoneInfo>> {
        {
            let guard = self.cached_zones.read().await;
            if let Some(zones) = guard.as_ref() {
                return Ok(zones.clone());
            }
        }

        let mut zones = Vec::new();
        let mut page = 1usize;
        loop {
            let path = format!("/zones?page={page}&per_page={API_PAGE_SIZE}");
            let env: CfEnvelope<Vec<ZoneInfo>> =
                self.send_json::<_, ()>(Method::GET, &path, None).await?;
            let batch = env.result.unwrap_or_default();
            let count = batch.len();
            for mut z in batch {
                z.name = normalize_domain(&z.name);
                zones.push(z);
            }
            if count < API_PAGE_SIZE {
                break;
            }
            page += 1;
        }

        let mut guard = self.cached_zones.write().await;
        *guard = Some(zones.clone());
        Ok(zones)
    }

    async fn list_a_records_raw(&self, zone_id: &str, domain: &str) -> Result<Vec<CfDnsRecord>> {
        let norm = normalize_domain(domain);
        let mut records = Vec::new();
        let mut page = 1usize;
        loop {
            let path = format!(
                "/zones/{zone_id}/dns_records?type=A&name={norm}&page={page}&per_page={API_PAGE_SIZE}"
            );
            let env: CfEnvelope<Vec<CfDnsRecord>> =
                self.send_json::<_, ()>(Method::GET, &path, None).await?;
            let batch = env.result.unwrap_or_default();
            let count = batch.len();
            records.extend(batch);
            if count < API_PAGE_SIZE {
                break;
            }
            page += 1;
        }
        Ok(records)
    }

    async fn send_json<T, B>(&self, method: Method, path: &str, body: Option<&B>) -> Result<CfEnvelope<T>>
    where
        T: for<'de> Deserialize<'de>,
        B: Serialize + ?Sized,
    {
        let url = format!("{}{}", self.base_url, path);
        let mut req = self.client.request(method, &url).bearer_auth(&self.token);
        if let Some(payload) = body {
            req = req.json(payload);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("Cloudflare API 请求失败: {url}"))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .with_context(|| format!("读取 Cloudflare API 响应失败: {url}"))?;

        let env: CfEnvelope<T> = serde_json::from_str(&text)
            .with_context(|| format!("解析 Cloudflare API 响应失败 (HTTP {status}): {text}"))?;

        if !status.is_success() || !env.success {
            let detail = env
                .errors
                .iter()
                .map(|e| format!("[{}] {}", e.code, e.message))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(anyhow!(
                "Cloudflare API 错误 (HTTP {}): {}",
                status.as_u16(),
                if detail.is_empty() { text } else { detail }
            ));
        }

        Ok(env)
    }
}

impl DnsProvider for CloudflareDnsProvider {
    fn provider_name(&self) -> &'static str {
        "Cloudflare"
    }

    fn get_a_records<'a>(&'a self, domain: &'a str) -> BoxFuture<'a, Result<Vec<IpAddr>>> {
        Box::pin(async move {
            let Some(zone) = self.resolve_zone(domain).await? else {
                return Ok(Vec::new());
            };
            let records = self.list_a_records_raw(&zone.id, domain).await?;
            let mut seen = HashSet::new();
            let mut ips = Vec::new();
            for rec in records {
                if let Ok(ip) = rec.content.trim().parse::<Ipv4Addr>() {
                    let addr = IpAddr::V4(ip);
                    if seen.insert(addr) {
                        ips.push(addr);
                    }
                }
            }
            Ok(ips)
        })
    }

    fn sync_a_records<'a>(
        &'a self,
        domain: &'a str,
        ips: &'a [IpAddr],
        ttl: u32,
    ) -> BoxFuture<'a, Result<DnsSyncResult>> {
        Box::pin(async move {
            let norm = normalize_domain(domain);
            let mut desired: Vec<String> = Vec::new();
            for ip in ips {
                if let IpAddr::V4(v4) = ip {
                    let s = v4.to_string();
                    if !desired.contains(&s) {
                        desired.push(s);
                    }
                }
            }
            if desired.is_empty() {
                return Err(anyhow!("sync_a_records 至少需要一个 IPv4 地址"));
            }

            let zone = self
                .resolve_zone(&norm)
                .await?
                .ok_or_else(|| anyhow!("Cloudflare 未找到域名 {norm} 对应的 Zone"))?;
            let existing = self.list_a_records_raw(&zone.id, &norm).await?;

            // Partition existing records into exact matches (content + ttl + proxied=false) vs reusable/stale
            let mut remaining_desired = desired.clone();
            let mut matched_ids = HashSet::new();
            let mut unchanged = 0usize;

            for rec in &existing {
                if !rec.proxied
                    && rec.ttl == ttl
                    && let Some(pos) = remaining_desired.iter().position(|ip| ip == &rec.content)
                {
                    remaining_desired.remove(pos);
                    matched_ids.insert(rec.id.clone());
                    unchanged += 1;
                }
            }

            let reusable: Vec<&CfDnsRecord> = existing
                .iter()
                .filter(|r| !matched_ids.contains(&r.id))
                .collect();

            if remaining_desired.is_empty() && reusable.is_empty() {
                return Ok(DnsSyncResult {
                    updated: false,
                    created: 0,
                    modified: 0,
                    deleted: 0,
                    unchanged,
                });
            }

            let mut modified = 0usize;
            let mut created = 0usize;
            let mut deleted = 0usize;

            // Update unmatched existing records in-place first (zero-downtime swap)
            let reuse_count = reusable.len().min(remaining_desired.len());
            for i in 0..reuse_count {
                let rec = reusable[i];
                let ip = &remaining_desired[i];
                let payload = UpsertRecordPayload {
                    record_type: "A",
                    name: &norm,
                    content: ip,
                    ttl,
                    proxied: false,
                };
                let path = format!("/zones/{}/dns_records/{}", zone.id, rec.id);
                let _: CfEnvelope<serde_json::Value> = self
                    .send_json(Method::PUT, &path, Some(&payload))
                    .await?;
                modified += 1;
            }

            // Create any remaining desired A records (e.g. expanding record_count 1 -> 3)
            for ip in &remaining_desired[reuse_count..] {
                let payload = UpsertRecordPayload {
                    record_type: "A",
                    name: &norm,
                    content: ip,
                    ttl,
                    proxied: false,
                };
                let path = format!("/zones/{}/dns_records", zone.id);
                let _: CfEnvelope<serde_json::Value> = self
                    .send_json(Method::POST, &path, Some(&payload))
                    .await?;
                created += 1;
            }

            // Delete surplus old records (e.g. shrinking record_count 3 -> 1)
            for rec in &reusable[reuse_count..] {
                let path = format!("/zones/{}/dns_records/{}", zone.id, rec.id);
                let _: CfEnvelope<serde_json::Value> = self
                    .send_json::<_, ()>(Method::DELETE, &path, None)
                    .await?;
                deleted += 1;
            }

            Ok(DnsSyncResult {
                updated: true,
                created,
                modified,
                deleted,
                unchanged,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use bytes::Bytes;
    use http::{Response, StatusCode};
    use http_body_util::{BodyExt, Full};
    use hyper::body::Incoming;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use tokio::net::TcpListener;

    #[derive(Clone)]
    struct MockRec {
        id: String,
        name: String,
        content: String,
        ttl: u32,
        proxied: bool,
    }

    async fn spawn_mock_cf(
        initial: Vec<MockRec>,
    ) -> (String, Arc<Mutex<Vec<MockRec>>>, tokio::task::JoinHandle<()>) {
        let state = Arc::new(Mutex::new(initial));
        let next_id = Arc::new(Mutex::new(100usize));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let state_bg = Arc::clone(&state);

        let handle = tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let st = Arc::clone(&state_bg);
                let nid = Arc::clone(&next_id);
                tokio::spawn(async move {
                    let io = TokioIo::new(tcp);
                    let svc = service_fn(move |req: hyper::Request<Incoming>| {
                        let st = Arc::clone(&st);
                        let nid = Arc::clone(&nid);
                        async move {
                            let method = req.method().clone();
                            let path = req.uri().path().to_string();
                            let body_bytes = req
                                .into_body()
                                .collect()
                                .await
                                .map(|b| b.to_bytes())
                                .unwrap_or_default();

                            let json = if path == "/zones" {
                                serde_json::json!({
                                    "success": true,
                                    "result": [{"id": "zone-1", "name": "example.com"}]
                                })
                            } else if path == "/user/tokens/verify" {
                                serde_json::json!({
                                    "success": true,
                                    "result": {"status": "active"}
                                })
                            } else if path == "/zones/zone-1/dns_records" && method == hyper::Method::GET {
                                let recs: Vec<serde_json::Value> = st
                                    .lock()
                                    .unwrap()
                                    .iter()
                                    .map(|r| {
                                        serde_json::json!({
                                            "id": r.id,
                                            "name": r.name,
                                            "type": "A",
                                            "content": r.content,
                                            "ttl": r.ttl,
                                            "proxied": r.proxied
                                        })
                                    })
                                    .collect();
                                serde_json::json!({"success": true, "result": recs})
                            } else if path == "/zones/zone-1/dns_records" && method == hyper::Method::POST {
                                let v: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
                                let mut id_g = nid.lock().unwrap();
                                *id_g += 1;
                                let id = format!("rec-{}", *id_g);
                                st.lock().unwrap().push(MockRec {
                                    id: id.clone(),
                                    name: v["name"].as_str().unwrap().into(),
                                    content: v["content"].as_str().unwrap().into(),
                                    ttl: v["ttl"].as_u64().unwrap() as u32,
                                    proxied: v["proxied"].as_bool().unwrap(),
                                });
                                serde_json::json!({"success": true, "result": {"id": id}})
                            } else if let Some(rec_id) = path.strip_prefix("/zones/zone-1/dns_records/") {
                                if method == hyper::Method::PUT {
                                    let v: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
                                    let mut guard = st.lock().unwrap();
                                    if let Some(r) = guard.iter_mut().find(|r| r.id == rec_id) {
                                        r.content = v["content"].as_str().unwrap().into();
                                        r.ttl = v["ttl"].as_u64().unwrap() as u32;
                                        r.proxied = v["proxied"].as_bool().unwrap();
                                    }
                                    serde_json::json!({"success": true, "result": {"id": rec_id}})
                                } else if method == hyper::Method::DELETE {
                                    st.lock().unwrap().retain(|r| r.id != rec_id);
                                    serde_json::json!({"success": true, "result": {"id": rec_id}})
                                } else {
                                    serde_json::json!({"success": false})
                                }
                            } else {
                                serde_json::json!({"success": false})
                            };

                            let resp = Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(json.to_string())))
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

        (format!("http://127.0.0.1:{port}"), state, handle)
    }

    #[tokio::test]
    async fn syncs_explicit_ttl_and_multi_a_records_cleanly() {
        let (base_url, state, server) = spawn_mock_cf(vec![MockRec {
            id: "rec-1".into(),
            name: "cdn.example.com".into(),
            content: "104.16.1.1".into(),
            ttl: 1, // legacy Auto TTL
            proxied: false,
        }])
        .await;

        let cf = CloudflareDnsProvider::with_base_url("test-token", &base_url).unwrap();
        assert_eq!(cf.verify_token().await.unwrap(), "active");

        // 1. Same IP but TTL changed from Auto (1) -> explicit 60 -> MUST update in-place
        let ip1 = IpAddr::V4(Ipv4Addr::new(104, 16, 1, 1));
        let ip2 = IpAddr::V4(Ipv4Addr::new(104, 16, 1, 2));
        let ip3 = IpAddr::V4(Ipv4Addr::new(104, 16, 1, 3));

        let r1 = cf.sync_a_records("cdn.example.com", &[ip1], 60).await.unwrap();
        assert!(r1.updated);
        assert_eq!(r1.modified, 1);
        assert_eq!(state.lock().unwrap()[0].ttl, 60);

        // 2. Identical IP + TTL=60 -> no-op skip
        let r2 = cf.sync_a_records("cdn.example.com", &[ip1], 60).await.unwrap();
        assert!(!r2.updated);
        assert_eq!(r2.unchanged, 1);

        // 3. Expand to 3 A records -> 1 unchanged, 2 created
        let r3 = cf
            .sync_a_records("cdn.example.com", &[ip1, ip2, ip3], 60)
            .await
            .unwrap();
        assert!(r3.updated);
        assert_eq!(r3.unchanged, 1);
        assert_eq!(r3.created, 2);
        assert_eq!(cf.get_a_records("cdn.example.com").await.unwrap().len(), 3);

        // 4. Shrink back to 1 A record (ip2) -> keeps ip2, deletes ip1 & ip3
        let r4 = cf.sync_a_records("cdn.example.com", &[ip2], 60).await.unwrap();
        assert!(r4.updated);
        assert_eq!(r4.unchanged, 1);
        assert_eq!(r4.deleted, 2);
        assert_eq!(cf.get_a_records("cdn.example.com").await.unwrap(), vec![ip2]);

        server.abort();
    }
}
