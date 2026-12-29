// Lightweight API + reactive helpers for the SolidJS Puck workbench.
import { createEffect, createSignal, onCleanup } from 'solid-js';

export async function api(path, opts = {}) {
  const hasBody = opts.body !== undefined;
  const res = await fetch(path, {
    ...opts,
    headers: { ...(hasBody ? { 'Content-Type': 'application/json' } : {}), ...(opts.headers || {}) },
    body: hasBody && typeof opts.body !== 'string' ? JSON.stringify(opts.body) : opts.body,
  });
  let data = null;
  try { data = await res.json(); } catch { /* empty body / non-JSON */ }
  if (!res.ok) throw new Error(data?.error || `请求失败（${res.status}）`);
  return data;
}

export const getJson = (path) => api(path);
export const postJson = (path, body = {}) => api(path, { method: 'POST', body });
export const putJson = (path, body = {}) => api(path, { method: 'PUT', body });
export const deleteJson = (path) => api(path, { method: 'DELETE' });

// ---------------------------------------------------------------------------
// Text-selection guard
//
// The workbench polls every ~1.5s and replaces whole data objects; Solid's <For> then
// re-creates record cards (agent/session cards, routing logs, input lists), which kills
// the user's text selection mid-copy. While the user is dragging or has a non-collapsed
// selection, pause SSE/poll ticks and skip applying in-flight refresh responses. The next
// tick after the selection is cleared brings the view up to date again.
// ---------------------------------------------------------------------------
let primaryPointerDown = false;
if (typeof document !== 'undefined') {
  document.addEventListener('pointerdown', (e) => { if (e.button === 0) primaryPointerDown = true; }, true);
  document.addEventListener('pointerup', () => { primaryPointerDown = false; }, true);
  document.addEventListener('pointercancel', () => { primaryPointerDown = false; }, true);
  document.addEventListener('pointermove', (e) => { if (primaryPointerDown && e.buttons === 0) primaryPointerDown = false; }, true);
  window.addEventListener('blur', () => { primaryPointerDown = false; });
}

export function textSelectionActive() {
  if (typeof window === 'undefined') return false;
  if (primaryPointerDown) return true;
  const sel = window.getSelection?.();
  if (sel && sel.rangeCount > 0 && !sel.isCollapsed && sel.toString().trim().length > 0) return true;
  const ae = document.activeElement;
  if (ae && (ae.tagName === 'INPUT' || ae.tagName === 'TEXTAREA')) {
    try { if (typeof ae.selectionStart === 'number' && ae.selectionStart !== ae.selectionEnd) return true; } catch { /* ignore */ }
  }
  return false;
}

/**
 * Remove harness-injected context reminders (opencode-dcp) from user-facing run output.
 * They are internal model instructions, not part of the agent's answer; the delivery summary
 * already strips them, and run-record/trace/session-detail views should match.
 */
export function stripHarnessReminders(text) {
  return String(text || '')
    .replace(/<dcp-system-reminder>[\s\S]*?<\/dcp-system-reminder>\s*/gi, '')
    .replace(/<dcp-system-reminder>[\s\S]*$/i, '')
    .trim();
}

/**
 * Reactive fetch hook. `path` may be a string or an accessor; `tick` may be a
 * number or an accessor. Re-fetches whenever either changes, plus on refetch().
 */
export function useApi(path, tick = 0) {
  const [data, setData] = createSignal(null);
  const [error, setError] = createSignal(null);
  const [loading, setLoading] = createSignal(true);
  const [nonce, setNonce] = createSignal(0);
  let seq = 0;

  createEffect(() => {
    const p = typeof path === 'function' ? path() : path;
    if (typeof tick === 'function') tick(); else tick;
    nonce();
    if (!p) { setLoading(false); return; }
    const my = ++seq;
    let cancelled = false;
    (async () => {
      try {
        const d = await getJson(p);
        if (!cancelled && my === seq) {
          // Keep existing data (and the user's text selection) stable while they copy.
          if (data() != null && textSelectionActive()) return;
          setData(() => d); setError(null); setLoading(false);
        }
      } catch (e) {
        if (!cancelled && my === seq) { setError(e?.message || String(e)); setLoading(false); }
      }
    })();
    onCleanup(() => { cancelled = true; });
  });

  return { data, error, loading, setData, refetch: () => setNonce((n) => n + 1) };
}

