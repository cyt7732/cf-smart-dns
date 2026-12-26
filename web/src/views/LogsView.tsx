import { useEffect, useMemo, useRef, useState } from 'react';
import { Pause, Play, Search, Terminal, Trash2 } from 'lucide-react';
import type { LogEntry } from '../types';

const LEVELS = ['all', 'info', 'warn', 'error'] as const;

export function LogsView() {
  const [logs, setLogs] = useState<LogEntry[]>([]);
  const [connected, setConnected] = useState(false);
  const [levelFilter, setLevelFilter] = useState<(typeof LEVELS)[number]>('all');
  const [keyword, setKeyword] = useState('');
  const [autoScroll, setAutoScroll] = useState(true);
  const endRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    const es = new EventSource('/api/logs/stream');
    es.onopen = () => setConnected(true);
    es.onerror = () => setConnected(false);
    es.addEventListener('log', (evt) => {
      try {
        const entry = JSON.parse((evt as MessageEvent).data) as LogEntry;
        setLogs((prev) => {
          if (prev.length > 0 && prev[prev.length - 1].seq === entry.seq) return prev;
          const next = [...prev, entry];
          return next.length > 600 ? next.slice(next.length - 600) : next;
        });
      } catch {
        /* ignore malformed line */
      }
    });

    return () => {
      es.close();
    };
  }, []);

  const filtered = useMemo(() => {
    const kw = keyword.trim().toLowerCase();
    return logs.filter((l) => {
      if (levelFilter !== 'all' && l.level !== levelFilter) return false;
      if (kw && !l.message.toLowerCase().includes(kw) && !l.target.toLowerCase().includes(kw)) {
        return false;
      }
      return true;
    });
  }, [logs, levelFilter, keyword]);

  useEffect(() => {
    if (autoScroll && endRef.current) {
      endRef.current.scrollIntoView({ behavior: 'auto' });
    }
  }, [filtered.length, autoScroll]);

  const levelColor = (lvl: string) => {
    if (lvl === 'error') return 'text-rose-400';
    if (lvl === 'warn') return 'text-amber-300';
    if (lvl === 'debug') return 'text-slate-500';
    return 'text-emerald-400';
  };

  return (
    <div className="flex h-[calc(100vh-11rem)] min-h-[480px] flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-center gap-3">
          <div className="flex items-center gap-2">
            <Terminal className="h-4 w-4 text-emerald-400" />
            <h2 className="text-lg font-semibold text-white">实时终端日志</h2>
          </div>
          <span
            className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-[11px] font-medium ${
              connected
                ? 'border-emerald-400/30 bg-emerald-500/12 text-emerald-300'
                : 'border-amber-400/30 bg-amber-500/12 text-amber-200'
            }`}
          >
            <span
              className={`h-1.5 w-1.5 rounded-full ${
                connected ? 'animate-pulse bg-emerald-400' : 'bg-amber-400'
              }`}
            />
            {connected ? 'SSE 已连接' : '重连中...'}
          </span>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {/* Level pills */}
          <div className="inline-flex rounded-xl border border-white/[0.08] bg-slate-950/60 p-1">
            {LEVELS.map((lv) => (
              <button
                key={lv}
                onClick={() => setLevelFilter(lv)}
                className={`rounded-lg px-2.5 py-1 text-xs font-medium uppercase transition ${
                  levelFilter === lv
                    ? 'bg-white/12 text-white'
                    : 'text-slate-400 hover:text-slate-200'
                }`}
              >
                {lv}
              </button>
            ))}
          </div>

          {/* Search box */}
          <div className="relative">
            <Search className="pointer-events-none absolute top-1/2 left-3 h-3.5 w-3.5 -translate-y-1/2 text-slate-500" />
            <input
              value={keyword}
              onChange={(e) => setKeyword(e.target.value)}
              placeholder="筛选关键词 / IP / 机房..."
              className="w-48 rounded-xl border border-white/10 bg-slate-950/70 py-1.5 pr-3 pl-8 text-xs text-slate-200 placeholder-slate-500 outline-none focus:border-emerald-400/40"
            />
          </div>

          <button
            onClick={() => setAutoScroll((v) => !v)}
            className="inline-flex items-center gap-1.5 rounded-xl border border-white/10 bg-white/[0.04] px-3 py-1.5 text-xs text-slate-300 hover:bg-white/[0.08]"
          >
            {autoScroll ? <Pause className="h-3.5 w-3.5" /> : <Play className="h-3.5 w-3.5" />}
            {autoScroll ? '自动滚屏' : '已暂停滚屏'}
          </button>

          <button
            onClick={() => setLogs([])}
            className="inline-flex items-center gap-1.5 rounded-xl border border-white/10 bg-white/[0.04] px-3 py-1.5 text-xs text-slate-400 hover:bg-white/[0.08] hover:text-slate-200"
          >
            <Trash2 className="h-3.5 w-3.5" />
            清屏
          </button>
        </div>
      </div>

      {/* Terminal Glass Surface */}
      <div className="glass-card mono-num flex-1 overflow-auto rounded-2xl bg-[#07090E]/90 p-4 text-xs leading-relaxed">
        {filtered.length === 0 ? (
          <div className="flex h-full items-center justify-center text-slate-500">
            {logs.length === 0 ? '等待 SSE 推送日志...' : '没有匹配筛选条件的日志行'}
          </div>
        ) : (
          <div className="space-y-1">
            {filtered.map((entry) => (
              <div
                key={entry.seq}
                className="flex items-start gap-2.5 rounded px-2 py-0.5 hover:bg-white/[0.03]"
              >
                <span className="shrink-0 text-slate-500">{entry.ts.slice(11, 19)}</span>
                <span className={`w-11 shrink-0 font-semibold uppercase ${levelColor(entry.level)}`}>
                  {entry.level}
                </span>
                <span className="break-words text-slate-200">{entry.message}</span>
              </div>
            ))}
            <div ref={endRef} />
          </div>
        )}
      </div>
    </div>
  );
}
