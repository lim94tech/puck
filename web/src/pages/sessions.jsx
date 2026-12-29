// 全局 Session 运行时：本工作空间 Main / 任务 Agent 会话 / handoff 血缘。
import { createEffect, createMemo, createSignal, For, Show } from 'solid-js';
import { Icon } from '../components/icons.jsx';
import { ContextBar, EmptyState, ErrorBox, Modal, PageHead, Panel, RoleBadge, SelectMenu, Spinner } from '../components/ui.jsx';
import { executorLabel, fmtDateTime, fmtRelative, fmtTime, getJson, postJson, roleLabel, stripHarnessReminders, taskHref, useApi, withGroup } from '../lib/api.js';

const VIEW_KEY = 'puck.sessions.view';
const VIEWS = [
  { id: 'card', label: '卡片', icon: 'LayoutGrid', hint: '按任务分组，查看每个 Agent 会话' },
  { id: 'list', label: '列表', icon: 'List', hint: '紧凑列表，一屏看更多会话' },
];
const VIEW_IDS = VIEWS.map((v) => v.id);
// 首屏有界渲染：卡片视图按任务分组分页（6 组/页），列表视图按会话行分页（18 行/页）。
const SESS_GROUP_PAGE = 6;
const SESS_ROW_PAGE = 18;
const ROLE_ORDER = ['builder', 'reviewer', 'tester', 'subagent'];
const STATUS_FILTERS = [
  { id: 'all', label: '全部' },
  { id: 'active', label: '有活跃会话' },
  { id: 'archived', label: '已归档' },
];

function readPref(key, fallback, allowed) {
  try {
    if (typeof window === 'undefined') return fallback;
    const v = window.localStorage.getItem(key);
    if (v && allowed.includes(v)) return v;
  } catch { /* localStorage unavailable */ }
  return fallback;
}
function savePref(key, value) {
  try { window.localStorage.setItem(key, value); } catch { /* ignore */ }
}
function pctLabel(n) {
  const v = Number(n) || 0;
  return `${v % 1 === 0 ? v.toFixed(0) : v.toFixed(1)}%`;
}

function sessionKindLabel(kind, role) {
  if (kind === 'main') return '主 Agent Session';
  if (kind === 'task') return '任务 Session';
  return `Agent Session${role ? ' · ' + roleLabel(role) : ''}`;
}
function sessionStatusLabel(status) {
  return ({ active: '活跃', handoff: '已交接', archived: '已归档', closed: '已关闭' }[status] || status || '—');
}
function routingDecisionLabel(d) {
  return ({ new_task: '新建任务', route_existing: '续接任务', control: '控制指令', direct_answer: '直接回答', clarify: '澄清', pending: '判定中' }[d] || d || '—');
}
function routingInputKindLabel(k) {
  return ({ new_task: '新任务', steer: '补充 / 插话', signoff_fix: '退回修订', answer: '人工答复', retry: '重试', delivery_feedback: '交付反馈', control: '控制', signoff: '签收', status_query: '状态查询' }[k] || k || '—');
}

