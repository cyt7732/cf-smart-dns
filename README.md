# cf-smart-dns

面向自建站点的 **Cloudflare 边缘 IP 持续优选与智能 DNS 守护服务**。  
采用 **Rust (Edition 2024) + SQLite (WAL) + React 19 + ECharts** 单二进制全栈架构，以 **「全网大盘态势感知 + 动态策略自适应」** 为核心设计原则。

## 核心特性

- **极致轻小单二进制**：Windows 单文件约 **8 MB**，Docker 静态镜像约 **15 MB**、常驻内存 ~8 MB，纯走 TCP 443 + HTTPS，**不再需要 `NET_RAW` 权限**。
- **精确单连接分段探测**：基于 `tokio + hyper 1.x + tokio-rustls` 显式持有单条连接，一次精测拆解 **TCP 握手 / TLS 握手 / 首字节 TTFB / 稳态热路径 / 下载吞吐 / `CF-RAY` 机房三字码**，支持机房白/黑名单过滤。
- **不看时钟只看大盘的环境态势引擎**：对每轮精测 Top-5 稳态中位与吞吐中位做短周期 EMA（$\alpha = 0.5$）+ 迟滞回差两档态（`平稳态` / `劣化态`），精准识别早晚高峰与突发性全天拥堵且零边界振荡。
- **零滞后动态带宽门控**：下载硬门槛 `clamp(round_med * 0.5, 1.0, MIN_SPEED_MBPS)` 与连续罚分参考 `clamp(round_p75, 4.0, TARGET_SPEED_MBPS)`（最高 +45%）随本轮大盘即时缩放；已测速通过候选永远排在未测速尾部之前。
- **稳态健康监测 + 5 种子实时小大盘快切**：每 3 分钟（黄牌期 1 分钟）单连接 `1 冷 + 2 热` 探测，连续 3 次偏慢时对 Top 5 种子同步实测——全网同慢则主动切入劣化态并跳过无效切换；单点独烂（≥25% 更快）或硬断连立即秒切并写入真实评分。
- **强制直连 + 透明代理防呆**：探测完全绕过 `HTTP_PROXY`/`HTTPS_PROXY`；整轮 TCP 中位 `< 5ms` 自动告警并跳过写入网段分数表。
- **Cloudflare 显式 TTL + 多 A 记录容灾 + 传播追踪**：默认显式写入 `TTL = 60`（可配置 `60..3600` 或 `1=Auto`），支持每域名写入多条 A 记录（`RECORD_COUNT`），自动追踪写入到本机解析生效的端到端传播耗时。
- **现代暗色曜石玻璃 Web 看板**：内嵌于单二进制，含态势总览、24h/7d/30d 趋势图、轮次候选抽屉、种子与网段分布、事件与传播统计、SSE 零延迟实时日志及热生效配置中心。

---

## 快速上手

### 1. Docker Compose（推荐用于 NAS / Linux）

```bash
cp .env.example .env
# 编辑 .env 或直接启动后在 Web 页面中配置
docker compose up -d
```

打开浏览器访问 `http://<NAS_IP>:19401`。

### 2. 一键自检（`--check`）

部署或排障时可一键校验配置合法性、SQLite WAL 读写、5,956 个 `/24` 网段展开、直连 Cloudflare 边缘探测（含 `CF-RAY` 与代理防呆）以及 Cloudflare Token / Zone 权限：

```bash
# 本地 / Windows
./cf-smart-dns --check

# Docker 容器内
docker exec cf-smart-dns cf-smart-dns --check
```

### 3. 从旧版 `CloudflareFastCDN` 平滑迁移（零冷启动）

支持通过 CLI 或 Web「系统设置 → 旧版数据导入」读取旧版 `seed_pool.json`、`subnet_scores.json`（及可选 `switch_state.json`），自动换算至 v1.0 相对标尺 `[180..420]`：

