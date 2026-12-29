// Token usage analytics page (用量): filters by time range / agent role / executor / model / task creator / task.
import { createEffect, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import { Portal } from 'solid-js/web';
import { Icon } from '../components/icons.jsx';
import { EmptyState, ErrorBox, PageHead, Panel, SelectMenu, Spinner } from '../components/ui.jsx';
import { fmtCost, fmtDateTime, fmtInt, fmtTokens, postJson, taskHref, useApi } from '../lib/api.js';

const ROLE_LABEL = { builder: 'Builder', reviewer: 'Reviewer', tester: 'Tester' };
const EXEC_LABEL = { 'dsh-acp': 'DSH ACP', 'opencode-acp': 'opencode ACP', 'pi-rpc': 'pi RPC', 'codex-cli': 'Codex CLI' };
const STATUS_LABEL = { awaiting_signoff: '待签收', done: '已签收', archived: '已归档', building: 'Builder 执行中', reviewing: 'Reviewer 审核中', testing: 'Tester 验收中', failed: '失败', cancelled: '已停止', queued: '排队中', needs_input: '待确认' };
const DAY = 86400000;
const BY_TASK_PAGE = 10;

// Pricing source badges: default = built-in estimate, auto = executor model catalog,
// manual = user saved, inherited = observed model that falls back to the executor's `*` row.
const PRICING_SRC_LABEL = { default: '默认估算', auto: '自动查询', manual: '手工配置', inherited: '继承默认' };
const PRICING_SRC_TITLE = {
  default: '默认估算：系统内置的默认单价',
  auto: '自动查询：来自执行器模型目录的自动查询结果',
  manual: '手工配置：用户保存的模型单价',
  inherited: '继承默认：该模型有实际用量但未单独配置，沿用该执行器的 * 默认行；修改并保存后成为手工行',
};
// Fallback only when the executor has no `*` row: input 0.3 / cache 0.006 / output 1.2 USD per 1M.
const DEFAULT_MODEL_PRICE = { currency: 'USD', input_per_m: 0.3, cache_per_m: 0.006, output_per_m: 1.2, peak_enabled: false, peak_days: '', peak_periods: '', peak_input_per_m: null, peak_cache_per_m: null, peak_output_per_m: null };
const WEEKDAYS = [
  { n: 1, label: '一' }, { n: 2, label: '二' }, { n: 3, label: '三' }, { n: 4, label: '四' },
  { n: 5, label: '五' }, { n: 6, label: '六' }, { n: 7, label: '日' },
];
const ALL_DAYS = '1,2,3,4,5,6,7';

function startOfDay(ms) { const d = new Date(ms); d.setHours(0, 0, 0, 0); return d.getTime(); }
function endOfDay(ms) { const d = new Date(ms); d.setHours(23, 59, 59, 999); return d.getTime(); }
function pct(part, total) { return total > 0 ? Math.max(0, Math.min(100, (Number(part) || 0) / total * 100)) : 0; }

function priceRowKey(row) {
  return row && row.id != null && row.id !== '' ? String(row.id) : `${row?.executor || ''}|${row?.model || ''}`;
}
function priceSrcOf(row) { return row?.source || (row?.inherited ? 'inherited' : 'default'); }
function priceIsInherited(row) { return priceSrcOf(row) === 'inherited' || row?.inherited === true; }
function peakOrNull(v) {
  if (v === '' || v == null) return null;
  const n = Number(v);
  return Number.isFinite(n) ? n : null;
}
function peakText(v) { return v == null ? '' : v; }
function currencyLabel(c) { return c === 'CNY' ? 'CNY (¥)' : c === 'USD' ? 'USD ($)' : c; }
// peak_days: "1"=周一 … "7"=周日. Empty string means every day, i.e. the same as all seven.
function peakDayList(v) {
  const raw = String(v ?? '').trim();
  if (!raw) return [1, 2, 3, 4, 5, 6, 7];
  const nums = [...new Set(raw.split(/[^1-7]+/).filter(Boolean).map(Number))].sort((a, b) => a - b);
  return nums.length ? nums : [1, 2, 3, 4, 5, 6, 7];
}
function normPeakDays(v) { return peakDayList(v).join(','); }
const DAY_CN = ['', '一', '二', '三', '四', '五', '六', '日'];
// Compact weekday summary: every day / workdays / weekend / runs like "周一至周五" or "周一、周三、周五".
function peakDaysSummary(v) {
  const days = peakDayList(v);
  if (days.length === 7) return '每天';
  if (days.length === 5 && days.every((d, i) => d === i + 1)) return '工作日';
  if (days.length === 2 && days[0] === 6 && days[1] === 7) return '周末';
  const parts = [];
  let i = 0;
  while (i < days.length) {
    let j = i;
    while (j + 1 < days.length && days[j + 1] === days[j] + 1) j += 1;
    if (j - i + 1 >= 3) parts.push(`周${DAY_CN[days[i]]}至周${DAY_CN[days[j]]}`);
    else for (let k = i; k <= j; k += 1) parts.push(`周${DAY_CN[days[k]]}`);
    i = j + 1;
  }
  return parts.join('、');
}
// "09:00-12:00,14:00-18:00" -> "09:00–12:00、14:00–18:00"; empty -> "未设时段".
function peakPeriodsSummary(v) {
  const raw = String(v ?? '').trim();
  if (!raw) return '未设时段';
  return raw.split(/[,，;；]+/).map((x) => x.trim()).filter(Boolean).map((x) => x.replace(/\s*-\s*/, '–')).join('、');
}
function normDraftVal(k, v) {
  if (k === 'peak_enabled') return !!v;
  if (k === 'currency') return String(v || 'USD');
  if (k === 'peak_periods') return String(v ?? '').trim();
  if (k === 'peak_days') return normPeakDays(v);
  return v == null || v === '' ? '' : String(v);
}
// Base price hint in the drawer, e.g. "¥1" / "¥0.02" / "$0.3" (keeps the typed precision).
function fmtBasePrice(v, currency) {
  const n = Number(v) || 0;
  return `${currency === 'CNY' ? '¥' : '$'}${n}`;
}
// Global statutory-holiday calendar range, e.g. "2026–2027 共 62 天" (from GET /api/pricing .holidays).
function holidayRangeText(cal) {
  const years = (cal?.years || []).map((y) => Number(y && y.year)).filter((y) => y > 0).sort((a, b) => a - b);
  const total = Number(cal?.total) || 0;
  if (!years.length) return total ? `共 ${total} 天` : '暂无官方日历';
  const span = years.length === 1 ? String(years[0]) : `${years[0]}–${years[years.length - 1]}`;
  return `${span} 共 ${total} 天`;
}
function holidayAutoText(cal) {
  const h = Number(cal?.autoRefreshHours) || 24;
  return `每 ${h} 小时自动更新`;
}
function lockPeakDrawerScroll() {
  const root = document.documentElement;
  const prev = { overflow: root.style.overflow, gutter: root.style.scrollbarGutter };
  // Hide the page scrollbar and also drop the global `scrollbar-gutter: stable` reservation while
  // the drawer is open so the slide-over sits flush against the real viewport edge (no gutter gap).
  root.style.overflow = 'hidden';
  root.style.scrollbarGutter = 'auto';
  return () => { root.style.overflow = prev.overflow; root.style.scrollbarGutter = prev.gutter; };
}

/**
 * Right-side slide-over for editing one row's peak settings (periods / weekdays / peak prices),
 * plus the read-only global statutory-holiday calendar. Local state lives in PricingPanel
 * (`form`), initialised once on open, so refetches never reset unsaved edits; "取消" discards.
 */
function PeakDrawer(props) {
  let closeEl;
  onMount(() => {
    const trigger = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const unlock = lockPeakDrawerScroll();
    queueMicrotask(() => { try { closeEl?.focus?.({ preventScroll: true }); } catch { /* ignore */ } });
    const onKey = (e) => {
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); props.onClose?.(); }
    };
    window.addEventListener('keydown', onKey, true);
    onCleanup(() => {
      window.removeEventListener('keydown', onKey, true);
      unlock();
      try { trigger?.focus?.({ preventScroll: true }); } catch { /* ignore */ }
    });
  });
  const f = () => props.form || {};
  const enabled = () => !!f().peak_enabled;
  const cal = () => props.holidays || { years: [], total: 0, updatedAt: null, autoRefreshHours: 24 };
  const source = () => { const y = (cal().years || []).find((x) => x && x.source); return y ? String(y.source) : ''; };
  const sourceIsUrl = () => /^https?:\/\//i.test(source());
  const daySet = () => new Set(peakDayList(f().peak_days));
  const toggleEnabled = () => {
    const next = !enabled();
    const patch = { peak_enabled: next };
    if (next && !String(f().peak_days ?? '').trim()) patch.peak_days = ALL_DAYS;
    props.onChange?.(patch);
  };
  const toggleDay = (n) => {
    const cur = new Set(peakDayList(f().peak_days));
    if (cur.has(n)) cur.delete(n); else cur.add(n);
    // Never allow zero peak days: dropping the last selected day falls back to all seven.
    if (!cur.size) for (let i = 1; i <= 7; i += 1) cur.add(i);
    props.onChange?.({ peak_days: [...cur].sort((a, b) => a - b).join(',') });
  };
  const row = () => props.row || {};
  const rowLabel = () => (row().model === '*' ? '默认（其他未列出模型）' : (row().model || ''));
  return (
    <Portal>
      <div class="peak-drawer-root" data-testid="pricing-peak-drawer-root" onMouseDown={(e) => { if (e.target === e.currentTarget) props.onClose?.(); }}>
        <div class="peak-drawer-backdrop" aria-hidden="true" onMouseDown={() => props.onClose?.()} />
        <aside class="peak-drawer" role="dialog" aria-modal="true" aria-label="峰谷配置" data-testid="pricing-peak-drawer">
          <header class="peak-drawer-head">
            <div class="peak-drawer-title">
              <span class="peak-drawer-ico"><Icon name="Settings" size={16} /></span>
              <div>
                <div class="peak-drawer-kicker">峰谷定价</div>
                <h2>峰谷配置</h2>
                <div class="peak-drawer-sub">{EXEC_LABEL[row().executor] || row().executor} · <span class="mono">{rowLabel()}</span></div>
              </div>
            </div>
            <button type="button" class="icon-btn peak-drawer-close" aria-label="关闭峰谷配置" title="关闭（Esc）" ref={(el) => { closeEl = el; }} onClick={() => props.onClose?.()} data-testid="pricing-peak-drawer-close"><Icon name="X" size={18} /></button>
          </header>
          <div class="peak-drawer-body">
            <div class="peak-drawer-enable">
              <div class="peak-drawer-enable-main">
                <div class="peak-drawer-enable-title">启用峰谷</div>
                <div class="peak-drawer-enable-sub">关闭则全天按平时价</div>
              </div>
              <button type="button" role="switch" aria-checked={enabled()} aria-label="启用峰谷定价" class={`price-switch ${enabled() ? 'is-on' : ''}`} onClick={toggleEnabled} data-testid="pricing-peak-drawer-toggle"><span class="price-switch-dot" /></button>
            </div>
            <div class="peak-drawer-currency">当前币种 <b>{currencyLabel(props.currency || 'USD')}</b> / 1M tokens</div>
            <Show when={enabled()}>
              <section class="peak-drawer-section">
                <div class="peak-drawer-label">峰时时段 <span class="peak-drawer-label-hint">北京时间 · 逗号分隔 · 支持跨零点</span></div>
                <input class="peak-input" type="text" placeholder="09:00-12:00,14:00-18:00" value={f().peak_periods || ''} onInput={(e) => props.onChange?.({ peak_periods: e.currentTarget.value })} aria-label="峰时时段（北京时间）" data-testid="pricing-peak-periods" />
              </section>
              <section class="peak-drawer-section">
                <div class="peak-drawer-label">峰时星期 <span class="peak-drawer-label-hint">空 = 每天</span></div>
                <div class="peak-days" role="group" aria-label="峰时星期">
                  <For each={WEEKDAYS}>{(d) => (
                    <button type="button" class={`peak-day ${daySet().has(d.n) ? 'is-on' : ''}`} aria-pressed={daySet().has(d.n)} aria-label={`周${d.label}`} title={`周${d.label} · ${daySet().has(d.n) ? '峰时' : '谷时'}`} onClick={() => toggleDay(d.n)} data-testid={`pricing-peak-day-${d.n}`}>{d.label}</button>
                  )}</For>
                </div>
              </section>
              <section class="peak-drawer-section">
                <div class="peak-drawer-label">峰时单价 <span class="peak-drawer-label-hint">留空 = 同平时价</span></div>
                <div class="peak-price-list">
                  <label class="peak-price-row">
                    <span class="peak-price-name">输入·未缓存 <em>平时 {fmtBasePrice(props.base?.input_per_m, props.currency)}</em></span>
                    <input class="peak-input" type="number" step="0.001" min="0" placeholder="同平时" value={peakText(f().peak_input_per_m)} onInput={(e) => props.onChange?.({ peak_input_per_m: e.currentTarget.value })} data-testid="pricing-peak-input" />
                  </label>
                  <label class="peak-price-row">
                    <span class="peak-price-name">输入·缓存 <em>平时 {fmtBasePrice(props.base?.cache_per_m, props.currency)}</em></span>
                    <input class="peak-input" type="number" step="0.001" min="0" placeholder="同平时" value={peakText(f().peak_cache_per_m)} onInput={(e) => props.onChange?.({ peak_cache_per_m: e.currentTarget.value })} data-testid="pricing-peak-cache" />
                  </label>
                  <label class="peak-price-row">
                    <span class="peak-price-name">输出 <em>平时 {fmtBasePrice(props.base?.output_per_m, props.currency)}</em></span>
                    <input class="peak-input" type="number" step="0.001" min="0" placeholder="同平时" value={peakText(f().peak_output_per_m)} onInput={(e) => props.onChange?.({ peak_output_per_m: e.currentTarget.value })} data-testid="pricing-peak-output" />
                  </label>
                </div>
              </section>
              <section class="peak-drawer-section peak-holiday-section">
                <div class="peak-drawer-label">法定节假日 <span class="peak-drawer-label-hint">官方日历 · 只读</span></div>
                <div class="peak-holiday-card">
                  <div class="peak-holiday-main"><Icon name="Clock3" size={13} /> <b data-testid="pricing-holiday-summary">法定节假日按谷时：{holidayRangeText(cal())}</b></div>
                  <div class="peak-holiday-meta">
                    <span>来源：{sourceIsUrl() ? <a href={source()} target="_blank" rel="noopener noreferrer">国务院办公厅（gov.cn）</a> : '国务院办公厅（gov.cn）'}</span>
                    <span>更新于 {cal().updatedAt ? fmtDateTime(cal().updatedAt) : '—'}</span>
                    <span>{holidayAutoText(cal())}</span>
                  </div>
                  <div class="peak-holiday-actions">
                    <button type="button" class="btn btn-ghost btn-sm peak-holiday-refresh-btn" onClick={props.onRefreshHolidays} disabled={!!props.holidayBusy} data-testid="pricing-holiday-refresh"><Show when={props.holidayBusy} fallback={<Icon name="RefreshCw" size={12} />}><Icon name="LoaderCircle" size={12} class="spin" /></Show> 立即刷新</button>
                    <Show when={props.holidayMsg}><span class="peak-holiday-msg" role="status" aria-live="polite" data-testid="pricing-holiday-msg">{props.holidayMsg}</span></Show>
                  </div>
                </div>
              </section>
            </Show>
          </div>
          <Show when={props.error}><div class="peak-drawer-error" role="alert" data-testid="pricing-peak-error"><Icon name="TriangleAlert" size={13} /><span>{props.error}</span></div></Show>
          <footer class="peak-drawer-foot">
            <button type="button" class="btn btn-ghost btn-sm" onClick={() => props.onClose?.()} disabled={!!props.saving} data-testid="pricing-peak-cancel">取消</button>
            <button type="button" class="btn btn-primary btn-sm" onClick={props.onSave} disabled={!!props.saving} data-testid="pricing-peak-save"><Show when={props.saving} fallback={<Icon name="Check" size={13} />}><Icon name="LoaderCircle" size={13} class="spin" /></Show> 保存峰谷配置</button>
          </footer>
        </aside>
      </div>
    </Portal>
  );
}


