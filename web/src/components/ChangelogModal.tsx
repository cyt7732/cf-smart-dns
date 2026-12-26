import { useEffect, useState } from 'react';
import { Sparkles, X } from 'lucide-react';
import { api } from '../api';
import type { ChangelogResponse } from '../types';

interface ChangelogModalProps {
  open: boolean;
  onClose: () => void;
}

export function ChangelogModal({ open, onClose }: ChangelogModalProps) {
  const [data, setData] = useState<ChangelogResponse | null>(null);

  useEffect(() => {
    if (!open || data) return;
    api
      .changelog()
      .then(setData)
      .catch(() => {});
  }, [open, data]);

  if (!open) return null;

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-sm"
      onClick={onClose}
    >
      <div
        className="glass-card w-full max-w-2xl overflow-hidden rounded-2xl border border-white/12 bg-[#0D121D]/98 shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center justify-between border-b border-white/[0.08] px-6 py-4">
          <div className="flex items-center gap-2.5">
            <Sparkles className="h-4 w-4 text-emerald-400" />
            <h3 className="text-base font-semibold text-white">CF Smart DNS 更新日志</h3>
            <span className="mono-num rounded-full border border-emerald-400/30 bg-emerald-500/12 px-2 py-0.5 text-[11px] font-semibold text-emerald-300">
              v{data?.current ?? '1.0.0'}
            </span>
          </div>
          <button
            onClick={onClose}
            aria-label="关闭"
            className="rounded-lg p-1 text-slate-400 transition hover:bg-white/10 hover:text-white"
          >
            <X className="h-5 w-5" />
          </button>
        </div>

        <div className="max-h-[70vh] space-y-6 overflow-auto p-6">
          {(data?.releases ?? []).map((rel) => (
            <div key={rel.version} className="space-y-3">
              <div className="flex flex-wrap items-baseline justify-between gap-2">
                <div className="flex items-center gap-2">
                  <span className="mono-num text-sm font-bold text-emerald-300">
                    v{rel.version}
                  </span>
                  <span className="text-sm font-semibold text-white">{rel.title}</span>
                </div>
                <span className="mono-num text-xs text-slate-500">{rel.date}</span>
              </div>
              <ul className="space-y-2 text-xs leading-relaxed text-slate-300">
                {rel.highlights.map((item, idx) => (
                  <li key={idx} className="flex items-start gap-2">
                    <span className="mt-1.5 h-1.5 w-1.5 shrink-0 rounded-full bg-emerald-400/80" />
                    <span>{item}</span>
                  </li>
                ))}
              </ul>
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
