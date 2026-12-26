import { useCallback, useEffect, useState } from 'react';
import {
  Activity,
  Bell,
  History,
  LayoutDashboard,
  Network,
  Settings,
  Sparkles,
  Terminal,
} from 'lucide-react';
import { api } from './api';
import { ChangelogModal } from './components/ChangelogModal';
import type { OverviewResponse } from './types';
import { EventsView } from './views/EventsView';
import { LogsView } from './views/LogsView';
import { OverviewView } from './views/OverviewView';
import { PoolsView } from './views/PoolsView';
import { RunsView } from './views/RunsView';
import { SettingsView } from './views/SettingsView';

type TabKey = 'overview' | 'runs' | 'pools' | 'events' | 'logs' | 'settings';

const NAV_ITEMS: { key: TabKey; label: string; icon: typeof LayoutDashboard }[] = [
  { key: 'overview', label: '态势总览', icon: LayoutDashboard },
  { key: 'runs', label: '优选记录', icon: History },
  { key: 'pools', label: '节点与网段', icon: Network },
  { key: 'events', label: '监控与事件', icon: Bell },
  { key: 'logs', label: '实时日志', icon: Terminal },
  { key: 'settings', label: '系统设置', icon: Settings },
];

export function App() {
  const [tab, setTab] = useState<TabKey>('overview');
  const [overview, setOverview] = useState<OverviewResponse | null>(null);
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000));
  const [changelogOpen, setChangelogOpen] = useState(false);
  const [toast, setToast] = useState<{ msg: string; isError: boolean } | null>(null);

  const showToast = useCallback((msg: string, isError = false) => {
    setToast({ msg, isError });
  }, []);

  useEffect(() => {
    if (!toast) return;
    const t = setTimeout(() => setToast(null), 3500);
    return () => clearTimeout(t);
  }, [toast]);

  const refreshOverview = useCallback(async () => {
    try {
      const data = await api.overview();
      setOverview(data);
    } catch {
      /* backend offline or auth pending */
    }
  }, []);

  useEffect(() => {
    void refreshOverview();
    const poll = setInterval(() => {
      void refreshOverview();
    }, 5000);
    const clock = setInterval(() => {
      setNowSec(Math.floor(Date.now() / 1000));
    }, 1000);
    return () => {
      clearInterval(poll);
      clearInterval(clock);
    };
  }, [refreshOverview]);

  const isDegraded = overview?.runtime.regime === 'degraded';

  return (
    <div
      className={`min-h-screen transition-colors duration-700 ${
        isDegraded ? 'ambient-degraded' : 'ambient-normal'
      }`}
    >
      {/* Top Bar */}
      <header className="sticky top-0 z-30 border-b border-white/[0.06] bg-[#090B10]/78 backdrop-blur-xl">
        <div className="mx-auto flex max-w-[1440px] items-center justify-between gap-4 px-5 py-3.5 sm:px-7">
          <div className="flex items-center gap-3">
            <div className="flex h-9 w-9 items-center justify-center rounded-xl bg-gradient-to-br from-emerald-400/25 via-sky-500/20 to-indigo-500/25 ring-1 ring-white/15">
              <Activity className="h-5 w-5 text-emerald-300" />
            </div>
            <div className="flex flex-wrap items-center gap-2.5">
              <span className="text-base font-bold tracking-tight text-white">CF Smart DNS</span>
              <button
                onClick={() => setChangelogOpen(true)}
                className="mono-num inline-flex items-center gap-1 rounded-full border border-white/12 bg-white/[0.05] px-2.5 py-0.5 text-[11px] font-medium text-slate-300 transition hover:border-emerald-400/40 hover:bg-emerald-500/12 hover:text-emerald-200"
                title="查看版本更新日志"
              >
                <Sparkles className="h-3 w-3 text-emerald-400" />
                v{overview?.version ?? '1.0.0'} · 更新日志
              </button>
              {overview?.dry_run && (
                <span className="mono-num rounded-full border border-amber-400/35 bg-amber-500/15 px-2.5 py-0.5 text-[11px] font-semibold text-amber-200">
                  DRY_RUN 演练
                </span>
              )}
            </div>
          </div>

          <div className="hidden items-center gap-3 text-xs text-slate-400 sm:flex">
            <span className="inline-flex items-center gap-1.5 rounded-full border border-white/[0.07] bg-white/[0.03] px-3 py-1">
              <span
                className={`h-2 w-2 rounded-full ${
                  overview?.status.running_action
                    ? 'animate-ping bg-sky-400'
                    : isDegraded
                      ? 'bg-amber-400'
                      : 'bg-emerald-400'
                }`}
              />
              <span className="max-w-[260px] truncate text-slate-300">
                {overview?.status.detail ?? '连接服务中...'}
              </span>
            </span>
          </div>
        </div>
      </header>

      {/* Main Shell: Minimal Left Sidebar + Spacious Content Area */}
      <div className="mx-auto flex max-w-[1440px] flex-col gap-6 px-4 py-6 sm:px-7 lg:flex-row">
        {/* Sidebar / Mobile Nav */}
        <aside className="lg:w-52 lg:shrink-0">
          <nav className="flex gap-1.5 overflow-x-auto pb-1 lg:sticky lg:top-20 lg:flex-col lg:overflow-visible">
            {NAV_ITEMS.map((item) => {
              const Icon = item.icon;
              const active = tab === item.key;
              return (
                <button
                  key={item.key}
                  onClick={() => setTab(item.key)}
                  className={`flex shrink-0 items-center gap-2.5 rounded-xl px-3.5 py-2.5 text-sm font-medium outline-none transition focus-visible:ring-1 focus-visible:ring-emerald-400/50 ${
                    active
                      ? 'border border-white/12 bg-white/[0.08] text-white shadow-[inset_0_1px_0_0_rgba(255,255,255,0.08)]'
                      : 'border border-transparent text-slate-400 hover:bg-white/[0.04] hover:text-slate-200'
                  }`}
                >
                  <Icon
                    className={`h-4 w-4 ${active ? 'text-emerald-400' : 'text-slate-500'}`}
                  />
                  <span>{item.label}</span>
                </button>
              );
            })}
          </nav>
        </aside>

        {/* Active View */}
        <main className="min-w-0 flex-1">
          {tab === 'overview' && (
            <OverviewView
              overview={overview}
              nowSec={nowSec}
              onActionDone={showToast}
              onRefreshOverview={refreshOverview}
            />
          )}
          {tab === 'runs' && <RunsView />}
          {tab === 'pools' && <PoolsView />}
          {tab === 'events' && <EventsView />}
          {tab === 'logs' && <LogsView />}
          {tab === 'settings' && (
            <SettingsView onToast={showToast} onSaved={refreshOverview} />
          )}
        </main>
      </div>

      {/* Changelog Modal */}
      <ChangelogModal open={changelogOpen} onClose={() => setChangelogOpen(false)} />

      {/* Toast Notification */}
      {toast && (
        <div
          className={`fixed top-18 right-6 z-50 rounded-xl border px-4 py-2.5 text-xs font-medium shadow-2xl backdrop-blur-xl ${
            toast.isError
              ? 'border-rose-400/35 bg-rose-950/90 text-rose-200'
              : 'border-emerald-400/35 bg-emerald-950/90 text-emerald-200'
          }`}
        >
          {toast.msg}
        </div>
      )}
    </div>
  );
}
