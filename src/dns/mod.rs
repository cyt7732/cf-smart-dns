pub mod cloudflare;
pub mod propagation;

use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;

use anyhow::Result;
use serde::{Deserialize, Serialize};

pub use cloudflare::{CloudflareDnsProvider, ZoneInfo};
pub use propagation::{
    DomainPropagationStats, PropagationSummary, PropagationTracker, compute_propagation_summary,
};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DnsSyncResult {
    pub updated: bool,
    pub created: usize,
    pub modified: usize,
    pub deleted: usize,
    pub unchanged: usize,
}

/// Extensible DNS provider trait (v1.0 ships Cloudflare; ready for additional providers).
pub trait DnsProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;

    fn get_a_records<'a>(&'a self, domain: &'a str) -> BoxFuture<'a, Result<Vec<IpAddr>>>;

    /// Synchronize A records for `domain` to match `ips` with explicit `ttl` (`1` = Auto or `60..=3600`).
    fn sync_a_records<'a>(
        &'a self,
        domain: &'a str,
        ips: &'a [IpAddr],
        ttl: u32,
    ) -> BoxFuture<'a, Result<DnsSyncResult>>;
}

pub fn normalize_domain(domain: &str) -> String {
    domain.trim().trim_end_matches('.').to_ascii_lowercase()
}
