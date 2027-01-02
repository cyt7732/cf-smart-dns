use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::{Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use rand::SeedableRng;
use rand::rngs::StdRng;
use rcgen::generate_simple_self_signed;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use url::Url;

use cf_smart_dns::check::run_self_check;
use cf_smart_dns::config::AppConfig;
use cf_smart_dns::db::{
    Database, MetricPoint, NewEventRecord, NewRunCandidateRecord, NewRunRecord,
};
use cf_smart_dns::probe::{
    ColoFilter, HttpProber, SpeedTestOutcome, SpeedTester, TcpPingConfig, run_tcp_screen,
};
use cf_smart_dns::strategy::regime::{Regime, RegimeEngine};
use cf_smart_dns::strategy::score::ProbeScore;
use cf_smart_dns::strategy::seed::SeedPool;
use cf_smart_dns::strategy::speed_gate::{
    SpeedCandidateInput, SpeedGateConfig, apply_speed_gate,
};
use cf_smart_dns::strategy::subnet::{SubnetScoreTable, parse_cidrs_to_subnets};
use cf_smart_dns::strategy::switch::{SwitchEvalInput, evaluate_switch};

fn make_tls_pair(domain: &str) -> (Arc<ServerConfig>, Arc<ClientConfig>) {
    let cert = generate_simple_self_signed(vec![domain.to_string()]).unwrap();
    let cert_der: CertificateDer<'static> = cert.cert.der().clone();
    let key_der = PrivateKeyDer::Pkcs8(cert.key_pair.serialize_der().into());
    let provider = cf_smart_dns::probe::crypto_provider();

    let mut srv = ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], key_der)
        .unwrap();
    srv.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    let mut roots = RootCertStore::empty();
    roots.add(cert_der).unwrap();
    let mut cli = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    cli.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    (Arc::new(srv), Arc::new(cli))
}