```bash
# CLI 方式
./cf-smart-dns import-legacy /path/to/old-data

# Docker 方式（先在 docker-compose.yml 挂载旧目录到 /legacy-data:ro）
docker exec cf-smart-dns cf-smart-dns import-legacy /legacy-data
```

**推荐平滑切换流程**：
1. 新容器先以 `DRY_RUN=true` 启动，并导入旧版 `/data` 历史积累；
2. 观察一晚日志、态势总览与切换判定记录，确认稳态与切换表现优于旧版；
3. 在 Web 设置中关闭 `DRY_RUN`（或改 `.env` 后重启）并停用旧容器，完成无感切换。

---

## 常用 CLI 参数

```text
cf-smart-dns [OPTIONS] [COMMAND]

选项:
  --check             一键自检配置、SQLite、直连探测与 Cloudflare API 权限
  --offline           配合 --check 使用，跳过外网探测与 API 请求
  --db <PATH>         覆盖 SQLite 数据库路径
  --once              单次执行一轮优选后退出（适合搭配 DRY_RUN=true 验证）
  --fast              紧凑探测间隔（仅建议本地演练）
  --web-only          仅启动 Web 看板（不运行后台调度与健康监测）

子命令:
  run                 运行完整守护服务（默认）
  check               同 --check
  import-legacy <DIR> 导入旧版 CloudflareFastCDN 数据目录
```

## 核心环境变量（环境变量作初值，Web 修改落库热生效）

| 变量 | 默认值 | 说明 |
|---|---|---|
| `CLOUDFLARE_API_TOKEN` | — | Cloudflare API Token（需 `Zone:Read` + `DNS:Edit`，兼容 `CLOUDFLARE_KEY`） |
| `CLOUDFLARE_DOMAINS` | — | Top 1 主域名组（逗号分隔；支持 `CLOUDFLARE_DOMAINS2` / `3`） |
| `DNS_TTL` | `60` | 显式 TTL 秒数（`60..3600` 或 `1` 表示 Auto） |
| `RECORD_COUNT` | `1` | 每域名写入的 A 记录条数（`1..10`） |
| `HTTP_PROBE_URL` | `https://www.visa.cn/` | HTTPS 探测地址（推荐填写自有 CF 代理站点） |
| `HTTP_SPEEDTEST_URL` | *(探测站点 `/speedtest`)* | 下载测速载荷 URL |
| `COLO_ALLOW` / `COLO_BLOCK` | — | `CF-RAY` 机房三字码白/黑名单（如 `HKG,NRT` / `SJC,LAX`） |
| `MIN_SPEED_MBPS` | `4.0` | 动态带宽门槛上限（Mbps），`0` 关闭硬门槛 |
| `TARGET_SPEED_MBPS` | `10.0` | 带宽罚分舒适参考值上限（Mbps），最高罚分 +45% |
| `RUN_MINUTES` | `60` | 全量优选周期（分钟） |
| `DRY_RUN` | `false` | 演练模式：正常探测评分入库，跳过所有 DNS 写请求 |
| `PROXY_ANOMALY_MS` | `5.0` | TCP 443 中位低于该值判定疑似透明代理，熔断写网段表 |
| `WEBHOOK_URL` | — | 通用 Webhook（企微/飞书/钉钉/Telegram/PushPlus），仅关键事件推送 |
| `WEB_PORT` | `19401` | Web 看板端口，`0` 关闭 Web 服务 |
| `WEB_USERNAME` / `WEB_PASSWORD` | `admin` / *(空)* | 可选 HTTP Basic Auth，公网暴露前务必设置密码 |

---

## 本地开发与构建

```bash
# 1. 构建前端产物到 web/dist（Rust 编译期由 rust-embed 打入单二进制）
cd web && pnpm install && pnpm build && cd ..

# 2. 运行离线单测与 Clippy 静态检查
cargo test
cargo clippy --all-targets -- -D warnings

# 3. 编译 Release 单二进制（输出 target/release/cf-smart-dns）
cargo build --release
```

完整架构与算法规范详见 [docs/SPEC.md](docs/SPEC.md)。