// 主 Agent Session 的完整详情：会话全部字段 + 路由记录 / 轮替链 / handoff / 统计 / 原始 JSON。
function SessionDetailModal(props) {
  const d = () => props.data || {};
  const s = () => d().session || {};
  const routing = () => d().routing || [];
  const handoffs = () => d().handoffs || [];
  const runs = () => d().runs || [];
  const chain = () => d().chain || [];
  const stats = () => d().stats || {};
  const isMain = () => (s().kind || 'main') === 'main';
  const rawJson = () => { try { return JSON.stringify(s(), null, 2); } catch { return '{}'; } };
  return (
    <Modal title={`Session 详情 · ${props.id || s().id || ''}`}
      subtitle={isMain() ? '主 Agent Session：查看全部字段、路由记录、轮替链与 handoff 详情。' : 'Agent Session：查看全部字段、运行记录与 handoff 详情。'}
      onClose={props.onClose} width={980}>
      <Show when={!props.loading} fallback={<div class="sess-detail-state"><Spinner /> 正在读取会话详情…</div>}>
        <Show when={!props.error} fallback={<ErrorBox message={props.error} onRetry={props.onRetry} />}>
          <div class="sess-detail">
            <section class="sess-detail-section">
              <h3>会话信息</h3>
              <dl class="sess-detail-grid">
                <div><dt>会话 ID</dt><dd class="mono">{s().id || '—'}</dd></div>
                <div><dt>类型</dt><dd>{s().kindLabel || sessionKindLabel(s().kind, s().role)}</dd></div>
                <div><dt>角色</dt><dd>{roleLabel(s().role) || s().role || '—'}{s().role ? <span class="mono"> ({s().role})</span> : null}</dd></div>
                <div><dt>状态</dt><dd>{sessionStatusLabel(s().status)}<span class="mono"> ({s().status || '—'})</span></dd></div>
                <div><dt>工作空间</dt><dd>{d().group?.name || s().groupName || '—'}<span class="mono"> {s().group_id || ''}</span></dd></div>
                <div><dt>创建时间</dt><dd>{fmtDateTime(s().created_at)}</dd></div>
                <div><dt>最后活跃</dt><dd>{fmtDateTime(s().last_active_at)}{s().last_active_at ? `（${fmtRelative(s().last_active_at)}）` : ''}</dd></div>
                <div><dt>Lineage</dt><dd class="mono">{s().lineage_id || '—'}</dd></div>
                <div><dt>外部 Session ID</dt><dd class="mono">{s().external_session_id || '—'}</dd></div>
                <div><dt>执行器</dt><dd>{isMain() ? (s().roleRuntime?.executor ? executorLabel(s().roleRuntime.executor) : '—') : executorLabel(s().executor)}</dd></div>
                <div><dt>模型</dt><dd class="mono">{isMain() ? (s().roleRuntime?.model || '—') : (s().model || '—')}</dd></div>
                <Show when={isMain()}><div><dt>思考强度</dt><dd>{s().roleRuntime?.reasoning || '—'}</dd></div></Show>
                <div><dt>上下文占用</dt><dd>{s().context_used ?? 0} / {s().context_window ?? 0} tokens<span class="mono"> · {pctLabel(s().context_pct)}</span></dd></div>
                <div><dt>上下文来源</dt><dd class="mono">{s().context_source || '—'}</dd></div>
                <Show when={s().handoff_from}><div><dt>Handoff 来自</dt><dd class="mono">{s().handoff_from}</dd></div></Show>
                <Show when={s().handoff_reason}><div><dt>Handoff 原因</dt><dd>{s().handoff_reason}</dd></div></Show>
              </dl>
              <div class="sess-detail-summary"><span>摘要 Summary</span><div>{s().summary || '（无）'}</div></div>
            </section>

            <Show when={isMain()}>
              <section class="sess-detail-section">
                <h3>主会话统计</h3>
                <div class="sess-detail-stats">
                  <div><b>{stats().routingCount ?? routing().length}</b><span>路由次数</span></div>
                  <div><b>{stats().handoffCount ?? handoffs().length}</b><span>交接记录</span></div>
                  <For each={Object.entries(stats().byDecision || {})}>{([k, v]) => <div><b>{v}</b><span>{routingDecisionLabel(k)}</span></div>}</For>
                </div>
                <div class="muted-note sess-detail-times">
                  首次路由：{stats().firstRoutingAt ? fmtDateTime(stats().firstRoutingAt) : '—'}
                  <span> · </span>
                  最近路由：{stats().lastRoutingAt ? fmtDateTime(stats().lastRoutingAt) : '—'}
                </div>
              </section>

              <section class="sess-detail-section">
                <h3>路由记录 <span class="count-chip">{routing().length}</span></h3>
                <Show when={routing().length > 0} fallback={<div class="muted-note">还没有路由记录。用户消息经 Main Session 判定后会记录在这里。</div>}>
                  <div class="sess-routing-list">
                    <For each={routing()}>{(r) => (
                      <div class="sess-routing-item">
                        <div class="sess-routing-head">
                          <span class="sess-routing-time">{fmtDateTime(r.created_at)}</span>
                          <span class={`sess-route-dec is-${r.decision || 'other'}`}>{routingDecisionLabel(r.decision)}</span>
                          <Show when={r.input_kind}><span class="sess-route-kind">{routingInputKindLabel(r.input_kind)}</span></Show>
                          <Show when={r.task_code}>
                            <button type="button" class="text-link strong" onClick={() => props.navigate(taskHref(r.task_code, d().activeGroupId || '', ''))}>{r.task_code}</button>
                          </Show>
                          <span class="sess-route-conf">置信度 {Math.round((r.confidence || 0) * 100)}%</span>
                          <span class="sess-route-conv">{r.conversation_name || r.conversation_kind || '—'}</span>
                        </div>
                        <Show when={r.message_text}><div class="sess-route-msg"><span>用户消息</span><div>{r.message_text}</div></div></Show>
                        <div class="sess-route-reason"><span>判定依据</span><div>{r.reason || '—'}</div></div>
                        <div class="sess-route-ids mono">route={r.id} · message={r.message_id || '—'} · key={r.message_key || '—'}</div>
                      </div>
                    )}</For>
                  </div>
                </Show>
              </section>

              <section class="sess-detail-section">
                <h3>主会话轮替链 <span class="count-chip">{chain().length}</span></h3>
                <Show when={chain().length > 0} fallback={<div class="muted-note">暂无 Main Session 轮替记录。</div>}>
                  <div class="sess-chain-list">
                    <For each={chain()}>{(m) => (
                      <button type="button" class={`sess-chain-row ${m.id === s().id ? 'is-on' : ''}`} onClick={() => props.onOpen(m.id)} title="查看该 Main Session 详情">
                        <span class={`dot ${m.status === 'active' ? 'dot-live' : 'dot-old'}`} />
                        <span class="mono">{m.id}</span>
                        <span class="sess-chain-state">{sessionStatusLabel(m.status)}</span>
                        <span class="sess-chain-pct">{pctLabel(m.context_pct)}</span>
                        <span class="sess-chain-time">{fmtDateTime(m.created_at)}</span>
                        <Show when={m.id === s().id}><em class="sess-chain-cur">当前查看</em></Show>
                      </button>
                    )}</For>
                  </div>
                </Show>
              </section>
            </Show>

            <Show when={!isMain()}>
              <section class="sess-detail-section">
                <h3>运行记录 <span class="count-chip">{runs().length}</span></h3>
                <Show when={runs().length > 0} fallback={<div class="muted-note">暂无运行记录。</div>}>
                  <div class="sess-run-list">
                    <For each={runs()}>{(r) => (
                      <div class="sess-run-item">
                        <div class="sess-routing-head">
                          <span class="mono">{r.id}</span>
                          <span class="sess-route-kind">{roleLabel(r.role)} · {r.input_kind || '—'}</span>
                          <span class="sess-route-conf">{r.status}</span>
                          <span class="sess-routing-time">{fmtDateTime(r.started_at)}</span>
                        </div>
                        <Show when={r.prompt_preview}><div class="sess-route-msg"><span>输入</span><div>{r.prompt_preview}</div></div></Show>
                        <Show when={stripHarnessReminders(r.output_preview)}><div class="sess-route-reason"><span>输出</span><div>{stripHarnessReminders(r.output_preview)}</div></div></Show>
                        <Show when={r.error}><div class="sess-route-reason"><span>错误</span><div>{r.error}</div></div></Show>
                      </div>
                    )}</For>
                  </div>
                </Show>
              </section>
            </Show>

            <Show when={handoffs().length > 0}>
              <section class="sess-detail-section">
                <h3>Handoff 记录 <span class="count-chip">{handoffs().length}</span></h3>
                <For each={handoffs()}>{(h) => (
                  <div class="sess-handoff-item">
                    <div class="sess-handoff-line"><span class="mono">{h.from_session_id}</span> → <span class="mono">{h.to_session_id}</span><em>{h.reason || '—'}</em></div>
                    <div class="muted-note">{h.role || 'main'} · 触发 {Math.round(h.trigger_pct || 0)}% · {fmtDateTime(h.created_at)}{h.task_code ? ` · ${h.task_code}` : ''}</div>
                    <Show when={h.packet}><details><summary>交接包（packet）</summary><pre class="sess-packet">{h.packet}</pre></details></Show>
                  </div>
                )}</For>
              </section>
            </Show>

            <section class="sess-detail-section">
              <details><summary>原始字段（sessions 全部列 JSON）</summary><pre class="sess-packet">{rawJson()}</pre></details>
            </section>
          </div>
        </Show>
      </Show>
    </Modal>
  );
}

