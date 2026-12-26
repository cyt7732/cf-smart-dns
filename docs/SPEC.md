# `cf-smart-dns` 架构与工程规范（v1.0 设计蓝图）

> **定位**：面向自建站点的 **Cloudflare 边缘 IP 持续优选与智能 DNS 守护服务**。脱离历史上游壳子，采用 **Rust + SQLite + 现代单页 Web 看板** 的单二进制全栈架构，以 **「全网大盘态势感知 + 动态策略自适应」** 为第一设计原则。

---

## 一、技术选型拍板：为什么选 Rust

在 Go 与 Rust 之间，结合本项目定位与 NAS/Windows 双端部署需求，**直接拍板选 Rust（Edition 2024）**：

1. **精准测速零抖动**：`tokio + hyper 1.x + tokio-rustls` 显式持有单条连接句柄，一次精测可精确拆出 **TCP 握手 / TLS 握手 / 首字节 TTFB / 稳态热路径 / 下载吞吐 / `CF-RAY` 机房三字码**，彻底告别高层 `HttpClient` 连接池黑盒与运行时 GC 停顿。
2. **原生 SQLite 无折腾**：`rusqlite (bundled)` 直接将官方 C 版 SQLite 静态编译进单二进制，WAL 模式下稳定省心，无需处理 Go 的 CGO 交叉编译难题或退回翻译版 SQLite。
3. **NAS 与 Windows 双端极致轻小**：
   - NAS Docker（静态 musl + `distroless/scratch`）：镜像约 **10–15 MB**，常驻内存 **5–10 MB**，且纯走 TCP 443 + HTTPS，**不再需要 `cap_add: NET_RAW`**。
   - Windows 端：单二进制 **6–8 MB**（对比旧版 `.NET` 49 MB + WinSW 18 MB），后续可用 `windows-service` 原生注册服务。
4. **强类型兜底复杂状态机**：环境态势（`Regime`）、健康监测与主循环互斥边界、错误分类全部编译期强约束，避免并发竞态回归。

---

## 二、总体架构与核心流水线

```mermaid
flowchart TD
    A["抽样层: 50% 网段加权 + 50% 全量随机"] --> B["TCP 443 并发快筛 (强制直连 + 代理防呆)"]
    B --> C["TCP 延迟分位数写入网段表 [240..900]"]
    B --> D["并发粗筛: Top 60 (1冷+1热, 纯稳态排序取 Top 8)"]
    D --> E["串行精测: 种子 Top 4 + 粗筛 Top 8 + 当前 IP"]
    E --> F["hyper 单连接精测: 拆 TCP / TLS / TTFB / 稳态 / CF-RAY"]
    F --> G["大盘水位计算 & 环境态更新 (平稳 / 劣化)"]
    G --> H["动态下载测速门控 + 连续带宽罚分"]
    H --> I["更新种子库 (Top 10) & 网段相对分表"]
    I --> J["SwitchLock 内策略态切换判定"]
    J --> K["Cloudflare DNS 更新 (显式 TTL=60) + 传播追踪 + Webhook"]
    M["独立健康监测: 3min 稳态探测 (1冷+2热)"] -.->|"连续3次偏慢/失败"| N["快切: 测 5 种子实时小大盘"]
    N -.->|"单点独烂 (>=25% 更优) 或断连"| J
    N -.->|"5 种子同慢 = 全网刚劣化"| G
```

---

## 三、核心算法设计（基于 10 天 400 轮实测数据标定）

### 1. 环境态势引擎（不看时钟，只看大盘）

旧版与固定钟点规则的死穴在于：**劣化并不只在固定晚高峰出现**（实测 `12-20` 周日 `09:33` 断崖劣化一整天，工作日 `09:00–10:30` 也常有毛刺）。每轮精测的 12–13 个候选天然就是全网实时大盘样本：