// Model pricing editor v2: per-row currency (USD/CNY), off-peak + peak prices (Beijing time),
// no separate thought price (thought tokens are billed at the output price), add/delete rows.
// Collapsed by default: the heading row stays visible, everything editable lives inside <details>.
function PricingPanel(props) {
  const api = useApi('/api/pricing');
  const [draft, setDraft] = createSignal({});
  const [busy, setBusy] = createSignal('');
  const [msg, setMsg] = createSignal('');
  const [addOpen, setAddOpen] = createSignal(false);
  const [addExec, setAddExec] = createSignal('');
  const [addModel, setAddModel] = createSignal('');
  // Global holiday calendar (GET /api/pricing .holidays; refreshed via POST /api/holidays/refresh).
  const [holidayCal, setHolidayCal] = createSignal(null);
  const [holidayBusy, setHolidayBusy] = createSignal(false);
  const [holidayMsg, setHolidayMsg] = createSignal('');
  // Right-side peak-config drawer: the open row's key + a local copy of its peak fields. The form
  // is initialised once on open, so background refetches never clobber unsaved edits; 取消 drops it.
  const [peakRowKey, setPeakRowKey] = createSignal(null);
  const [peakForm, setPeakForm] = createSignal(null);
  const [peakError, setPeakError] = createSignal('');
  const [peakSaving, setPeakSaving] = createSignal(false);
  const items = () => api.data()?.items || [];
  const observed = () => (Array.isArray(api.data()?.observed) ? api.data().observed : []);
  // Keep in-progress edits across refetches (auto query / recalc / manual refresh): only drop
  // drafts whose row no longer exists. The draft is cleared explicitly after a successful save.
  createEffect(() => {
    const list = api.data()?.items;
    if (!Array.isArray(list)) return;
    const keys = new Set(list.map(priceRowKey));
    setDraft((p) => {
      const entries = Object.entries(p);
      const kept = entries.filter(([k]) => keys.has(k));
      return kept.length === entries.length ? p : Object.fromEntries(kept);
    });
  });
  // The global holiday calendar comes with GET /api/pricing; keep a local copy so a manual
  // refresh can update it immediately without waiting for the next pricing refetch.
  createEffect(() => { const h = api.data()?.holidays; if (h) setHolidayCal(h); });
  // If the row being edited disappears after a refetch, close the drawer.
  createEffect(() => {
    const k = peakRowKey();
    if (!k) return;
    const list = api.data()?.items;
    if (Array.isArray(list) && !list.some((r) => priceRowKey(r) === k)) closePeakDrawer();
  });

  const val = (row, k) => { const d = draft()[priceRowKey(row)]; return d && d[k] !== undefined ? d[k] : row[k]; };
  const setVal = (row, k, v) => setDraft((p) => { const key = priceRowKey(row); return { ...p, [key]: { ...(p[key] || {}), [k]: v } }; });
  const rowDirty = (row) => {
    const d = draft()[priceRowKey(row)];
    if (!d) return false;
    return Object.keys(d).some((k) => normDraftVal(k, d[k]) !== normDraftVal(k, row[k]));
  };
  const dirtyRows = () => items().filter(rowDirty);
  const dirty = () => dirtyRows().length > 0;
  const star = (row) => row.model === '*';
  const inherited = priceIsInherited;
  const srcOf = priceSrcOf;
  const modelLabel = (row) => (row.model === '*' ? '默认（其他未列出模型）' : row.model);
  const modelTitle = (row) => {
    if (star(row)) return '默认（其他未列出模型）：该执行器未单列模型的统一默认价';
    if (inherited(row)) return `继承默认：${row.model} 未单独配置，沿用该执行器 * 默认行；修改并保存后成为手工行`;
    return row.model;
  };
  const peakOn = (row) => !!val(row, 'peak_enabled');
  // Short summary used as the narrow peak cell's title (no holiday text any more — holidays are global).
  const peakSummary = (row) => [peakDaysSummary(val(row, 'peak_days')), peakPeriodsSummary(val(row, 'peak_periods'))].join(' ');
  // Title for the narrow peak switch cell, e.g. "峰谷定价（北京时间）：已启用 · 工作日 09:00–12:00、14:00–18:00".
  const peakTitle = (row) => (peakOn(row)
    ? `峰谷定价（北京时间）：已启用 · ${peakSummary(row)}`
    : '峰谷定价（北京时间）：未启用，全天按平时价');
  const holidays = () => holidayCal() || api.data()?.holidays || { years: [], total: 0, updatedAt: null, autoRefreshHours: 24 };
  const peakRow = () => { const k = peakRowKey(); return k ? items().find((r) => priceRowKey(r) === k) || null : null; };
  const peakBase = () => {
    const row = peakRow();
    if (!row) return {};
    return { input_per_m: val(row, 'input_per_m'), cache_per_m: val(row, 'cache_per_m'), output_per_m: val(row, 'output_per_m') };
  };
  const peakCurrency = () => { const row = peakRow(); return row ? String(val(row, 'currency') || 'USD') : 'USD'; };
  const updatePeakForm = (patch) => setPeakForm((p) => ({ ...(p || {}), ...patch }));
  function openPeakDrawer(row) {
    if (!row) return;
    setPeakRowKey(priceRowKey(row));
    setPeakForm({
      peak_enabled: !!val(row, 'peak_enabled'),
      peak_periods: String(val(row, 'peak_periods') ?? ''),
      peak_days: String(val(row, 'peak_days') ?? ''),
      peak_input_per_m: peakText(val(row, 'peak_input_per_m')),
      peak_cache_per_m: peakText(val(row, 'peak_cache_per_m')),
      peak_output_per_m: peakText(val(row, 'peak_output_per_m')),
    });
    setPeakError('');
    setHolidayMsg('');
  }
  function closePeakDrawer() {
    setPeakRowKey(null);
    setPeakForm(null);
    setPeakError('');
    setHolidayMsg('');
  }
  function togglePeak(row) {
    const next = !peakOn(row);
    setVal(row, 'peak_enabled', next);
    if (next) {
      // Turning peak on with no weekday configured means "every day" -> store the explicit full list.
      if (!String(val(row, 'peak_days') ?? '').trim()) setVal(row, 'peak_days', ALL_DAYS);
      // No periods yet -> open the drawer so the user can configure them; otherwise just flip the draft.
      if (!String(val(row, 'peak_periods') ?? '').trim()) openPeakDrawer(row);
    }
  }
  async function savePeakDrawer() {
    const row = peakRow();
    const f = peakForm();
    if (!row || !f || peakSaving()) return;
    if (f.peak_enabled && !String(f.peak_periods ?? '').trim()) {
      setPeakError('启用峰谷定价时请填写峰时时段（HH:MM-HH:MM）');
      return;
    }
    setPeakSaving(true); setPeakError('');
    try {
      await postJson('/api/pricing', {
        executor: row.executor,
        model: row.model,
        currency: String(val(row, 'currency') || 'USD'),
        input_per_m: Number(val(row, 'input_per_m')) || 0,
        cache_per_m: Number(val(row, 'cache_per_m')) || 0,
        output_per_m: Number(val(row, 'output_per_m')) || 0,
        peak_enabled: !!f.peak_enabled,
        peak_days: String(f.peak_days ?? '').trim(),
        peak_periods: String(f.peak_periods ?? '').trim(),
        peak_input_per_m: peakOrNull(f.peak_input_per_m),
        peak_cache_per_m: peakOrNull(f.peak_cache_per_m),
        peak_output_per_m: peakOrNull(f.peak_output_per_m),
      });
      const key = priceRowKey(row);
      setDraft((p) => { if (!(key in p)) return p; const n = { ...p }; delete n[key]; return n; });
      const name = `${EXEC_LABEL[row.executor] || row.executor} · ${modelLabel(row)}`;
      setMsg(`已保存 ${name} 的峰谷配置`);
      closePeakDrawer();
      api.refetch(); props.onChanged?.();
    } catch (e) { setPeakError(e?.message || '保存峰谷配置失败'); }
    finally { setPeakSaving(false); }
  }
  async function refreshHolidays() {
    if (holidayBusy()) return;
    setHolidayBusy(true); setHolidayMsg('');
    try {
      const r = await postJson('/api/holidays/refresh', {});
      if (r?.calendar) setHolidayCal(r.calendar);
      const errs = Array.isArray(r?.errors) ? r.errors : [];
      const failed = Number(r?.failed) || 0;
      const total = r?.calendar?.total ?? holidays().total ?? 0;
      if (errs.length || failed) setHolidayMsg(`刷新未完全成功：${errs[0] || `${failed} 个年份失败`}`);
      else setHolidayMsg(`已刷新 ${r?.updated ?? 0} 个年份 · 共 ${total} 天`);
    } catch (e) { setHolidayMsg(e?.message ? `节假日刷新失败：${e.message}` : '节假日刷新失败'); }
    finally { setHolidayBusy(false); }
  }
  const currencyOptions = (row) => {
    const base = Array.isArray(api.data()?.currencies) && api.data().currencies.length ? [...api.data().currencies] : ['USD', 'CNY'];
    for (const c of ['USD', 'CNY']) if (!base.includes(c)) base.push(c);
    if (row?.currency && !base.includes(row.currency)) base.push(row.currency);
    return base;
  };
  const execIds = () => {
    const ids = Object.keys(EXEC_LABEL);
    for (const r of [...items(), ...observed()]) {
      if (r && r.executor && !ids.includes(r.executor)) ids.push(r.executor);
    }
    return ids;
  };
  const addCandidates = () => observed().filter((o) => o && o.model && (!addExec() || o.executor === addExec()));
  const toggleAdd = () => {
    const next = !addOpen();
    setAddOpen(next);
    if (next && !addExec()) setAddExec(execIds()[0] || 'dsh-acp');
  };

  const payloadFor = (row) => ({
    executor: row.executor,
    model: row.model,
    currency: String(val(row, 'currency') || 'USD'),
    input_per_m: Number(val(row, 'input_per_m')) || 0,
    cache_per_m: Number(val(row, 'cache_per_m')) || 0,
    output_per_m: Number(val(row, 'output_per_m')) || 0,
    peak_enabled: !!val(row, 'peak_enabled'),
    peak_days: String(val(row, 'peak_days') ?? '').trim(),
    peak_periods: String(val(row, 'peak_periods') ?? '').trim(),
    peak_input_per_m: peakOrNull(val(row, 'peak_input_per_m')),
    peak_cache_per_m: peakOrNull(val(row, 'peak_cache_per_m')),
    peak_output_per_m: peakOrNull(val(row, 'peak_output_per_m')),
  });

  async function saveAll() {
    if (busy()) return;
    const rows = dirtyRows();
    if (!rows.length) { setMsg('没有需要保存的修改'); return; }
    // Fast local feedback for the most common mistake; the server re-validates (400).
    const missingPeriod = rows.find((row) => peakOn(row) && !String(val(row, 'peak_periods') ?? '').trim());
    if (missingPeriod) {
      setMsg(`启用峰谷定价时请填写峰时时段（HH:MM-HH:MM）：${EXEC_LABEL[missingPeriod.executor] || missingPeriod.executor} · ${modelLabel(missingPeriod)}`);
      return;
    }
    setBusy('save'); setMsg('');
    try {
      let n = 0;
      for (const row of rows) {
        await postJson('/api/pricing', payloadFor(row));
        n += 1;
      }
      setDraft({});
      setMsg(`已保存 ${n} 条单价`);
      api.refetch(); props.onChanged?.();
    } catch (e) { setMsg(e?.message || '保存失败'); }
    finally { setBusy(''); }
  }
  async function autoQuery() {
    if (busy()) return; setBusy('refresh'); setMsg('');
    try {
      const r = await postJson('/api/pricing/refresh', {});
      let m = `已获取 ${r.updated || 0} 条模型单价`;
      if (Number(r.removed) > 0) m += ` · 移除 ${r.removed} 条失效模型`;
      if (Number(r.skippedManual) > 0) m += ` · 跳过 ${r.skippedManual} 条手工配置`;
      const errCount = Array.isArray(r.errors) ? r.errors.length : Number(r.errors) || 0;
      if (errCount > 0) m += ` · ${errCount} 条查询失败`;
      setMsg(m);
      api.refetch();
    } catch (e) { setMsg(e?.message || '自动查询失败'); }
    finally { setBusy(''); }
  }
  async function recalc() {
    if (busy()) return; setBusy('recalc'); setMsg('');
    try {
      const r = await postJson('/api/pricing/recalculate', {});
      setMsg(`已重算 ${r.updated || 0} 条运行 · 合计 ${fmtCost(r.totalCostUsd, r.totalCostCny)}`);
      api.refetch(); props.onChanged?.();
    } catch (e) { setMsg(e?.message || '重算失败'); }
    finally { setBusy(''); }
  }
  async function removeRow(row) {
    if (busy()) return;
    const name = `${EXEC_LABEL[row.executor] || row.executor} · ${modelLabel(row)}`;
    if (!window.confirm(`删除 ${name} 的模型单价？\n该模型如仍有用量，删除后会回退显示「继承默认」行。`)) return;
    setBusy('delete'); setMsg('');
    try {
      const r = await postJson('/api/pricing/delete', { executor: row.executor, model: row.model });
      const deleted = r?.deleted;
      setMsg(deleted === false || deleted === 0 ? `未找到 ${name} 的可删除单价行` : `已删除 ${name} 的单价`);
      setDraft((p) => { const k = priceRowKey(row); if (!(k in p)) return p; const next = { ...p }; delete next[k]; return next; });
      api.refetch(); props.onChanged?.();
    } catch (e) { setMsg(e?.message || '删除失败'); }
    finally { setBusy(''); }
  }
  async function addPriceRow() {
    if (busy()) return;
    const ex = addExec();
    const model = addModel().trim();
    if (!ex) { setMsg('请选择执行器'); return; }
    if (!model) { setMsg('请填写模型名'); return; }
    if (model === '*') { setMsg('模型名不能为 *；* 是该执行器的默认行'); return; }
    const existing = items().find((r) => r.executor === ex && r.model === model);
    if (existing && !inherited(existing)) { setMsg('该执行器下已存在同名模型的单价行'); return; }
    setBusy('add'); setMsg('');
    try {
      const base = items().find((r) => r.executor === ex && r.model === '*') || DEFAULT_MODEL_PRICE;
      await postJson('/api/pricing', {
        executor: ex,
        model,
        currency: String(base.currency || 'USD'),
        input_per_m: Number(base.input_per_m) || 0,
        cache_per_m: Number(base.cache_per_m) || 0,
        output_per_m: Number(base.output_per_m) || 0,
        peak_enabled: !!base.peak_enabled,
        peak_days: String(base.peak_days ?? ''),
        peak_periods: String(base.peak_periods ?? ''),
        peak_input_per_m: peakOrNull(base.peak_input_per_m),
        peak_cache_per_m: peakOrNull(base.peak_cache_per_m),
        peak_output_per_m: peakOrNull(base.peak_output_per_m),
      });
      setAddModel('');
      setMsg(`已添加 ${EXEC_LABEL[ex] || ex} · ${model} 的模型单价`);
      api.refetch(); props.onChanged?.();
    } catch (e) { setMsg(e?.message || '添加失败'); }
    finally { setBusy(''); }
  }

  // One price column: every row uses the same 平时 tag + fixed-width input; peak rows add a
  // second 峰时 line below, so all inputs keep the same width and column alignment.
  const priceCell = (row, baseKey, peakKey, label, baseTid, peakTid) => (
    <td data-label={label} class="pricing-price">
      <div class="price-lines">
        <div class="price-line">
          <span class="price-tag">平时</span>
          <input class="price-input" type="number" step="0.001" min="0" placeholder="0" value={val(row, baseKey) ?? ''} onInput={(e) => setVal(row, baseKey, e.currentTarget.value)} title="平时（谷时）单价" aria-label={`${modelLabel(row)} 平时${label}单价`} data-testid={baseTid} />
        </div>
        <Show when={peakOn(row)}>
          <div class="price-line">
            <span class="price-tag">峰时</span>
            <input class="price-input is-peak" type="number" step="0.001" min="0" placeholder="同平时" value={peakText(val(row, peakKey))} onInput={(e) => setVal(row, peakKey, e.currentTarget.value)} title="峰时（北京时间）单价；留空 = 沿用平时价" aria-label={`${modelLabel(row)} 峰时${label}单价（留空同平时）`} data-testid={peakTid} />
          </div>
        </Show>
      </div>
    </td>
  );

  return (
    <Panel class="usage-task-panel pricing-panel pricing-v2">
      <details class="pricing-details">
        <summary class="pricing-summary">
          <h2>模型单价与成本</h2>
          <Show when={items().length > 0}><span class="pricing-sum-hint">{items().length} 条</span></Show>
          <span class="pricing-toggle" aria-hidden="true">
            <span class="pricing-toggle-open">展开</span>
            <span class="pricing-toggle-close">收起</span>
            <Icon name="ChevronDown" size={15} />
          </span>
        </summary>
        <div class="pricing-body">
          <div class="pricing-actions">
            <button type="button" class="btn btn-ghost btn-sm" onClick={autoQuery} disabled={!!busy() || !api.data()} data-testid="pricing-refresh"><Show when={busy() === 'refresh'} fallback={<Icon name="RefreshCw" size={13} />}><Icon name="LoaderCircle" size={13} class="spin" /></Show> 自动查询模型单价</button>
            <button type="button" class="btn btn-ghost btn-sm" onClick={recalc} disabled={!!busy() || !api.data()} data-testid="pricing-recalc"><Show when={busy() === 'recalc'} fallback={<Icon name="Gauge" size={13} />}><Icon name="LoaderCircle" size={13} class="spin" /></Show> 按单价重算历史成本</button>
            <button type="button" class="btn btn-primary btn-sm" onClick={saveAll} disabled={!!busy() || !dirty() || !api.data()} data-testid="pricing-save"><Show when={busy() === 'save'} fallback={<Icon name="Check" size={13} />}><Icon name="LoaderCircle" size={13} class="spin" /></Show> 保存单价修改</button>
            <button type="button" class="btn btn-ghost btn-sm" onClick={toggleAdd} disabled={!api.data()} aria-expanded={addOpen()} title="按该执行器默认行新增一条模型单价" data-testid="pricing-add-toggle"><Show when={addOpen()} fallback={<Icon name="Plus" size={13} />}><Icon name="X" size={13} /></Show> {addOpen() ? '收起添加表单' : '添加模型单价'}</button>
            <Show when={msg()}><span class="pricing-msg" role="status" aria-live="polite" data-testid="pricing-msg">{msg()}</span></Show>
          </div>

          <Show when={addOpen()}>
            <div class="pricing-addform" role="group" aria-label="添加模型单价">
              <label class="pricing-add-field">
                <span>执行器</span>
                <select class="price-select" value={addExec()} onChange={(e) => setAddExec(e.currentTarget.value)} data-testid="pricing-add-exec">
                  <For each={execIds()}>{(id) => <option value={id} selected={addExec() === id}>{EXEC_LABEL[id] || id}</option>}</For>
                </select>
              </label>
              <label class="pricing-add-field pricing-add-model">
                <span>模型</span>
                <input type="text" list="pricing-observed-models" placeholder="模型 ID，如 deepseek/deepseek-flash" value={addModel()} onInput={(e) => setAddModel(e.currentTarget.value)} autocomplete="off" data-testid="pricing-add-model" />
                <datalist id="pricing-observed-models">
                  <For each={addCandidates()}>{(o) => <option value={o.model} label={`${fmtInt(o.runs || 0)} 次运行 · ${fmtTokens(o.totalTokens || 0)} tokens`} />}</For>
                </datalist>
              </label>
              <div class="pricing-add-btns">
                <button type="button" class="btn btn-primary btn-sm" onClick={addPriceRow} disabled={!!busy() || !addModel().trim()} data-testid="pricing-add-submit">
                  <Show when={busy() === 'add'} fallback={<Icon name="Plus" size={13} />}><Icon name="LoaderCircle" size={13} class="spin" /></Show> 添加
                </button>
                <button type="button" class="btn btn-ghost btn-sm" onClick={() => setAddOpen(false)} disabled={!!busy()}>取消</button>
              </div>
            </div>
          </Show>

          <Show when={api.data()} fallback={
            api.error()
              ? <div class="pricing-state is-error" role="alert"><Icon name="AlertTriangle" size={14} /><span>模型单价加载失败：{api.error()}</span><button type="button" class="btn btn-ghost btn-sm" onClick={() => api.refetch()}>重试</button></div>
              : <div class="pricing-state is-loading" role="status" aria-live="polite"><Spinner /><span>加载模型单价…</span></div>
          }>
          <div class="usage-table-wrap">
            <table class="usage-table pricing-table">
              <colgroup>
                <col class="pricing-col-model" />
                <col class="pricing-col-currency" />
                <col class="pricing-col-price" />
                <col class="pricing-col-price" />
                <col class="pricing-col-price" />
                <col class="pricing-col-source" />
                <col class="pricing-col-peak" />
                <col class="pricing-col-action" />
              </colgroup>
              <thead>
                <tr>
                  <th class="pricing-th is-left" title="模型名（执行器与来源见名称下方副行）">模型</th>
                  <th class="pricing-th is-center" title="计价币种（USD / CNY）">币种</th>
                  <th class="pricing-th is-center" title="输入（未缓存）单价，每 1M tokens">输入·未缓存</th>
                  <th class="pricing-th is-center" title="输入（缓存）单价，每 1M tokens">输入·缓存</th>
                  <th class="pricing-th is-center" title="输出单价（含思考 tokens），每 1M tokens">输出</th>
                  <th class="pricing-th is-center" title="默认识别：默认估算 / 自动查询 / 手工配置 / 继承默认">来源</th>
                  <th class="pricing-th is-center" title="峰时 = 工作日 09:00–12:00、14:00–18:00；周末与法定节假日按谷时；点操作列 ⚙ 配置">峰谷定价</th>
                  <th class="pricing-th is-center" title="峰谷配置 ⚙ / 删除">操作</th>
                </tr>
              </thead>
              <tbody>
                <For each={items()}>
                  {(row) => (
                    <tr class={`pricing-row ${inherited(row) ? 'is-inherited' : ''} ${star(row) ? 'is-default-row' : ''}`.trim()} data-testid="pricing-row" data-executor={row.executor} data-model={row.model} data-source={srcOf(row)} data-peak-enabled={peakOn(row) ? '1' : '0'}>
                      <td data-label="模型" class="pricing-model" title={modelTitle(row)}>
                        <span class="pricing-model-name mono">{modelLabel(row)}</span>
                        <span class="pricing-model-sub">{EXEC_LABEL[row.executor] || row.executor}<Show when={inherited(row)}> · 沿用 * 默认行</Show></span>
                      </td>
                      <td data-label="币种" class="pricing-center">
                        <select class="price-select" value={String(val(row, 'currency') || 'USD')} onChange={(e) => setVal(row, 'currency', e.currentTarget.value)} aria-label={`${modelLabel(row)} 币种`} data-testid="pricing-currency">
                          <For each={currencyOptions(row)}>{(c) => <option value={c} selected={String(val(row, 'currency') || 'USD') === c}>{currencyLabel(c)}</option>}</For>
                        </select>
                      </td>
                      {priceCell(row, 'input_per_m', 'peak_input_per_m', '输入·未缓存', 'pricing-input', 'pricing-inline-peak-input')}
                      {priceCell(row, 'cache_per_m', 'peak_cache_per_m', '输入·缓存', 'pricing-cache', 'pricing-inline-peak-cache')}
                      {priceCell(row, 'output_per_m', 'peak_output_per_m', '输出', 'pricing-output', 'pricing-inline-peak-output')}
                      <td data-label="来源" class="pricing-center"><span class={`pricing-src is-${srcOf(row)}`} title={PRICING_SRC_TITLE[srcOf(row)] || ''} data-testid="pricing-source">{PRICING_SRC_LABEL[srcOf(row)] || srcOf(row)}</span></td>
                      <td data-label="峰谷定价" class="pricing-center pricing-peak-cell">
                        <div class={`peak-box ${peakOn(row) ? 'is-on' : ''}`} title={peakTitle(row)}>
                          <button type="button" role="switch" aria-checked={peakOn(row)} aria-label={`${modelLabel(row)} 启用峰谷定价`} class={`price-switch ${peakOn(row) ? 'is-on' : ''}`} onClick={() => togglePeak(row)} title="打开后按北京时间配置峰时时段、星期与峰时价；关闭时全天按平时价" data-testid="pricing-peak-toggle"><span class="price-switch-dot" /></button>
                        </div>
                      </td>
                      <td data-label="操作" class="pricing-center pricing-actions-cell">
                        <div class="pricing-row-actions">
                          <button type="button" class={`icon-btn peak-gear ${peakOn(row) ? 'is-on' : ''}`} onClick={() => openPeakDrawer(row)} aria-label="峰谷配置" aria-haspopup="dialog" title="峰谷配置" data-testid="pricing-peak-config"><Icon name="Settings" size={14} /></button>
                          <Show when={!star(row) && !inherited(row)} fallback={<span class="pricing-action-ghost" aria-hidden="true" title={star(row) ? '* 默认行不可删除，可直接编辑' : '继承行未落库，无需删除'} />}>
                            <button type="button" class="icon-btn pricing-del" onClick={() => removeRow(row)} disabled={!!busy()} title="删除该模型单价" aria-label={`删除 ${modelLabel(row)} 单价`} data-testid="pricing-delete"><Icon name="Trash2" size={14} /></button>
                          </Show>
                        </div>
                      </td>
                    </tr>
                  )}
                </For>
                <Show when={items().length === 0}>
                  <tr class="pricing-empty-row"><td colspan="8"><div class="usage-empty"><Icon name="Gauge" size={13} /> 暂无模型单价配置，可点「自动查询模型单价」或「添加模型单价」。</div></td></tr>
                </Show>
              </tbody>
            </table>
          </div>
          <div class="usage-chart-foot pricing-foot" data-testid="pricing-foot">每 1M tokens 计价 · 思考按输出计费 · <span data-testid="pricing-holiday-legend">法定节假日按官方日历（{holidayRangeText(holidays())}，自动更新）</span> · 改价后点「按单价重算历史成本」</div>
          </Show>
        </div>
      </details>
      <Show when={peakRow() && peakForm()}>
        <PeakDrawer
          row={peakRow()}
          form={peakForm()}
          base={peakBase()}
          currency={peakCurrency()}
          holidays={holidays()}
          holidayBusy={holidayBusy()}
          holidayMsg={holidayMsg()}
          error={peakError()}
          saving={peakSaving()}
          onChange={updatePeakForm}
          onClose={closePeakDrawer}
          onSave={savePeakDrawer}
          onRefreshHolidays={refreshHolidays}
        />
      </Show>
    </Panel>
  );
}

