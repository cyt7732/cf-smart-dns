use std::collections::HashMap;
use std::env;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

/// Built-in official Cloudflare IPv4 CIDR list fallback when `ip.txt` is absent.
pub const DEFAULT_IP_LIST: &str = include_str!("../ip.txt");

pub const DEFAULT_PROBE_URL: &str = "https://www.visa.cn/";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    // Runtime & storage
    pub db_path: PathBuf,
    pub ip_list_path: PathBuf,
    pub log_level: String,

    // Cloudflare DNS
    pub cloudflare_api_token: Option<String>,
    pub cloudflare_domains: Vec<String>,
    pub cloudflare_domains2: Vec<String>,
    pub cloudflare_domains3: Vec<String>,
    /// Cloudflare DNS TTL: `1` (Auto) or `60..=3600` seconds. Default `60`.
    pub dns_ttl: u32,
    /// Number of A records to write per domain group (1..=10). Default `1`.
    pub record_count: usize,

    // Probe settings
    pub http_probe_url: String,
    pub http_speedtest_url: Option<String>,
    pub http_probe_headers: Vec<(String, String)>,
    pub http_probe_timeout_ms: u64,
    pub http_speedtest_timeout_ms: u64,
    pub http_speedtest_idle_timeout_ms: u64,
    pub max_ips: usize,
    pub tcp_threads: usize,
    pub tcp_timeout_ms: u64,
    /// Optional additional independent cold-start probes (0..=2). Default `1`.
    pub extra_cold_probes: usize,
    /// Median TCP RTT (ms) below which transparent proxy / loopback is suspected. Default `5.0`.
    pub proxy_anomaly_ms: f64,
    /// Optional CF-RAY colo allow-list (uppercase 3-letter codes, e.g. HKG, NRT).
    pub colo_allow: Vec<String>,
    /// Optional CF-RAY colo block-list (uppercase 3-letter codes, e.g. SJC).
    pub colo_block: Vec<String>,

    // Strategy & scheduling
    pub min_speed_mbps: f64,
    pub target_speed_mbps: f64,
    pub bandwidth_priority: bool,
    pub run_minutes: u64,
    pub dry_run: bool,
    pub update_ip_list: bool,
    pub force_initial_full_selection: bool,

    // Health monitor & DNS propagation
    pub health_check_enabled: bool,
    pub dns_propagation_enabled: bool,
    pub dns_propagation_poll_secs: u64,
    pub dns_propagation_max_wait_secs: u64,

    // Generic webhook (critical events only)
    pub webhook_url: Option<String>,
    pub webhook_headers: Vec<(String, String)>,
    pub webhook_template: Option<String>,

    // Web UI
    pub web_host: String,
    pub web_port: u16,
    pub web_username: String,
    pub web_password: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let is_docker = Path::new("/.dockerenv").exists();
        let db_path = if is_docker {
            PathBuf::from("/data/cf-smart-dns.db")
        } else {
            PathBuf::from("data/cf-smart-dns.db")
        };

        Self {
            db_path,
            ip_list_path: PathBuf::from("ip.txt"),
            log_level: "info".to_string(),

            cloudflare_api_token: None,
            cloudflare_domains: Vec::new(),
            cloudflare_domains2: Vec::new(),
            cloudflare_domains3: Vec::new(),
            dns_ttl: 60,
            record_count: 1,

            http_probe_url: DEFAULT_PROBE_URL.to_string(),
            http_speedtest_url: None,
            http_probe_headers: Vec::new(),
            http_probe_timeout_ms: 4000,
            http_speedtest_timeout_ms: 10000,
            http_speedtest_idle_timeout_ms: 3000,
            max_ips: 400,
            tcp_threads: 32,
            tcp_timeout_ms: 1000,
            extra_cold_probes: 1,
            proxy_anomaly_ms: 5.0,
            colo_allow: Vec::new(),
            colo_block: Vec::new(),

            min_speed_mbps: 4.0,
            target_speed_mbps: 10.0,
            bandwidth_priority: false,
            run_minutes: 60,
            dry_run: false,
            update_ip_list: false,
            force_initial_full_selection: false,

            health_check_enabled: true,
            dns_propagation_enabled: true,
            dns_propagation_poll_secs: 5,
            dns_propagation_max_wait_secs: 300,

            webhook_url: None,
            webhook_headers: Vec::new(),
            webhook_template: None,

            web_host: "0.0.0.0".to_string(),
            web_port: 19401,
            web_username: "admin".to_string(),
            web_password: None,
        }
    }
}