- **大盘稳态水位 `env_warm_ms`**：本轮精测通过候选中 Top-5 稳态延迟中位数，做短周期 EMA（$\alpha = 0.5$）。
- **大盘吞吐水位 `env_speed_mbps`**：本轮已测速候选的下载速度中位数，做短周期 EMA（$\alpha = 0.5$）。
- **两档策略态（带迟滞回差，防边界振荡）**：
  - `Normal → Degraded`：`env_warm_ms >= 150ms` **或** `env_speed_mbps < 6.0 Mbps`
  - `Degraded → Normal`：`env_warm_ms <= 130ms` **且** `env_speed_mbps >= 8.0 Mbps`
  - *(400 轮实测回放：9.5 天仅切换 33 次，日均 3.5 次，零振荡，精准命中早高峰、晚高峰与周日全天拥堵。)*

### 2. 动态标准与策略联动矩阵

| 模块 | 平稳态（`Normal`） | 劣化态（`Degraded`） | 核心规则 |
|---|---|---|---|
| **下载硬门槛** | 自动顶在配置上限（默认 `4.0 Mbps`） | 自动下探保底（实测约 `1.3 Mbps`） | 零滞后取本轮中位：`clamp(round_speed_med * 0.5, 1.0, config.min_speed_mbps)` |
| **带宽罚分参考** | 参考配置值（默认 `10.0 Mbps`） | 自动贴近本轮高分位（约 `4–6 Mbps`） | `clamp(round_speed_p75, 4.0, config.target_speed_mbps)`，最大罚分 `+45%`，晚高峰一旦冒出 `10M+` 稀缺节点立刻以 0 罚分胜出 |
| **未测速尾部修正** | 严禁绕过测速白嫖排名 | 同左 | 修复旧版 Bug：已通过速度测验的候选永远排在未测速尾部之前；未测速候选仅在已测候选不足时兜底，绝不因前列低速淘汰而被反超入种子库 |
| **主循环切换守卫** | 提升 `>= 15%` **且** 降分 `>= 20` | 提升 `>= 20%` **且** 降分 `>= 35` | 保留白昼路由漂移纠偏能力，同时挡掉凌晨 `105→93ms` 微抖与高峰噪声横跳；排入后 `1/3` 或硬故障仍直接切 |
| **健康监测 & 快切** | 稳态阈值 `max(220ms, env_warm * 1.8)` | 稳态阈值自动跟随放大（约 `380–450ms`） | 见下节「稳态健康监测 + 小大盘快切」 |
| **网段分数学习** | HTTP 命中记**本轮相对分** | 同左，绝不因大盘劣化惩罚主力网段 | `clamp(200 * (item.score / top.score), 180, 420)`；下载低速**不调用**失败扣分，仅 HTTP 硬故障/测速彻底超时才扣分 |

### 3. 稳态健康监测 + 5 种子实时小大盘快切

彻底废除旧版「单次冷启动 + `700~1050ms` 绝对阈值」导致的连环误切：

- **探测方式**：独立后台任务每 3 分钟（黄牌期 1 分钟）用**单条复用连接做 1 冷 + 2 热**（约 3 秒），只依据**稳态延迟**与**硬失败**判定偏慢。
- **快切自带实时小大盘对照**：连续 3 次偏慢触发快切时，对种子库 Top 5 同样执行 `1 冷 + 2 热` 稳态探测：
  - **若全部种子稳态均接近当前慢样本（种子最优未快 `>= 25%`）**：证明是**全网刚发生大盘劣化**而非单点故障 → **跳过无效 DNS 切换**，并立即将这 5 个种子的稳态中位写入 `env_warm_ms` 主动感知劣化。
  - **若种子最优显著更快（`>= 25%`）或当前 IP 硬断连**：立即切 DNS，并将该种子的**真实稳态分**写入 `switch_state`（不再写 `0`）。

### 4. 精准探测与评分口径

- **粗筛（并发 6 路，60 选 8）**：1 冷 + 1 热，**纯按稳态 `WarmScore` 排序**（彻底清除旧版冷启动分层干扰）。
- **精测（串行，种子 Top 4 + 粗筛 Top 8 + 当前 IP）**：
  - 单条 `hyper + tokio-rustls` 连接连续发 5 次探测（第 1 次记 `tcp_ms` / `tls_ms` / `ttfb_ms` / `cold_ms` 与响应头 `cf-ray` 机房码；第 2–5 次记热路径 `warm_ms`）。
  - 统一评分公式：$\text{Score} = \text{Median}(\text{warm}) \times (1 + \text{CV}_{\text{warm}}) \times (1 + \text{LossRate})$。
  - 冷启动仅作观测记录，不淘汰候选、不扣种子分；追加观测可选 0–2 次，默认精简为复用首测 + 1 次独立冷测以缩短单轮耗时。

