import { useEffect, useState } from 'react';
import { Bell, Radio, RefreshCw } from 'lucide-react';
import { api, formatTime } from '../api';
import type { EventsResponse } from '../types';

const CATEGORIES = [
  { key: '', label: '全部' },
  { key: 'regime', label: '环境态' },
  { key: 'health', label: '健康监测' },
  { key: 'switch', label: 'IP 切换' },
  { key: 'dns', label: 'DNS 写入' },
  { key: 'system', label: '系统告警' },
];

export function EventsView() {
  const [category, setCategory] = useState('');
  const [data, setData] = useState<EventsResponse | null>(null);
  const [loading, setLoading] = useState(true);

  const load = async (cat: string) => {
    setLoading(true);
    try {
      setData(await api.events(cat, 100));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load(category);
  }, [category]);

  const prop = data?.propagation_summary;
  const fmtSec = (ms: number | null | undefined) =>
    ms !== null && ms !== undefined ? `${(ms / 1000).toFixed(1)}s` : '—';

  const levelBadge = (level: string) => {
    if (level === 'error') return 'border-rose-400/30 bg-rose-500/15 text-rose-300';
    if (level === 'warn') return 'border-amber-400/30 bg-amber-500/15 text-amber-200';
    return 'border-emerald-400/25 bg-emerald-500/10 text-emerald-300';
  };

  return (
    <div className="space-y-6">
      {/* DNS Propagation Stats */}
      <section className="glass-card rounded-2xl p-6">
        <div className="mb-4 flex items-center justify-between">
          <div className="flex items-center gap-2">
            <Radio className="h-4 w-4 text-sky-400" />
            <h3 className="text-sm font-semibold text-white">DNS 传播延迟统计（写入 → 本机解析生效）</h3>
          </div>
          <span className="mono-num text-xs text-slate-400">
            总样本 {prop?.overall.total ?? 0} · 成功 {prop?.overall.success ?? 0}
          </span>
        </div>

        <div className="grid grid-cols-2 gap-3.5 sm:grid-cols-4">
          {[
            { label: '中位传播耗时', val: fmtSec(prop?.overall.median_ms) },
            { label: 'P95 传播耗时', val: fmtSec(prop?.overall.p95_ms) },
            { label: '最快生效', val: fmtSec(prop?.overall.min_ms) },
            { label: '超时 / 被取代', val: `${prop?.overall.timeout ?? 0} / ${prop?.overall.superseded ?? 0}` },
          ].map((card) => (
            <div key={card.label} className="glass-card-subtle rounded-xl p-4">
              <div className="text-xs text-slate-400">{card.label}</div>
              <div className="mono-num mt-1.5 text-xl font-semibold text-white">{card.val}</div>
            </div>
          ))}
        </div>

        {(prop?.by_domain.length ?? 0) > 0 && (
          <div className="mt-4 overflow-x-auto rounded-xl border border-white/[0.06]">
            <table className="w-full text-left text-xs">
              <thead>
                <tr className="border-b border-white/[0.06] bg-white/[0.02] text-slate-400">
                  <th className="px-3.5 py-2.5 font-medium">域名</th>
                  <th className="px-3 py-2.5 font-medium">成功/总计</th>
                  <th className="px-3 py-2.5 font-medium">中位</th>
                  <th className="px-3 py-2.5 font-medium">P95</th>
                  <th className="px-3 py-2.5 font-medium">范围</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-white/[0.05]">
                {prop?.by_domain.map((d) => (
                  <tr key={d.domain}>
                    <td className="mono-num px-3.5 py-2.5 font-medium text-white">{d.domain}</td>
                    <td className="mono-num px-3 py-2.5 text-slate-300">
                      {d.success}/{d.total}
                    </td>
                    <td className="mono-num px-3 py-2.5 text-emerald-300">
                      {fmtSec(d.median_ms)}
                    </td>
                    <td className="mono-num px-3 py-2.5 text-sky-300">{fmtSec(d.p95_ms)}</td>
                    <td className="mono-num px-3 py-2.5 text-slate-400">
                      {fmtSec(d.min_ms)} ~ {fmtSec(d.max_ms)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>

      {/* Unified Event Timeline */}
      <section className="glass-card rounded-2xl p-6">
        <div className="mb-5 flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-2">
            <Bell className="h-4 w-4 text-amber-400" />
            <h3 className="text-sm font-semibold text-white">统一事件时间线</h3>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <div className="inline-flex flex-wrap rounded-xl border border-white/[0.08] bg-slate-950/60 p-1">
              {CATEGORIES.map((c) => (
                <button
                  key={c.key}
                  onClick={() => setCategory(c.key)}
                  className={`rounded-lg px-2.5 py-1 text-xs font-medium transition ${
                    category === c.key
                      ? 'bg-white/12 text-white'
                      : 'text-slate-400 hover:text-slate-200'
                  }`}
                >
                  {c.label}
                </button>
              ))}
            </div>
            <button
              onClick={() => load(category)}
              className="rounded-xl border border-white/10 bg-white/[0.04] p-2 text-slate-300 hover:bg-white/[0.08]"
              title="刷新"
            >
              <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} />
            </button>
          </div>
        </div>

        {(data?.events.length ?? 0) === 0 ? (
          <div className="rounded-xl border border-dashed border-white/10 py-12 text-center text-sm text-slate-500">
            暂无符合条件的事件记录
          </div>
        ) : (
          <div className="space-y-2.5">
            {data?.events.map((ev) => (
              <div
                key={ev.id}
                className="glass-card-subtle flex flex-col gap-2 rounded-xl px-4 py-3.5 sm:flex-row sm:items-center sm:justify-between"
              >
                <div className="space-y-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span
                      className={`rounded-full border px-2 py-0.5 text-[10px] font-semibold uppercase ${levelBadge(ev.level)}`}
                    >
                      {ev.category}
                    </span>
                    <span className="mono-num text-xs text-slate-400">
                      {formatTime(ev.ts, true)}
                    </span>
                    {ev.ip && (
                      <span className="mono-num text-xs text-slate-300">
                        {ev.ip}
                        {ev.target_ip ? ` → ${ev.target_ip}` : ''}
                      </span>
                    )}
                  </div>
                  <p className="text-sm text-slate-200">{ev.message}</p>
                </div>
                {ev.metric_ms !== null && (
                  <div className="mono-num shrink-0 text-xs text-slate-400">
                    {ev.metric_ms.toFixed(1)}ms
                    {ev.threshold ? ` / 阈 ${ev.threshold.toFixed(0)}ms` : ''}
                  </div>
                )}
              </div>
            ))}
          </div>
        )}
      </section>
    </div>
  );
}
