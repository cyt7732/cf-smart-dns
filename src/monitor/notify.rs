use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use chrono::{Local, SecondsFormat};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};

use crate::config::AppConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebhookEventKind {
    RegimeChanged,
    FailoverSwitch,
    DnsUpdateFailed,
    ProxyAnomaly,
    Test,
}

impl WebhookEventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RegimeChanged => "regime_changed",
            Self::FailoverSwitch => "failover_switch",
            Self::DnsUpdateFailed => "dns_update_failed",
            Self::ProxyAnomaly => "proxy_anomaly",
            Self::Test => "test",
        }
    }

    pub fn title_zh(self) -> &'static str {
        match self {
            Self::RegimeChanged => "环境态势切换",
            Self::FailoverSwitch => "灾备快切触发",
            Self::DnsUpdateFailed => "DNS 更新失败",
            Self::ProxyAnomaly => "代理防呆告警",
            Self::Test => "Webhook 测试通知",
        }
    }

    pub fn level(self) -> &'static str {
        match self {
            Self::RegimeChanged | Self::Test => "info",
            Self::FailoverSwitch | Self::ProxyAnomaly => "warn",
            Self::DnsUpdateFailed => "error",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct WebhookEvent {
    pub kind: WebhookEventKind,
    pub title: String,
    pub message: String,
    pub ip: Option<String>,
    pub target_ip: Option<String>,
    pub regime: Option<String>,
}

impl WebhookEvent {
    pub fn new(kind: WebhookEventKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            title: format!("[cf-smart-dns] {}", kind.title_zh()),
            message: message.into(),
            ip: None,
            target_ip: None,
            regime: None,
        }
    }
}

/// Minimal generic Webhook notifier (Spec B4): pushes critical events only.
/// Compatible with Telegram / WeCom / Feishu / DingTalk / PushPlus / custom JSON templates.
#[derive(Clone)]
pub struct WebhookNotifier {
    client: reqwest::Client,
}

impl Default for WebhookNotifier {
    fn default() -> Self {
        Self::new()
    }
}

impl WebhookNotifier {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { client }
    }

    pub async fn send_if_configured(&self, cfg: &AppConfig, event: &WebhookEvent) {
        let Some(url) = cfg
            .webhook_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };

        if let Err(err) = self
            .send(
                url,
                &cfg.webhook_headers,
                cfg.webhook_template.as_deref(),
                event,
            )
            .await
        {
            tracing::warn!(
                event = event.kind.as_str(),
                error = %err,
                "Webhook 推送失败"
            );
        }
    }

    pub async fn send(
        &self,
        url: &str,
        custom_headers: &[(String, String)],
        template: Option<&str>,
        event: &WebhookEvent,
    ) -> Result<()> {
        let body = render_payload(url, template, event);
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        for (k, v) in custom_headers {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.trim().as_bytes()),
                HeaderValue::from_str(v.trim()),
            ) {
                headers.insert(name, val);
            }
        }

        let resp = self
            .client
            .post(url)
            .headers(headers)
            .body(body)
            .send()
            .await
            .context("发送 Webhook 请求失败")?;

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!(
                "Webhook 返回非成功状态 HTTP {}: {}",
                status.as_u16(),
                text
            ));
        }

        Ok(())
    }
}

pub fn render_payload(url: &str, template: Option<&str>, event: &WebhookEvent) -> String {
    let ts = Local::now().to_rfc3339_opts(SecondsFormat::Secs, false);
    let combined = format!("{}\n{}", event.title, event.message);

    if let Some(tpl) = template.map(str::trim).filter(|s| !s.is_empty()) {
        return tpl
            .replace("{{title}}", &json_escape_inner(&event.title))
            .replace("{{message}}", &json_escape_inner(&event.message))
            .replace("{{text}}", &json_escape_inner(&combined))
            .replace("{{event}}", event.kind.as_str())
            .replace("{{level}}", event.kind.level())
            .replace(
                "{{ip}}",
                &json_escape_inner(event.ip.as_deref().unwrap_or("")),
            )
            .replace(
                "{{target_ip}}",
                &json_escape_inner(event.target_ip.as_deref().unwrap_or("")),
            )
            .replace(
                "{{regime}}",
                &json_escape_inner(event.regime.as_deref().unwrap_or("")),
            )
            .replace("{{timestamp}}", &json_escape_inner(&ts));
    }

    let lower = url.to_ascii_lowercase();
    if lower.contains("qyapi.weixin.qq.com") {
        serde_json::json!({
            "msgtype": "markdown",
            "markdown": { "content": format!("**{}**\n> {}\n> 时间: {}", event.title, event.message, ts) }
        })
        .to_string()
    } else if lower.contains("open.feishu.cn") || lower.contains("open.larksuite.com") {
        serde_json::json!({
            "msg_type": "text",
            "content": { "text": format!("{}\n{}\n{}", event.title, event.message, ts) }
        })
        .to_string()
    } else if lower.contains("oapi.dingtalk.com") {
        serde_json::json!({
            "msgtype": "text",
            "text": { "content": format!("{}\n{}\n{}", event.title, event.message, ts) }
        })
        .to_string()
    } else {
        serde_json::json!({
            "event": event.kind.as_str(),
            "level": event.kind.level(),
            "title": event.title,
            "message": event.message,
            "content": combined,
            "text": combined,
            "ip": event.ip,
            "target_ip": event.target_ip,
            "regime": event.regime,
            "timestamp": ts
        })
        .to_string()
    }
}

fn json_escape_inner(s: &str) -> String {
    serde_json::to_string(s)
        .map(|quoted| quoted[1..quoted.len() - 1].to_string())
        .unwrap_or_else(|_| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::sync::{Arc, Mutex};

    use bytes::Bytes;
    use http::{Response, StatusCode};
    use http_body_util::{BodyExt, Full};
    use hyper::body::Incoming;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn webhook_sends_custom_template_and_headers() {
        let captured = Arc::new(Mutex::new((String::new(), String::new())));
        let captured_bg = Arc::clone(&captured);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = tokio::spawn(async move {
            if let Ok((tcp, _)) = listener.accept().await {
                let io = TokioIo::new(tcp);
                let svc = service_fn(move |req: hyper::Request<Incoming>| {
                    let cap = Arc::clone(&captured_bg);
                    async move {
                        let auth = req
                            .headers()
                            .get("x-secret")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        let body = req
                            .into_body()
                            .collect()
                            .await
                            .map(|b| String::from_utf8_lossy(&b.to_bytes()).to_string())
                            .unwrap_or_default();
                        *cap.lock().unwrap() = (auth, body);
                        Ok::<_, std::convert::Infallible>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::from_static(b"ok")))
                                .unwrap(),
                        )
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, svc)
                    .await;
            }
        });

        let notifier = WebhookNotifier::new();
        let mut ev = WebhookEvent::new(
            WebhookEventKind::FailoverSwitch,
            "单点故障切换 104.16.1.1 -> 104.16.1.2",
        );
        ev.ip = Some("104.16.1.1".into());
        ev.target_ip = Some("104.16.1.2".into());

        notifier
            .send(
                &format!("http://127.0.0.1:{port}/hook"),
                &[("X-Secret".into(), "top-secret".into())],
                Some(r#"{"evt":"{{event}}","msg":"{{message}}","to":"{{target_ip}}"}"#),
                &ev,
            )
            .await
            .unwrap();

        let (hdr, body) = captured.lock().unwrap().clone();
        assert_eq!(hdr, "top-secret");
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["evt"], "failover_switch");
        assert_eq!(parsed["to"], "104.16.1.2");

        server.abort();
    }
}