---

## 四、高星项目借鉴清单（全部纳入 v1.0）

| 编号 | 能力 | 实现要点 | 价值 |
|---|---|---|---|
| **B1** | **`CF-RAY` 机房三字码** | 从每次探测 HTTPS 响应头解析 `CF-RAY: <id>-<COLO>`（如 `HKG`/`NRT`/`SIN`/`SJC`），随候选、种子、历史落库展示；支持可选机房白/黑名单过滤 | 零额外请求开销；一眼看清晚高峰是否绕道美西 |
| **B2** | **强制直连 + 代理防呆** | 探测层原生直连 Socket，完全无视 `HTTP_PROXY`/`HTTPS_PROXY` 环境变量；整轮 TCP 中位 `< 5ms` 判定疑似透明代理/回环，告警并跳过写库 | 彻底杜绝宿主机误开代理毒化 5,956 个网段分 |
| **B3** | **显式可控 TTL + 多 A 记录预留** | Cloudflare API 更新 A 记录默认显式传 `ttl = 60`（可配置 `60..3600` 或 `1=Auto`），解决 `Auto` 导致传播延迟达 5 分钟的问题；每组域名支持配置 `record_count`（默认 `1`，可设 `2..N` 写多条 A 记录） | DNS 切换生效提速 5 倍；天然支持多 IP 容灾 |
| **B4** | **极简通用 Webhook** | 单一可配置 Webhook（URL + 可选 JSON 模板/Header，兼容 Telegram / 企微 / PushPlus / 飞书），**仅关键事件推送**（环境态切换、灾备快切、DNS 更新失败、代理异常告警） | 零刷屏、运维有感知、无需维护十几个 SDK |
| **B5** | **双栈 `IpAddr` + `--check` 自检** | 数据结构与数据库均按 `IpAddr`（文本存标准 IP）设计，首版跑 IPv4，后续开 IPv6/AAAA 零重构；CLI 提供 `cf-smart-dns --check` 一键验配置、直连探测、CF Token Zone 权限与 SQLite 读写 | 部署排障一步到位 |

---

## 五、SQLite 存储设计（单文件 `cf-smart-dns.db`，WAL 模式）

全部状态收敛进单个 SQLite 文件（默认 `/data/cf-smart-dns.db`），开启 `journal_mode = WAL`、`synchronous = NORMAL`、`busy_timeout = 5000`，支持长周期 30 天+ 聚合查询与自动清理过期明细：