// ---------------------------------------------------------------------------
// 卡片视角：一个 Agent 会话
// ---------------------------------------------------------------------------
function AgentCard(props) {
  const s = () => props.s;
  const live = () => s().status === 'active';
  const ext = () => (s().external_session_id ? String(s().external_session_id) : '');
  return (
    <article class={`agent-card rt-agent-card ${live() ? '' : 'is-archived'}`}>
      <div class="agent-card-top">
        <RoleBadge role={s().role} small />
        <span class="agent-state"><span class={`dot ${live() ? 'dot-live' : 'dot-old'}`} />{live() ? '活跃' : '已归档'}</span>
      </div>
      <div class="agent-ext mono" title={ext() || '尚未运行'}>{ext() || '未运行'}</div>
      <div class="rt-agent-ctx">
        <span class="rt-agent-ctx-label">上下文</span>
        <ContextBar pct={s().context_pct || 0} soft={props.settings?.softHandoffPct} hard={props.settings?.hardHandoffPct} compact />
        <span class="rt-ctx-pct">{pctLabel(s().context_pct)}</span>
      </div>
      <div class="agent-meta-row">
        <span class="rt-agent-handoff" title={s().handoff_from ? `handoff 自 ${s().handoff_from}` : ''}>{s().handoff_from ? `handoff 自 ${s().handoff_from}` : '首次会话'}</span>
        <span>{props.runs} 次运行</span>
      </div>
    </article>
  );
}

