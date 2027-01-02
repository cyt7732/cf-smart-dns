# Changelog

## [1.1.0] - 2027-01-02

### Highlights
- **机房拓扑感知筛选漏斗 (`src/db/schema.rs`, `src/strategy/subnet.rs`, `src/strategy/seed.rs`, `src/scheduler.rs`)**：混合抽样升级为 `80/20` 聚焦多主机抽样（单 `/24` 每轮最多抽取 4 个不同主机 IP）；新增网段 `colo` 记忆并在 SQLite Schema `v1 → v2` 迁移时自动从历史记录回填；粗筛入围（`24/60`）、粗筛晋级（`4/8`）与种子池（`6/10`）全链路引入两趟单机房软配额，兼顾异地机房热备与单机房满额回填。
- **4 路同窗并发精测与防横跳切换守卫 (`src/scheduler.rs`, `src/strategy/switch.rs`)**：精测队列升级为 4 路同窗并发探测并收紧节拍，单轮优选总耗时压缩约 5 倍（`~530s → ~90s`），消除候选间跨时段水位偏差；新增同/跨机房差异化切换门槛（同机房平稳态 `≥ 25% / 35 分`、劣化态 `≥ 35% / 60 分`），显著抑制同机房赢家诅咒横跳。
- **下载测速慢启动预热扣除与异机房代表补测 (`src/probe/speed.rs`, `src/scheduler.rs`)**：下载测速扣除首 `128 KB` TCP/TLS 慢启动预热段后计算稳态吞吐（小载荷 `< 384 KB` 自动回退全程均值）；前 5 名未达目标带宽时自动补测最多 2 个异机房榜首代表，同时免除已通过 HTTP 精测候选因测速超时导致的网段 `http_score` 重罚。
- **状态机边界收口与看板网段机房徽章 (`src/monitor/health.rs`, `src/strategy/switch.rs`, `src/scheduler.rs`, `web/src/views/PoolsView.tsx`)**：健康监测快切改为 5 种子并发探测（含异机房种子保底），双向同步小大盘 `RegimeEngine` 水位并校验目标种子延迟不超动态慢阈值；修复主循环收尾 `regime` 并发写回覆写竞态；Web 看板优质 `/24` 网段榜新增 `CF-RAY` 机房三字码徽章展示。

## [1.0.1] - 2026-12-26

### Fixed
- **种子池「僵尸种子」锁死修复 (`src/strategy/seed.rs`, `src/scheduler.rs`)**：本轮精测过的已有种子即使未进入 Top 5 下载测速或被带宽软淘汰，也会回写最新真实评分并按序更新（带宽硬错误继续累计失败并淘汰，未入库尾部节点不误入池），避免劣化节点长期霸占种子槽位挤出优质节点。

### Improved
- **独立健康监测复用 TLS 会话缓存 (`src/probe/http.rs`, `src/monitor/health.rs`)**：新增 `HttpProber::with_shared_tls` 并在 `HealthMonitor` 实例级共享 `Arc<rustls::ClientConfig>`，保留 rustls TLS 1.3 Session Ticket 缓存并消除每 3 分钟重建 `webpki-roots` 证书库开销，对齐主优选的冷启动 TLS 观测口径。
- **版本号与更新日志统一 (`Cargo.toml`, `src/web/api.rs`)**：Webhook 连通性测试消息改为动态读取 `CARGO_PKG_VERSION`，同步新增 v1.0.1 更新日志条目。

## [1.0.0] - 2026-12-26

### Highlights
- **Rust 全栈单二进制架构**：基于 Rust (Edition 2024) + `rusqlite` (bundled SQLite WAL) + `axum 0.8` + `rust-embed` 单二进制封装（Windows ~8 MB / Docker 静态镜像 ~15 MB），纯 TCP 443 + HTTPS，免除 `NET_RAW` 权限。
- **单连接精准拆段探测 (`src/probe/`)**：使用 `tokio + hyper 1.x + tokio-rustls` 显式复用单条连接，拆解 TCP / TLS / TTFB / 稳态热路径 / 下载吞吐与 `CF-RAY` 机房三字码；强制直连 Socket 并内置 `< 5ms` 透明代理防呆熔断。
- **大盘环境态势引擎 (`src/strategy/regime.rs`)**：脱离固定钟点规则，按每轮 Top-5 稳态中位与吞吐中位做 EMA（$\alpha = 0.5$）+ 迟滞回差两档态（`平稳态` / `劣化态`），联动动态带宽门槛、连续罚分（最高 +45%）、分态切换守卫与动态健康监测阈值。
- **稳态健康监测 + 5 种子小大盘快切 (`src/monitor/health.rs`)**：单连接 `1 冷 + 2 热` 稳态监测；连续 3 次偏慢时对 Top 5 种子实时对照，精准区分单点劣化与全网拥堵，快切写入真实评分。
- **Cloudflare API v4 & 传播追踪 (`src/dns/`)**：默认显式设置 `TTL = 60`（支持 `60..3600` 或 `1=Auto`）与多 A 记录容灾同步，内置写入到本机解析生效的端到端传播延迟追踪（含 `superseded` 取代状态）。
- **旧版无缝迁移 (`import-legacy`)**：CLI 与 Web 双入口支持导入旧版 `CloudflareFastCDN` 的 `seed_pool.json` / `subnet_scores.json` / `switch_state.json`，自动换算至相对标尺 `[180..420]`。
- **现代暗色曜石玻璃看板 (`web/`)**：React 19 + TypeScript + Tailwind CSS v4 + ECharts，含态势总览、耗时拆解条、24h/7d/30d 趋势图（劣化带 + 切换锚点）、轮次候选明细抽屉、种子与网段分布、SSE 实时终端日志、分组设置中心与版本更新日志弹窗。