```sql
-- 1. 运行配置（环境变量作初值，Web 修改落库热生效；敏感字段掩码输出）
CREATE TABLE settings (
    key         TEXT PRIMARY KEY,
    value       TEXT NOT NULL,
    updated_at  INTEGER NOT NULL
);

-- 2. 当前全局状态（单例行 id=1：当前在用 IP、评分、环境态、大盘 EMA 水位）
CREATE TABLE runtime_state (
    id              INTEGER PRIMARY KEY CHECK (id = 1),
    current_ip      TEXT,
    current_colo    TEXT,
    current_score   REAL NOT NULL DEFAULT 0,
    current_warm_ms REAL NOT NULL DEFAULT 0,
    current_cold_ms REAL NOT NULL DEFAULT 0,
    current_mbps    REAL,
    last_switch_at  INTEGER,
    consec_failures INTEGER NOT NULL DEFAULT 0,
    regime          TEXT NOT NULL DEFAULT 'normal', -- 'normal' | 'degraded'
    env_warm_ms     REAL NOT NULL DEFAULT 110,
    env_speed_mbps  REAL NOT NULL DEFAULT 12,
    regime_since    INTEGER NOT NULL
);

-- 3. 优选轮次汇总（默认保留 90 天）
CREATE TABLE runs (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    started_at         INTEGER NOT NULL,
    finished_at        INTEGER NOT NULL,
    trigger            TEXT NOT NULL,     -- 'scheduled' | 'manual' | 'failover' | 'config'
    regime             TEXT NOT NULL,     -- 本轮判定环境态
    env_warm_ms        REAL,
    env_speed_mbps     REAL,
    eff_min_speed_mbps REAL,              -- 本轮实际生效动态门槛
    eff_target_mbps    REAL,
    sampled_count      INTEGER NOT NULL,
    tcp_passed         INTEGER NOT NULL,
    coarse_passed      INTEGER NOT NULL,
    refine_total       INTEGER NOT NULL,
    refine_passed      INTEGER NOT NULL,
    assigned_ip        TEXT,
    assigned_colo      TEXT,
    assigned_warm_ms   REAL,
    assigned_cold_ms   REAL,
    assigned_mbps      REAL,
    switched           INTEGER NOT NULL DEFAULT 0,
    switch_reason      TEXT,
    dns_ok             INTEGER NOT NULL DEFAULT 1
);

-- 4. 每轮候选明细（默认保留 14 天，按 run_id 级联删除）
CREATE TABLE run_candidates (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id      INTEGER NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    ip          TEXT NOT NULL,
    source      TEXT NOT NULL,            -- 'seed' | 'coarse' | 'current'
    colo        TEXT,
    http_ok     INTEGER NOT NULL,
    http_total  INTEGER NOT NULL,
    tcp_ms      REAL,
    tls_ms      REAL,
    cold_ms     REAL,
    warm_ms     REAL,
    warm_cv     REAL,
    mbps        REAL,
    raw_score   REAL,
    final_score REAL,
    passed      INTEGER NOT NULL,
    reject_note TEXT
);

-- 5. 延迟与吞吐采样序列（供 24h / 7d / 30d 趋势图，默认保留 30 天）
CREATE TABLE metrics_series (
    ts          INTEGER NOT NULL,
    source      TEXT NOT NULL,            -- 'selection' | 'health' | 'heartbeat'
    ip          TEXT NOT NULL,
    colo        TEXT,
    regime      TEXT NOT NULL,
    tcp_ms      REAL,
    tls_ms      REAL,
    cold_ms     REAL,
    warm_ms     REAL NOT NULL,
    mbps        REAL,
    ok          INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX idx_metrics_ts ON metrics_series(ts);

-- 6. 种子 IP 库（Top 10）
CREATE TABLE seed_pool (
    ip              TEXT PRIMARY KEY,
    colo            TEXT,
    score           REAL NOT NULL,
    warm_ms         REAL NOT NULL,
    mbps            REAL,
    consec_failures INTEGER NOT NULL DEFAULT 0,
    last_seen       INTEGER NOT NULL
);

-- 7. /24 网段分数表（~5956 条，采用相对分）
CREATE TABLE subnet_scores (
    subnet      TEXT PRIMARY KEY,
    http_score  REAL NOT NULL DEFAULT 0,  -- 相对分 EMA [180..420]
    best_score  REAL NOT NULL DEFAULT 0,
    hits        INTEGER NOT NULL DEFAULT 0,
    failures    INTEGER NOT NULL DEFAULT 0,
    tcp_score   REAL NOT NULL DEFAULT 500,
    tcp_samples INTEGER NOT NULL DEFAULT 0,
    last_seen   INTEGER NOT NULL
);

-- 8. 统一事件流（环境态切换、黄牌、解除、快切、灾备、告警，保留 30 天）
CREATE TABLE events (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    ts         INTEGER NOT NULL,
    category   TEXT NOT NULL,             -- 'regime' | 'health' | 'switch' | 'dns' | 'system'
    level      TEXT NOT NULL,             -- 'info' | 'warn' | 'error'
    ip         TEXT,
    target_ip  TEXT,
    metric_ms  REAL,
    threshold  REAL,
    message    TEXT NOT NULL
);
CREATE INDEX idx_events_ts ON events(ts DESC);

-- 9. DNS 传播延迟记录（保留 30 天）
CREATE TABLE dns_propagations (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    ts          INTEGER NOT NULL,
    provider    TEXT NOT NULL,
    domain      TEXT NOT NULL,
    target_ip   TEXT NOT NULL,
    ttl         INTEGER NOT NULL,
    delay_ms    INTEGER,
    status      TEXT NOT NULL             -- 'success' | 'timeout' | 'superseded'
);
CREATE INDEX idx_dns_prop_ts ON dns_propagations(ts DESC);
```