// ---------------------------------------------------------------------------
// 列表视角：一行一个 Agent 会话
// ---------------------------------------------------------------------------
function SessionRow(props) {
  const s = () => props.s;
  const live = () => s().status === 'active';
  const ext = () => (s().external_session_id ? String(s().external_session_id) : '');
  const code = () => props.taskCode || s().task_code || '—';
  const title = () => props.taskTitle || s().task_title || '—';
  const href = () => taskHref(code(), props.group);
  return (
    <div class="rt-srow" role="listitem">
      <div class="rt-srow-task">
        <a class="rt-task-code" href={href()} title={`打开任务 ${code()}`}>{code()}</a>
        <a class="rt-task-title" href={href()} title={title()}>{title()}</a>
      </div>
      <div class="rt-srow-role"><RoleBadge role={s().role} small /></div>
      <div class="rt-srow-status">
        <span class={`rt-state ${live() ? 'is-live' : 'is-archived'}`}><span class={`dot ${live() ? 'dot-live' : 'dot-old'}`} />{live() ? '活跃' : '已归档'}</span>
      </div>
      <div class="rt-srow-ctx">
        <span class="rt-mlabel">上下文</span>
        <ContextBar pct={s().context_pct || 0} soft={props.settings?.softHandoffPct} hard={props.settings?.hardHandoffPct} compact />
        <span class="rt-ctx-pct">{pctLabel(s().context_pct)}</span>
      </div>
      <div class="rt-srow-runs"><span class="rt-mlabel">运行</span>{props.runs} 次</div>
      <div class="rt-srow-ext" title={ext() || '尚未运行'}>
        <span class="rt-ext-label">外部会话</span>
        <span class="rt-ext-id mono">{ext() || '—'}</span>
      </div>
    </div>
  );
}

