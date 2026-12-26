import type {
  ChangelogResponse,
  EventsResponse,
  LegacyImportReport,
  MetricsResponse,
  OverviewResponse,
  PoolsResponse,
  RunCandidate,
  RunRecord,
  SettingsResponse,
} from './types';

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const headers = new Headers(init?.headers);
  if (init?.method && init.method !== 'GET') {
    headers.set('X-CFSD-Action', '1');
    if (init.body && !headers.has('Content-Type')) {
      headers.set('Content-Type', 'application/json');
    }
  }
  const resp = await fetch(path, { ...init, headers });
  const text = await resp.text();
  let data: unknown = null;
  if (text) {
    try {
      data = JSON.parse(text);
    } catch {
      data = { error: text };
    }
  }
  if (!resp.ok) {
    const msg =
      (data && typeof data === 'object' && 'error' in data && typeof (data as { error: unknown }).error === 'string'
        ? (data as { error: string }).error
        : `请求失败 (HTTP ${resp.status})`);
    throw new Error(msg);
  }
  return data as T;
}

export const api = {
  overview: () => request<OverviewResponse>('/api/overview'),
  metrics: (range: '24h' | '7d' | '30d') =>
    request<MetricsResponse>(`/api/metrics?range=${range}`),
  runs: (limit = 30, before?: number) =>
    request<{ runs: RunRecord[]; next_before: number | null }>(
      `/api/runs?limit=${limit}${before ? `&before=${before}` : ''}`
    ),
  runDetail: (id: number) =>
    request<{ run: RunRecord; candidates: RunCandidate[] }>(`/api/runs/${id}`),
  pools: () => request<PoolsResponse>('/api/pools'),
  events: (category = '', limit = 100) =>
    request<EventsResponse>(
      `/api/events?limit=${limit}${category ? `&category=${encodeURIComponent(category)}` : ''}`
    ),
  settings: () => request<SettingsResponse>('/api/settings'),
  saveSettings: (settings: Record<string, string | number | boolean>) =>
    request<{ ok: boolean; updated: number; cleared: number }>('/api/settings', {
      method: 'PUT',
      body: JSON.stringify({ settings }),
    }),
  triggerSelect: () =>
    request<{ ok: boolean; message: string }>('/api/actions/select', { method: 'POST' }),
  triggerRevalidate: () =>
    request<{ ok: boolean; message: string }>('/api/actions/revalidate', { method: 'POST' }),
  testCf: (payload: { token?: string; domains?: string[] }) =>
    request<{
      ok: boolean;
      token_status: string;
      zones: { domain: string; ok: boolean; zone?: string; error?: string }[];
    }>('/api/actions/test-cf', {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
  testWebhook: (payload: { url?: string; template?: string }) =>
    request<{ ok: boolean; message: string }>('/api/actions/test-webhook', {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
  importLegacy: (payload: {
    dir_path?: string;
    seed_pool_json?: string;
    subnet_scores_json?: string;
    switch_state_json?: string;
  }) =>
    request<LegacyImportReport>('/api/actions/import-legacy', {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
  changelog: () => request<ChangelogResponse>('/api/changelog'),
};

export function formatTime(ts: number | null | undefined, withSeconds = false): string {
  if (!ts) return '—';
  const d = new Date(ts * 1000);
  const pad = (n: number) => String(n).padStart(2, '0');
  const base = `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
  return withSeconds ? `${base}:${pad(d.getSeconds())}` : base;
}

export function formatRelativeCountdown(targetTs: number | null, nowTs: number): string {
  if (!targetTs) return '—';
  const diff = Math.max(0, targetTs - nowTs);
  if (diff < 60) return `${diff}s`;
  const m = Math.floor(diff / 60);
  const s = diff % 60;
  if (m < 60) return `${m}m ${s}s`;
  const h = Math.floor(m / 60);
  return `${h}h ${m % 60}m`;
}

export function fmtMs(val: number | null | undefined, digits = 1): string {
  if (val === null || val === undefined || !Number.isFinite(val) || val <= 0) return '—';
  return `${val.toFixed(digits)} ms`;
}

export function fmtMbps(val: number | null | undefined): string {
  if (val === null || val === undefined || !Number.isFinite(val) || val <= 0) return '—';
  return `${val.toFixed(2)} Mbps`;
}