> **旧版平滑迁移**：内置 `cf-smart-dns import-legacy <old_data_dir>` 子命令（同时支持 Web 端导入），自动读取旧版 `seed_pool.json`、`subnet_scores.json` 并按新相对标尺转换入库，零冷启动成本无缝接管历史积累。

---

## 六、后端接口契约（`axum` + SSE）

| 接口 | 用途 |
|---|---|
| `GET /api/overview` | 首页聚合：运行状态、当前 IP 与分段耗时、机房码、环境态与大盘水位、实时生效动态门槛、下轮倒计时、DNS 域名组 |
| `GET /api/metrics?range=24h\|7d\|30d` | SQLite 降采样趋势数据（稳态、冷启动、吞吐、劣化态背景区间、IP 切换锚点） |
| `GET /api/runs?limit=50&before=<id>` | 优选轮次分页列表；`GET /api/runs/{id}` 返回该轮全部候选明细 |
| `GET /api/pools` | 种子库 Top 10 + 网段分数榜 Top 20 + 全网覆盖统计 + 机房分布统计 |
| `GET /api/events?category=&limit=100` | 健康检查、快切、环境态切换、DNS 传播统计 |
| `GET /api/logs/stream` | **SSE 实时日志推送**（支持历史回放最近 300 行 + 实时增量，告别轮询） |
| `GET /api/settings` / `PUT /api/settings` | 配置读写与热更新（写操作校验自定义请求头 `X-CFSD-Action` 防 CSRF，支持可选 Basic Auth） |
| `POST /api/actions/select` / `revalidate` | 手动触发「立即优选」或「立即复检」 |
| `GET /api/changelog` | 返回内置版本更新日志，供前端顶栏版本徽章点击弹出查看 |

---

## 七、现代精致前端设计规范

- **技术栈**：`React 19` + `TypeScript` + `Vite` + `Tailwind CSS v4` + `ECharts` + `Lucide`（编译产物放 `web/dist`，由 Rust `rust-embed` 打入单二进制）。
- **视觉美学与质感**：
  - **基底**：深邃曜石黑（`#090B10`）+ 细微径向环境微光（随当前环境态微妙变色：平稳态为克制青翠/靛蓝光晕，劣化态转为琥珀暖光晕）+ 半透明玻璃卡片与 `1px` 柔光边框，杜绝旧版局促、廉价的表格堆砌感。
  - **排版**：清晰的大字号等宽关键数字（`JetBrains Mono` / `tabular-nums`），充分留白与视觉呼吸感。
  - **版本与更新日志**：顶栏 `CF Smart DNS` 标题旁固定放置 `v1.0.0` + 可点击更新日志标签，便于随时查阅版本变更。
- **五大精炼视图**（左侧极简导航，桌面/移动端自适应）：
  1. **态势总览（Overview）**：
     - Hero 主卡：当前 IP + 机房徽章（如 `HKG`）+ **实时环境态胶囊（平稳 / 劣化）** + 大盘水位与当前生效动态门槛（一目了然看出系统此刻为何收紧或放宽）+ 一键「立即优选 / 复检」
     - **耗时拆解条**：可视化 `TCP` / `TLS` / `TTFB` / `稳态` / `下载吞吐` 分段条
     - **多周期趋势主图（24h / 7d / 30d）**：渐变面积折线叠加吞吐、背景淡色带标出劣化区间、竖向标记点展示 IP 切换
  2. **优选记录（Runs）**：轮次卡片流 + 抽屉式展开每轮 13 个候选明细（机房、分段耗时、动态门槛通过/罚分详情）
  3. **节点与网段（Pools）**：种子库 Top 10、优质 `/24` 网段 Top 15（相对分与权重进度条）、机房 `colo` 命中占比环图
  4. **监控与事件（Events）**：健康监测/快切/环境态切换统一时间线 + DNS 传播延迟统计卡片（中位 / P95 / 域名对比）
  5. **实时日志 & 设置（Logs / Settings）**：SSE 零延迟终端日志流（级别与关键字筛选）+ 分组卡片式设置中心（含 CF Token 测试、TTL、Webhook 测试与旧版 `/data` 导入）

