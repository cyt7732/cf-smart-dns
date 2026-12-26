import { useEffect, useState } from 'react';
import {
  BellRing,
  CheckCircle2,
  Cloud,
  DatabaseBackup,
  FolderUp,
  Gauge,
  Lock,
  Radar,
  Save,
  Send,
  ShieldCheck,
} from 'lucide-react';
import { api } from '../api';
import type { LegacyImportReport } from '../types';

interface SettingsViewProps {
  onToast: (msg: string, isError?: boolean) => void;
  onSaved: () => void;
}

export function SettingsView({ onToast, onSaved }: SettingsViewProps) {
  const [form, setForm] = useState<Record<string, string | number | boolean>>({});
  const [dirty, setDirty] = useState(false);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [testingCf, setTestingCf] = useState(false);
  const [cfResult, setCfResult] = useState<string | null>(null);
  const [testingHook, setTestingHook] = useState(false);

  // Legacy import state
  const [legacyDir, setLegacyDir] = useState('/data');
  const [legacyFiles, setLegacyFiles] = useState<{
    seed?: string;
    subnet?: string;
    sw?: string;
  }>({});
  const [importing, setImporting] = useState(false);
  const [importReport, setImportReport] = useState<LegacyImportReport | null>(null);

  const loadSettings = async () => {
    setLoading(true);
    try {
      const res = await api.settings();
      setForm({
        ...res.values,
        WEB_PASSWORD: '',
      });
      setDirty(false);
    } catch (e) {
      onToast(e instanceof Error ? e.message : '加载配置失败', true);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void loadSettings();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const setField = (key: string, val: string | number | boolean) => {
    setForm((prev) => ({ ...prev, [key]: val }));
    setDirty(true);
  };

  const handleSave = async () => {
    setSaving(true);
    try {
      await api.saveSettings(form);
      onToast('配置已落库并实时热生效');
      setDirty(false);
      onSaved();
      await loadSettings();
    } catch (e) {
      onToast(e instanceof Error ? e.message : '保存失败', true);
    } finally {
      setSaving(false);
    }
  };

  const handleTestCf = async () => {
    setTestingCf(true);
    setCfResult(null);
    try {
      const domainList = [
        String(form.CLOUDFLARE_DOMAINS ?? ''),
        String(form.CLOUDFLARE_DOMAINS2 ?? ''),
        String(form.CLOUDFLARE_DOMAINS3 ?? ''),
      ]
        .join(',')
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean);
      const res = await api.testCf({
        token: String(form.CLOUDFLARE_API_TOKEN ?? ''),
        domains: domainList,
      });
      const zoneSummary = res.zones
        .map((z) => (z.ok ? `${z.domain} ✓ (${z.zone})` : `${z.domain} ✗ (${z.error})`))
        .join(' · ');
      setCfResult(`Token ${res.token_status}${zoneSummary ? ` | ${zoneSummary}` : ''}`);
      onToast('Cloudflare Token 校验通过');
    } catch (e) {
      const msg = e instanceof Error ? e.message : 'Cloudflare 校验失败';
      setCfResult(msg);
      onToast(msg, true);
    } finally {
      setTestingCf(false);
    }
  };

  const handleTestWebhook = async () => {
    setTestingHook(true);
    try {
      const res = await api.testWebhook({
        url: String(form.WEBHOOK_URL ?? ''),
        template: String(form.WEBHOOK_TEMPLATE ?? ''),
      });
      onToast(res.message);
    } catch (e) {
      onToast(e instanceof Error ? e.message : 'Webhook 测试失败', true);
    } finally {
      setTestingHook(false);
    }
  };

  const handleLegacyFileSelect = async (
    kind: 'seed' | 'subnet' | 'sw',
    file: File | undefined
  ) => {
    if (!file) return;
    const text = await file.text();
    setLegacyFiles((prev) => ({ ...prev, [kind]: text }));
  };

  const handleImportLegacy = async (mode: 'dir' | 'files') => {
    setImporting(true);
    setImportReport(null);
    try {
      const res =
        mode === 'dir'
          ? await api.importLegacy({ dir_path: legacyDir })
          : await api.importLegacy({
              seed_pool_json: legacyFiles.seed,
              subnet_scores_json: legacyFiles.subnet,
              switch_state_json: legacyFiles.sw,
            });
      setImportReport(res);
      onToast(`导入完成：${res.seeds_imported} 个种子，${res.subnets_imported} 个网段`);
      onSaved();
    } catch (e) {
      onToast(e instanceof Error ? e.message : '旧版数据导入失败', true);
    } finally {
      setImporting(false);
    }
  };

  if (loading) {
    return (
      <div className="glass-card rounded-2xl p-12 text-center text-sm text-slate-500">
        加载配置项中...
      </div>
    );
  }

  const inputCls =
    'mono-num mt-1.5 w-full rounded-xl border border-white/10 bg-slate-950/75 px-3.5 py-2.5 text-xs text-slate-100 placeholder-slate-500 outline-none transition focus:border-emerald-400/50 focus:ring-2 focus:ring-emerald-400/10';
  const labelCls = 'block text-xs font-medium text-slate-300';

  return (
    <div className="space-y-6 pb-20">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-lg font-semibold text-white">运行配置与迁移中心</h2>
          <p className="text-xs text-slate-400">
            环境变量作启动初值，此处修改直接落入 SQLite 热生效；敏感令牌默认脱敏展示，留空或保持掩码不覆盖原值
          </p>
        </div>
        <button
          onClick={handleSave}
          disabled={!dirty || saving}
          className="inline-flex items-center gap-2 rounded-xl bg-gradient-to-b from-emerald-400 to-emerald-500 px-4 py-2 text-xs font-semibold text-slate-950 shadow-lg shadow-emerald-500/20 transition hover:brightness-110 disabled:cursor-not-allowed disabled:opacity-40"
        >
          <Save className="h-4 w-4" />
          {saving ? '保存中...' : '保存并热生效'}
        </button>
      </div>

      <div className="grid grid-cols-1 gap-6 xl:grid-cols-2">
        {/* Card 1: Cloudflare DNS */}
        <section className="glass-card rounded-2xl p-6">
          <div className="mb-5 flex items-center justify-between">
            <div className="flex items-center gap-2">
              <Cloud className="h-4 w-4 text-sky-400" />
              <h3 className="text-sm font-semibold text-white">Cloudflare DNS 集成</h3>
            </div>
            <button
              onClick={handleTestCf}
              disabled={testingCf}
              className="inline-flex items-center gap-1.5 rounded-lg border border-sky-400/30 bg-sky-500/12 px-3 py-1 text-xs font-medium text-sky-200 transition hover:bg-sky-500/20 disabled:opacity-50"
            >
              <ShieldCheck className="h-3.5 w-3.5" />
              {testingCf ? '测试中...' : '测试 Token & Zone'}
            </button>
          </div>

          <div className="space-y-4">
            <div>
              <label className={labelCls}>
                Cloudflare API Token{' '}
                {form.CLOUDFLARE_API_TOKEN_SET ? (
                  <span className="text-emerald-400">（已配置）</span>
                ) : (
                  <span className="text-slate-500">（未配置）</span>
                )}
              </label>
              <input
                type="password"
                value={String(form.CLOUDFLARE_API_TOKEN ?? '')}
                onChange={(e) => setField('CLOUDFLARE_API_TOKEN', e.target.value)}
                placeholder="需要 Zone:Read 与 DNS:Edit 权限"
                className={inputCls}
              />
            </div>

            {cfResult && (
              <div className="mono-num rounded-xl border border-sky-400/20 bg-sky-500/10 px-3.5 py-2 text-[11px] text-sky-200">
                {cfResult}
              </div>
            )}

            <div>
              <label className={labelCls}>主域名组 Top 1（英文逗号分隔）</label>
              <input
                value={String(form.CLOUDFLARE_DOMAINS ?? '')}
                onChange={(e) => setField('CLOUDFLARE_DOMAINS', e.target.value)}
                placeholder="cdn.example.com, app.example.com"
                className={inputCls}
              />
            </div>

            <div className="grid grid-cols-1 gap-3.5 sm:grid-cols-2">
              <div>
                <label className={labelCls}>备选域名组 Top 2（可选）</label>
                <input
                  value={String(form.CLOUDFLARE_DOMAINS2 ?? '')}
                  onChange={(e) => setField('CLOUDFLARE_DOMAINS2', e.target.value)}
                  placeholder="可选"
                  className={inputCls}
                />
              </div>
              <div>
                <label className={labelCls}>备选域名组 Top 3（可选）</label>
                <input
                  value={String(form.CLOUDFLARE_DOMAINS3 ?? '')}
                  onChange={(e) => setField('CLOUDFLARE_DOMAINS3', e.target.value)}
                  placeholder="可选"
                  className={inputCls}
                />
              </div>
            </div>

            <div className="grid grid-cols-2 items-end gap-3.5 sm:grid-cols-3">
              <div>
                <label className={labelCls}>显式 TTL（60-3600 / 1自动）</label>
                <input
                  type="number"
                  value={Number(form.DNS_TTL ?? 60)}
                  onChange={(e) => setField('DNS_TTL', Number(e.target.value))}
                  className={inputCls}
                />
              </div>
              <div>
                <label className={labelCls}>每域名 A 记录数</label>
                <input
                  type="number"
                  min={1}
                  max={10}
                  value={Number(form.RECORD_COUNT ?? 1)}
                  onChange={(e) => setField('RECORD_COUNT', Number(e.target.value))}
                  className={inputCls}
                />
              </div>
              <div className="flex flex-col justify-end">
                <label className="flex cursor-pointer items-center gap-2.5 rounded-xl border border-white/10 bg-slate-950/60 px-3 py-2.5 text-xs text-slate-200">
                  <input
                    type="checkbox"
                    checked={Boolean(form.DRY_RUN)}
                    onChange={(e) => setField('DRY_RUN', e.target.checked)}
                    className="h-4 w-4 accent-amber-400"
                  />
                  <span>演练模式 DRY_RUN</span>
                </label>
              </div>
            </div>
          </div>
        </section>

        {/* Card 2: Probe & Colo Strategy */}
        <section className="glass-card rounded-2xl p-6">
          <div className="mb-5 flex items-center gap-2">
            <Radar className="h-4 w-4 text-emerald-400" />
            <h3 className="text-sm font-semibold text-white">探测目标与机房过滤</h3>
          </div>

          <div className="space-y-4">
            <div>
              <label className={labelCls}>HTTP 探测地址（建议填自有 CF 代理站点）</label>
              <input
                value={String(form.HTTP_PROBE_URL ?? '')}
                onChange={(e) => setField('HTTP_PROBE_URL', e.target.value)}
                className={inputCls}
              />
            </div>

            <div>
              <label className={labelCls}>下载测速载荷地址（留空默认探测站点 /speedtest）</label>
              <input
                value={String(form.HTTP_SPEEDTEST_URL ?? '')}
                onChange={(e) => setField('HTTP_SPEEDTEST_URL', e.target.value)}
                placeholder="https://your-site.example.com/speedtest"
                className={inputCls}
              />
            </div>

            <div className="grid grid-cols-1 gap-3.5 sm:grid-cols-2">
              <div>
                <label className={labelCls}>CF-RAY 机房白名单（逗号分隔）</label>
                <input
                  value={String(form.COLO_ALLOW ?? '')}
                  onChange={(e) => setField('COLO_ALLOW', e.target.value)}
                  placeholder="例如 HKG, NRT, SIN（留空不限）"
                  className={inputCls}
                />
              </div>
              <div>
                <label className={labelCls}>CF-RAY 机房黑名单（逗号分隔）</label>
                <input
                  value={String(form.COLO_BLOCK ?? '')}
                  onChange={(e) => setField('COLO_BLOCK', e.target.value)}
                  placeholder="例如 SJC, LAX"
                  className={inputCls}
                />
              </div>
            </div>

            <div className="grid grid-cols-2 gap-3.5 sm:grid-cols-4">
              <div>
                <label className={labelCls}>每轮抽样 IP</label>
                <input
                  type="number"
                  value={Number(form.MAX_IPS ?? 400)}
                  onChange={(e) => setField('MAX_IPS', Number(e.target.value))}
                  className={inputCls}
                />
              </div>
              <div>
                <label className={labelCls}>TCP 并发</label>
                <input
                  type="number"
                  value={Number(form.TCP_THREADS ?? 32)}
                  onChange={(e) => setField('TCP_THREADS', Number(e.target.value))}
                  className={inputCls}
                />
              </div>
              <div>
                <label className={labelCls}>额外冷测(0-2)</label>
                <input
                  type="number"
                  min={0}
                  max={2}
                  value={Number(form.EXTRA_COLD_PROBES ?? 1)}
                  onChange={(e) => setField('EXTRA_COLD_PROBES', Number(e.target.value))}
                  className={inputCls}
                />
              </div>
              <div>
                <label className={labelCls}>代理防呆(ms)</label>
                <input
                  type="number"
                  step="0.5"
                  value={Number(form.PROXY_ANOMALY_MS ?? 5)}
                  onChange={(e) => setField('PROXY_ANOMALY_MS', Number(e.target.value))}
                  className={inputCls}
                />
              </div>
            </div>
          </div>
        </section>

        {/* Card 3: Adaptive Gates & Scheduling */}
        <section className="glass-card rounded-2xl p-6">
          <div className="mb-5 flex items-center gap-2">
            <Gauge className="h-4 w-4 text-amber-400" />
            <h3 className="text-sm font-semibold text-white">动态门控与运行节奏</h3>
          </div>

          <div className="space-y-4">
            <div className="grid grid-cols-1 gap-3.5 sm:grid-cols-3">
              <div>
                <label className={labelCls}>动态门槛上限 (Mbps)</label>
                <input
                  type="number"
                  step="0.5"
                  value={Number(form.MIN_SPEED_MBPS ?? 4)}
                  onChange={(e) => setField('MIN_SPEED_MBPS', Number(e.target.value))}
                  className={inputCls}
                />
              </div>
              <div>
                <label className={labelCls}>舒适参考速度 (Mbps)</label>
                <input
                  type="number"
                  step="0.5"
                  value={Number(form.TARGET_SPEED_MBPS ?? 10)}
                  onChange={(e) => setField('TARGET_SPEED_MBPS', Number(e.target.value))}
                  className={inputCls}
                />
              </div>
              <div>
                <label className={labelCls}>轮次间隔 (分钟)</label>
                <input
                  type="number"
                  value={Number(form.RUN_MINUTES ?? 60)}
                  onChange={(e) => setField('RUN_MINUTES', Number(e.target.value))}
                  className={inputCls}
                />
              </div>
            </div>

            <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
              <label className="flex cursor-pointer items-center gap-2.5 rounded-xl border border-white/10 bg-slate-950/60 px-3 py-2.5 text-xs text-slate-200">
                <input
                  type="checkbox"
                  checked={Boolean(form.HEALTH_CHECK_ENABLED)}
                  onChange={(e) => setField('HEALTH_CHECK_ENABLED', e.target.checked)}
                  className="h-4 w-4 accent-emerald-400"
                />
                <span>稳态健康监测 + 快切</span>
              </label>

              <label className="flex cursor-pointer items-center gap-2.5 rounded-xl border border-white/10 bg-slate-950/60 px-3 py-2.5 text-xs text-slate-200">
                <input
                  type="checkbox"
                  checked={Boolean(form.DNS_PROPAGATION_ENABLED)}
                  onChange={(e) => setField('DNS_PROPAGATION_ENABLED', e.target.checked)}
                  className="h-4 w-4 accent-emerald-400"
                />
                <span>DNS 传播延迟追踪</span>
              </label>

              <label className="flex cursor-pointer items-center gap-2.5 rounded-xl border border-white/10 bg-slate-950/60 px-3 py-2.5 text-xs text-slate-200">
                <input
                  type="checkbox"
                  checked={Boolean(form.BANDWIDTH_PRIORITY)}
                  onChange={(e) => setField('BANDWIDTH_PRIORITY', e.target.checked)}
                  className="h-4 w-4 accent-sky-400"
                />
                <span>纯带宽优先模式</span>
              </label>
            </div>
          </div>
        </section>

        {/* Card 4: Generic Webhook */}
        <section className="glass-card rounded-2xl p-6">
          <div className="mb-5 flex items-center justify-between">
            <div className="flex items-center gap-2">
              <BellRing className="h-4 w-4 text-violet-400" />
              <h3 className="text-sm font-semibold text-white">关键事件 Webhook</h3>
            </div>
            <button
              onClick={handleTestWebhook}
              disabled={testingHook}
              className="inline-flex items-center gap-1.5 rounded-lg border border-violet-400/30 bg-violet-500/12 px-3 py-1 text-xs font-medium text-violet-200 transition hover:bg-violet-500/20 disabled:opacity-50"
            >
              <Send className="h-3.5 w-3.5" />
              {testingHook ? '发送中...' : '发送测试通知'}
            </button>
          </div>

          <div className="space-y-4">
            <div>
              <label className={labelCls}>
                Webhook URL（兼容 企微 / 飞书 / 钉钉 / Telegram / PushPlus）
              </label>
              <input
                value={String(form.WEBHOOK_URL ?? '')}
                onChange={(e) => setField('WEBHOOK_URL', e.target.value)}
                placeholder="https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=..."
                className={inputCls}
              />
            </div>

            <div>
              <label className={labelCls}>
                自定义 JSON 模板（可选，支持 {'{{title}}'} {'{{message}}'} {'{{event}}'} {'{{ip}}'} {'{{target_ip}}'}）
              </label>
              <textarea
                rows={2}
                value={String(form.WEBHOOK_TEMPLATE ?? '')}
                onChange={(e) => setField('WEBHOOK_TEMPLATE', e.target.value)}
                placeholder='留空按 URL 自动适配企微/飞书/钉钉或通用 JSON'
                className={inputCls}
              />
            </div>
          </div>
        </section>

        {/* Card 5: Legacy Import */}
        <section className="glass-card rounded-2xl p-6">
          <div className="mb-4 flex items-center gap-2">
            <DatabaseBackup className="h-4 w-4 text-teal-400" />
            <h3 className="text-sm font-semibold text-white">旧版 CloudflareFastCDN 数据无缝导入</h3>
          </div>
          <p className="mb-4 text-xs text-slate-400">
            读取旧版 <code className="text-slate-300">seed_pool.json</code> 与{' '}
            <code className="text-slate-300">subnet_scores.json</code>，自动换算至 v1.0 相对标尺 [180..420]，零冷启动成本接管历史积累。
          </p>

          <div className="space-y-4">
            {/* Option A: Server directory path */}
            <div className="flex gap-2">
              <input
                value={legacyDir}
                onChange={(e) => setLegacyDir(e.target.value)}
                placeholder="服务端旧版 /data 路径"
                className="mono-num flex-1 rounded-xl border border-white/10 bg-slate-950/75 px-3.5 py-2 text-xs text-slate-100 outline-none focus:border-teal-400/40"
              />
              <button
                onClick={() => handleImportLegacy('dir')}
                disabled={importing}
                className="shrink-0 rounded-xl border border-teal-400/30 bg-teal-500/12 px-3.5 py-2 text-xs font-medium text-teal-200 transition hover:bg-teal-500/20 disabled:opacity-50"
              >
                从目录导入
              </button>
            </div>

            {/* Option B: Browser JSON file pickers */}
            <div className="rounded-xl border border-white/[0.06] bg-white/[0.02] p-3.5">
              <div className="mb-2.5 flex items-center gap-1.5 text-xs font-medium text-slate-300">
                <FolderUp className="h-3.5 w-3.5 text-teal-400" />
                或从本机上传 JSON 文件
              </div>
              <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                <label className="block text-[11px] text-slate-400">
                  seed_pool.json
                  <input
                    type="file"
                    accept=".json"
                    onChange={(e) => handleLegacyFileSelect('seed', e.target.files?.[0])}
                    className="mt-1 block w-full text-[11px] text-slate-300 file:mr-2 file:rounded-lg file:border-0 file:bg-white/10 file:px-2.5 file:py-1 file:text-xs file:text-white"
                  />
                </label>
                <label className="block text-[11px] text-slate-400">
                  subnet_scores.json
                  <input
                    type="file"
                    accept=".json"
                    onChange={(e) => handleLegacyFileSelect('subnet', e.target.files?.[0])}
                    className="mt-1 block w-full text-[11px] text-slate-300 file:mr-2 file:rounded-lg file:border-0 file:bg-white/10 file:px-2.5 file:py-1 file:text-xs file:text-white"
                  />
                </label>
              </div>
              <button
                onClick={() => handleImportLegacy('files')}
                disabled={importing || (!legacyFiles.seed && !legacyFiles.subnet)}
                className="mt-3 rounded-lg border border-white/12 bg-white/[0.06] px-3 py-1.5 text-xs font-medium text-slate-200 transition hover:bg-white/[0.12] disabled:opacity-40"
              >
                导入已选文件
              </button>
            </div>

            {importReport && (
              <div className="rounded-xl border border-emerald-400/25 bg-emerald-500/10 p-3 text-xs text-emerald-200">
                <div className="flex items-center gap-1.5 font-semibold">
                  <CheckCircle2 className="h-3.5 w-3.5" />
                  导入成功
                </div>
                <ul className="mt-1.5 space-y-0.5 text-[11px] text-emerald-100/90">
                  {importReport.notes.map((n, i) => (
                    <li key={i}>• {n}</li>
                  ))}
                </ul>
              </div>
            )}
          </div>
        </section>

        {/* Card 6: Web Auth Security */}
        <section className="glass-card rounded-2xl p-6">
          <div className="mb-5 flex items-center gap-2">
            <Lock className="h-4 w-4 text-rose-400" />
            <h3 className="text-sm font-semibold text-white">Web 访问保护（HTTP Basic Auth）</h3>
          </div>
          <div className="grid grid-cols-1 gap-3.5 sm:grid-cols-2">
            <div>
              <label className={labelCls}>登录用户名</label>
              <input
                value={String(form.WEB_USERNAME ?? 'admin')}
                onChange={(e) => setField('WEB_USERNAME', e.target.value)}
                className={inputCls}
              />
            </div>
            <div>
              <label className={labelCls}>
                新密码 {form.WEB_PASSWORD_SET ? '（当前已设密码，留空保持不变）' : '（当前免密）'}
              </label>
              <input
                type="password"
                value={String(form.WEB_PASSWORD ?? '')}
                onChange={(e) => setField('WEB_PASSWORD', e.target.value)}
                placeholder="暴露公网前建议设置强密码"
                className={inputCls}
              />
            </div>
          </div>
        </section>
      </div>

      {/* Floating Save Banner */}
      {dirty && (
        <div className="fixed right-6 bottom-6 z-40 flex items-center gap-4 rounded-2xl border border-emerald-400/30 bg-[#0D1320]/95 px-5 py-3 shadow-2xl backdrop-blur-xl">
          <span className="text-xs text-slate-200">存在未保存的配置改动</span>
          <button
            onClick={handleSave}
            disabled={saving}
            className="inline-flex items-center gap-1.5 rounded-xl bg-emerald-400 px-4 py-1.5 text-xs font-semibold text-slate-950 transition hover:brightness-110"
          >
            <Save className="h-3.5 w-3.5" />
            {saving ? '保存中...' : '立即保存'}
          </button>
        </div>
      )}
    </div>
  );
}