impl AppConfig {
    /// Load initial configuration from defaults + environment variables (`.env` loaded if present).
    pub fn from_env() -> Self {
        let _ = dotenvy::dotenv();
        let mut cfg = Self::default();
        let env_map: HashMap<String, String> = env::vars().collect();
        cfg.apply_map(&env_map);
        cfg
    }

    /// Apply persisted SQLite settings over environment defaults (Web changes take hot effect).
    pub fn apply_db_overrides(&mut self, db_settings: &HashMap<String, String>) {
        self.apply_map(db_settings);
    }

    /// Apply key/value string pairs (case-insensitive keys normalized to UPPER_SNAKE_CASE).
    pub fn apply_map(&mut self, values: &HashMap<String, String>) {
        let lookup = |key: &str| -> Option<&str> {
            values
                .get(key)
                .or_else(|| values.get(&key.to_lowercase()))
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
        };

        if let Some(v) = lookup("DB_PATH") {
            self.db_path = PathBuf::from(v);
        }
        if let Some(v) = lookup("IP_LIST_PATH") {
            self.ip_list_path = PathBuf::from(v);
        }
        if let Some(v) = lookup("LOG_LEVEL") {
            self.log_level = v.to_string();
        }

        // Accept both CLOUDFLARE_API_TOKEN and legacy CLOUDFLARE_KEY
        if let Some(v) = lookup("CLOUDFLARE_API_TOKEN").or_else(|| lookup("CLOUDFLARE_KEY")) {
            self.cloudflare_api_token = Some(v.to_string());
        }
        if let Some(v) = lookup("CLOUDFLARE_DOMAINS") {
            self.cloudflare_domains = parse_csv_list(v);
        }
        if let Some(v) = lookup("CLOUDFLARE_DOMAINS2") {
            self.cloudflare_domains2 = parse_csv_list(v);
        }
        if let Some(v) = lookup("CLOUDFLARE_DOMAINS3") {
            self.cloudflare_domains3 = parse_csv_list(v);
        }
        if let Some(v) = lookup("DNS_TTL").and_then(|s| s.parse::<u32>().ok()) {
            self.dns_ttl = v;
        }
        if let Some(v) = lookup("RECORD_COUNT").and_then(|s| s.parse::<usize>().ok()) {
            self.record_count = v.clamp(1, 10);
        }

        if let Some(v) = lookup("HTTP_PROBE_URL") {
            self.http_probe_url = v.to_string();
        }
        if let Some(v) = lookup("HTTP_SPEEDTEST_URL") {
            self.http_speedtest_url = Some(v.to_string());
        }
        if let Some(v) = lookup("HTTP_PROBE_HEADERS") {
            self.http_probe_headers = parse_headers(v);
        }
        if let Some(v) = lookup("HTTP_PROBE_TIMEOUT_MS").and_then(|s| s.parse::<u64>().ok()) {
            self.http_probe_timeout_ms = v.clamp(500, 60_000);
        }
        if let Some(v) = lookup("HTTP_SPEEDTEST_TIMEOUT_MS").and_then(|s| s.parse::<u64>().ok()) {
            self.http_speedtest_timeout_ms = v.clamp(1000, 120_000);
        }
        if let Some(v) =
            lookup("HTTP_SPEEDTEST_IDLE_TIMEOUT_MS").and_then(|s| s.parse::<u64>().ok())
        {
            self.http_speedtest_idle_timeout_ms = v.clamp(500, 30_000);
        }
        if let Some(v) = lookup("MAX_IPS").and_then(|s| s.parse::<usize>().ok()) {
            self.max_ips = v.clamp(10, 10_000);
        }
        if let Some(v) = lookup("TCP_THREADS")
            .or_else(|| lookup("PING_THREADS"))
            .and_then(|s| s.parse::<usize>().ok())
        {
            self.tcp_threads = v.clamp(1, 512);
        }
        if let Some(v) = lookup("TCP_TIMEOUT_MS").and_then(|s| s.parse::<u64>().ok()) {
            self.tcp_timeout_ms = v.clamp(200, 10_000);
        }
        if let Some(v) = lookup("EXTRA_COLD_PROBES").and_then(|s| s.parse::<usize>().ok()) {
            self.extra_cold_probes = v.min(2);
        }
        if let Some(v) = lookup("PROXY_ANOMALY_MS").and_then(|s| s.parse::<f64>().ok())
            && v.is_finite()
            && v >= 0.0
        {
            self.proxy_anomaly_ms = v;
        }
        if let Some(v) = lookup("COLO_ALLOW") {
            self.colo_allow = parse_colo_list(v);
        }
        if let Some(v) = lookup("COLO_BLOCK") {
            self.colo_block = parse_colo_list(v);
        }

        if let Some(v) = lookup("MIN_SPEED_MBPS").and_then(|s| s.parse::<f64>().ok())
            && v.is_finite()
            && v >= 0.0
        {
            self.min_speed_mbps = v;
        }
        if let Some(v) = lookup("TARGET_SPEED_MBPS").and_then(|s| s.parse::<f64>().ok())
            && v.is_finite()
            && v >= 0.0
        {
            self.target_speed_mbps = v;
        }
        if let Some(v) = lookup("BANDWIDTH_PRIORITY").and_then(parse_bool) {
            self.bandwidth_priority = v;
        }
        if let Some(v) = lookup("RUN_MINUTES").and_then(|s| s.parse::<u64>().ok()) {
            self.run_minutes = v;
        }
        if let Some(v) = lookup("DRY_RUN").and_then(parse_bool) {
            self.dry_run = v;
        }
        if let Some(v) = lookup("UPDATE_IP_LIST").and_then(parse_bool) {
            self.update_ip_list = v;
        }
        if let Some(v) = lookup("FORCE_INITIAL_FULL_SELECTION").and_then(parse_bool) {
            self.force_initial_full_selection = v;
        }

        if let Some(v) = lookup("HEALTH_CHECK_ENABLED").and_then(parse_bool) {
            self.health_check_enabled = v;
        }
        if let Some(v) = lookup("DNS_PROPAGATION_ENABLED").and_then(parse_bool) {
            self.dns_propagation_enabled = v;
        }
        if let Some(v) = lookup("DNS_PROPAGATION_POLL_SECS")
            .or_else(|| lookup("DNS_PROPAGATION_POLL_SECONDS"))
            .and_then(|s| s.parse::<u64>().ok())
        {
            self.dns_propagation_poll_secs = v.clamp(1, 60);
        }
        if let Some(v) = lookup("DNS_PROPAGATION_MAX_WAIT_SECS")
            .or_else(|| lookup("DNS_PROPAGATION_MAX_WAIT_SECONDS"))
            .and_then(|s| s.parse::<u64>().ok())
        {
            self.dns_propagation_max_wait_secs = v.clamp(10, 3600);
        }

        if let Some(v) = lookup("WEBHOOK_URL") {
            self.webhook_url = Some(v.to_string());
        }
        if let Some(v) = lookup("WEBHOOK_HEADERS") {
            self.webhook_headers = parse_headers(v);
        }
        if let Some(v) = lookup("WEBHOOK_TEMPLATE") {
            self.webhook_template = Some(v.to_string());
        }

        if let Some(v) = lookup("WEB_HOST") {
            self.web_host = v.to_string();
        }
        if let Some(v) = lookup("WEB_PORT").and_then(|s| s.parse::<u16>().ok()) {
            self.web_port = v;
        }
        if let Some(v) = lookup("WEB_USERNAME") {
            self.web_username = v.to_string();
        }
        if let Some(v) = lookup("WEB_PASSWORD") {
            self.web_password = Some(v.to_string());
        }
    }