---

## 八、推荐目录结构与分阶段落地计划

### 仓库结构（`cf-smart-dns`）

```text
cf-smart-dns/
├── Cargo.toml
├── Dockerfile                  # 多阶段静态构建 (~15MB 最终镜像)
├── docker-compose.yml
├── .github/workflows/
│   └── release.yml             # CI 单测 + linux/amd64 & arm64 ghcr.io + Windows exe
├── crates / src/
│   ├── main.rs                 # CLI 入口 (run / --check / import-legacy)
│   ├── config.rs               # 强类型配置、环境变量与 DB 热加载
│   ├── db/                     # SQLite 初始化、迁移、读写仓储、历史保留清理
│   ├── probe/
│   │   ├── tcp.rs              # TCP 443 并发快筛 + 代理异常检测
│   │   ├── http.rs             # hyper + tokio-rustls 单连接精测 (拆 TCP/TLS/TTFB/稳态/CF-RAY)
│   │   └── speed.rs            # 真实载荷流式下载测速 (含 SPA 回退识别与空闲超时)
│   ├── strategy/
│   │   ├── score.rs            # 统一 ProbeScore 评分器
│   │   ├── regime.rs           # 环境大盘水位 EMA + 平稳/劣化迟滞状态机
│   │   ├── speed_gate.rs       # 零滞后动态带宽门槛 + 连续罚分 + 尾部修正
│   │   ├── subnet.rs           # /24 网段表 (TCP 分位数 + HTTP 相对分 + 衰减加权抽样)
│   │   ├── seed.rs             # 种子库 Top 10 (轮换复测 + 硬故障淘汰)
│   │   └── switch.rs           # 策略态切换判定
│   ├── dns/
│   │   ├── mod.rs              # DnsProvider trait (预留多服务商扩展)
│   │   ├── cloudflare.rs       # Cloudflare API v4 (显式 TTL + 多 A 记录)
│   │   └── propagation.rs      # DNS 传播延迟端到端监控
│   ├── monitor/
│   │   ├── health.rs           # 独立稳态健康监测 + 5 种子实时小大盘快切
│   │   └── notify.rs           # 关键事件通用 Webhook
│   ├── scheduler.rs            # 主优选循环、SwitchLock 协调、手动动作队列
│   └── web/                    # axum 路由、SSE 日志广播、rust-embed 前端托管
└── web/                        # React 19 + Vite + Tailwind v4 + ECharts 前端工程
```

### 分阶段里程碑（建议新工作区按此顺序推进）

1. **M1 · 骨架与核心引擎**：建仓 + SQLite Schema + 配置/自检 `--check` + `probe`（TCP/HTTP/SpeedTest/`CF-RAY`）+ `strategy`（评分、环境态、动态门控、网段相对分、切换判定）+ 全套离线单元测试。
2. **M2 · 守护闭环与 CF 集成**：`dns/cloudflare`（含 TTL=60 与传播监控）+ `monitor/health`（稳态监测 + 5 种子小大盘快切）+ `notify` Webhook + `import-legacy` 旧数据导入 + `DRY_RUN` 真机实测验证。
3. **M3 · 精致现代前端**：搭建 `web/` 现代暗色看板 + SSE 实时日志 + 多周期图表 + 在线配置，打入 `rust-embed` 验证单二进制运行。
4. **M4 · 交付与平滑切换**：补齐多架构 `Dockerfile` 与 GitHub Actions 自动发版，NAS 先拉新镜像用 `DRY_RUN` + 导入旧数据对照跑一晚，确认稳态与切换表现优于旧版后直接切正式生产。
