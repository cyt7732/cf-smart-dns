import { useEffect, useState } from 'react';
import {
  ArrowRight,
  CheckCircle2,
  ChevronRight,
  Clock,
  Globe,
  Layers,
  X,
  XCircle,
} from 'lucide-react';
import { api, fmtMbps, fmtMs, formatTime } from '../api';
import type { RunCandidate, RunRecord } from '../types';

export function RunsView() {
  const [runs, setRuns] = useState<RunRecord[]>([]);
  const [nextBefore, setNextBefore] = useState<number | null>(null);
  const [loading, setLoading] = useState(true);
  const [selectedRun, setSelectedRun] = useState<RunRecord | null>(null);
  const [candidates, setCandidates] = useState<RunCandidate[]>([]);
  const [loadingDetail, setLoadingDetail] = useState(false);

  const loadRuns = async (before?: number) => {
    setLoading(true);
    try {
      const res = await api.runs(30, before);
      setRuns((prev) => (before ? [...prev, ...res.runs] : res.runs));
      setNextBefore(res.next_before);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void loadRuns();
  }, []);

  const openDetail = async (run: RunRecord) => {
    setSelectedRun(run);
    setLoadingDetail(true);
    setCandidates([]);
    try {
      const res = await api.runDetail(run.id);
      setSelectedRun(res.run);
      setCandidates(res.candidates);
    } finally {
      setLoadingDetail(false);
    }
  };

  const triggerLabel = (t: string) => {
    switch (t) {
      case 'manual':
        return '手动触发';
      case 'failover':
        return '灾备快切';
      case 'config':
        return '配置触发';
      default:
        return '定时优选';
    }
  };

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-lg font-semibold text-white">优选轮次记录</h2>
          <p className="text-xs text-slate-400">
            点击任意轮次展开精测候选分段耗时、机房码、动态带宽门控与罚分详情
          </p>
        </div>
        <button
          onClick={() => loadRuns()}
          className="rounded-xl border border-white/10 bg-white/[0.04] px-3.5 py-2 text-xs font-medium text-slate-300 transition hover:bg-white/[0.08] hover:text-white"
        >
          刷新列表
        </button>
      </div>

      {loading && runs.length === 0 ? (
        <div className="glass-card rounded-2xl p-12 text-center text-sm text-slate-500">
          加载轮次历史中...
        </div>
      ) : runs.length === 0 ? (
        <div className="glass-card rounded-2xl p-12 text-center text-sm text-slate-500">
          暂无优选轮次记录，完成首轮优选后将在此展示完整轨迹。
        </div>
      ) : (
        <div className="space-y-3">
          {runs.map((run) => {
            const isDeg = run.regime === 'degraded';
            const durSec = Math.max(0, run.finished_at - run.started_at);
            return (
              <button
                key={run.id}
                onClick={() => openDetail(run)}
                className="glass-card group flex w-full flex-col gap-4 rounded-2xl p-5 text-left transition hover:border-white/18 hover:bg-white/[0.03] lg:flex-row lg:items-center lg:justify-between"
              >
                <div className="space-y-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="mono-num text-xs font-semibold text-slate-400">
                      #{run.id}
                    </span>
                    <span className="mono-num inline-flex items-center gap-1 text-xs text-slate-300">
                      <Clock className="h-3 w-3 text-slate-500" />
                      {formatTime(run.finished_at, true)}
                    </span>
                    <span className="rounded-md bg-white/[0.06] px-2 py-0.5 text-[11px] text-slate-300">
                      {triggerLabel(run.trigger)}
                    </span>
                    <span
                      className={`rounded-full px-2 py-0.5 text-[11px] font-medium ${
                        isDeg
                          ? 'bg-amber-500/15 text-amber-300'
                          : 'bg-emerald-500/12 text-emerald-300'
                      }`}
                    >
                      {isDeg ? '劣化态' : '平稳态'}
                    </span>
                    {run.switched ? (
                      <span className="rounded-full bg-sky-500/15 px-2 py-0.5 text-[11px] font-medium text-sky-300">
                        已切换 DNS
                      </span>
                    ) : (
                      <span className="rounded-full bg-slate-800/80 px-2 py-0.5 text-[11px] text-slate-400">
                        保持不变
                      </span>
                    )}
                    <span className="mono-num text-[11px] text-slate-500">
                      耗时 {durSec}s
                    </span>
                  </div>

                  <div className="flex flex-wrap items-center gap-2.5 text-sm">
                    <span className="mono-num font-semibold text-white">
                      {run.assigned_ip ?? '未分配'}
                    </span>
                    {run.assigned_colo && (
                      <span className="mono-num inline-flex items-center gap-1 rounded bg-sky-500/12 px-1.5 py-0.5 text-xs text-sky-300">
                        <Globe className="h-3 w-3" />
                        {run.assigned_colo}
                      </span>
                    )}
                    <span className="mono-num text-xs text-emerald-300">
                      稳态 {fmtMs(run.assigned_warm_ms)}
                    </span>
                    <span className="mono-num text-xs text-cyan-300">
                      {fmtMbps(run.assigned_mbps)}
                    </span>
                    {run.eff_min_speed_mbps !== null && run.eff_min_speed_mbps > 0 && (
                      <span className="mono-num text-[11px] text-slate-400">
                        动态门槛 {run.eff_min_speed_mbps.toFixed(2)}M
                      </span>
                    )}
                  </div>

                  {run.switch_reason && (
                    <p className="text-xs text-slate-400">{run.switch_reason}</p>
                  )}
                </div>

                {/* Funnel summary */}
                <div className="flex items-center gap-3 self-start lg:self-center">
                  <div className="mono-num flex items-center gap-1.5 rounded-xl border border-white/[0.06] bg-slate-950/50 px-3 py-2 text-xs text-slate-300">
                    <Layers className="h-3.5 w-3.5 text-slate-500" />
                    <span>{run.sampled_count}</span>
                    <ArrowRight className="h-3 w-3 text-slate-600" />
                    <span>{run.tcp_passed}</span>
                    <ArrowRight className="h-3 w-3 text-slate-600" />
                    <span>{run.coarse_passed}</span>
                    <ArrowRight className="h-3 w-3 text-slate-600" />
                    <span className="font-semibold text-emerald-300">
                      {run.refine_passed}/{run.refine_total}
                    </span>
                  </div>
                  <ChevronRight className="h-4 w-4 text-slate-500 transition group-hover:translate-x-0.5 group-hover:text-slate-200" />
                </div>
              </button>
            );
          })}

          {nextBefore && (
            <div className="pt-2 text-center">
              <button
                onClick={() => loadRuns(nextBefore)}
                disabled={loading}
                className="rounded-xl border border-white/10 bg-white/[0.04] px-5 py-2 text-xs text-slate-300 transition hover:bg-white/[0.08]"
              >
                {loading ? '加载中...' : '加载更多轮次'}
              </button>
            </div>
          )}
        </div>
      )}

      {/* Slide-over Candidate Detail Drawer */}
      {selectedRun && (
        <div
          className="fixed inset-0 z-50 flex justify-end bg-black/65 backdrop-blur-sm"
          onClick={() => setSelectedRun(null)}
        >
          <div
            className="flex h-full w-full max-w-4xl flex-col border-l border-white/10 bg-[#0C101A]/96 shadow-2xl"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="flex items-center justify-between border-b border-white/[0.08] px-6 py-4">
              <div>
                <div className="flex items-center gap-2.5">
                  <span className="mono-num text-base font-bold text-white">
                    轮次 #{selectedRun.id} 候选明细
                  </span>
                  <span className="mono-num text-xs text-slate-400">
                    {formatTime(selectedRun.finished_at, true)}
                  </span>
                </div>
                <p className="mt-0.5 text-xs text-slate-400">
                  大盘稳态 {selectedRun.env_warm_ms?.toFixed(1) ?? '—'}ms · 吞吐{' '}
                  {selectedRun.env_speed_mbps?.toFixed(2) ?? '—'}M · 生效门槛{' '}
                  {selectedRun.eff_min_speed_mbps?.toFixed(2) ?? '—'}M / 参考{' '}
                  {selectedRun.eff_target_mbps?.toFixed(1) ?? '—'}M
                </p>
              </div>
              <button
                onClick={() => setSelectedRun(null)}
                aria-label="关闭"
                className="rounded-lg p-1.5 text-slate-400 transition hover:bg-white/10 hover:text-white"
              >
                <X className="h-5 w-5" />
              </button>
            </div>

            <div className="flex-1 overflow-auto p-6">
              {loadingDetail ? (
                <div className="py-12 text-center text-sm text-slate-500">加载候选明细中...</div>
              ) : candidates.length === 0 ? (
                <div className="py-12 text-center text-sm text-slate-500">
                  该轮次无候选明细（可能已超过 14 天明细保留期或 TCP 阶段跳过）
                </div>
              ) : (
                <div className="overflow-x-auto rounded-xl border border-white/[0.07]">
                  <table className="w-full border-collapse text-left text-xs">
                    <thead>
                      <tr className="border-b border-white/[0.07] bg-white/[0.03] text-slate-400">
                        <th className="px-3.5 py-3 font-medium">IP / 来源</th>
                        <th className="px-3 py-3 font-medium">机房</th>
                        <th className="px-3 py-3 font-medium">TCP / TLS</th>
                        <th className="px-3 py-3 font-medium">冷 / 稳态</th>
                        <th className="px-3 py-3 font-medium">下载吞吐</th>
                        <th className="px-3 py-3 font-medium">原始 → 最终分</th>
                        <th className="px-3 py-3 font-medium">状态</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-white/[0.05]">
                      {candidates.map((c) => {
                        const penalized =
                          c.raw_score && c.final_score && c.final_score > c.raw_score + 0.2;
                        const isWinner = selectedRun.assigned_ip === c.ip;
                        return (
                          <tr
                            key={c.id}
                            className={
                              isWinner
                                ? 'bg-emerald-500/[0.06] hover:bg-emerald-500/[0.09]'
                                : 'hover:bg-white/[0.02]'
                            }
                          >
                            <td className="px-3.5 py-3">
                              <div className="flex items-center gap-1.5">
                                <span className="mono-num font-medium text-white">{c.ip}</span>
                                {isWinner && (
                                  <span className="rounded bg-emerald-500/20 px-1.5 py-0.5 text-[10px] font-semibold text-emerald-300">
                                    已选中
                                  </span>
                                )}
                              </div>
                              <div className="mt-0.5 text-[11px] text-slate-500">
                                {c.source === 'seed'
                                  ? '种子库'
                                  : c.source === 'current'
                                    ? '当前在用'
                                    : '粗筛新抽'}{' '}
                                · {c.http_ok}/{c.http_total}
                              </div>
                            </td>
                            <td className="mono-num px-3 py-3 text-sky-300">{c.colo ?? '—'}</td>
                            <td className="mono-num px-3 py-3 text-slate-300">
                              {c.tcp_ms ? `${c.tcp_ms.toFixed(0)}` : '—'} /{' '}
                              {c.tls_ms ? `${c.tls_ms.toFixed(0)}ms` : '—'}
                            </td>
                            <td className="mono-num px-3 py-3">
                              <span className="text-slate-400">
                                {c.cold_ms ? c.cold_ms.toFixed(0) : '—'}
                              </span>{' '}
                              /{' '}
                              <span className="font-semibold text-emerald-300">
                                {c.warm_ms ? `${c.warm_ms.toFixed(1)}ms` : '—'}
                              </span>
                            </td>
                            <td className="mono-num px-3 py-3 text-cyan-300">
                              {fmtMbps(c.mbps)}
                            </td>
                            <td className="mono-num px-3 py-3">
                              {c.raw_score ? (
                                <span>
                                  <span className="text-slate-400">{c.raw_score.toFixed(1)}</span>
                                  {c.final_score && (
                                    <>
                                      <span className="mx-1 text-slate-600">→</span>
                                      <span
                                        className={
                                          penalized
                                            ? 'font-semibold text-amber-300'
                                            : 'font-semibold text-white'
                                        }
                                      >
                                        {c.final_score.toFixed(1)}
                                      </span>
                                    </>
                                  )}
                                </span>
                              ) : (
                                '—'
                              )}
                            </td>
                            <td className="px-3 py-3">
                              {c.passed ? (
                                <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/12 px-2 py-0.5 text-[11px] text-emerald-300">
                                  <CheckCircle2 className="h-3 w-3" />
                                  通过
                                </span>
                              ) : (
                                <span
                                  className="inline-flex items-center gap-1 rounded-full bg-rose-500/12 px-2 py-0.5 text-[11px] text-rose-300"
                                  title={c.reject_note ?? undefined}
                                >
                                  <XCircle className="h-3 w-3 shrink-0" />
                                  <span className="max-w-[160px] truncate">
                                    {c.reject_note ?? '未通过'}
                                  </span>
                                </span>
                              )}
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
              )}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
