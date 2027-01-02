import { useEffect, useMemo, useState } from 'react';
import type * as echarts from 'echarts';
import { Award, Globe, Network, RefreshCw } from 'lucide-react';
import { api, fmtMbps, fmtMs, formatTime } from '../api';
import { EChartBox } from '../components/EChartBox';
import type { PoolsResponse } from '../types';

export function PoolsView() {
  const [data, setData] = useState<PoolsResponse | null>(null);
  const [loading, setLoading] = useState(true);

  const load = async () => {
    setLoading(true);
    try {
      setData(await api.pools());
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  const coloOption = useMemo<echarts.EChartsOption>(() => {
    const dist = data?.colo_distribution ?? [];
    const total = dist.reduce((acc, d) => acc + d.count, 0);
    return {
      backgroundColor: 'transparent',
      tooltip: {
        trigger: 'item',
        backgroundColor: 'rgba(11, 15, 24, 0.94)',
        borderColor: 'rgba(255,255,255,0.12)',
        textStyle: { color: '#e2e8f0', fontSize: 12 },
        formatter: '{b}: {c} ({d}%)',
      },
      legend: {
        bottom: 0,
        textStyle: { color: '#94a3b8', fontSize: 11, fontFamily: 'JetBrains Mono, monospace' },
      },
      color: ['#34d399', '#38bdf8', '#818cf8', '#f59e0b', '#fb7185', '#2dd4bf', '#c084fc'],
      series: [
        {
          name: 'CF-RAY 机房',
          type: 'pie',
          radius: ['54%', '78%'],
          center: ['50%', '44%'],
          avoidLabelOverlap: true,
          itemStyle: { borderColor: '#0c101a', borderWidth: 2, borderRadius: 6 },
          label: { show: false },
          data: dist.map((d) => ({ name: d.colo, value: d.count })),
        },
      ],
      title: {
        text: String(total),
        subtext: '机房命中',
        left: 'center',
        top: '36%',
        textStyle: {
          color: '#ffffff',
          fontSize: 22,
          fontWeight: 700,
          fontFamily: 'JetBrains Mono, monospace',
        },
        subtextStyle: { color: '#64748b', fontSize: 11 },
      },
    };
  }, [data]);

  const subnets = data?.subnets;
  const coveragePct =
    subnets && subnets.total_subnets > 0
      ? ((subnets.recorded_subnets / subnets.total_subnets) * 100).toFixed(1)
      : '0.0';

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-lg font-semibold text-white">种子库与优质 /24 网段</h2>
          <p className="text-xs text-slate-400">
            种子库保留 Top 10（单机房软上限 6 席异地热备），网段采用 80/20 聚焦多主机抽样 + 轮内相对分 [180..420]
          </p>
        </div>
        <button
          onClick={load}
          className="inline-flex items-center gap-1.5 rounded-xl border border-white/10 bg-white/[0.04] px-3.5 py-2 text-xs text-slate-300 transition hover:bg-white/[0.08] hover:text-white"
        >
          <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} />
          刷新
        </button>
      </div>

      {/* Top Row: Seed Pool + Colo Donut */}
      <div className="grid grid-cols-1 gap-6 xl:grid-cols-3">
        <section className="glass-card rounded-2xl p-6 xl:col-span-2">
          <div className="mb-4 flex items-center justify-between">
            <div className="flex items-center gap-2">
              <Award className="h-4 w-4 text-emerald-400" />
              <h3 className="text-sm font-semibold text-white">种子 IP 库（Top 10）</h3>
            </div>
            <span className="mono-num text-xs text-slate-400">
              {data?.seeds.length ?? 0} / 10
            </span>
          </div>

          {(data?.seeds.length ?? 0) === 0 ? (
            <div className="rounded-xl border border-dashed border-white/10 py-12 text-center text-sm text-slate-500">
              种子库为空，首轮优选或导入旧版 seed_pool.json 后自动填充
            </div>
          ) : (
            <div className="overflow-x-auto">
              <table className="w-full text-left text-xs">
                <thead>
                  <tr className="border-b border-white/[0.07] text-slate-400">
                    <th className="pb-2.5 font-medium">#</th>
                    <th className="pb-2.5 font-medium">IP 地址</th>
                    <th className="pb-2.5 font-medium">机房</th>
                    <th className="pb-2.5 font-medium">评分</th>
                    <th className="pb-2.5 font-medium">稳态延迟</th>
                    <th className="pb-2.5 font-medium">吞吐</th>
                    <th className="pb-2.5 font-medium">最后复测</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-white/[0.05]">
                  {data?.seeds.map((s, idx) => (
                    <tr key={s.ip} className="hover:bg-white/[0.02]">
                      <td className="mono-num py-3 text-slate-500">{idx + 1}</td>
                      <td className="mono-num py-3 font-semibold text-white">{s.ip}</td>
                      <td className="mono-num py-3 text-sky-300">{s.colo ?? '—'}</td>
                      <td className="mono-num py-3 font-semibold text-emerald-300">
                        {s.score.toFixed(1)}
                      </td>
                      <td className="mono-num py-3 text-slate-200">{fmtMs(s.warm_ms)}</td>
                      <td className="mono-num py-3 text-cyan-300">{fmtMbps(s.mbps)}</td>
                      <td className="mono-num py-3 text-slate-400">{formatTime(s.last_seen)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </section>

        {/* Colo Distribution */}
        <section className="glass-card rounded-2xl p-6">
          <div className="mb-3 flex items-center gap-2">
            <Globe className="h-4 w-4 text-sky-400" />
            <h3 className="text-sm font-semibold text-white">CF-RAY 机房分布</h3>
          </div>
          {(data?.colo_distribution.length ?? 0) === 0 ? (
            <div className="flex h-64 items-center justify-center rounded-xl border border-dashed border-white/10 text-xs text-slate-500">
              尚无机房统计样本
            </div>
          ) : (
            <EChartBox option={coloOption} className="h-64 w-full" />
          )}
        </section>
      </div>

      {/* Subnet Leaderboard */}
      <section className="glass-card rounded-2xl p-6">
        <div className="mb-5 flex flex-wrap items-center justify-between gap-4">
          <div className="flex items-center gap-2">
            <Network className="h-4 w-4 text-indigo-400" />
            <h3 className="text-sm font-semibold text-white">优质 /24 网段榜（Top 20）</h3>
          </div>
          <div className="mono-num flex flex-wrap items-center gap-4 text-xs text-slate-400">
            <span>
              全网覆盖{' '}
              <strong className="text-white">
                {subnets?.recorded_subnets ?? 0} / {subnets?.total_subnets ?? 5956}
              </strong>{' '}
              ({coveragePct}%)
            </span>
            <span>
              HTTP 命中网段{' '}
              <strong className="text-emerald-300">{subnets?.http_hit_subnets ?? 0}</strong>
            </span>
          </div>
        </div>

        {(subnets?.top_subnets.length ?? 0) === 0 ? (
          <div className="rounded-xl border border-dashed border-white/10 py-10 text-center text-sm text-slate-500">
            暂无网段评分记录
          </div>
        ) : (
          <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
            {subnets?.top_subnets.map((sn, i) => {
              // Lower score = better; map [180..500] into a visual quality bar
              const qualityPct = Math.max(8, Math.min(100, ((520 - sn.effective_score) / 340) * 100));
              return (
                <div
                  key={sn.subnet}
                  className="glass-card-subtle rounded-xl p-3.5 transition hover:border-white/12"
                >
                  <div className="flex items-center justify-between gap-2">
                    <div className="flex items-center gap-2">
                      <span className="mono-num w-5 text-xs text-slate-500">{i + 1}</span>
                      <span className="mono-num text-sm font-semibold text-white">{sn.subnet}</span>
                      {sn.colo && sn.colo.trim() !== '' && (
                        <span className="px-1.5 py-0.5 rounded-md border border-sky-400/20 bg-sky-400/10 text-[10px] font-semibold text-sky-300 mono-num">
                          {sn.colo}
                        </span>
                      )}
                    </div>
                    <div className="mono-num flex items-center gap-3 text-xs">
                      <span className="text-emerald-300">相对分 {sn.effective_score.toFixed(1)}</span>
                      <span className="text-sky-300">权重 {sn.weight_pct.toFixed(2)}%</span>
                    </div>
                  </div>
                  <div className="mt-2.5 h-1.5 w-full overflow-hidden rounded-full bg-slate-900">
                    <div
                      style={{ width: `${qualityPct}%` }}
                      className="h-full rounded-full bg-gradient-to-r from-emerald-500 to-sky-400"
                    />
                  </div>
                  <div className="mono-num mt-2 flex items-center justify-between text-[11px] text-slate-400">
                    <span>
                      HTTP 命中 {sn.hits} · 失败 {sn.failures} · TCP 粗分 {sn.tcp_score.toFixed(0)}
                    </span>
                    <span>{formatTime(sn.last_seen)}</span>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </section>
    </div>
  );
}