#[tokio::test]
async fn m1_end_to_end_offline_pipeline_from_probe_to_sqlite() {
    let (srv_cfg, cli_cfg) = make_tls_pair("edge.example.test");
    let acceptor = TlsAcceptor::from(srv_cfg);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let server = tokio::spawn(async move {
        let speed_payload = Bytes::from(vec![b'Z'; 256 * 1024]);
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            let payload = speed_payload.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let is_h2 = tls.get_ref().1.alpn_protocol() == Some(b"h2");
                let io = TokioIo::new(tls);
                let svc = service_fn(move |req: hyper::Request<Incoming>| {
                    let payload = payload.clone();
                    async move {
                        let resp = if req.uri().path() == "/speedtest" {
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/octet-stream")
                                .header("cf-ray", "abcdef0123456789-HKG")
                                .body(Full::new(payload))
                                .unwrap()
                        } else {
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "text/html")
                                .header("cf-ray", "abcdef0123456789-HKG")
                                .body(Full::new(Bytes::from_static(b"<html>ok</html>")))
                                .unwrap()
                        };
                        Ok::<_, std::convert::Infallible>(resp)
                    }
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

    // 1. Open real WAL SQLite DB in temp dir
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("cf-smart-dns.db");
    let db = Database::open(&db_path).unwrap();
    let now = 1_800_000_000_i64;

    // 2. TCP fast screen (disable proxy guard for loopback test)
    let local_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let tcp_outcome = run_tcp_screen(
        &[local_ip],
        &TcpPingConfig {
            port,
            ping_count: 3,
            concurrency: 2,
            connect_timeout: Duration::from_secs(2),
            proxy_anomaly_ms: 0.0,
        },
    )
    .await;
    assert_eq!(tcp_outcome.passed(3).len(), 1);

    // 3. Coarse screen + single-connection 5-probe refine
    let probe_url = Url::parse(&format!("https://edge.example.test:{port}/")).unwrap();
    let prober = HttpProber::new(
        probe_url,
        Duration::from_secs(3),
        vec![("X-Probe".into(), "m1".into())],
        ColoFilter::new(vec!["HKG".into()], vec![]),
    )
    .unwrap()
    .with_tls_config(Arc::clone(&cli_cfg));

    let coarse = prober
        .coarse_screen(&[local_ip], 2, Duration::ZERO)
        .await;
    assert_eq!(coarse.len(), 1);
    assert_eq!(coarse[0].colo.as_deref(), Some("HKG"));

    let stats = prober
        .probe_connection(local_ip, 5, Duration::ZERO, Duration::ZERO, 4)
        .await;
    let scored = ProbeScore::compute(&stats);
    assert!(scored.valid);
    assert_eq!(stats.colo.as_deref(), Some("HKG"));

    // 4. Streaming speed test
    let speed_url = Url::parse(&format!("https://edge.example.test:{port}/speedtest")).unwrap();
    let speed_tester = SpeedTester::new(
        speed_url,
        Duration::from_secs(5),
        Duration::from_secs(2),
        vec![],
    )
    .unwrap()
    .with_tls_config(cli_cfg);
    let mbps = match speed_tester.run(local_ip).await {
        SpeedTestOutcome::Success { mbps, colo, .. } => {
            assert_eq!(colo.as_deref(), Some("HKG"));
            mbps
        }
        other => panic!("expected speed success, got {other:?}"),
    };

    // 5. Strategy pipeline: Regime + SpeedGate + SeedPool + SubnetTable + SwitchDecision
    let mut regime = RegimeEngine::new(now);
    let reg_up = regime.update_from_round(&[scored.warm_ms], &[mbps], now);
    assert_eq!(reg_up.current, Regime::Normal);

    let gate = apply_speed_gate(
        &[SpeedCandidateInput {
            ip: local_ip,
            colo: stats.colo.clone(),
            raw_score: scored.score,
            warm_ms: scored.warm_ms,
            cold_ms: scored.cold_ms,
            tcp_ms: stats.tcp_ms,
            tls_ms: stats.tls_ms,
            speed_tested: true,
            speed_ok: true,
            mbps: Some(mbps),
            speed_error: None,
        }],
        regime.env_speed_mbps,
        &SpeedGateConfig::default(),
    );
    assert_eq!(gate.tested_passed.len(), 1);
    let winner = &gate.tested_passed[0];

    let mut seeds = SeedPool::default();
    seeds.add_or_update(
        winner.ip,
        winner.colo.clone(),
        winner.final_score,
        winner.warm_ms,
        winner.mbps,
        now,
    );
    db.replace_seeds(&seeds.to_rows()).unwrap();

    let subnets = parse_cidrs_to_subnets("127.0.0.0/24\n104.16.0.0/22");
    let mut subnet_table = SubnetScoreTable::new(subnets, vec![]);
    subnet_table.record_colo(winner.ip, winner.colo.as_deref());
    subnet_table.record_http_hits(&[(winner.ip, winner.final_score)], now);
    db.upsert_subnet_scores(&subnet_table.all_rows()).unwrap();

    let mut rng = StdRng::seed_from_u64(7);
    assert_eq!(subnet_table.sample_hybrid(4, now, &mut rng).len(), 4);

    let decision = evaluate_switch(&SwitchEvalInput {
        current_ip: None,
        current_colo: None,
        current_baseline_score: 0.0,
        candidate_ip: winner.ip,
        candidate_colo: winner.colo.clone(),
        candidate_score: winner.final_score,
        current_rank: None,
        current_was_tested: false,
        candidate_count: 1,
        current_round_score: None,
        regime: regime.regime,
    });
    assert!(decision.should_switch);

    // 6. Persist run, candidates, metric, runtime_state, event
    let run_id = db
        .insert_run_with_candidates(
            &NewRunRecord {
                started_at: now - 5,
                finished_at: now,
                trigger: "manual".into(),
                regime: regime.regime.as_str().into(),
                env_warm_ms: Some(regime.env_warm_ms),
                env_speed_mbps: Some(regime.env_speed_mbps),
                eff_min_speed_mbps: Some(gate.eff_min_speed_mbps),
                eff_target_mbps: Some(gate.eff_target_mbps),
                sampled_count: 1,
                tcp_passed: 1,
                coarse_passed: 1,
                refine_total: 1,
                refine_passed: 1,
                assigned_ip: Some(winner.ip.to_string()),
                assigned_colo: winner.colo.clone(),
                assigned_warm_ms: Some(winner.warm_ms),
                assigned_cold_ms: Some(winner.cold_ms),
                assigned_mbps: winner.mbps,
                switched: decision.should_switch,
                switch_reason: Some(decision.reason.clone()),
                dns_ok: true,
            },
            &[NewRunCandidateRecord {
                ip: winner.ip.to_string(),
                source: "coarse".into(),
                colo: winner.colo.clone(),
                http_ok: stats.success,
                http_total: stats.total,
                tcp_ms: stats.tcp_ms,
                tls_ms: stats.tls_ms,
                cold_ms: Some(winner.cold_ms),
                warm_ms: Some(winner.warm_ms),
                warm_cv: Some(scored.cv_warm),
                mbps: winner.mbps,
                raw_score: Some(winner.raw_score),
                final_score: Some(winner.final_score),
                passed: true,
                reject_note: None,
            }],
        )
        .unwrap();

    db.insert_metric(&MetricPoint {
        ts: now,
        source: "selection".into(),
        ip: winner.ip.to_string(),
        colo: winner.colo.clone(),
        regime: regime.regime.as_str().into(),
        tcp_ms: stats.tcp_ms,
        tls_ms: stats.tls_ms,
        cold_ms: Some(winner.cold_ms),
        warm_ms: winner.warm_ms,
        mbps: winner.mbps,
        ok: true,
    })
    .unwrap();

    db.insert_event(&NewEventRecord {
        ts: now,
        category: "switch".into(),
        level: "info".into(),
        ip: None,
        target_ip: Some(winner.ip.to_string()),
        metric_ms: Some(winner.warm_ms),
        threshold: None,
        message: decision.reason,
    })
    .unwrap();

    let (loaded_run, loaded_cands) = db.get_run_with_candidates(run_id).unwrap().unwrap();
    assert_eq!(loaded_run.assigned_colo.as_deref(), Some("HKG"));
    assert_eq!(loaded_cands.len(), 1);
    assert_eq!(db.load_seeds().unwrap().len(), 1);
    assert_eq!(db.load_subnet_scores().unwrap().len(), 1);

    // 7. Offline `--check` passes cleanly on temp DB
    let cfg = AppConfig {
        db_path,
        ..AppConfig::default()
    };
    let check = run_self_check(&cfg, true).await.unwrap();
    assert!(check.ok());

    server.abort();
}

#[test]
fn replay_multi_day_regime_cycles_with_zero_boundary_oscillation() {
    let mut eng = RegimeEngine::new(0);
    let mut transitions = 0usize;

    // Simulate 10 days x 24 hourly rounds (240 rounds):
    // - Day 0..8: normal daytime (95-115ms, 12-18Mbps), evening peak 19-23 (170-210ms, 2-4Mbps)
    // - Day 5 (Sunday anomaly): degraded all day from 09:00 to 23:00 (180ms, 2.5Mbps)
    for day in 0..10 {
        for hour in 0..24 {
            let ts = (day * 24 + hour) * 3600;
            let is_degraded_window =
                (19..=23).contains(&hour) || (day == 5 && (9..=23).contains(&hour));

            let (warms, speeds) = if is_degraded_window {
                (vec![175.0, 185.0, 195.0, 200.0, 210.0], vec![2.2, 2.8, 3.4])
            } else if hour == 18 {
                // Boundary pre-peak jitter right inside hysteresis band (138ms, 7.2Mbps)
                (vec![132.0, 136.0, 138.0, 142.0, 145.0], vec![6.8, 7.2, 7.6])
            } else {
                (vec![98.0, 102.0, 105.0, 108.0, 112.0], vec![12.0, 14.5, 16.0])
            };

            let up = eng.update_from_round(&warms, &speeds, ts);
            if up.transitioned {
                transitions += 1;
            }
            if day == 5 && hour == 12 {
                assert_eq!(up.current, Regime::Degraded, "Sunday daytime anomaly must be detected without clock!");
            }
        }
    }

    // 10 days with 1 peak/day = ~20 transitions (enter + recover), never oscillating (>30 would mean jitter)
    assert!((18..=22).contains(&transitions), "unexpected transition count: {transitions}");
}