export const STATUS_META = {
  queued: { label: '排队中', tone: 'neutral' },
  building: { label: 'Builder 执行中', tone: 'running' },
  reviewing: { label: 'Reviewer 审核中', tone: 'running' },
  testing: { label: 'Tester 验收中', tone: 'running' },
  awaiting_signoff: { label: '待你签收', tone: 'warn' },
  needs_input: { label: '需要你确认', tone: 'warn' },
  done: { label: '已签收', tone: 'ok' },
  failed: { label: '执行失败', tone: 'fail' },
  cancelled: { label: '已停止', tone: 'neutral' },
  // 归档：事情已跟进完，只保留过程记录与交付物，任务只读且不再参与 main Agent 分析。
  archived: { label: '已归档', tone: 'neutral' },
};

/** Archived tasks are exposed as snake_case on the raw task and camelCase on list cards. */
export const isArchivedTask = (t) => t?.status === 'archived';
export const archivedAtOf = (t) => t?.archived_at ?? t?.archivedAt ?? null;
export const archivedFromOf = (t) => t?.archived_from_status ?? t?.archivedFromStatus ?? null;

export const ROLE_META = {
  main: { label: '主 Agent', desc: '路由', color: 'violet', initial: '主' },
  builder: { label: 'Builder', desc: '产出', color: 'blue', initial: 'B' },
  reviewer: { label: 'Reviewer', desc: '审核', color: 'amber', initial: 'R' },
  tester: { label: 'Tester', desc: '验收', color: 'green', initial: 'T' },
  subagent: { label: 'Subagent', desc: '子任务', color: 'violet', initial: 'S' },
};

export const EXECUTOR_LABELS = {
  'dsh-acp': 'DSH ACP',
  'opencode-acp': 'opencode ACP',
  'pi-rpc': 'pi RPC',
  'codex-cli': 'Codex CLI',
};

export function executorLabel(id) {
  return EXECUTOR_LABELS[id] || id || 'DSH ACP';
}

export function roleLabel(role) {
  return ROLE_META[role]?.label || (role === 'puck' ? 'Puck' : role || '');
}

/** Tolerate epoch-ms numbers (the API default), numeric strings and ISO timestamps. */
function tsMs(ts) {
  if (ts == null || ts === '') return 0;
  if (typeof ts === 'number') return Number.isFinite(ts) ? ts : 0;
  const s = String(ts).trim();
  if (/^\d+$/.test(s)) return Number(s);
  const parsed = Date.parse(s);
  return Number.isFinite(parsed) ? parsed : 0;
}

export function fmtTime(ts, withDate = false) {
  const ms = tsMs(ts);
  if (!ms) return '—';
  const d = new Date(ms);
  const now = new Date();
  const sameDay = d.toDateString() === now.toDateString();
  const hh = String(d.getHours()).padStart(2, '0');
  const mm = String(d.getMinutes()).padStart(2, '0');
  if (sameDay && !withDate) return `${hh}:${mm}`;
  const mo = String(d.getMonth() + 1).padStart(2, '0');
  const da = String(d.getDate()).padStart(2, '0');
  return `${mo}-${da} ${hh}:${mm}`;
}

export function fmtDateTime(ts) {
  const ms = tsMs(ts);
  if (!ms) return '—';
  const d = new Date(ms);
  const y = d.getFullYear();
  const mo = String(d.getMonth() + 1).padStart(2, '0');
  const da = String(d.getDate()).padStart(2, '0');
  const hh = String(d.getHours()).padStart(2, '0');
  const mm = String(d.getMinutes()).padStart(2, '0');
  return `${y}-${mo}-${da} ${hh}:${mm}`;
}

