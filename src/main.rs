use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;

use cf_smart_dns::check::run_self_check;
use cf_smart_dns::config::AppConfig;
use cf_smart_dns::db::Database;
use cf_smart_dns::legacy::import_legacy_dir;
use cf_smart_dns::logs::LogHub;
use cf_smart_dns::scheduler::{AppRuntime, SchedulerTimings};
use cf_smart_dns::web::{self, WebState};

#[derive(Debug, Parser)]
#[command(
    name = "cf-smart-dns",
    version,
    about = "Cloudflare edge IP optimizer and smart DNS daemon"
)]
struct Cli {
    /// 一键自检配置、SQLite 读写、直连探测与 Cloudflare API 权限
    #[arg(long)]
    check: bool,

    /// 自检时跳过外网探测与 Cloudflare API 请求（纯离线校验）
    #[arg(long)]
    offline: bool,

    /// 覆盖 SQLite 数据库文件路径
    #[arg(long)]
    db: Option<PathBuf>,

    /// 单次运行一轮优选后立即退出（配合 DRY_RUN=true 便于实机验证）
    #[arg(long)]
    once: bool,

    /// 使用紧凑探测间隔（仅建议用于本地演练/验证）
    #[arg(long)]
    fast: bool,

    /// 仅启动 Web 看板（不跑后台优选与健康探测，用于离线浏览历史库/UI 验收）
    #[arg(long)]
    web_only: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// 运行守护服务（默认模式）
    Run,
    /// 一键自检（等价于 --check）
    Check {
        /// 跳过外网探测与 Cloudflare API 请求
        #[arg(long)]
        offline: bool,
    },
    /// 导入旧版 CloudflareFastCDN 数据目录（seed_pool.json / subnet_scores.json）
    ImportLegacy {
        /// 旧版 /data 目录路径
        dir: PathBuf,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("fatal: {err:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    let mut cfg = AppConfig::from_env();
    if let Some(db_override) = cli.db {
        cfg.db_path = db_override;
    }

    let log_hub = LogHub::new();
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(cfg.log_level.clone()));
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_target(false))
        .with(log_hub.layer())
        .init();

    if cli.check {
        let report = run_self_check(&cfg, cli.offline).await?;
        return Ok(if report.ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }

    match cli.command {
        Some(Commands::Check { offline }) => {
            let report = run_self_check(&cfg, offline || cli.offline).await?;
            Ok(if report.ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Some(Commands::ImportLegacy { dir }) => {
            let db = Database::open(&cfg.db_path)?;
            let report = import_legacy_dir(&db, &dir)?;
            println!("=== 旧版数据导入完成 ===");
            println!("  目标数据库: {}", cfg.db_path.display());
            println!("  种子 IP:    {}", report.seeds_imported);
            println!(
                "  网段记录:   {}（含 HTTP 命中 {} 个）",
                report.subnets_imported, report.subnets_with_http_hits
            );
            if let Some(ip) = &report.current_ip_imported {
                println!("  当前 IP:    {ip}");
            }
            for note in &report.notes {
                println!("  - {note}");
            }
            Ok(ExitCode::SUCCESS)
        }
        Some(Commands::Run) | None => {
            let db = Database::open(&cfg.db_path)?;
            let overrides = db.get_all_settings()?;
            if !overrides.is_empty() {
                cfg.apply_db_overrides(&overrides);
            }
            if let Err(errs) = cfg.validate() {
                for e in errs {
                    tracing::error!("配置校验失败: {e}");
                }
                return Ok(ExitCode::FAILURE);
            }

            let timings = if cli.fast {
                SchedulerTimings::fast()
            } else {
                SchedulerTimings::default()
            };

            let (runtime, cmd_rx) = AppRuntime::new(db, cfg.clone(), timings);

            if cli.once {
                tracing::info!(
                    version = env!("CARGO_PKG_VERSION"),
                    dry_run = cfg.dry_run,
                    fast = cli.fast,
                    "单轮模式 (--once) 启动"
                );
                let out = runtime.run_selection_round("manual").await?;
                tracing::info!(
                    run_id = out.run_id,
                    assigned = ?out.assigned_ip,
                    switched = out.switched,
                    "单轮优选完成，正常退出"
                );
                return Ok(ExitCode::SUCCESS);
            }

            tracing::info!(
                version = env!("CARGO_PKG_VERSION"),
                db = %cfg.db_path.display(),
                web = %format!("{}:{}", cfg.web_host, cfg.web_port),
                dry_run = cfg.dry_run,
                web_only = cli.web_only,
                "cf-smart-dns 服务启动"
            );

            let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

            let web_state = WebState {
                runtime: runtime.clone(),
                logs: log_hub.clone(),
            };
            let web_host = cfg.web_host.clone();
            let web_port = cfg.web_port;
            let web_rx = shutdown_rx.clone();
            let web_task = tokio::spawn(async move {
                if let Err(e) = web::serve(web_state, &web_host, web_port, web_rx).await {
                    tracing::error!(error = %e, "Web 服务启动/运行失败");
                }
            });

            if cli.web_only {
                {
                    let mut st = runtime.status.write().await;
                    st.phase = "web_only".to_string();
                    st.detail = "看板模式（未启动后台调度）".to_string();
                }
                let _ = tokio::signal::ctrl_c().await;
                let _ = shutdown_tx.send(true);
                let _ = web_task.await;
                return Ok(ExitCode::SUCCESS);
            }

            // Spawn independent steady-state health monitor
            let health_mon = runtime.health_monitor();
            let health_rx = shutdown_rx.clone();
            let health_task = tokio::spawn(async move {
                health_mon.run_loop(health_rx).await;
            });

            // Spawn main selection scheduler
            let sched_runtime = runtime.clone();
            let sched_rx = shutdown_rx.clone();
            let sched_task = tokio::spawn(async move {
                sched_runtime.run_scheduler_loop(cmd_rx, sched_rx).await;
            });

            // Wait for Ctrl-C (or SIGTERM on Unix)
            wait_shutdown_signal().await;
            tracing::info!("收到退出信号，正在优雅关闭...");
            let _ = shutdown_tx.send(true);
            let _ = tokio::join!(web_task, health_task, sched_task);
            Ok(ExitCode::SUCCESS)
        }
    }
}

async fn wait_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
