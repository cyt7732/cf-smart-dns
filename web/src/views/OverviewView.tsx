import { useEffect, useMemo, useState } from 'react';
import type * as echarts from 'echarts';
import {
  Activity,
  Check,
  Copy,
  Gauge,
  Globe,
  Play,
  RefreshCw,
  ShieldAlert,
  ShieldCheck,
  Sparkles,
  Timer,
  Zap,
} from 'lucide-react';
import { api, fmtMbps, fmtMs, formatRelativeCountdown, formatTime } from '../api';
import { EChartBox } from '../components/EChartBox';
import type { MetricsResponse, OverviewResponse } from '../types';

interface OverviewViewProps {
  overview: OverviewResponse | null;
  nowSec: number;
  onActionDone: (msg: string, isError?: boolean) => void;
  onRefreshOverview: () => void;
}

export function OverviewView({
  overview,
  nowSec,
  onActionDone,
  onRefreshOverview,
}: OverviewViewProps) {
  const [range, setRange] = useState<'24h' | '7d' | '30d'>('24h');
  const [metrics, setMetrics] = useState<MetricsResponse | null>(null);
  const [loadingMetrics, setLoadingMetrics] = useState(false);
  const [copied, setCopied] = useState(false);
  const [busyBtn, setBusyBtn] = useState<'select' | 'revalidate' | null>(null);

  useEffect(() => {
    let active = true;
    setLoadingMetrics(true);
    api
      .metrics(range)
      .then((res) => {
        if (active) setMetrics(res);
      })
      .catch(() => {})
      .finally(() => {
        if (active) setLoadingMetrics(false);
      });
    return () => {
      active = false;
    };
  }, [range, overview?.status.last_run_id]);

  const rt = overview?.runtime;
  const st = overview?.status;
  const isDegraded = rt?.regime === 'degraded';

  const copyIp = async () => {
    if (!rt?.current_ip) return;
    try {
      await navigator.clipboard.writeText(rt.current_ip);
      setCopied(true);
      setTimeout(() => setCopied(false), 1600);
    } catch {
      /* ignore */
    }
  };

  const triggerAction = async (kind: 'select' | 'revalidate') => {
    setBusyBtn(kind);
    try {
      const res =
        kind === 'select' ? await api.triggerSelect() : await api.triggerRevalidate();
      onActionDone(res.message);
      onRefreshOverview();
    } catch (e) {
      onActionDone(e instanceof Error ? e.message : '操作失败', true);
    } finally {
      setBusyBtn(null);
    }
  };

  // Timing breakdown segments
  const bd = st?.latest_breakdown;
  const tcpVal = bd?.tcp_ms ?? null;
  const tlsVal = bd?.tls_ms ?? null;
  const ttfbVal = bd?.ttfb_ms ?? null;
  const warmVal = bd?.warm_ms ?? (rt && rt.current_warm_ms > 0 ? rt.current_warm_ms : null);
  const coldVal = bd?.cold_ms ?? (rt && rt.current_cold_ms > 0 ? rt.current_cold_ms : null);
  const mbpsVal = bd?.mbps ?? rt?.current_mbps ?? null;

  const segTotal = (tcpVal ?? 0) + (tlsVal ?? 0) + (ttfbVal ?? 0);
  const hasBreakdown = segTotal > 0;
  const tcpPct = hasBreakdown && tcpVal ? (tcpVal / segTotal) * 100 : 0;
  const tlsPct = hasBreakdown && tlsVal ? (tlsVal / segTotal) * 100 : 0;
  const ttfbPct = hasBreakdown && ttfbVal ? (ttfbVal / segTotal) * 100 : 0;

  const chartOption = useMemo<echarts.EChartsOption>(() => {
    const pts = metrics?.points ?? [];
    const warmSeries = pts.map((p) => [p.ts * 1000, Number(p.warm_ms.toFixed(1))]);
    const coldSeries = pts
      .filter((p) => p.cold_ms && p.cold_ms > 0)
      .map((p) => [p.ts * 1000, Number((p.cold_ms ?? 0).toFixed(1))]);
    const mbpsSeries = pts
      .filter((p) => p.mbps && p.mbps > 0)
      .map((p) => [p.ts * 1000, Number((p.mbps ?? 0).toFixed(2))]);

    const markAreaData = (metrics?.degraded_bands ?? []).map(([s, e]) => [
      { xAxis: s * 1000 },
      { xAxis: e * 1000 },
    ]);

    const markLineData = (metrics?.switches ?? []).map((sw) => ({
      xAxis: sw.ts * 1000,
      label: {
        show: true,
        formatter: sw.to_ip ? `切 → ${sw.to_ip}` : '切换',
        color: '#f8fafc',
        backgroundColor: 'rgba(15, 23, 42, 0.88)',
        borderColor: 'rgba(56, 189, 248, 0.45)',
        borderWidth: 1,
        borderRadius: 4,
        padding: [3, 6],
        fontSize: 10,
      },
    }));

    return {
      backgroundColor: 'transparent',
      animationDuration: 450,
      grid: { left: 48, right: 54, top: 48, bottom: 32 },
      tooltip: {
        trigger: 'axis',
        backgroundColor: 'rgba(11, 15, 24, 0.94)',
        borderColor: 'rgba(255,255,255,0.12)',
        borderWidth: 1,
        textStyle: { color: '#e2e8f0', fontSize: 12, fontFamily: 'JetBrains Mono, monospace' },
        axisPointer: {
          type: 'line',
          lineStyle: { color: 'rgba(148,163,184,0.3)', type: 'dashed' },
        },
      },
      legend: {
        top: 0,
        left: 'center',
        itemGap: 18,
        textStyle: { color: '#94a3b8', fontSize: 11 },
        itemWidth: 12,
        itemHeight: 8,
      },
      xAxis: {
        type: 'time',
        axisLine: { lineStyle: { color: 'rgba(255,255,255,0.08)' } },
        axisLabel: { color: '#64748b', fontSize: 11, fontFamily: 'JetBrains Mono, monospace' },
        splitLine: { show: false },
      },
      yAxis: [
        {
          type: 'value',
          name: '延迟 ms',
          nameTextStyle: { color: '#64748b', fontSize: 11, padding: [0, 0, 0, -10] },
          axisLabel: { color: '#64748b', fontSize: 11, fontFamily: 'JetBrains Mono, monospace' },
          splitLine: { lineStyle: { color: 'rgba(255,255,255,0.05)' } },
        },
        {
          type: 'value',
          name: 'Mbps',
          nameTextStyle: { color: '#64748b', fontSize: 11 },
          axisLabel: { color: '#64748b', fontSize: 11, fontFamily: 'JetBrains Mono, monospace' },
          splitLine: { show: false },
        },
      ],
      series: [
        {
          name: '稳态延迟',
          type: 'line',
          yAxisIndex: 0,
          smooth: 0.35,
          showSymbol: pts.length <= 24,
          symbolSize: 5,
          lineStyle: { width: 2.2, color: '#34d399' },
          itemStyle: { color: '#34d399' },
          areaStyle: {
            color: {
              type: 'linear',
              x: 0,
              y: 0,
              x2: 0,
              y2: 1,
              colorStops: [
                { offset: 0, color: 'rgba(52, 211, 153, 0.28)' },
                { offset: 1, color: 'rgba(52, 211, 153, 0.01)' },
              ],
            },
          },
          data: warmSeries,
          markArea:
            markAreaData.length > 0
              ? {
                  silent: true,
                  itemStyle: { color: 'rgba(245, 158, 11, 0.11)' },
                  data: markAreaData as unknown as never[],
                }
              : undefined,
          markLine:
            markLineData.length > 0
              ? {
                  symbol: ['none', 'circle'],
                  symbolSize: 5,
                  lineStyle: { color: 'rgba(56, 189, 248, 0.55)', type: 'dashed', width: 1.2 },
                  data: markLineData as unknown as never[],
                }
              : undefined,
        },
        {
          name: '冷启动(观测)',
          type: 'line',
          yAxisIndex: 0,
          smooth: 0.3,
          showSymbol: false,
          lineStyle: { width: 1.3, color: '#94a3b8', type: 'dashed' },
          itemStyle: { color: '#94a3b8' },
          data: coldSeries,
        },
        {
          name: '下载吞吐',
          type: 'line',
          yAxisIndex: 1,
          smooth: 0.35,
          showSymbol: pts.length <= 24,
          symbolSize: 4,
          lineStyle: { width: 2, color: '#38bdf8' },
          itemStyle: { color: '#38bdf8' },
          data: mbpsSeries,
        },
      ],
    };
  }, [metrics]);

  const allDomains = [
    ...(overview?.domains.rank1 ?? []),
    ...(overview?.domains.rank2 ?? []),
    ...(overview?.domains.rank3 ?? []),
  ];

  return (
    <div className="space-y-6">
      {/* Hero Card */}
      <section className="glass-card relative overflow-hidden rounded-2xl p-6 sm:p-7">
        {/* Decorative top accent line */}
        <div
          className={`pointer-events-none absolute inset-x-0 top-0 h-[2px] ${
            isDegraded
              ? 'bg-gradient-to-r from-amber-500/0 via-amber-400/75 to-orange-500/0'
              : 'bg-gradient-to-r from-emerald-500/0 via-emerald-400/70 to-sky-400/0'
          }`}
        />

        <div className="flex flex-col gap-6 lg:flex-row lg:items-start lg:justify-between">
          {/* Active IP + Colo + Regime */}
          <div className="space-y-3">
            <div className="flex flex-wrap items-center gap-2.5">
              <span className="text-xs font-medium tracking-wider text-slate-400 uppercase">
                当前在用优选节点
              </span>

              {/* Regime Capsule */}
              <span
                className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-xs font-medium ${
                  isDegraded
                    ? 'border-amber-400/30 bg-amber-500/15 text-amber-200'
                    : 'border-emerald-400/30 bg-emerald-500/12 text-emerald-200'
                }`}
              >
                <span
                  className={`h-1.5 w-1.5 rounded-full ${
                    isDegraded ? 'animate-pulse bg-amber-400' : 'bg-emerald-400'
                  }`}
                />
                {overview?.regime_meta.label ?? '平稳态'}
              </span>

              {/* Colo Badge */}
              {rt?.current_colo && (
                <span className="mono-num inline-flex items-center gap-1 rounded-full border border-sky-400/25 bg-sky-500/12 px-2.5 py-0.5 text-xs font-semibold text-sky-200">
                  <Globe className="h-3 w-3 text-sky-400" />
                  {rt.current_colo}
                </span>
              )}

              {/* Health Yellow Card Indicator */}
              {overview?.health.yellow_card && (
                <span className="inline-flex items-center gap-1 rounded-full border border-rose-400/35 bg-rose-500/15 px-2.5 py-0.5 text-xs font-medium text-rose-200">
                  <ShieldAlert className="h-3 w-3 text-rose-400" />
                  黄牌 {overview.health.bad_streak}/3
                </span>
              )}
            </div>

            <div className="flex flex-wrap items-baseline gap-3">
              <h2 className="mono-num text-3xl font-bold tracking-tight text-white sm:text-4xl">
                {rt?.current_ip ?? '等待首次优选'}
              </h2>
              {rt?.current_ip && (
                <button
                  onClick={copyIp}
                  className="inline-flex items-center gap-1 rounded-lg border border-white/10 bg-white/[0.04] px-2.5 py-1 text-xs text-slate-300 transition hover:border-white/20 hover:bg-white/[0.08] hover:text-white"
                >
                  {copied ? (
                    <>
                      <Check className="h-3.5 w-3.5 text-emerald-400" />
                      已复制
                    </>
                  ) : (
                    <>
                      <Copy className="h-3.5 w-3.5" />
                      复制 IP
                    </>
                  )}
                </button>
              )}
            </div>

            <div className="flex flex-wrap items-center gap-x-5 gap-y-1.5 text-xs text-slate-400">
              <span>
                综合评分{' '}
                <strong className="mono-num text-slate-100">
                  {rt && rt.current_score > 0 ? rt.current_score.toFixed(1) : '—'}
                </strong>
              </span>
              <span>
                上次切换{' '}
                <strong className="mono-num text-slate-200">
                  {formatTime(rt?.last_switch_at)}
                </strong>
              </span>
              <span>
                下轮倒计时{' '}
                <strong className="mono-num text-slate-200">
                  {formatRelativeCountdown(st?.next_run_at ?? null, nowSec)}
                </strong>
              </span>
              {allDomains.length > 0 && (
                <span>
                  托管域名{' '}
                  <strong className="mono-num text-slate-200">
                    {allDomains.slice(0, 2).join(', ')}
                    {allDomains.length > 2 ? ` +${allDomains.length - 2}` : ''}
                  </strong>{' '}
                  <span className="text-slate-500">
                    (TTL {overview?.domains.dns_ttl === 1 ? 'Auto' : `${overview?.domains.dns_ttl}s`}
                    {(overview?.domains.record_count ?? 1) > 1
                      ? ` · ${overview?.domains.record_count} A记录`
                      : ''}
                    )
                  </span>
                </span>
              )}
            </div>
          </div>

          {/* Quick Actions */}
          <div className="flex flex-wrap items-center gap-2.5">
            <button
              onClick={() => triggerAction('select')}
              disabled={busyBtn !== null || st?.running_action}
              className="inline-flex items-center gap-2 rounded-xl bg-gradient-to-b from-emerald-400 to-emerald-500 px-4 py-2.5 text-sm font-semibold text-slate-950 shadow-lg shadow-emerald-500/20 transition hover:brightness-110 disabled:cursor-not-allowed disabled:opacity-50"
            >
              <Play className="h-4 w-4 fill-current" />
              {busyBtn === 'select' || st?.running_action ? '执行中...' : '立即优选'}
            </button>
            <button
              onClick={() => triggerAction('revalidate')}
              disabled={busyBtn !== null || st?.running_action || !rt?.current_ip}
              className="inline-flex items-center gap-2 rounded-xl border border-white/12 bg-white/[0.05] px-4 py-2.5 text-sm font-medium text-slate-200 transition hover:border-white/25 hover:bg-white/[0.1] disabled:cursor-not-allowed disabled:opacity-45"
            >
              <RefreshCw className={`h-4 w-4 ${busyBtn === 'revalidate' ? 'animate-spin' : ''}`} />
              立即复检
            </button>
          </div>
        </div>

        {/* Dynamic Regime Watermark & Active Thresholds Grid */}
        <div className="mt-6 grid grid-cols-1 gap-3.5 sm:grid-cols-2 xl:grid-cols-4">
          <div className="glass-card-subtle rounded-xl p-4">
            <div className="flex items-center justify-between text-xs text-slate-400">
              <span>大盘稳态水位</span>
              <Activity className="h-3.5 w-3.5 text-emerald-400" />
            </div>
            <div className="mono-num mt-2 text-2xl font-semibold text-white">
              {rt ? `${rt.env_warm_ms.toFixed(1)} ms` : '—'}
            </div>
            <p className="mt-1 text-[11px] text-slate-400">
              劣化线 ≥{overview?.regime_meta.enter_warm_ms ?? 150}ms · 恢复线 ≤
              {overview?.regime_meta.recover_warm_ms ?? 130}ms
            </p>
          </div>

          <div className="glass-card-subtle rounded-xl p-4">
            <div className="flex items-center justify-between text-xs text-slate-400">
              <span>大盘吞吐水位</span>
              <Gauge className="h-3.5 w-3.5 text-sky-400" />
            </div>
            <div className="mono-num mt-2 text-2xl font-semibold text-white">
              {rt ? `${rt.env_speed_mbps.toFixed(2)} Mbps` : '—'}
            </div>
            <p className="mt-1 text-[11px] text-slate-400">
              劣化线 &lt;{overview?.regime_meta.enter_speed_mbps ?? 6}M · 恢复线 ≥
              {overview?.regime_meta.recover_speed_mbps ?? 8}M
            </p>
          </div>

          <div className="glass-card-subtle rounded-xl p-4">
            <div className="flex items-center justify-between text-xs text-slate-400">
              <span>实时动态带宽门控</span>
              <Zap className="h-3.5 w-3.5 text-amber-400" />
            </div>
            <div className="mono-num mt-2 text-2xl font-semibold text-white">
              {overview?.effective_gates.speed_enabled
                ? `${overview.effective_gates.min_speed_mbps.toFixed(2)} Mbps`
                : '未启用'}
            </div>
            <p className="mt-1 text-[11px] text-slate-400">
              配置上限 {overview?.effective_gates.config_min_speed_mbps ?? 4}M · 罚分参考{' '}
              {overview?.effective_gates.target_speed_mbps.toFixed(1) ?? 10}M
            </p>
          </div>

          <div className="glass-card-subtle rounded-xl p-4">
            <div className="flex items-center justify-between text-xs text-slate-400">
              <span>切换守卫 & 健康阈值</span>
              <ShieldCheck className="h-3.5 w-3.5 text-indigo-400" />
            </div>
            <div className="mono-num mt-2 text-2xl font-semibold text-white">
              ≥{overview?.regime_meta.switch_improve_pct ?? 15}% / -
              {overview?.regime_meta.switch_min_drop ?? 20}
            </div>
            <p className="mt-1 text-[11px] text-slate-400">
              健康监测偏慢线 {overview?.regime_meta.health_slow_threshold_ms.toFixed(0) ?? 220}ms
            </p>
          </div>
        </div>
      </section>

      {/* Timing Breakdown Bar */}
      <section className="glass-card rounded-2xl p-6">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-2">
            <Timer className="h-4 w-4 text-sky-400" />
            <h3 className="text-sm font-semibold text-slate-100">单连接分段耗时拆解</h3>
            <span className="text-xs text-slate-500">hyper + rustls 精确分项</span>
          </div>
          <div className="flex items-center gap-4 text-xs text-slate-400">
            <span>
              冷启动观测 <strong className="mono-num text-slate-200">{fmtMs(coldVal)}</strong>
            </span>
            <span>
              当前阶段 <strong className="text-slate-200">{st?.detail ?? '—'}</strong>
            </span>
          </div>
        </div>

        {/* Visual Segmented Progress Bar */}
        <div className="mt-4 flex h-3 w-full overflow-hidden rounded-full bg-slate-900/90 p-0.5 ring-1 ring-white/[0.06]">
          {hasBreakdown ? (
            <>
              <div
                style={{ width: `${Math.max(6, tcpPct)}%` }}
                className="h-full rounded-l-full bg-gradient-to-r from-emerald-500 to-emerald-400 transition-all duration-500"
                title={`TCP: ${fmtMs(tcpVal)}`}
              />
              <div
                style={{ width: `${Math.max(6, tlsPct)}%` }}
                className="mx-0.5 h-full bg-gradient-to-r from-sky-500 to-cyan-400 transition-all duration-500"
                title={`TLS: ${fmtMs(tlsVal)}`}
              />
              <div
                style={{ width: `${Math.max(6, ttfbPct)}%` }}
                className="h-full rounded-r-full bg-gradient-to-r from-indigo-500 to-violet-400 transition-all duration-500"
                title={`TTFB: ${fmtMs(ttfbVal)}`}
              />
            </>
          ) : (
            <div className="h-full w-full rounded-full bg-white/[0.04]" />
          )}
        </div>

        <div className="mt-4 grid grid-cols-2 gap-3 sm:grid-cols-5">
          {[
            { label: 'TCP 握手', val: fmtMs(tcpVal), dot: 'bg-emerald-400' },
            { label: 'TLS 握手', val: fmtMs(tlsVal), dot: 'bg-sky-400' },
            { label: '首字节 TTFB', val: fmtMs(ttfbVal), dot: 'bg-violet-400' },
            { label: '稳态热路径', val: fmtMs(warmVal), dot: 'bg-teal-300', accent: true },
            { label: '下载吞吐', val: fmtMbps(mbpsVal), dot: 'bg-cyan-300', accent: true },
          ].map((item) => (
            <div
              key={item.label}
              className="rounded-xl border border-white/[0.05] bg-white/[0.02] px-3.5 py-2.5"
            >
              <div className="flex items-center gap-1.5 text-[11px] text-slate-400">
                <span className={`h-2 w-2 rounded-full ${item.dot}`} />
                {item.label}
              </div>
              <div
                className={`mono-num mt-1 text-base font-semibold ${
                  item.accent ? 'text-white' : 'text-slate-200'
                }`}
              >
                {item.val}
              </div>
            </div>
          ))}
        </div>
      </section>

      {/* Multi-range Trend Chart */}
      <section className="glass-card rounded-2xl p-6">
        <div className="mb-4 flex flex-wrap items-center justify-between gap-3">
          <div>
            <div className="flex items-center gap-2">
              <Sparkles className="h-4 w-4 text-emerald-400" />
              <h3 className="text-sm font-semibold text-slate-100">
                稳态延迟 · 下载吞吐 · 环境态势趋势
              </h3>
            </div>
            <p className="mt-0.5 text-xs text-slate-400">
              琥珀色背景带标识大盘劣化时段 · 蓝色虚线锚点记录 IP 切换
            </p>
          </div>

          <div className="inline-flex rounded-xl border border-white/[0.08] bg-slate-950/60 p-1">
            {(['24h', '7d', '30d'] as const).map((r) => (
              <button
                key={r}
                onClick={() => setRange(r)}
                className={`mono-num rounded-lg px-3 py-1 text-xs font-medium transition ${
                  range === r
                    ? 'bg-white/12 text-white shadow-sm'
                    : 'text-slate-400 hover:text-slate-200'
                }`}
              >
                {r}
              </button>
            ))}
          </div>
        </div>

        {loadingMetrics && !metrics ? (
          <div className="flex h-80 items-center justify-center text-sm text-slate-500">
            加载趋势数据中...
          </div>
        ) : (metrics?.points.length ?? 0) === 0 ? (
          <div className="flex h-72 flex-col items-center justify-center gap-2 rounded-xl border border-dashed border-white/10 text-sm text-slate-500">
            <span>当前周期尚无采样数据</span>
            <span className="text-xs text-slate-600">
              点击上方「立即优选」或等待首轮定时优选完成后自动绘制
            </span>
          </div>
        ) : (
          <EChartBox option={chartOption} className="h-80 w-full" />
        )}
      </section>
    </div>
  );
}