export function fmtRelative(ts) {
  const ms = tsMs(ts);
  if (!ms) return '—';
  const diff = Date.now() - ms;
  if (diff < 0) return '刚刚';
  const s = Math.floor(diff / 1000);
  if (s < 45) return '刚刚';
  if (s < 3600) return `${Math.max(1, Math.floor(s / 60))} 分钟前`;
  if (s < 86400) return `${Math.floor(s / 3600)} 小时前`;
  if (s < 86400 * 7) return `${Math.floor(s / 86400)} 天前`;
  return fmtTime(ts, true);
}

export function fmtDuration(ms) {
  if (!ms && ms !== 0) return '—';
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s}s`;
  return `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, '0')}s`;
}

export function fmtTokens(n) {
  const v = Number(n) || 0;
  if (!v) return '0';
  if (v >= 1_000_000) return `${(v / 1_000_000).toFixed(v % 1_000_000 === 0 ? 0 : 1)}M`;
  if (v >= 100_000) return `${Math.round(v / 1000)}k`;
  if (v >= 1000) return `${(v / 1000).toFixed(1).replace(/\.0$/, '')}k`;
  return String(Math.round(v));
}

export function fmtInt(n) {
  return Number(n || 0).toLocaleString('en-US');
}

export function fmtSize(n) {
  const v = Number(n) || 0;
  if (v < 1024) return `${v} B`;
  if (v < 1024 * 1024) return `${(v / 1024).toFixed(v < 10240 ? 1 : 0)} KB`;
  return `${(v / (1024 * 1024)).toFixed(1)} MB`;
}

export function numOr0(v) {
  const n = Number(v);
  return Number.isFinite(n) ? n : 0;
}

/** USD with 4 decimals for tiny LLM costs; zero renders as $0.0000. */
export function fmtUsd(n) {
  const v = numOr0(n);
  if (v === 0) return '$0.0000';
  if (v < 0.00005) return '<$0.0001';
  if (v < 1) return `$${v.toFixed(4)}`;
  return `$${v.toFixed(2)}`;
}

/** CNY with the same precision as fmtUsd; zero renders as ¥0.0000. */
export function fmtCny(n) {
  const v = numOr0(n);
  if (v === 0) return '¥0.0000';
  if (v < 0.00005) return '<¥0.0001';
  if (v < 1) return `¥${v.toFixed(4)}`;
  return `¥${v.toFixed(2)}`;
}

/**
 * Cost display for rows that may carry both a USD and a CNY amount (per-model pricing
 * lets each price row use either currency, so one usage total can mix both).
 * Both non-zero -> "$0.1234 + ¥2.56" (same precision rules as fmtUsd/fmtCny);
 * only one -> that currency; both zero -> "—" (a zero-cost row in a CNY-priced
 * workspace should not imply USD).
 */
export function fmtCost(usd, cny) {
  const u = numOr0(usd);
  const c = numOr0(cny);
  const hasU = u > 0;
  const hasC = c > 0;
  if (!hasU && !hasC) return '—';
  if (hasU && hasC) return `${fmtUsd(u)} + ${fmtCny(c)}`;
  return hasC ? fmtCny(c) : fmtUsd(u);
}

export function cacheHitPct(input, cached) {
  // DSH reports cached prompt tokens separately from fresh input tokens.
  const i = numOr0(input);
  const c = numOr0(cached);
  const denom = i + c;
  if (!denom || !c) return 0;
  return Math.min(100, (c / denom) * 100);
}

/**
 * Token usage for one run. Backend contract: input_tokens, output_tokens,
 * cached_tokens, thought_tokens, total_tokens, cost_usd, cost_cny, cost_currency.
 * Every field is optional (older rows / executors that don't report usage) and
 * defaults to 0. `cost` is kept for older callers: it mirrors the CNY amount when
 * present, else the USD amount (new UI should use fmtCost(costUsd, costCny)).
 */
export function runTokenUsage(run) {
  const r = run || {};
  const input = numOr0(r.input_tokens ?? r.inputTokens);
  const output = numOr0(r.output_tokens ?? r.outputTokens);
  const cached = numOr0(r.cached_tokens ?? r.cachedTokens);
  const thought = numOr0(r.thought_tokens ?? r.thoughtTokens);
  const totalReported = r.total_tokens ?? r.totalTokens;
  const total = totalReported == null ? input + output : numOr0(totalReported);
  const costUsd = numOr0(r.cost_usd ?? r.costUsd);
  const costCny = numOr0(r.cost_cny ?? r.costCny);
  const costCurrency = String(r.cost_currency ?? r.costCurrency ?? '').trim().toUpperCase() || (costCny > 0 && costUsd === 0 ? 'CNY' : 'USD');
  const cost = costCny > 0 ? costCny : costUsd;
  return { input, output, cached, thought, total, cost, costUsd, costCny, costCurrency };
}

/** Sum token usage across runs (used as a fallback when taskUsage is absent). */
export function summarizeRuns(runs) {
  const list = Array.isArray(runs) ? runs : [];
  const out = { inputTokens: 0, outputTokens: 0, cachedTokens: 0, thoughtTokens: 0, totalTokens: 0, costUsd: 0, costCny: 0, runs: list.length };
  for (const r of list) {
    const t = runTokenUsage(r);
    out.inputTokens += t.input;
    out.outputTokens += t.output;
    out.cachedTokens += t.cached;
    out.thoughtTokens += t.thought;
    out.totalTokens += t.total;
    out.costUsd += t.costUsd;
    out.costCny += t.costCny;
  }
  return out;
}

/** `taskUsage` from GET /api/tasks/:code, tolerating missing/zero fields. */
export function taskUsageOf(detail) {
  const fallback = summarizeRuns(detail?.runs || []);
  const tu = detail?.taskUsage;
  if (!tu || typeof tu !== 'object') return fallback;
  const pick = (a, b) => (a == null ? b : numOr0(a));
  const runsCount = Array.isArray(tu.runs) ? tu.runs.length : (tu.runs != null ? numOr0(tu.runs) : fallback.runs);
  const input = pick(tu.inputTokens, fallback.inputTokens);
  const output = pick(tu.outputTokens, fallback.outputTokens);
  return {
    inputTokens: input,
    outputTokens: output,
    cachedTokens: pick(tu.cachedTokens, fallback.cachedTokens),
    thoughtTokens: pick(tu.thoughtTokens, fallback.thoughtTokens),
    totalTokens: pick(tu.totalTokens, input + output || fallback.totalTokens),
    costUsd: pick(tu.costUsd, fallback.costUsd),
    costCny: pick(tu.costCny ?? tu.cost_cny, fallback.costCny),
    runs: runsCount || fallback.runs,
  };
}

/** `usage` from GET /api/overview: totals + byRole + byTask, all optional. */
export function overviewUsage(usage) {
  const u = usage && typeof usage === 'object' ? usage : {};
  const inputTokens = numOr0(u.inputTokens);
  const outputTokens = numOr0(u.outputTokens);
  const totalRaw = u.totalTokens;
  return {
    inputTokens,
    outputTokens,
    cachedTokens: numOr0(u.cachedTokens),
    thoughtTokens: numOr0(u.thoughtTokens),
    totalTokens: totalRaw == null ? inputTokens + outputTokens : numOr0(totalRaw),
    costUsd: numOr0(u.costUsd),
    costCny: numOr0(u.costCny ?? u.cost_cny),
    runs: Array.isArray(u.runs) ? u.runs.length : numOr0(u.runs),
    byRole: Array.isArray(u.byRole) ? u.byRole : [],
    byTask: Array.isArray(u.byTask) ? u.byTask : [],
  };
}

export function verdictOf(text) {
  if (!text) return null;
  const m = String(text).match(/VERDICT\s*[:：]?\s*(PASS|FAIL)/i);
  if (m) return m[1].toUpperCase() === 'PASS' ? 'pass' : 'fail';
  if (/未通过|不通过/.test(text)) return 'fail';
  return null;
}

export function kindLabelOfInput(kind) {
  return ({
    initial: '首次产出', steer: '用户补充', follow_up: 'follow-up', review: '审核', recheck: '复审', review_fix: '按审核修订',
    test: '验收', retest: '复验', test_fix: '按验收修订', signoff_fix: '用户退回修订', retry: '重试', answer: '回答确认', deliverable_fix: '按交付要求补齐',
    diagnose_fix: '按定位校验修订', diagnose_continue: '补充信息继续定位', align: '需求对齐', alignment_fix: '按需求对齐修订',
  })[kind] || kind || '运行';
}

/** Group is part of every task link — a bare code is not a valid global address.
 * Use the human-friendly group slug in URLs; fall back to the raw id until groups load. */
const [groupUrlKeys, setGroupUrlKeys] = createSignal(new Map());
let groupUrlKeySig = '';
export function registerGroupUrlKeys(groups) {
  const rows = Array.isArray(groups) ? groups : [];
  const map = new Map(rows.filter((g) => g && g.id).map((g) => [String(g.id), String(g.slug || g.id)]));
  const sig = [...map.entries()].map(([k, v]) => `${k}:${v}`).sort().join('|');
  if (sig === groupUrlKeySig) return;
  groupUrlKeySig = sig;
  setGroupUrlKeys(map);
}
export function groupKeyForUrl(groupId) {
  if (!groupId) return '';
  return groupUrlKeys().get(String(groupId)) || String(groupId);
}
export function withGroup(path, groupId) {
  if (!groupId) return path;
  return `${path}${path.includes('?') ? '&' : '?'}group=${encodeURIComponent(groupKeyForUrl(groupId))}`;
}
export function taskHref(code, groupId, fromProject, fromArchived) {
  let href = withGroup(`#/tasks/${encodeURIComponent(code || '')}`, groupId);
  if (fromProject) href += `${href.includes('?') ? '&' : '?'}fromProject=${encodeURIComponent(fromProject)}`;
  if (fromArchived) href += `${href.includes('?') ? '&' : '?'}fromArchived=1`;
  return href;
}
export function previewHref(code, artifactId, groupId) {
  return withGroup(`#/preview/${encodeURIComponent(code || '')}?artifact=${encodeURIComponent(artifactId || '')}`, groupId);
}