    pub fn probe_uri(&self) -> Result<Url, url::ParseError> {
        Url::parse(&self.http_probe_url)
    }

    pub fn speedtest_uri(&self) -> Result<Url, url::ParseError> {
        if let Some(custom) = &self.http_speedtest_url
            && !custom.trim().is_empty()
        {
            return Url::parse(custom.trim());
        }
        let base = self.probe_uri()?;
        base.join("/speedtest")
    }

    pub fn is_speed_test_enabled(&self) -> bool {
        self.bandwidth_priority
            || self.min_speed_mbps > 0.0
            || self
                .http_speedtest_url
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }

    pub fn has_any_domains(&self) -> bool {
        !self.cloudflare_domains.is_empty()
            || !self.cloudflare_domains2.is_empty()
            || !self.cloudflare_domains3.is_empty()
    }

    pub fn domains_for_rank(&self, rank: usize) -> &[String] {
        match rank {
            0 => &self.cloudflare_domains,
            1 => &self.cloudflare_domains2,
            2 => &self.cloudflare_domains3,
            _ => &[],
        }
    }

    pub fn all_domains(&self) -> Vec<String> {
        let mut out = Vec::new();
        for d in self
            .cloudflare_domains
            .iter()
            .chain(self.cloudflare_domains2.iter())
            .chain(self.cloudflare_domains3.iter())
        {
            if !out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(d)) {
                out.push(d.clone());
            }
        }
        out
    }

    /// Validate structural invariants of the configuration.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();

        match self.probe_uri() {
            Ok(url) => {
                if url.scheme() != "https" && url.scheme() != "http" {
                    errors.push(format!(
                        "HTTP_PROBE_URL 仅支持 http/https 协议，当前为 {}",
                        url.scheme()
                    ));
                }
                if url.host_str().is_none() {
                    errors.push("HTTP_PROBE_URL 缺少主机名".to_string());
                }
            }
            Err(e) => errors.push(format!("HTTP_PROBE_URL 解析失败: {e}")),
        }

        if let Some(custom) = &self.http_speedtest_url {
            match Url::parse(custom) {
                Ok(url) if url.scheme() == "https" || url.scheme() == "http" => {
                    if url.host_str().is_none() {
                        errors.push("HTTP_SPEEDTEST_URL 缺少主机名".to_string());
                    }
                }
                Ok(url) => errors.push(format!(
                    "HTTP_SPEEDTEST_URL 仅支持 http/https 协议，当前为 {}",
                    url.scheme()
                )),
                Err(e) => errors.push(format!("HTTP_SPEEDTEST_URL 解析失败: {e}")),
            }
        }

        if self.dns_ttl != 1 && !(60..=3600).contains(&self.dns_ttl) {
            errors.push(format!(
                "DNS_TTL 必须为 1 (Auto) 或 60..=3600，当前为 {}",
                self.dns_ttl
            ));
        }

        if !(1..=10).contains(&self.record_count) {
            errors.push(format!(
                "RECORD_COUNT 必须在 1..=10 范围内，当前为 {}",
                self.record_count
            ));
        }

        if !self.dry_run
            && self.has_any_domains()
            && self
                .cloudflare_api_token
                .as_deref()
                .is_none_or(|t| t.trim().is_empty())
        {
            errors.push("已配置 CLOUDFLARE_DOMAINS*，但缺少 CLOUDFLARE_API_TOKEN".to_string());
        }

        if let Some(url) = &self.webhook_url
            && Url::parse(url).is_err()
        {
            errors.push(format!("WEBHOOK_URL 不是合法 URL: {url}"));
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// Return a masked key/value view safe for logs and `/api/settings`.
    pub fn masked_summary(&self) -> Vec<(String, String)> {
        vec![
            ("DB_PATH".into(), self.db_path.display().to_string()),
            ("IP_LIST_PATH".into(), self.ip_list_path.display().to_string()),
            (
                "CLOUDFLARE_API_TOKEN".into(),
                self.cloudflare_api_token
                    .as_deref()
                    .map(mask_secret)
                    .unwrap_or_else(|| "(未配置)".into()),
            ),
            (
                "CLOUDFLARE_DOMAINS".into(),
                join_or_empty(&self.cloudflare_domains),
            ),
            (
                "CLOUDFLARE_DOMAINS2".into(),
                join_or_empty(&self.cloudflare_domains2),
            ),
            (
                "CLOUDFLARE_DOMAINS3".into(),
                join_or_empty(&self.cloudflare_domains3),
            ),
            ("DNS_TTL".into(), self.dns_ttl.to_string()),
            ("RECORD_COUNT".into(), self.record_count.to_string()),
            ("HTTP_PROBE_URL".into(), self.http_probe_url.clone()),
            (
                "HTTP_SPEEDTEST_URL".into(),
                self.http_speedtest_url
                    .clone()
                    .unwrap_or_else(|| "(默认 /speedtest)".into()),
            ),
            ("MAX_IPS".into(), self.max_ips.to_string()),
            ("TCP_THREADS".into(), self.tcp_threads.to_string()),
            ("MIN_SPEED_MBPS".into(), format!("{:.1}", self.min_speed_mbps)),
            (
                "TARGET_SPEED_MBPS".into(),
                format!("{:.1}", self.target_speed_mbps),
            ),
            ("RUN_MINUTES".into(), self.run_minutes.to_string()),
            ("DRY_RUN".into(), self.dry_run.to_string()),
            (
                "COLO_ALLOW".into(),
                join_or_empty(&self.colo_allow),
            ),
            (
                "COLO_BLOCK".into(),
                join_or_empty(&self.colo_block),
            ),
            (
                "WEBHOOK_URL".into(),
                self.webhook_url
                    .as_deref()
                    .map(mask_url)
                    .unwrap_or_else(|| "(未配置)".into()),
            ),
            (
                "WEB_LISTEN".into(),
                format!("{}:{}", self.web_host, self.web_port),
            ),
            (
                "WEB_AUTH".into(),
                if self.web_password.as_deref().is_some_and(|p| !p.is_empty()) {
                    format!("{} / ****", self.web_username)
                } else {
                    "(无密码)".into()
                },
            ),
        ]
    }
}