export function UsageView(props) {
  const [range, setRange] = createSignal('7d');
  const [fromDate, setFromDate] = createSignal('');
  const [toDate, setToDate] = createSignal('');
  const [role, setRole] = createSignal('');
  const [executor, setExecutor] = createSignal('');
  const [model, setModel] = createSignal('');
  const [requester, setRequester] = createSignal('');
  const [task, setTask] = createSignal('');

  const bounds = () => {
    const now = Date.now();
    switch (range()) {
      case 'today': return { from: startOfDay(now), to: endOfDay(now) };
      case '7d': return { from: startOfDay(now - 6 * DAY), to: endOfDay(now) };
      case '30d': return { from: startOfDay(now - 29 * DAY), to: endOfDay(now) };
      case 'custom': {
        const f = fromDate() ? startOfDay(new Date(fromDate()).getTime()) : null;
        const t = toDate() ? endOfDay(new Date(toDate()).getTime()) : null;
        return { from: f, to: t };
      }
      default: return { from: null, to: null };
    }
  };
  const query = () => {
    const p = new URLSearchParams();
    const b = bounds();
    if (b.from) p.set('from', String(b.from));
    if (b.to) p.set('to', String(b.to));
    if (role()) p.set('role', role());
    if (executor()) p.set('executor', executor());
    if (model()) p.set('model', model());
    if (requester()) p.set('requester', requester());
    if (task()) p.set('task', task());
    const s = p.toString();
    return s ? `?${s}` : '';
  };
  const api = useApi(() => `/api/usage${query()}`, () => props.groupEpoch ?? 0);
  const d = () => api.data() || {};
  const t = () => d().totals || {};
  const opts = () => d().options || {};
  const byRole = () => {
    const map = new Map((d().byRole || []).map((r) => [r.role, r]));
    const rows = ['builder', 'reviewer', 'tester'].map((r) => ({ role: r, ...(map.get(r) || {}) }));
    for (const r of d().byRole || []) if (!['builder', 'reviewer', 'tester'].includes(r.role)) rows.push(r);
    return rows;
  };
  const byExecutor = () => (d().byExecutor || []).map((r) => ({ ...r, label: EXEC_LABEL[r.executor] || r.executor }));
  const byModel = () => d().byModel || [];
  const byRequester = () => d().byRequester || [];
  const byTask = () => d().byTask || [];
  // 按任务明细首屏只铺一页（10 条）；统计数字 / 图表仍用完整 byTask。
  const [taskPage, setTaskPage] = createSignal(1);
  const shownByTask = () => byTask().slice(0, taskPage() * BY_TASK_PAGE);
  const remainingByTask = () => Math.max(0, byTask().length - shownByTask().length);
  // 任一时间 / 维度筛选变化，或接口数据（含 byTask）刷新后回到第一页；加载更多只改 taskPage。
  createEffect(() => {
    range(); fromDate(); toDate(); role(); executor(); model(); requester(); task();
    api.data();
    setTaskPage(1);
  });
  const byDay = () => d().byDay || [];
  const maxDay = () => Math.max(1, ...byDay().map((x) => Number(x.totalTokens) || 0));
  const cacheRate = () => { const c = Number(t().cachedTokens) || 0, i = Number(t().inputTokens) || 0; return i + c > 0 ? (c / (i + c) * 100) : 0; };
  const hasRuns = () => (Number(t().runs) || 0) > 0;
  const reset = () => { setRange('7d'); setFromDate(''); setToDate(''); setRole(''); setExecutor(''); setModel(''); setRequester(''); setTask(''); };
  const activeFilters = () => [role(), executor(), model(), requester(), task()].filter(Boolean).length;
  const dualCost = () => Number(t().costUsd) > 0 && Number(t().costCny) > 0;
  const rangeLabel = () => {
    switch (range()) {
      case 'today': return '今天';
      case '7d': return '近 7 天';
      case '30d': return '近 30 天';
      case 'all': return '全部时间';
      case 'custom': {
        const f = fromDate(), to = toDate();
        if (f && to) return `${f} → ${to}`;
        if (f) return `${f} 起`;
        if (to) return `截至 ${to}`;
        return '自定义范围';
      }
      default: return '';
    }
  };

  return (
    <div class="view usage-view">
      <PageHead title="用量" desc="当前工作空间的 Token 与成本分布。" />

      <Panel class="usage-filter-panel">
        <div class="usage-filters">
          <label class="uf-field">
            <span>时间范围</span>
            <SelectMenu value={range()} onChange={setRange} options={[{ value: 'today', label: '今天' }, { value: '7d', label: '近 7 天' }, { value: '30d', label: '近 30 天' }, { value: 'all', label: '全部时间' }, { value: 'custom', label: '自定义…' }]} ariaLabel="时间范围" />
          </label>
          <Show when={range() === 'custom'}>
            <label class="uf-field uf-date"><span>开始日期</span><input type="date" value={fromDate()} onInput={(e) => setFromDate(e.currentTarget.value)} /></label>
            <label class="uf-field uf-date"><span>结束日期</span><input type="date" value={toDate()} onInput={(e) => setToDate(e.currentTarget.value)} /></label>
          </Show>
          <label class="uf-field">
            <span>Agent 角色</span>
            <SelectMenu value={role()} onChange={setRole} options={[{ value: '', label: '全部 Agent' }, { value: 'builder', label: 'Builder' }, { value: 'reviewer', label: 'Reviewer' }, { value: 'tester', label: 'Tester' }]} ariaLabel="Agent 角色" />
          </label>
          <label class="uf-field">
            <span>执行器</span>
            <SelectMenu value={executor()} onChange={setExecutor} options={[{ value: '', label: '全部执行器' }, ...(opts().executors || [{ id: 'dsh-acp', label: 'DSH ACP' }, { id: 'opencode-acp', label: 'opencode ACP' }, { id: 'pi-rpc', label: 'pi RPC' }, { id: 'codex-cli', label: 'Codex CLI' }]).map((x) => ({ value: x.id, label: x.label }))]} ariaLabel="执行器" />
          </label>
          <label class="uf-field uf-model">
            <span>模型</span>
            <SelectMenu value={model()} onChange={setModel} options={[{ value: '', label: '全部模型' }, ...(opts().models || []).map((x) => ({ value: x.id, label: x.label }))]} ariaLabel="模型" />
          </label>
          <label class="uf-field">
            <span>任务创建人</span>
            <SelectMenu value={requester()} onChange={setRequester} options={[{ value: '', label: '全部创建人' }, ...(opts().requesters || []).map((x) => ({ value: x.id, label: x.name }))]} ariaLabel="任务创建人" />
          </label>
          <label class="uf-field uf-wide">
            <span>任务</span>
            <SelectMenu value={task()} onChange={setTask} options={[{ value: '', label: '全部任务' }, ...(opts().tasks || []).map((x) => ({ value: x.code, label: `${x.code} · ${x.title}` }))]} ariaLabel="任务" />
          </label>
          <div class="uf-actions">
            <button type="button" class="btn btn-ghost btn-sm" onClick={() => api.refetch()} title="重新加载当前筛选的统计"><Icon name="RefreshCw" size={13} /> 刷新</button>
            <Show when={activeFilters() > 0 || range() !== '7d'}>
              <button type="button" class="btn btn-ghost btn-sm" onClick={reset}><Icon name="X" size={13} /> 重置筛选</button>
            </Show>
          </div>
        </div>
        <div class="uf-foot">
          <Show when={api.data()} fallback={<span class="uf-meta">加载中…</span>}>
            <span class="uf-meta">
              <span class="uf-meta-range">{rangeLabel()}</span>
              <span class="uf-meta-dot">·</span>
              <span><b>{fmtInt(t().tasks || 0)}</b> 个任务</span>
              <span class="uf-meta-dot">·</span>
              <span><b>{fmtInt(t().runs || 0)}</b> 次运行</span>
            </span>
          </Show>
        </div>
      </Panel>

      <Show when={api.loading() && !api.data()} fallback={
        <Show when={api.error()} fallback={
          <Show when={hasRuns()} fallback={
            <Panel><EmptyState icon={<Icon name="Gauge" size={20} />} title="当前筛选范围内没有运行记录">调整时间范围或清空筛选后再看。</EmptyState></Panel>
          }>
            <>
            <div class="usage-total-grid">
              <div class="usage-total-card is-hero">
                <span class="utc-ico"><Icon name="Zap" size={15} /></span>
                <em>总 Token 消耗</em>
                <b title={fmtInt(t().totalTokens)}>{fmtTokens(t().totalTokens)}</b>
                <span class="utc-sub">{fmtInt(t().totalTokens)} tokens · {fmtInt(t().runs)} 次运行</span>
              </div>
              <div class="usage-total-card"><span class="utc-ico is-blue"><Icon name="ArrowDownToLine" size={14} /></span><em>输入 tokens</em><b title={fmtInt(t().inputTokens)}>{fmtTokens(t().inputTokens)}</b><span class="utc-sub">占总量 {pct(t().inputTokens, t().totalTokens).toFixed(1)}%</span></div>
              <div class="usage-total-card"><span class="utc-ico is-green"><Icon name="ArrowUpFromLine" size={14} /></span><em>输出 tokens</em><b title={fmtInt(t().outputTokens)}>{fmtTokens(t().outputTokens)}</b><span class="utc-sub">占总量 {pct(t().outputTokens, t().totalTokens).toFixed(1)}%</span></div>
              <div class="usage-total-card" title="缓存命中率 = 缓存 /（输入 + 缓存）"><span class="utc-ico is-amber"><Icon name="Database" size={14} /></span><em>缓存命中</em><b title={fmtInt(t().cachedTokens)}>{fmtTokens(t().cachedTokens)}</b><span class="utc-sub">命中率 {cacheRate().toFixed(1)}%</span></div>
              <div class="usage-total-card" title="思考 tokens 按输出单价计费，不单独计价"><span class="utc-ico is-violet"><Icon name="Lightbulb" size={14} /></span><em>思考 tokens</em><b title={fmtInt(t().thoughtTokens)}>{fmtTokens(t().thoughtTokens)}</b><span class="utc-sub">按输出单价计费</span></div>
              <div class="usage-total-card is-cost" title="按模型单价估算，含峰时/谷时与币种；输出单价含思考 tokens；修改单价后请点「按单价重算历史成本」"><span class="utc-ico"><Icon name="Activity" size={14} /></span><em>估算成本</em><b class={`utc-cost-val ${dualCost() ? 'is-dual' : ''}`} title={fmtCost(t().costUsd, t().costCny)}>{fmtCost(t().costUsd, t().costCny)}</b><span class="utc-sub">按模型单价估算</span></div>
            </div>

            <div class="usage-masonry">
              <div class="usage-masonry-col">
<Panel class="usage-chart-panel">
                <div class="usage-panel-head"><h2>按日期</h2></div>
                <div class="usage-day-bars">
                  <For each={byDay()}>
                    {(x) => (
                      <div class="usage-day-row" title={`${x.date} · ${fmtInt(x.totalTokens)} tokens · ${x.runs} 次运行`}>
                        <span class="usage-day-label">{String(x.date || '').slice(5)}</span>
                        <div class="usage-bar-track"><span class="usage-bar-fill is-accent" style={{ width: `${Math.max(2, pct(x.totalTokens, maxDay()))}%` }} /></div>
                        <span class="usage-day-val">{fmtTokens(x.totalTokens)}</span>
                        <span class="usage-day-runs">{fmtInt(x.runs)} 次</span>
                      </div>
                    )}
                  </For>
                </div>
              </Panel>

<Panel class="usage-chart-panel">
                <div class="usage-panel-head"><h2>按执行器</h2></div>
                <Show when={byExecutor().length > 0} fallback={<div class="usage-empty"><Icon name="Gauge" size={13} /> 暂无执行器维度数据</div>}>
                  <div class="usage-dim-list">
                    <For each={byExecutor()}>
                      {(x) => (
                        <div class="usage-dim-row">
                          <div class="usage-dim-top"><b>{x.label}</b><span class="usage-dim-runs">{fmtInt(x.runs || 0)} 次运行</span><span class="usage-dim-total" title={fmtInt(x.totalTokens)}>{fmtTokens(x.totalTokens)}</span><span class="usage-dim-share">{pct(x.totalTokens, t().totalTokens).toFixed(1)}%</span></div>
                          <div class="usage-bar-track"><span class="usage-bar-fill is-exec" style={{ width: `${pct(x.totalTokens, t().totalTokens)}%` }} /></div>
                          <div class="usage-dim-sub">输入 {fmtTokens(x.inputTokens)} · 输出 {fmtTokens(x.outputTokens)} · 缓存 {fmtTokens(x.cachedTokens)} · {fmtCost(x.costUsd, x.costCny)}</div>
                        </div>
                      )}
                    </For>
                  </div>
                </Show>
              </Panel>

<Panel class="usage-chart-panel usage-model-panel">
                <div class="usage-panel-head"><h2>按模型</h2><span class="sub">按总 Token 降序</span></div>
                <Show when={byModel().length > 0} fallback={<div class="usage-empty"><Icon name="Gauge" size={13} /> 暂无模型维度数据</div>}>
                  <div class="usage-dim-list">
                    <For each={byModel()}>
                      {(x) => (
                        <div class="usage-dim-row">
                          <div class="usage-dim-top"><b class="mono usage-model-name" title={x.model || x.label || ''}>{x.label || x.model || '未指定模型'}</b><span class="usage-dim-runs">{fmtInt(x.runs || 0)} 次运行</span><span class="usage-dim-total" title={fmtInt(x.totalTokens)}>{fmtTokens(x.totalTokens)}</span><span class="usage-dim-share">{pct(x.totalTokens, t().totalTokens).toFixed(1)}%</span></div>
                          <div class="usage-bar-track"><span class="usage-bar-fill is-model" style={{ width: `${pct(x.totalTokens, t().totalTokens)}%` }} /></div>
                          <div class="usage-dim-sub">输入 {fmtTokens(x.inputTokens)} · 输出 {fmtTokens(x.outputTokens)} · 缓存 {fmtTokens(x.cachedTokens)} · {fmtCost(x.costUsd, x.costCny)}</div>
                        </div>
                      )}
                    </For>
                  </div>
                </Show>
              </Panel>
              </div>
              <div class="usage-masonry-col">
<Panel class="usage-chart-panel">
                <div class="usage-panel-head"><h2>按 Agent 角色</h2></div>
                <div class="usage-dim-list">
                  <For each={byRole()}>
                    {(x) => (
                      <div class="usage-dim-row">
                        <div class="usage-dim-top"><span class={`role-dot is-${x.role}`} /><b>{ROLE_LABEL[x.role] || x.role}</b><span class="usage-dim-runs">{fmtInt(x.runs || 0)} 次运行</span><span class="usage-dim-total" title={fmtInt(x.totalTokens)}>{fmtTokens(x.totalTokens)}</span><span class="usage-dim-share">{pct(x.totalTokens, t().totalTokens).toFixed(1)}%</span></div>
                        <div class="usage-bar-track"><span class={`usage-bar-fill is-${x.role}`} style={{ width: `${pct(x.totalTokens, t().totalTokens)}%` }} /></div>
                        <div class="usage-dim-sub">输入 {fmtTokens(x.inputTokens)} · 输出 {fmtTokens(x.outputTokens)} · 缓存 {fmtTokens(x.cachedTokens)} · 思考 {fmtTokens(x.thoughtTokens)} · {fmtCost(x.costUsd, x.costCny)}</div>
                      </div>
                    )}
                  </For>
                </div>
              </Panel>

<Panel class="usage-chart-panel">
                <div class="usage-panel-head"><h2>按任务创建人</h2></div>
                <Show when={byRequester().length > 0} fallback={<div class="usage-empty"><Icon name="Gauge" size={13} /> 暂无创建人维度数据</div>}>
                  <div class="usage-dim-list">
                    <For each={byRequester()}>
                      {(x) => (
                        <div class="usage-dim-row">
                          <div class="usage-dim-top"><b>{x.requester_name || x.requester_id || '未知'}</b><span class="usage-dim-runs">{fmtInt(x.runs || 0)} 次运行</span><span class="usage-dim-total" title={fmtInt(x.totalTokens)}>{fmtTokens(x.totalTokens)}</span><span class="usage-dim-share">{pct(x.totalTokens, t().totalTokens).toFixed(1)}%</span></div>
                          <div class="usage-bar-track"><span class="usage-bar-fill is-requester" style={{ width: `${pct(x.totalTokens, t().totalTokens)}%` }} /></div>
                          <div class="usage-dim-sub">输入 {fmtTokens(x.inputTokens)} · 输出 {fmtTokens(x.outputTokens)} · 缓存 {fmtTokens(x.cachedTokens)} · {fmtCost(x.costUsd, x.costCny)}</div>
                        </div>
                      )}
                    </For>
                  </div>
                </Show>
              </Panel>
              </div>
            </div>

            <Panel class="usage-task-panel">
              <div class="usage-panel-head"><h2>按任务明细</h2><span class="sub">按总 Token 降序</span></div>
              <div class="usage-table-wrap">
                <table class="usage-table">
                  <thead><tr><th>任务</th><th>创建人</th><th>状态</th><th class="num">运行</th><th class="num">总 tokens</th><th class="num">输入</th><th class="num">输出</th><th class="num">缓存</th><th class="num">思考</th><th class="num">成本</th><th class="num">占比</th></tr></thead>
                  <tbody>
                    <For each={shownByTask()}>
                      {(x) => (
                        <tr>
                          <td data-label="任务"><button type="button" class="usage-task-link" title="查看任务详情" onClick={() => props.navigate(taskHref(x.code, props.activeGroup?.()?.id))}><b>{x.code}</b><span>{x.title}</span></button></td>
                          <td data-label="创建人">{x.requester_name || '—'}</td>
                          <td data-label="状态">{STATUS_LABEL[x.status] || x.status || '—'}</td>
                          <td data-label="运行" class="num">{fmtInt(x.runs)}</td>
                          <td data-label="总 tokens" class="num"><b>{fmtInt(x.totalTokens)}</b></td>
                          <td data-label="输入" class="num">{fmtInt(x.inputTokens)}</td>
                          <td data-label="输出" class="num">{fmtInt(x.outputTokens)}</td>
                          <td data-label="缓存" class="num">{fmtInt(x.cachedTokens)}</td>
                          <td data-label="思考" class="num">{fmtInt(x.thoughtTokens)}</td>
                          <td data-label="成本" class="num">{fmtCost(x.costUsd, x.costCny)}</td>
                          <td data-label="占比" class="num">{pct(x.totalTokens, t().totalTokens).toFixed(1)}%</td>
                        </tr>
                      )}
                    </For>
                  </tbody>
                </table>
              </div>
              <Show when={byTask().length > 0}>
                <div class="artlib-pager usage-task-pager" data-testid="usage-pager" data-shown={shownByTask().length} data-total={byTask().length}>
                  <span class="artlib-pager-meta" role="status" aria-live="polite">已显示 <b>{shownByTask().length}</b> / 共 <b>{byTask().length}</b> 条</span>
                  <Show when={remainingByTask() > 0} fallback={<span class="artlib-pager-done"><Icon name="Check" size={13} /> 已全部加载</span>}>
                    <button type="button" class="btn btn-ghost btn-sm artlib-more-btn" data-testid="usage-more" onClick={() => setTaskPage((p) => p + 1)}>
                      <Icon name="ChevronDown" size={14} /> 加载更多（剩余 {remainingByTask()} 条）
                    </button>
                  </Show>
                </div>
              </Show>
            </Panel>
            <PricingPanel onChanged={() => api.refetch()} />
            </>
          </Show>
        }>
          <ErrorBox message={api.error()} onRetry={api.refetch} />
        </Show>
      }>
        <Spinner />
      </Show>
    </div>
  );
}