// ===========================================================================
// Sessions view (global)
// ===========================================================================
export function SessionsView(props) {
  const api = useApi('/api/sessions', props.tick);
  const data = () => api.data();
  const d = () => data() || {};
  const [busy, setBusy] = createSignal(false);
  const [q, setQ] = createSignal('');
  const [statusF, setStatusF] = createSignal('all');
  const [roleF, setRoleF] = createSignal('all');
  const [view, setView] = createSignal(readPref(VIEW_KEY, 'card', VIEW_IDS));
  const [page, setPage] = createSignal(1);
  const main = () => d().main || [];
  const agentSessions = () => d().agentSessions || [];
  const handoffs = () => d().handoffs || [];
  const runs = () => d().runs || [];
  const settings = () => d().settings || {};
  const activeMain = () => main().find((s) => s.status === 'active') || main()[0] || null;

  const [detailOpen, setDetailOpen] = createSignal(false);
  const [detailId, setDetailId] = createSignal('');
  const [detailData, setDetailData] = createSignal(null);
  const [detailLoading, setDetailLoading] = createSignal(false);
  const [detailError, setDetailError] = createSignal('');
  async function openSessionDetail(id) {
    if (!id) return;
    setDetailId(id); setDetailOpen(true); setDetailLoading(true); setDetailError(''); setDetailData(null);
    try {
      const r = await getJson(withGroup(`/api/sessions/${encodeURIComponent(id)}`, d().activeGroupId || ''));
      if (detailId() === id) setDetailData(r);
    } catch (e) {
      if (detailId() === id) setDetailError(e?.message || '加载会话详情失败');
    } finally {
      if (detailId() === id) setDetailLoading(false);
    }
  }
  const closeSessionDetail = () => { setDetailOpen(false); setDetailData(null); setDetailError(''); };

  const runCounts = createMemo(() => {
    const map = new Map();
    const all = runs();
    for (const s of agentSessions()) {
      map.set(s.id, all.filter((r) => r.session_id === s.id || (r.task_id === s.task_id && r.role === s.role)).length);
    }
    return map;
  });
  const runsOf = (s) => runCounts().get(s.id) || 0;

  const roleOptions = createMemo(() => {
    const present = new Set(agentSessions().map((s) => s.role).filter(Boolean));
    const list = ROLE_ORDER.filter((r) => present.has(r));
    for (const r of present) if (!list.includes(r)) list.push(r);
    return list;
  });

  const totalGroups = createMemo(() => {
    const ids = new Set();
    for (const s of agentSessions()) ids.add(s.task_id || 'none');
    return ids.size;
  });
  const hasFilter = () => !!q().trim() || statusF() !== 'all' || roleF() !== 'all';
  const clearFilters = () => { setQ(''); setStatusF('all'); setRoleF('all'); };
  const changeView = (id) => { setView(id); savePref(VIEW_KEY, id); };

  const filteredGroups = createMemo(() => {
    const term = q().trim().toLowerCase();
    const byTask = new Map();
    for (const s of agentSessions()) {
      if (statusF() === 'active' && s.status !== 'active') continue;
      if (statusF() === 'archived' && s.status === 'active') continue;
      if (roleF() !== 'all' && s.role !== roleF()) continue;
      if (term) {
        const hay = `${s.task_code || ''} ${s.task_title || ''} ${s.id || ''} ${s.external_session_id || ''} ${s.handoff_from || ''}`.toLowerCase();
        if (!hay.includes(term)) continue;
      }
      const key = s.task_id || 'none';
      if (!byTask.has(key)) byTask.set(key, { key, taskCode: s.task_code || '', taskTitle: s.task_title || '', sessions: [] });
      byTask.get(key).sessions.push(s);
    }
    const roleOrder = { builder: 0, reviewer: 1, tester: 2 };
    const list = [...byTask.values()];
    for (const g of list) g.sessions.sort((a, b) => (roleOrder[a.role] ?? 9) - (roleOrder[b.role] ?? 9));
    return list;
  });
  const flatFiltered = createMemo(() => filteredGroups().flatMap((g) => g.sessions.map((s) => ({ s, taskCode: g.taskCode, taskTitle: g.taskTitle }))));
  // 加载更多：不改变筛选统计（bar-meta 仍显示全量），只限制初始铺开的节点数。
  const pagedGroups = createMemo(() => filteredGroups().slice(0, page() * SESS_GROUP_PAGE));
  const pagedFlat = createMemo(() => flatFiltered().slice(0, page() * SESS_ROW_PAGE));
  const shownSessions = createMemo(() => (view() === 'card'
    ? pagedGroups().reduce((n, g) => n + g.sessions.length, 0)
    : pagedFlat().length));
  const remainingSessions = () => Math.max(0, flatFiltered().length - shownSessions());
  // 任一筛选/搜索/视图切换后回到第一页。
  createEffect(() => { q(); statusF(); roleF(); view(); setPage(1); });

  async function rotate() {
    if (busy()) return;
    setBusy(true);
    try {
      const r = await postJson('/api/main/rotate');
      props.toast(`已轮替：${r.from} → ${r.to}`);
      api.refetch();
    } catch (e) { props.toast(e?.message || '轮替失败', 'error'); }
    finally { setBusy(false); }
  }

  return (
    <div class="view sess-view rt-view">
      <PageHead title="Session 运行时" desc="Main 会话、任务 Agent 会话与 handoff。" />
      <Show when={data()} fallback={api.loading() ? <Spinner /> : <ErrorBox message={api.error()} onRetry={api.refetch} />}>
        <Panel class="main-sess-panel rt-main-panel">
          <div class="main-sess-grid">
            <div class="main-sess-info">
              <div class="rt-main-kicker"><span class="live-dot"><span /></span>本工作空间 Main Session</div>
              <div class="rt-main-id mono" title={activeMain()?.id || 'main-global-s1'}>{activeMain()?.id || 'main-global-s1'}</div>
              <ContextBar pct={activeMain()?.context_pct || 0} soft={settings().softHandoffPct} hard={settings().hardHandoffPct} />
              <div class="rt-main-note">
                <Icon name="GitBranch" size={12} />
                <span>达 {settings().softHandoffPct ?? 70}% 自动轮替（硬阈值 {settings().hardHandoffPct ?? 85}%），路由与引用保留。</span>
              </div>
              <div class="main-actions">
                <button type="button" class="btn btn-ghost btn-sm" onClick={() => openSessionDetail(activeMain()?.id)} disabled={!activeMain()} title="查看主 Agent Session 的全部详细信息">
                  <Icon name="Info" size={14} /> 查看详情
                </button>
                <button type="button" class="btn btn-ghost btn-sm" onClick={rotate} disabled={busy()}>
                  <Show when={busy()} fallback={<Icon name="RefreshCw" size={14} />}><Icon name="LoaderCircle" size={14} class="spin" /></Show> 手动轮替
                </button>
              </div>
            </div>
            <div class="main-handoff-history">
              <div class="history-title">轮替链</div>
              <For each={[...main()].reverse()}>
                {(s) => (
                  <button type="button" class={`chain-node is-clickable ${s.status === 'active' ? 'is-active' : ''}`} onClick={() => openSessionDetail(s.id)} title="查看该 Main Session 详情">
                    <span class={`dot ${s.status === 'active' ? 'dot-live' : 'dot-old'}`} />
                    <span class="mono" title={s.id}>{s.id}</span>
                    <em>{s.status === 'active' ? '当前' : '已交接'}</em>
                    <span class="chain-pct">{pctLabel(s.context_pct)}</span>
                  </button>
                )}
              </For>
              <Show when={main().length === 0}><div class="muted-note">暂无 Main Session。</div></Show>
            </div>
          </div>
        </Panel>

        <div class="section-title-row rt-sec-head"><h2>任务与 Agent 会话</h2></div>

        <Show when={agentSessions().length > 0} fallback={
          <div class="card rt-empty">
            <EmptyState icon={<Icon name="Layers" size={20} />} title="还没有 Agent 会话">任务开始执行后，Builder / Reviewer / Tester 的会话会显示在这里。</EmptyState>
          </div>
        }>
          <section class="card artlib-bar rt-toolbar" aria-label="Agent 会话筛选与展现方式">
            <div class="artlib-bar-row">
              <div class="artlib-search">
                <Icon name="Search" size={15} />
                <input type="search" placeholder="搜任务编号 / 标题 / 会话 ID…" aria-label="搜索任务与 Agent 会话" value={q()}
                  onInput={(e) => setQ(e.currentTarget.value)} />
                <Show when={q()}>
                  <button type="button" class="artlib-search-x" aria-label="清空搜索" onClick={() => setQ('')}><Icon name="X" size={13} /></button>
                </Show>
              </div>
              <div class="artlib-field">
                <span>状态</span>
                <SelectMenu value={statusF()} onChange={setStatusF} options={STATUS_FILTERS.map((f) => ({ value: f.id, label: f.label }))} ariaLabel="按会话状态筛选" />
              </div>
              <div class="artlib-field">
                <span>角色</span>
                <SelectMenu value={roleF()} onChange={setRoleF} options={[{ value: 'all', label: '全部角色' }, ...roleOptions().map((r) => ({ value: r, label: roleLabel(r) }))]} ariaLabel="按 Agent 角色筛选" />
              </div>
              <div class="artlib-viewswitch" role="group" aria-label="展现形式">
                <For each={VIEWS}>
                  {(v) => (
                    <button type="button" class={view() === v.id ? 'is-on' : ''} aria-pressed={view() === v.id}
                      aria-label={v.label} title={v.hint} onClick={() => changeView(v.id)}>
                      <Icon name={v.icon} size={15} /><span>{v.label}</span>
                    </button>
                  )}
                </For>
              </div>
            </div>
            <div class="artlib-bar-meta">
              <span>
                <Show when={hasFilter()} fallback={<><b>{agentSessions().length}</b> 个 Agent 会话<span class="artlib-dot">·</span>共 {totalGroups()} 个任务</>}>
                  <b>{flatFiltered().length}</b> / {agentSessions().length} 个 Agent 会话<span class="artlib-dot">·</span><b>{filteredGroups().length}</b> / {totalGroups()} 个任务（已筛选）
                </Show>
              </span>
              <Show when={hasFilter()}>
                <button type="button" class="artlib-clear" onClick={clearFilters}><Icon name="X" size={12} /> 清空筛选</button>
              </Show>
            </div>
          </section>

          <Show when={flatFiltered().length > 0} fallback={
            <div class="card rt-empty">
              <EmptyState icon={<Icon name="Search" size={20} />} title="没有匹配的会话"
                action={<div class="empty-actions"><button type="button" class="btn btn-ghost btn-sm" onClick={clearFilters}>清空筛选</button></div>}>
                换个关键词、状态或角色，或清空筛选再看。
              </EmptyState>
            </div>
          }>
            <Show when={view() === 'card'} fallback={
              <div class="card rt-slist">
                <div class="rt-slist-head" aria-hidden="true">
                  <span>任务</span><span>角色</span><span>状态</span><span>上下文</span><span>运行</span><span>外部会话 ID</span>
                </div>
                <div role="list">
                  <For each={pagedFlat()}>
                    {(row) => <SessionRow s={row.s} taskCode={row.taskCode} taskTitle={row.taskTitle} group={d().activeGroupId} runs={runsOf(row.s)} settings={settings()} />}
                  </For>
                </div>
              </div>
            }>
              <div class="sess-groups">
                <For each={pagedGroups()}>
                  {(g) => (
                    <Panel class="sess-group rt-sess-group">
                      <div class="sess-group-head">
                        <div>
                          <button type="button" class="text-link strong" title={`打开任务 ${g.taskCode}`} onClick={() => props.navigate(taskHref(g.taskCode || '', d().activeGroupId))}>{g.taskCode || '—'}</button>
                          <span title={g.taskTitle}>{g.taskTitle}</span>
                        </div>
                        <div class="rt-group-side">
                          <span class="rt-group-count">{g.sessions.length} 个会话</span>
                          <button type="button" class="text-link" onClick={() => props.navigate(taskHref(g.taskCode || '', d().activeGroupId))}>任务详情 <Icon name="ChevronRight" size={14} /></button>
                        </div>
                      </div>
                      <div class="sess-agent-mini-grid">
                        <For each={g.sessions}>
                          {(s) => <AgentCard s={s} runs={runsOf(s)} settings={settings()} />}
                        </For>
                      </div>
                    </Panel>
                  )}
                </For>
              </div>
            </Show>
            <div class="artlib-pager" data-testid="sess-pager" data-shown={shownSessions()} data-total={flatFiltered().length}>
              <span class="artlib-pager-meta" role="status" aria-live="polite">已显示 <b>{shownSessions()}</b> / 共 <b>{flatFiltered().length}</b> 个会话</span>
              <Show when={remainingSessions() > 0} fallback={<span class="artlib-pager-done"><Icon name="Check" size={13} /> 已全部加载</span>}>
                <button type="button" class="btn btn-ghost btn-sm artlib-more-btn" data-testid="sess-more" onClick={() => setPage((p) => p + 1)}>
                  <Icon name="ChevronDown" size={14} /> 加载更多（剩余 {remainingSessions()} 个会话）
                </button>
              </Show>
            </div>
          </Show>
        </Show>

        <Show when={handoffs().length > 0}>
          <Panel class="rt-handoff-panel">
            <div class="card-head"><div><h2>Handoff 记录</h2></div><span class="count-chip">{handoffs().length}</span></div>
            <div class="handoff-list">
              <For each={handoffs()}>
                {(h) => (
                  <div class="handoff-card">
                    <div class="handoff-from"><span class="mono">{h.from_session_id}{h.task_code ? ` · ${h.task_code}` : ' · main'}</span><em>已交接</em></div>
                    <Icon name="ArrowUpRight" size={15} class="handoff-arrow" />
                    <div class="handoff-to"><span class="mono">{h.to_session_id}</span><em>{h.reason}</em></div>
                    <div class="handoff-meta"><span class="chip-warn">{h.role} · 触发 {Math.round(h.trigger_pct || 0)}%</span><span>{fmtTime(h.created_at, true)}</span></div>
                  </div>
                )}
              </For>
            </div>
          </Panel>
        </Show>
      </Show>

      <Show when={detailOpen()}>
        <SessionDetailModal id={detailId()} data={detailData()} loading={detailLoading()} error={detailError()}
          onClose={closeSessionDetail} onOpen={openSessionDetail} onRetry={() => openSessionDetail(detailId())} navigate={props.navigate} />
      </Show>
    </div>
  );
}