pub fn mask_secret(secret: &str) -> String {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return "(空)".to_string();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        "****".to_string()
    } else {
        let prefix: String = chars[..4].iter().collect();
        let suffix: String = chars[chars.len() - 4..].iter().collect();
        format!("{prefix}****{suffix}")
    }
}

pub fn mask_url(raw: &str) -> String {
    match Url::parse(raw) {
        Ok(url) => {
            let host = url.host_str().unwrap_or("?");
            format!("{}://{}/****", url.scheme(), host)
        }
        Err(_) => "****".to_string(),
    }
}

fn join_or_empty(items: &[String]) -> String {
    if items.is_empty() {
        "(无)".to_string()
    } else {
        items.join(", ")
    }
}

pub fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

pub fn parse_csv_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect()
}

pub fn parse_colo_list(raw: &str) -> Vec<String> {
    parse_csv_list(raw)
        .into_iter()
        .map(|s| s.to_ascii_uppercase())
        .collect()
}

pub fn parse_headers(raw: &str) -> Vec<(String, String)> {
    raw.split(';')
        .filter_map(|entry| {
            let (name, value) = entry.split_once(':')?;
            let name = name.trim();
            let value = value.trim();
            if name.is_empty() {
                None
            } else {
                Some((name.to_string(), value.to_string()))
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        let cfg = AppConfig::default();
        assert!(cfg.validate().is_ok());
        assert_eq!(cfg.dns_ttl, 60);
        assert_eq!(cfg.record_count, 1);
        assert_eq!(cfg.min_speed_mbps, 4.0);
        assert_eq!(cfg.target_speed_mbps, 10.0);
        assert_eq!(
            cfg.speedtest_uri().unwrap().as_str(),
            "https://www.visa.cn/speedtest"
        );
    }

    #[test]
    fn env_and_db_overrides_precedence() {
        let mut cfg = AppConfig::default();
        let env = HashMap::from([
            ("CLOUDFLARE_KEY".to_string(), "tok_1234567890abcdef".to_string()),
            ("CLOUDFLARE_DOMAINS".to_string(), "a.example.com, b.example.com".to_string()),
            ("DNS_TTL".to_string(), "120".to_string()),
            ("COLO_ALLOW".to_string(), "hkg, nrt".to_string()),
            ("HTTP_PROBE_HEADERS".to_string(), "X-Test:1; X-Token:abc:def".to_string()),
        ]);
        cfg.apply_map(&env);
        assert_eq!(cfg.cloudflare_api_token.as_deref(), Some("tok_1234567890abcdef"));
        assert_eq!(cfg.cloudflare_domains, vec!["a.example.com", "b.example.com"]);
        assert_eq!(cfg.dns_ttl, 120);
        assert_eq!(cfg.colo_allow, vec!["HKG", "NRT"]);
        assert_eq!(
            cfg.http_probe_headers,
            vec![
                ("X-Test".to_string(), "1".to_string()),
                ("X-Token".to_string(), "abc:def".to_string())
            ]
        );

        // DB overrides hot-update values
        let db = HashMap::from([
            ("DNS_TTL".to_string(), "60".to_string()),
            ("MIN_SPEED_MBPS".to_string(), "3.5".to_string()),
        ]);
        cfg.apply_db_overrides(&db);
        assert_eq!(cfg.dns_ttl, 60);
        assert_eq!(cfg.min_speed_mbps, 3.5);
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn invalid_ttl_and_missing_token_are_caught() {
        let mut cfg = AppConfig {
            dns_ttl: 30,
            cloudflare_domains: vec!["site.example.com".into()],
            ..AppConfig::default()
        };
        let errs = cfg.validate().unwrap_err();
        assert_eq!(errs.len(), 2);
        assert!(errs.iter().any(|e| e.contains("DNS_TTL")));
        assert!(errs.iter().any(|e| e.contains("CLOUDFLARE_API_TOKEN")));

        // DRY_RUN allows testing configured domains without supplying a live token
        let dry_cfg = AppConfig {
            dry_run: true,
            cloudflare_domains: vec!["site.example.com".into()],
            ..AppConfig::default()
        };
        assert!(dry_cfg.validate().is_ok());

        // TTL = 1 (Auto) is valid
        cfg.dns_ttl = 1;
        cfg.cloudflare_api_token = Some("secret_token_123456".into());
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn secret_masking_hides_middle() {
        assert_eq!(mask_secret("abcd12345678wxyz"), "abcd****wxyz");
        assert_eq!(mask_secret("short"), "****");
        assert_eq!(
            mask_url("https://api.telegram.org/bot12345:SECRET/sendMessage"),
            "https://api.telegram.org/****"
        );
    }
}