export function safeDecode(s) {
  try { return decodeURIComponent(s); } catch { return s; }
}

/** Global tick driven by SSE + a fallback poll. Returns an accessor. */
export function useDebouncedTick(intervalMs = 1500) {
  const [tick, setTick] = createSignal(0);
  let last = 0;
  let timer = null;
  let es = null;
  const bump = () => {
    if (textSelectionActive()) return;
    const now = Date.now();
    if (now - last < 900) {
      if (timer) return;
      timer = setTimeout(() => { last = Date.now(); setTick((t) => t + 1); timer = null; }, 900);
      return;
    }
    last = now;
    setTick((t) => t + 1);
  };
  try {
    es = new EventSource('/api/events');
    es.addEventListener('tick', bump);
    es.addEventListener('hello', bump);
    es.onerror = () => { /* EventSource auto-reconnects */ };
  } catch { /* ignore */ }
  const poll = setInterval(bump, 4500);
  onCleanup(() => {
    try { es?.close(); } catch { /* ignore */ }
    clearInterval(poll);
    if (timer) clearTimeout(timer);
  });
  return tick;
}

export function useHashRoute() {
  const read = () => (window.location.hash || '#/').replace(/^#/, '') || '/';
  const [path, setPath] = createSignal(read());
  const onHash = () => { setPath(read()); window.scrollTo({ top: 0 }); };
  window.addEventListener('hashchange', onHash);
  onCleanup(() => window.removeEventListener('hashchange', onHash));
  const navigate = (p) => {
    const target = p.startsWith('#') ? p : `#${p.startsWith('/') ? p : `/${p}`}`;
    if ((window.location.hash || '#/') === target) setPath(read());
    else window.location.hash = target;
  };
  return [path, navigate];
}
