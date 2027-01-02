export interface TimingBreakdown {
  tcp_ms: number | null;
  tls_ms: number | null;
  ttfb_ms: number | null;
  cold_ms: number | null;
  warm_ms: number | null;
  mbps: number | null;
}

export interface DaemonStatus {
  phase: string;
  detail: string;
  started_at: number;
  next_run_at: number | null;
  last_run_id: number | null;
  running_action: boolean;
  latest_breakdown: TimingBreakdown | null;
  eff_min_speed_mbps: number | null;
  eff_target_mbps: number | null;
}

export interface RuntimeState {
  current_ip: string | null;
  current_colo: string | null;
  current_score: number;
  current_warm_ms: number;
  current_cold_ms: number;
  current_mbps: number | null;
  last_switch_at: number | null;
  consec_failures: number;
  regime: 'normal' | 'degraded' | string;
  env_warm_ms: number;
  env_speed_mbps: number;
  regime_since: number;
}

export interface HealthSnapshot {
  enabled: boolean;
  last_check_at: number | null;
  bad_streak: number;
  yellow_card: boolean;
  last_warm_ms: number | null;
  last_threshold_ms: number | null;
  last_status: string;
}

export interface OverviewResponse {
  version: string;
  now: number;
  dry_run: boolean;
  status: DaemonStatus;
  runtime: RuntimeState;
  health: HealthSnapshot;
  regime_meta: {
    label: string;
    enter_warm_ms: number;
    enter_speed_mbps: number;
    recover_warm_ms: number;
    recover_speed_mbps: number;
    health_slow_threshold_ms: number;
    switch_improve_pct: number;
    switch_min_drop: number;
  };
  effective_gates: {
    speed_enabled: boolean;
    min_speed_mbps: number;
    target_speed_mbps: number;
    config_min_speed_mbps: number;
    config_target_speed_mbps: number;
  };
  domains: {
    rank1: string[];
    rank2: string[];
    rank3: string[];
    dns_ttl: number;
    record_count: number;
    configured: boolean;
  };
}

export interface MetricPoint {
  ts: number;
  source: string;
  ip: string;
  colo: string | null;
  regime: string;
  tcp_ms: number | null;
  tls_ms: number | null;
  cold_ms: number | null;
  warm_ms: number;
  mbps: number | null;
  ok: boolean;
}

export interface SwitchMarker {
  ts: number;
  from_ip: string | null;
  to_ip: string | null;
  message: string;
}

export interface MetricsResponse {
  range: '24h' | '7d' | '30d';
  since: number;
  until: number;
  raw_count: number;
  points: MetricPoint[];
  degraded_bands: [number, number][];
  switches: SwitchMarker[];
}

export interface RunRecord {
  id: number;
  started_at: number;
  finished_at: number;
  trigger: string;
  regime: string;
  env_warm_ms: number | null;
  env_speed_mbps: number | null;
  eff_min_speed_mbps: number | null;
  eff_target_mbps: number | null;
  sampled_count: number;
  tcp_passed: number;
  coarse_passed: number;
  refine_total: number;
  refine_passed: number;
  assigned_ip: string | null;
  assigned_colo: string | null;
  assigned_warm_ms: number | null;
  assigned_cold_ms: number | null;
  assigned_mbps: number | null;
  switched: boolean;
  switch_reason: string | null;
  dns_ok: boolean;
}

export interface RunCandidate {
  id: number;
  run_id: number;
  ip: string;
  source: string;
  colo: string | null;
  http_ok: number;
  http_total: number;
  tcp_ms: number | null;
  tls_ms: number | null;
  cold_ms: number | null;
  warm_ms: number | null;
  warm_cv: number | null;
  mbps: number | null;
  raw_score: number | null;
  final_score: number | null;
  passed: boolean;
  reject_note: string | null;
}

export interface SeedRow {
  ip: string;
  colo: string | null;
  score: number;
  warm_ms: number;
  mbps: number | null;
  consec_failures: number;
  last_seen: number;
}

export interface SubnetSnapshotEntry {
  subnet: string;
  colo?: string | null;
  effective_score: number;
  http_score: number;
  best_score: number;
  hits: number;
  failures: number;
  tcp_score: number;
  weight_pct: number;
  last_seen: number;
}

export interface PoolsResponse {
  seeds: SeedRow[];
  subnets: {
    total_subnets: number;
    recorded_subnets: number;
    http_hit_subnets: number;
    top_subnets: SubnetSnapshotEntry[];
  };
  colo_distribution: { colo: string; count: number }[];
}

export interface EventRecord {
  id: number;
  ts: number;
  category: string;
  level: string;
  ip: string | null;
  target_ip: string | null;
  metric_ms: number | null;
  threshold: number | null;
  message: string;
}

export interface DomainPropagationStats {
  domain: string;
  total: number;
  success: number;
  timeout: number;
  superseded: number;
  min_ms: number | null;
  median_ms: number | null;
  p95_ms: number | null;
  max_ms: number | null;
}

export interface DnsPropagationRecord {
  id: number;
  ts: number;
  provider: string;
  domain: string;
  target_ip: string;
  ttl: number;
  delay_ms: number | null;
  status: string;
}

export interface EventsResponse {
  events: EventRecord[];
  propagation_summary: {
    overall: DomainPropagationStats;
    by_domain: DomainPropagationStats[];
  };
  recent_propagations: DnsPropagationRecord[];
}

export interface LogEntry {
  seq: number;
  ts: string;
  level: string;
  target: string;
  message: string;
}

export interface SettingsResponse {
  values: Record<string, string | number | boolean>;
  persisted_keys: string[];
}

export interface ChangelogRelease {
  version: string;
  date: string;
  title: string;
  highlights: string[];
}

export interface ChangelogResponse {
  current: string;
  releases: ChangelogRelease[];
}

export interface LegacyImportReport {
  seeds_imported: number;
  subnets_imported: number;
  subnets_with_http_hits: number;
  current_ip_imported: string | null;
  notes: string[];
}
