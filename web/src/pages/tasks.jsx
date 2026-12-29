// Task row + activity feed (shared presentation) and the task list page.
import { createEffect, createMemo, createSignal, For, on, Show } from 'solid-js';
import { Icon } from '../components/icons.jsx';
import { EmptyState, ErrorBox, Panel, SelectMenu, Spinner, StatusPill } from '../components/ui.jsx';
import { archivedAtOf, archivedFromOf, fmtRelative, fmtTime, ROLE_META, taskHref, useApi } from '../lib/api.js';

// Workflow type shown on every task list item (list / card / board). The backend annotates each
// task with `workflowLabel` (short type) and `workflowName` (snapshot name, may be customized).
const WF_FALLBACK = { standard: '标准交付', dev: '开发', review: '评审 / 巡检', doc: '文档 / 方案 / 操作', answer: '快速问答', diagnose: '定位 / 排查' };
const WF_ORDER = ['standard', 'dev', 'review', 'doc', 'answer', 'diagnose'];
// Group-by-workflow color tones (mirrors the task workflow chips + filter pills in base.css).
const WF_TONE = { standard: 'indigo', dev: 'blue', review: 'violet', doc: 'green', answer: 'orange', diagnose: 'teal' };
const wfToneOf = (id) => WF_TONE[id] || 'slate';
const wfLabelOf = (t) => t?.workflowLabel || WF_FALLBACK[t?.workflow || 'standard'] || t?.workflowName || t?.workflow || '标准交付';
const wfNameOf = (t) => t?.workflowName || wfLabelOf(t);
// diagnose tasks carry a task-level outcome once the fix-decision branch resolves.
export const OUTCOME_META = {
  fixed: { label: '已修复', icon: 'Wrench', tone: 'fixed' },
  located_no_fix: { label: '已定位 · 无需修复', icon: 'CircleCheck', tone: 'located' },
  suspected_no_fix: { label: '疑似原因 · 暂未修复', icon: 'CircleHelp', tone: 'suspected' },
  not_located_no_fix: { label: '未定位 · 已结案', icon: 'CircleMinus', tone: 'unlocated' },
};
const outcomeMetaOf = (t) => OUTCOME_META[t?.outcome || ''] || null;
const outcomeLabelOf = (t) => outcomeMetaOf(t)?.label || '';
const ROLE_ORDER = ['builder', 'reviewer', 'tester'];
/** Only show role dots for roles the task's workflow snapshot actually runs. */
function taskRoles(task) {
  let cfg = task?.workflow_config;
  if (typeof cfg === 'string') {
    try { cfg = JSON.parse(cfg); } catch { cfg = null; }
  }
  const roles = Array.isArray(cfg?.roles) ? ROLE_ORDER.filter((r) => cfg.roles.includes(r)) : [];
  return roles.length ? roles : ROLE_ORDER;
}

const projectLabelOf = (t) => t?.projectName || (t?.projectSource === 'pending' ? '识别中…' : '未归属项目');
// Always render the project column so every task row lines up in fixed columns (unassigned/doc included).
const projectTagVisible = () => true;
const projectTone = (t) => t?.projectId ? (t?.e2eMode === 'deploy' ? 'is-deploy' : 'is-local') : (t?.projectSource === 'pending' ? 'is-pending' : 'is-none');

// ===========================================================================
// Shared bits
// ===========================================================================
// Hint badges for a task row. In the task list / group list / archive list every badge
// (签收提示 + 诊断结论) renders inside the single 5th-column `.task-hints` wrapper so it
// lines up under the 提示 column header. Project detail keeps its 4-column row and does
// not render the wrapper (see `alignedHints` below).
function TaskHintBadges(props) {
  const task = () => props.task || {};
  return (
    <>
      <Show when={task().status === 'awaiting_signoff'}><span class="task-note">等你签收</span></Show>
      <Show when={task().status === 'archived'}>
        <span class="task-note is-archived"><Icon name="Archive" size={11} /> 只读留档</span>
      </Show>
      <Show when={outcomeMetaOf(task())}>
        <span class={`task-outcome is-${outcomeMetaOf(task()).tone}`} title={`诊断结论：${outcomeMetaOf(task()).label}`}>
          <Icon name={outcomeMetaOf(task()).icon} size={12} />{outcomeMetaOf(task()).label}
        </span>
      </Show>
    </>
  );
}

export function TaskRow(props) {
  const task = () => props.task || {};
  // 5-column list/group/archive rows reserve the last column for 提示; project detail
  // (fromProject) uses a 4-column grid and keeps 等你签收 after the status pill + outcome
  // in the meta line, exactly as before.
  const alignedHints = () => !props.fromProject;
  const hasHint = () => task().status === 'awaiting_signoff' || task().status === 'archived' || Boolean(outcomeMetaOf(task()));
  const railState = (role) => {
    const st = task().status;
    if (st === 'archived') return 'archived';
    if (st === 'building' && role === 'builder') return 'active';
    if (st === 'reviewing' && role === 'reviewer') return 'active';
    if (st === 'testing' && role === 'tester') return 'active';
    if (['awaiting_signoff', 'done'].includes(st)) return 'done';
    if (st === 'reviewing' && role === 'builder') return 'done';
    if (st === 'testing' && ['builder', 'reviewer'].includes(role)) return 'done';
    if (st === 'failed' && role === 'builder') return 'failed';
    return 'todo';
  };
  return (
    <button type="button" class={`task-row ${task().status === 'archived' ? 'is-archived' : ''}`} onClick={() => props.navigate(taskHref(task().code || task().id, task().group_id, props.fromProject || null, props.fromArchived ? 1 : null))}>
      <div class="task-row-main">
        <div class="task-row-top">
          <span class="task-code">{task().code}</span>
          <span class={`task-wf wf-${task().workflow || 'standard'}`} title={`工作流：${wfNameOf(task())}`}>
            <Icon name="Workflow" size={12} />{wfLabelOf(task())}
          </span>
          <Show when={projectTagVisible(task())}>
            <span class={`task-project-tag ${projectTone(task())}`} title={task().projectId ? `项目：${task().projectName}${task().e2eMode === 'deploy' ? ' · 测试环境部署后验收' : ' · 本地全栈联调'}` : task().projectSource === 'pending' ? 'Puck 正在识别任务所属项目' : '未识别到所属项目，可在任务详情指定'}>
              <Icon name="Blocks" size={12} />{projectLabelOf(task())}
            </span>
          </Show>
          <StatusPill status={task().status} label={task().statusLabel} size="sm" />
          <Show when={!alignedHints()}>
            <Show when={task().status === 'awaiting_signoff'}><span class="task-note">等你签收</span></Show>
            <Show when={task().status === 'archived'}>
              <span class="task-note is-archived"><Icon name="Archive" size={11} /> 只读留档</span>
            </Show>
          </Show>
          <Show when={alignedHints() && hasHint()}>
            <div class="task-hints"><TaskHintBadges task={task()} /></div>
          </Show>
        </div>
        <div class="task-title">{task().title}</div>
        <div class="task-meta">
          <span>{task().requester_name || '—'} 发起</span>
          <Show when={task().status === 'archived'} fallback={<span>{fmtRelative(task().updated_at)}更新</span>}>
            <span>归档于 {fmtTime(archivedAtOf(task()), true)}</span>
          </Show>
          <span>{task().deliverables || 0} 个交付文件</span>
          <Show when={!alignedHints() && outcomeMetaOf(task())}>
            <span class={`task-outcome is-${outcomeMetaOf(task()).tone}`} title={`诊断结论：${outcomeMetaOf(task()).label}`}>
              <Icon name={outcomeMetaOf(task()).icon} size={12} />{outcomeMetaOf(task()).label}
            </span>
          </Show>
        </div>
      </div>
      <div class="task-row-right">
        <div class="task-rail-mini">
          <For each={taskRoles(task())}>
            {(role) => <span class={`rail-dot rail-${railState(role)} rail-${role}`} title={`${ROLE_META[role].label} · ${railState(role)}`} />}
          </For>
        </div>
        <Icon name="ChevronRight" size={17} class="task-chev" />
      </div>
    </button>
  );
}

// ===========================================================================
// 已归档 — dedicated read-only page (archived tasks are hidden from regular views)
// ===========================================================================
const ARCHIVE_VIEWS = [
  { id: 'list', label: '列表', icon: 'List' },
  { id: 'board', label: '看板', icon: 'Columns3' },
  { id: 'group', label: '分组', icon: 'ListTree' },
];
const ARCHIVE_SORTS = [
  { id: 'archived', label: '最近归档' },
  { id: 'created', label: '最新创建' },
  { id: 'oldest', label: '最早创建' },
  { id: 'title', label: '标题 A→Z' },
];
const ARCHIVE_GROUP_BYS = [
  { id: 'project', label: '项目' },
  { id: 'from', label: '归档前状态' },
  { id: 'workflow', label: '流程类型' },
];
const ARCHIVE_VIEW_KEY = 'puck.archived.view';
const ARCHIVE_SORT_KEY = 'puck.archived.sort';
const ARCHIVE_GROUP_BY_KEY = 'puck.archived.groupby';
const ARCHIVE_VIEW_IDS = ARCHIVE_VIEWS.map((v) => v.id);
const ARCHIVE_SORT_IDS = ARCHIVE_SORTS.map((s) => s.id);
const ARCHIVE_GROUP_BY_IDS = ARCHIVE_GROUP_BYS.map((g) => g.id);
const archivedTimeOf = (t) => Number(archivedAtOf(t) || t?.updated_at || 0);
// 归档前状态 buckets: 已签收 (done) / 已停止 (cancelled) / 其他 (mid-flight or legacy archived rows).
const ARCHIVE_FROM_META = {
  done: { label: '已签收', icon: 'CircleCheck', tone: 'green' },
  cancelled: { label: '已停止', icon: 'Square', tone: 'slate' },
  other: { label: '其他', icon: 'Archive', tone: 'slate' },
};
const ARCHIVE_FROM_ORDER = ['done', 'cancelled', 'other'];
const archiveFromKey = (t) => {
  const v = archivedFromOf(t);
  return v === 'done' ? 'done' : v === 'cancelled' ? 'cancelled' : 'other';
};
const archiveProjectKey = (t) => t.projectId || (t.projectSource === 'pending' ? '__pending' : '__none');

export function ArchivedView(props) {
  const api = useApi('/api/tasks?archived=1', props.tick);
  const data = () => api.data();
  // Contract: ?archived=1 returns archived only; filtering defensively keeps this page
  // read-only archive-only even if an older server ignores the query parameter.
  const tasks = () => (data()?.tasks || []).filter((t) => t.status === 'archived');
  const archiveDays = () => {
    const n = Number(props.autoArchiveDays);
    return Number.isFinite(n) && n >= 1 && n <= 365 ? Math.round(n) : 7;
  };
  const [query, setQuery] = createSignal('');
  const [fromFilter, setFromFilter] = createSignal('all');
  const [wfFilter, setWfFilter] = createSignal('all');
  const [projectFilter, setProjectFilter] = createSignal('all');
  const [sort, setSort] = createSignal(readPref(ARCHIVE_SORT_KEY, 'archived', ARCHIVE_SORT_IDS));
  // No 卡片 view on the archived page either; a persisted "card" falls back to 列表.
  const [view, setView] = createSignal(readPref(ARCHIVE_VIEW_KEY, 'list', ARCHIVE_VIEW_IDS));
  const [groupBy, setGroupBy] = createSignal(readPref(ARCHIVE_GROUP_BY_KEY, 'project', ARCHIVE_GROUP_BY_IDS));
  const [collapsed, setCollapsed] = createSignal({});

  const fromOptions = createMemo(() => {
    const present = new Set(tasks().map(archiveFromKey));
    return ['all', 'done', 'cancelled', ...(present.has('other') || fromFilter() === 'other' ? ['other'] : [])];
  });
  const fromLabel = (key) => key === 'all' ? '全部' : (ARCHIVE_FROM_META[key]?.label || key);

  const wfOptions = createMemo(() => {
    const present = new Set(tasks().map((t) => t.workflow || 'standard'));
    const ids = [...WF_ORDER.filter((id) => present.has(id)), ...[...present].filter((id) => !WF_ORDER.includes(id))];
    if (wfFilter() !== 'all' && !ids.includes(wfFilter())) ids.push(wfFilter());
    return ids;
  });
  const wfOptionLabel = (id) => WF_FALLBACK[id] || tasks().find((t) => (t.workflow || 'standard') === id)?.workflowLabel || id;

  const projectOptions = createMemo(() => {
    const map = new Map();
    for (const t of tasks()) {
      const key = archiveProjectKey(t);
      if (!map.has(key)) map.set(key, key === '__pending' ? '识别中' : key === '__none' ? '未归属' : (t.projectName || '项目'));
    }
    const out = [...map.entries()].map(([key, label]) => ({ key, label }));
    if (projectFilter() !== 'all' && !out.some((p) => p.key === projectFilter())) {
      out.push({ key: projectFilter(), label: projectFilter() === '__pending' ? '识别中' : projectFilter() === '__none' ? '未归属' : projectFilter() });
    }
    return out;
  });
  const showProjectFilter = () => projectOptions().length > 1 || projectFilter() !== 'all';

  const baseFiltered = createMemo(() => {
    const q = query().trim().toLowerCase();
    return tasks().filter((t) => {
      if (wfFilter() !== 'all' && (t.workflow || 'standard') !== wfFilter()) return false;
      if (projectFilter() !== 'all' && archiveProjectKey(t) !== projectFilter()) return false;
      if (q && !(`${t.code || ''} ${t.title || ''} ${t.requester_name || ''} ${t.projectName || ''} ${wfLabelOf(t)} ${wfNameOf(t)} ${outcomeLabelOf(t)} ${t.statusLabel || ''} ${archivedFromOf(t) || ''}`.toLowerCase().includes(q))) return false;
      return true;
    });
  });
  const visible = createMemo(() => {
    const mode = sort();
    const compare = mode === 'created' ? (a, b) => (b.created_at || 0) - (a.created_at || 0)
      : mode === 'oldest' ? (a, b) => (a.created_at || 0) - (b.created_at || 0)
        : mode === 'title' ? (a, b) => String(a.title || '').localeCompare(String(b.title || ''), 'zh-Hans-CN')
          : (a, b) => archivedTimeOf(b) - archivedTimeOf(a);
    return baseFiltered().filter((t) => fromFilter() === 'all' || archiveFromKey(t) === fromFilter()).sort(compare);
  });
  const hasFilter = () => fromFilter() !== 'all' || wfFilter() !== 'all' || projectFilter() !== 'all' || !!query().trim();
  const clearFilters = () => { setFromFilter('all'); setWfFilter('all'); setProjectFilter('all'); setQuery(''); };
  const changeView = (id) => { setView(id); savePref(ARCHIVE_VIEW_KEY, id); };
  const changeSort = (id) => { setSort(id); savePref(ARCHIVE_SORT_KEY, id); };
  const changeGroupBy = (id) => { setGroupBy(id); setCollapsed({}); savePref(ARCHIVE_GROUP_BY_KEY, id); };

  const boardCols = createMemo(() => {
    const f = fromFilter();
    const keys = f === 'all'
      ? ARCHIVE_FROM_ORDER.filter((key) => baseFiltered().some((t) => archiveFromKey(t) === key))
      : [f];
    return keys.map((key) => ({
      ...(ARCHIVE_FROM_META[key] || ARCHIVE_FROM_META.other), key,
      items: visible().filter((t) => archiveFromKey(t) === key),
    }));
  });
  const boardSelectedEmpty = () => view() === 'board' && fromFilter() !== 'all' && baseFiltered().length > 0 && visible().length === 0;
  const showEmptyPanel = () => visible().length === 0 && !boardSelectedEmpty();

  const grouped = createMemo(() => {
    const items = visible();
    if (groupBy() === 'project') {
      const map = new Map();
      for (const t of items) {
        const key = archiveProjectKey(t);
        if (!map.has(key)) map.set(key, {
          key, label: t.projectId ? (t.projectName || '未命名项目') : (t.projectSource === 'pending' ? '识别中…' : '未归属项目'),
          icon: 'Blocks', tone: t.e2eMode === 'deploy' ? 'violet' : t.e2eMode === 'local' ? 'teal' : 'slate', sub: '', items: [],
        });
        map.get(key).items.push(t);
      }
      return [...map.values()].sort((a, b) => (a.key === '__none' || a.key === '__pending' ? 1 : 0) - (b.key === '__none' || b.key === '__pending' ? 1 : 0) || String(a.label).localeCompare(String(b.label), 'zh-Hans-CN'));
    }
    if (groupBy() === 'from') {
      return ARCHIVE_FROM_ORDER.map((key) => {
        const meta = ARCHIVE_FROM_META[key];
        return { key, label: meta.label, icon: meta.icon, tone: meta.tone, sub: key === 'other' ? '归档前非已签收 / 已停止' : '', items: items.filter((t) => archiveFromKey(t) === key) };
      }).filter((g) => g.items.length > 0);
    }
    const map = new Map();
    for (const t of items) {
      const id = t.workflow || 'standard';
      if (!map.has(id)) map.set(id, {
        key: id, label: WF_FALLBACK[id] || wfLabelOf(t), icon: 'Workflow',
        tone: wfToneOf(id),
        sub: wfNameOf(t) === (WF_FALLBACK[id] || wfLabelOf(t)) ? '' : wfNameOf(t), items: [],
      });
      map.get(id).items.push(t);
    }
    return [...map.values()].sort((a, b) => { const ai = WF_ORDER.indexOf(a.key); const bi = WF_ORDER.indexOf(b.key); return (ai < 0 ? 99 : ai) - (bi < 0 ? 99 : bi); });
  });
  const groupCollapsed = (key) => Boolean(collapsed()[groupBy() + ':' + key]);
  const toggleGroup = (key) => { const k = groupBy() + ':' + key; setCollapsed({ ...collapsed(), [k]: !collapsed()[k] }); };

  return (
    <div class="view archived-view" data-testid="archived-view">
      <div class="page-head archived-page-head">
        <div>
          <h1>已归档</h1>
          <p class="page-desc">已签收 / 已停止超过 {archiveDays()} 天自动归档；只读留档。</p>
        </div>
      </div>

      <section class="archive-page-note" aria-label="归档说明">
        <span class="archive-page-note-ico"><Icon name="Archive" size={17} /></span>
        <div>
          <b>自动归档 · 只读留档</b>
          <p>超过 {archiveDays()} 天自动归档（设置 → 工作空间设置可调）；默认不出现在任务列表与待办，仅可查看过程记录与交付物。</p>
        </div>
      </section>

      <Show when={data()} fallback={api.loading() ? <div class="archived-loading"><Spinner label="读取已归档任务…" /></div> : <ErrorBox message={api.error()} onRetry={api.refetch} />}>
        <section class="card artlib-bar archived-toolbar" aria-label="已归档任务筛选与展现方式">
          <div class="filter-row archived-filter-row" role="group" aria-label="按归档前状态筛选">
            <span class="archived-filter-label"><Icon name="History" size={13} /> 归档前状态</span>
            <For each={fromOptions()}>
              {(key) => (
                <button type="button" class={`filter-pill archived-from-pill ${fromFilter() === key ? 'is-on' : ''}`} data-from={key} aria-pressed={fromFilter() === key} onClick={() => setFromFilter(key)}>
                  {fromLabel(key)}
                </button>
              )}
            </For>
          </div>
          <div class="filter-row archived-filter-row" role="group" aria-label="按工作流类型筛选">
            <span class="archived-filter-label"><Icon name="Workflow" size={13} /> 工作流类型</span>
            <button type="button" class={`filter-pill archived-wf-pill ${wfFilter() === 'all' ? 'is-on' : ''}`} data-wf="all" aria-pressed={wfFilter() === 'all'} onClick={() => setWfFilter('all')}>全部</button>
            <For each={wfOptions()}>
              {(id) => (
                <button type="button" class={`filter-pill archived-wf-pill wf-${id} ${wfFilter() === id ? 'is-on' : ''}`} data-wf={id} aria-pressed={wfFilter() === id} onClick={() => setWfFilter(id)}>
                  {wfOptionLabel(id)}
                </button>
              )}
            </For>
          </div>
          <Show when={showProjectFilter()}>
            <div class="filter-row archived-filter-row" role="group" aria-label="按项目筛选">
              <span class="archived-filter-label"><Icon name="Blocks" size={13} /> 项目</span>
              <button type="button" class={`filter-pill archived-project-pill ${projectFilter() === 'all' ? 'is-on' : ''}`} data-project="all" aria-pressed={projectFilter() === 'all'} onClick={() => setProjectFilter('all')}>全部</button>
              <For each={projectOptions()}>
                {(p) => (
                  <button type="button" class={`filter-pill archived-project-pill ${projectFilter() === p.key ? 'is-on' : ''}`} data-project={p.key} aria-pressed={projectFilter() === p.key} onClick={() => setProjectFilter(p.key)}>
                    {p.label}
                  </button>
                )}
              </For>
            </div>
          </Show>
          <div class="artlib-bar-row">
            <div class="artlib-search">
              <Icon name="Search" size={15} />
              <input type="search" placeholder="搜索已归档任务编号 / 标题 / 发起人 / 项目…" value={query()} onInput={(e) => setQuery(e.currentTarget.value)} aria-label="搜索已归档任务" />
              <Show when={query()}>
                <button type="button" class="artlib-search-x" aria-label="清空搜索" onClick={() => setQuery('')}><Icon name="X" size={13} /></button>
              </Show>
            </div>
            <div class="artlib-field">
              <span>排序</span>
              <SelectMenu value={sort()} onChange={changeSort} options={ARCHIVE_SORTS.map((s) => ({ value: s.id, label: s.label }))} ariaLabel="排序方式" />
            </div>
            <div class="artlib-viewswitch" role="group" aria-label="已归档任务展现形式">
              <For each={ARCHIVE_VIEWS}>
                {(v) => (
                  <button type="button" class={view() === v.id ? 'is-on' : ''} aria-pressed={view() === v.id} aria-label={v.label} onClick={() => changeView(v.id)}>
                    <Icon name={v.icon} size={15} /><span>{v.label}</span>
                  </button>
                )}
              </For>
            </div>
          </div>
          <Show when={view() === 'group'}>
            <div class="tasks-groupby-row archived-groupby-row" role="group" aria-label="分组方式">
              <span class="archived-filter-label"><Icon name="ListTree" size={13} /> 分组方式</span>
              <For each={ARCHIVE_GROUP_BYS}>
                {(g) => (
                  <button type="button" class={`filter-pill archived-groupby-pill ${groupBy() === g.id ? 'is-on' : ''}`} data-groupby={g.id} aria-pressed={groupBy() === g.id} onClick={() => changeGroupBy(g.id)}>
                    {g.label}
                  </button>
                )}
              </For>
            </div>
          </Show>
          <Show when={hasFilter()}>
            <div class="artlib-bar-meta archived-filter-meta">
              <span>已应用筛选</span>
              <button type="button" class="artlib-clear" onClick={clearFilters}><Icon name="X" size={12} /> 清空筛选</button>
            </div>
          </Show>
        </section>

        <Show when={!showEmptyPanel()} fallback={
          <Panel class="archived-empty-panel">
            <EmptyState icon={<Icon name="Archive" size={22} />} title={hasFilter() ? '没有匹配的已归档任务' : '还没有已归档任务'}
              action={hasFilter() ? <div class="empty-actions"><button type="button" class="btn btn-primary" onClick={clearFilters}><Icon name="X" size={14} /> 清空筛选</button></div> : undefined}>
              {hasFilter() ? '换个筛选条件或关键词试试。' : `已签收或已停止超过 ${archiveDays()} 天的任务会自动归档到这里；也可以在任务详情点「归档任务」手动归档。归档后仅保留过程记录与交付物，不可再继续执行。`}
            </EmptyState>
          </Panel>
        }>
          <Show when={view() === 'list'}>
            <Panel class="tasks-panel archived-list-panel">
              <div class="task-list">
                <div class="task-list-head" aria-hidden="true"><span>任务编号</span><span>流程类型</span><span>所属项目</span><span>状态</span><span>提示</span></div>
                <For each={visible()}>{(t) => <TaskRow task={t} navigate={props.navigate} fromArchived />}</For>
              </div>
            </Panel>
          </Show>

          <Show when={view() === 'board'}>
            <div class="task-flow-head archived-board-head">
              <div class="task-flow-heading">
                <span class="task-flow-title"><Icon name="History" size={14} /> 归档前状态</span>
                <span class="task-flow-sub">按任务归档前的最后状态分列{fromFilter() !== 'all' ? ` · 仅显示「${fromLabel(fromFilter())}」` : ''}</span>
              </div>
              <div class="task-flow-head-right">
                <button type="button" class="text-link task-flow-list-link" onClick={() => changeView('list')}><Icon name="List" size={13} /> 列表查看</button>
              </div>
            </div>
            <div class={`archived-board task-flow-board ${boardCols().length === 1 ? 'is-focused' : ''}`} role="group" aria-label="按归档前状态查看已归档任务">
              <For each={boardCols()}>
                {(col) => (
                  <section class={`task-board-col card is-${col.tone || 'slate'}`} aria-label={`${col.label}任务`} data-from={col.key}>
                    <header class="task-board-head">
                      <span class="task-board-title"><span class={`task-board-ico is-${col.tone || 'slate'}`}><Icon name={col.icon} size={14} /></span>{col.label}</span>
                    </header>
                    <Show when={col.items.length > 0} fallback={
                      <div class="task-board-empty">
                        <span class="task-board-empty-ico"><Icon name={col.icon} size={18} /></span>
                        <b>暂无任务</b>
                        <span class="task-board-empty-hint">归档前状态为「{col.label}」的归档任务会出现在这里。</span>
                      </div>
                    }>
                      <div class="task-board-list">
                        <For each={col.items}>{(t) => <TaskCard task={t} navigate={props.navigate} fromArchived compact />}</For>
                      </div>
                    </Show>
                  </section>
                )}
              </For>
            </div>
          </Show>

          <Show when={view() === 'group'}>
            <div class="task-groups archived-groups">
              <For each={grouped()}>
                {(g) => (
                  <section class={`task-group-card tone-${g.tone || 'slate'}`} aria-label={`${g.label} 分组`}>
                    <button type="button" class="task-group-head" aria-expanded={!groupCollapsed(g.key)} onClick={() => toggleGroup(g.key)}>
                      <span class="task-group-chev"><Icon name={groupCollapsed(g.key) ? 'ChevronRight' : 'ChevronDown'} size={16} /></span>
                      <span class={`task-group-icon is-${g.tone || 'slate'}`}><Icon name={g.icon} size={16} /></span>
                      <span class="task-group-title"><b>{g.label}</b><Show when={g.sub}><em>{g.sub}</em></Show></span>
                      <span class="task-group-hint">{groupCollapsed(g.key) ? '展开' : '收起'}</span>
                    </button>
                    <Show when={!groupCollapsed(g.key)}>
                      <div class="task-group-list">
                        <For each={g.items}>{(t) => <TaskRow task={t} navigate={props.navigate} fromArchived />}</For>
                      </div>
                    </Show>
                  </section>
                )}
              </For>
            </div>
          </Show>
        </Show>
      </Show>
    </div>
  );
}

const ACTIVITY_ICONS = {
  task_created: 'Sparkles', run_started: 'LoaderCircle', run_completed: 'CheckCircle2', review_result: 'ShieldCheck',
  test_result: 'ShieldCheck', delivered: 'PackageCheck', signed: 'BadgeCheck', failed: 'AlertTriangle',
  user_input: 'MessageCircle', handoff: 'GitBranch', session_created: 'Layers', cancelled: 'Square', needs_input: 'HelpCircle',
  run_failed: 'AlertTriangle', panel_action: 'Activity', interrupted: 'AlertTriangle',
  title_refined: 'Sparkles',
  archived: 'Archive', archive: 'Archive', archive_cancel: 'Archive', task_archived: 'Archive',
};

export function ActivityFeed(props) {
  const items = () => props.items || [];
  return (
    <Show when={items().length > 0} fallback={<div class="muted-note">{props.empty || '还没有动态'}</div>}>
      <div class={`activity-feed ${props.compact ? 'is-compact' : ''}`}>
        <For each={items()}>
          {(e) => {
            const cls = ['failed', 'run_failed', 'interrupted'].includes(e.type) ? 'is-fail'
              : ['delivered', 'signed', 'review_result', 'test_result', 'run_completed'].includes(e.type) ? 'is-ok'
                : ['handoff', 'user_input', 'needs_input', 'archive_cancel'].includes(e.type) ? 'is-warn' : '';
            return (
              <div class={`activity-item ${cls}`}>
                <span class="activity-icon"><Icon name={ACTIVITY_ICONS[e.type] || 'Activity'} size={13} class={e.type === 'run_started' && !props.readOnly ? 'spin' : ''} /></span>
                <div class="activity-body">
                  <div class="activity-text" title={e.text || e.type}>{e.text || e.type}</div>
                  <div class="activity-meta">
                    <Show when={e.task_code && props.onClickTask}>
                      <button type="button" class="link-btn" onClick={() => props.onClickTask?.(e.task_code)}>{e.task_code}</button>
                    </Show>
                    <span>{fmtTime(e.created_at, true)}</span>
                  </div>
                </div>
              </div>
            );
          }}
        </For>
      </div>
    </Show>
  );
}

// ===========================================================================
// Tasks list — filters + search + sort + list / card / board views
// ===========================================================================
const VIEWS = [
  { id: 'list', label: '列表', icon: 'List' },
  { id: 'board', label: '看板', icon: 'Columns3' },
  { id: 'group', label: '分组', icon: 'ListTree' },
];
const GROUP_BYS = [
  { id: 'project', label: '按项目' },
  { id: 'status', label: '按状态' },
  { id: 'workflow', label: '按流程类型' },
];
const GROUP_BY_KEY = 'puck.tasks.groupby';
const GROUP_BY_IDS = GROUP_BYS.map((g) => g.id);
const SORTS = [
  { id: 'updated', label: '最近更新' },
  { id: 'created', label: '最新创建' },
  { id: 'oldest', label: '最早创建' },
  { id: 'title', label: '标题 A→Z' },
];
const VIEW_KEY = 'puck.tasks.view';
const SORT_KEY = 'puck.tasks.sort';
const VIEW_IDS = VIEWS.map((v) => v.id);
const SORT_IDS = SORTS.map((s) => s.id);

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

const isActive = (t) => ['queued', 'building', 'reviewing', 'testing'].includes(t.status);
const isAttention = (t) => ['failed', 'needs_input'].includes(t.status);
const FLOW_COL_KEYS = ['active', 'awaiting_signoff', 'attention'];
const TERMINAL_COL_KEYS = ['done', 'cancelled'];
const ENDED_PAGE_SIZE = 8;
const FLOW_EMPTY_HINT = {
  active: '新任务开始执行后会出现在这里。',
  awaiting_signoff: '交付完成、等待你验收的任务会出现在这里。',
  attention: '失败或等待你确认的任务会出现在这里。',
};
const ENDED_EMPTY_HINT = {
  done: '签收交付的任务会出现在这里。',
  cancelled: '中途停止的任务会出现在这里。',
};
const inFilter = (t, f) => {
  if (f === 'all') return true;
  if (f === 'active') return isActive(t);
  if (f === 'attention') return isAttention(t);
  return t.status === f;
};

const ROLE_RAIL_STATE = (task, role) => {
  const st = task.status;
  if (st === 'archived') return 'archived';
  if (st === 'building' && role === 'builder') return 'active';
  if (st === 'reviewing' && role === 'reviewer') return 'active';
  if (st === 'testing' && role === 'tester') return 'active';
  if (['awaiting_signoff', 'done'].includes(st)) return 'done';
  if (st === 'reviewing' && role === 'builder') return 'done';
  if (st === 'testing' && ['builder', 'reviewer'].includes(role)) return 'done';
  if (st === 'failed' && role === 'builder') return 'failed';
  return 'todo';
};

function TaskCard(props) {
  const t = () => props.task || {};
  return (
    <button type="button" class={`task-card ${props.compact ? 'is-compact' : ''} ${t().status === 'archived' ? 'is-archived' : ''}`} onClick={() => props.navigate(taskHref(t().code || t().id, t().group_id, props.fromProject || null, props.fromArchived ? 1 : null))}>
      <div class="task-card-top">
        <span class="task-code">{t().code}</span>
        <span class={`task-wf wf-${t().workflow || 'standard'}`} title={`工作流：${wfNameOf(t())}`}>
          <Icon name="Workflow" size={12} />{wfLabelOf(t())}
        </span>
        <Show when={projectTagVisible(t())}>
          <span class={`task-project-tag ${projectTone(t())}`} title={t().projectId ? `项目：${t().projectName}` : '项目未归属/识别中'}>
            <Icon name="Blocks" size={12} />{projectLabelOf(t())}
          </span>
        </Show>
        <StatusPill status={t().status} label={t().statusLabel} size="sm" />
        <Show when={t().status === 'archived'}>
          <span class="task-note is-archived"><Icon name="Archive" size={11} /> 只读留档</span>
        </Show>
        <Icon name="ChevronRight" size={15} class="task-card-chev" />
      </div>
      <div class="task-card-title">{t().title}</div>
      <div class="task-card-meta">
        <span>{t().requester_name || '—'} 发起</span>
        <Show when={t().status === 'archived'} fallback={<span>{fmtRelative(t().updated_at)}更新</span>}>
          <span>归档于 {fmtTime(archivedAtOf(t()), true)}</span>
        </Show>
        <Show when={outcomeMetaOf(t())}>
          <span class={`task-outcome is-${outcomeMetaOf(t()).tone}`} title={`诊断结论：${outcomeMetaOf(t()).label}`}>
            <Icon name={outcomeMetaOf(t()).icon} size={12} />{outcomeMetaOf(t()).label}
          </span>
        </Show>
      </div>
      <div class="task-card-foot">
        <span class="task-card-files"><Icon name="FileText" size={12} /> {t().deliverables || 0} 个交付文件</span>
        <div class="task-rail-mini">
          <For each={taskRoles(t())}>
            {(role) => <span class={`rail-dot rail-${ROLE_RAIL_STATE(t(), role)} rail-${role}`} title={`${ROLE_META[role].label} · ${ROLE_RAIL_STATE(t(), role)}`} />}
          </For>
        </div>
      </div>
    </button>
  );
}

const BOARD_COLS = [
  { key: 'active', label: '进行中', icon: 'LoaderCircle', tone: 'blue', statuses: ['queued', 'building', 'reviewing', 'testing'] },
  { key: 'awaiting_signoff', label: '待签收', icon: 'BadgeCheck', tone: 'amber', statuses: ['awaiting_signoff'] },
  { key: 'attention', label: '需处理', icon: 'TriangleAlert', tone: 'red', statuses: ['failed', 'needs_input'] },
  { key: 'done', label: '已签收', icon: 'CircleCheck', tone: 'green', statuses: ['done'] },
  { key: 'cancelled', label: '已停止', icon: 'Square', tone: 'slate', statuses: ['cancelled'] },
];
// Board view splits statuses into a wide 3-column flow board (进行中 / 待签收 / 需处理)
// and a full-width 已结束任务 tray (已签收 / 已停止). Archived tasks live on their own page.
const FLOW_COLS = BOARD_COLS.filter((c) => FLOW_COL_KEYS.includes(c.key));
const TERMINAL_COLS = BOARD_COLS.filter((c) => TERMINAL_COL_KEYS.includes(c.key));

export function TasksView(props) {
  const api = useApi('/api/tasks', props.tick);
  const data = () => api.data();
  const allowed = ['all', 'active', 'awaiting_signoff', 'done', 'attention', 'cancelled'];
  const [filter, setFilter] = createSignal(allowed.includes(props.initialStatus) ? props.initialStatus : 'all');
  const [wfFilter, setWfFilter] = createSignal('all');
  const [projectFilter, setProjectFilter] = createSignal('all');
  const [query, setQuery] = createSignal('');
  // No 卡片 view anymore; a persisted "card" preference falls back to 列表 via readPref's allow-list.
  const [view, setView] = createSignal(readPref(VIEW_KEY, 'list', VIEW_IDS));
  const [sort, setSort] = createSignal(readPref(SORT_KEY, 'updated', SORT_IDS));
  const [groupBy, setGroupBy] = createSignal(readPref(GROUP_BY_KEY, 'project', GROUP_BY_IDS));
  const [collapsed, setCollapsed] = createSignal({});
  const [endedTab, setEndedTab] = createSignal('done');
  const [endedExpanded, setEndedExpanded] = createSignal(false);
  // ≤640 only: the 任务状态 / 工作流类型 / 项目 rows collapse behind a "筛选 N" toggle so the
  // first task card fits in the first screen (M17). Desktop ignores this signal and always
  // shows every row (the panel is `display: contents` above 640px, toggle/summary hidden).
  const [filtersOpen, setFiltersOpen] = createSignal(false);
  // /api/tasks excludes archived by default; keep regular views defensive too (已归档 has its own page).
  const tasks = () => (data()?.tasks || []).filter((t) => t.status !== 'archived');
  const archiveDays = () => {
    const n = Number(props.autoArchiveDays);
    return Number.isFinite(n) && n >= 1 && n <= 365 ? Math.round(n) : 7;
  };

  const filters = createMemo(() => [
    ['all', '全部', tasks().length],
    ['active', '进行中', tasks().filter(isActive).length],
    ['awaiting_signoff', '待签收', tasks().filter((t) => t.status === 'awaiting_signoff').length],
    ['attention', '需处理', tasks().filter(isAttention).length],
    ['done', '已签收', tasks().filter((t) => t.status === 'done').length],
    ['cancelled', '已停止', tasks().filter((t) => t.status === 'cancelled').length],
  ]);

  // wf / project / search filters shared by flow columns and the ended tray. Tab counts and
  // tray items use this list (ignoring the status filter); flow columns add the status filter.
  const baseFiltered = createMemo(() => {
    const q = query().trim().toLowerCase();
    return tasks().filter((t) => {
      if (wfFilter() !== 'all' && (t.workflow || 'standard') !== wfFilter()) return false;
      if (projectFilter() !== 'all') {
        const pk = t.projectId || (t.projectSource === 'pending' ? '__pending' : '__none');
        if (pk !== projectFilter()) return false;
      }
      if (q && !(`${t.code || ''} ${t.title || ''} ${t.requester_name || ''} ${wfLabelOf(t)} ${wfNameOf(t)} ${outcomeLabelOf(t)} ${t.projectName || ''}`.toLowerCase().includes(q))) return false;
      return true;
    });
  });
  const filtered = createMemo(() => baseFiltered().filter((t) => inFilter(t, filter())));

  // Workflow-type filter options with counts across the current task list. All six known
  // types stay visible (0-count included) so the filter also documents the available types
  // (标准交付 → 开发 → 评审 → 文档 / 方案 / 操作 → 快速问答 → 定位 / 排查); unknown/custom ids appended.
  const wfFilters = createMemo(() => {
    const counts = {};
    for (const t of tasks()) { const id = t.workflow || 'standard'; counts[id] = (counts[id] || 0) + 1; }
    const ids = [...new Set([...WF_ORDER, ...Object.keys(counts).filter((id) => !WF_ORDER.includes(id)), ...(wfFilter() !== 'all' ? [wfFilter()] : [])])];
    const labelOf = (id) => WF_FALLBACK[id] || tasks().find((t) => (t.workflow || 'standard') === id)?.workflowLabel || id;
    return [['all', '全部', tasks().length], ...ids.map((id) => [id, labelOf(id), counts[id] || 0])];
  });

  const projectFilters = createMemo(() => {
    const counts = new Map();
    for (const t of tasks()) {
      const key = t.projectId || (t.projectSource === 'pending' ? '__pending' : '__none');
      counts.set(key, (counts.get(key) || 0) + 1);
    }
    const out = [...counts.entries()].map(([key, n]) => {
      const sample = tasks().find((t) => (t.projectId || (t.projectSource === 'pending' ? '__pending' : '__none')) === key);
      return [key, key === '__pending' ? '识别中' : key === '__none' ? '未归属' : (sample?.projectName || '项目'), n];
    });
    return [['all', '全部', tasks().length], ...out];
  });

  // Values currently narrowing the list in the collapsible rows, rendered as removable
  // chips in the compact mobile summary and counted by the "筛选 N" toggle. Search has its
  // own visible input + clear button, so it is not part of this count.
  const activeFilterChips = createMemo(() => {
    const out = [];
    if (filter() !== 'all') out.push({ key: 'status', label: filters().find(([k]) => k === filter())?.[1] || filter(), clear: () => setFilter('all') });
    if (wfFilter() !== 'all') out.push({ key: 'workflow', label: wfFilters().find(([k]) => k === wfFilter())?.[1] || wfFilter(), clear: () => setWfFilter('all') });
    if (projectFilter() !== 'all') out.push({ key: 'project', label: projectFilters().find(([k]) => k === projectFilter())?.[1] || '项目', clear: () => setProjectFilter('all') });
    return out;
  });

  const compareTasks = (a, b) => {
    const mode = sort();
    const compare = {
      updated: (a, b) => (b.updated_at || 0) - (a.updated_at || 0),
      created: (a, b) => (b.created_at || 0) - (a.created_at || 0),
      oldest: (a, b) => (a.created_at || 0) - (b.created_at || 0),
      title: (a, b) => String(a.title || '').localeCompare(String(b.title || ''), 'zh-Hans-CN'),
    }[mode] || ((a, b) => (b.updated_at || 0) - (a.updated_at || 0));
    return compare(a, b);
  };
  const visible = createMemo(() => [...filtered()].sort(compareTasks));
  const sortedBase = createMemo(() => [...baseFiltered()].sort(compareTasks));

  const grouped = createMemo(() => {
    const items = visible();
    if (groupBy() === 'project') {
      const map = new Map();
      for (const t of items) {
        const key = t.projectId || (t.projectSource === 'pending' ? '__pending' : '__none');
        if (!map.has(key)) map.set(key, {
          key, label: t.projectName || (t.projectSource === 'pending' ? '识别中…' : '未归属项目'),
          icon: 'Blocks', tone: t.e2eMode === 'deploy' ? 'violet' : t.e2eMode === 'local' ? 'teal' : 'slate',
          sub: t.projectId ? '' : (t.projectSource === 'pending' ? '等待 Puck 自动识别' : '可在任务详情指定所属项目'), items: [],
        });
        map.get(key).items.push(t);
      }
      return [...map.values()].sort((a, b) => (a.key === '__none' || a.key === '__pending' ? 1 : 0) - (b.key === '__none' || b.key === '__pending' ? 1 : 0) || String(a.label).localeCompare(String(b.label), 'zh-Hans-CN'));
    }
    if (groupBy() === 'status') {
      return BOARD_COLS.map((col) => ({ key: col.key, label: col.label, icon: col.icon, tone: col.tone, sub: '', items: items.filter((t) => col.statuses.includes(t.status)) })).filter((g) => g.items.length > 0);
    }
    // workflow type
    const map = new Map();
    for (const t of items) {
      const id = t.workflow || 'standard';
      if (!map.has(id)) map.set(id, { key: id, label: WF_FALLBACK[id] || wfLabelOf(t), icon: 'Workflow', tone: wfToneOf(id), sub: wfNameOf(t) === (WF_FALLBACK[id] || wfLabelOf(t)) ? '' : wfNameOf(t), items: [] });
      map.get(id).items.push(t);
    }
    return [...map.values()].sort((a, b) => { const ai = WF_ORDER.indexOf(a.key); const bi = WF_ORDER.indexOf(b.key); return (ai < 0 ? 99 : ai) - (bi < 0 ? 99 : bi); });
  });
  const groupCollapsed = (key) => Boolean(collapsed()[groupBy() + ':' + key]);
  const toggleGroup = (key) => { const k = groupBy() + ':' + key; setCollapsed({ ...collapsed(), [k]: !collapsed()[k] }); };

  const isTerminalFilter = () => TERMINAL_COL_KEYS.includes(filter());
  const isFlowFilter = () => FLOW_COL_KEYS.includes(filter());
  const showFlowBoard = () => filter() === 'all' || isFlowFilter();
  const showEndedTray = () => filter() === 'all' || isTerminalFilter();
  const activeEndedTab = () => isTerminalFilter() ? filter() : endedTab();
  const flowCols = createMemo(() => {
    const f = filter();
    const cols = f === 'all' ? FLOW_COLS : (FLOW_COL_KEYS.includes(f) ? FLOW_COLS.filter((c) => c.key === f) : []);
    return cols.map((col) => ({ ...col, items: visible().filter((t) => col.statuses.includes(t.status)) }));
  });
  const flowTotal = () => flowCols().reduce((n, c) => n + c.items.length, 0);
  const flowFilterLabel = () => ({ active: '进行中', awaiting_signoff: '待签收', attention: '需处理' }[filter()] || '');
  // Tab counts ignore the global status filter but respect wf/project/search (baseFiltered).
  const endedTabs = createMemo(() => TERMINAL_COLS.map((col) => {
    const items = sortedBase().filter((t) => col.statuses.includes(t.status));
    return { ...col, items, count: items.length };
  }));
  const endedCurrent = () => endedTabs().find((c) => c.key === activeEndedTab()) || endedTabs()[0];
  const endedItems = () => endedCurrent()?.items || [];
  const endedVisible = () => endedExpanded() ? endedItems() : endedItems().slice(0, ENDED_PAGE_SIZE);
  const endedRemaining = () => Math.max(0, endedItems().length - ENDED_PAGE_SIZE);
  const endedTotal = () => endedTabs().reduce((n, c) => n + c.count, 0);
  const hasBaseFilter = () => wfFilter() !== 'all' || projectFilter() !== 'all' || !!query().trim();
  const endedEmptyHint = () => {
    const label = endedCurrent()?.label || '';
    if (hasBaseFilter()) return `当前筛选条件下没有${label}的任务，试试调整筛选条件。`;
    return ENDED_EMPTY_HINT[activeEndedTab()] || '';
  };
  function selectEndedTab(status) {
    setEndedExpanded(false);
    if (isTerminalFilter()) {
      // Terminal filter: the tray tab IS the global status filter, so toolbar pills stay in sync.
      if (filter() !== status) setFilter(status);
    } else if (endedTab() !== status) {
      setEndedTab(status);
    }
  }
  // Any filter / search / sort / tab change resets the ended tray to its 8-card window.
  createEffect(on(
    () => [filter(), wfFilter(), projectFilter(), query(), sort(), endedTab()],
    () => setEndedExpanded(false),
    { defer: true },
  ));

  const hasFilter = () => filter() !== 'all' || wfFilter() !== 'all' || projectFilter() !== 'all' || !!query().trim();
  const clearFilters = () => { setFilter('all'); setWfFilter('all'); setProjectFilter('all'); setQuery(''); };
  const changeView = (id) => { setView(id); savePref(VIEW_KEY, id); };
  const changeSort = (id) => { setSort(id); savePref(SORT_KEY, id); };

  return (
    <Show when={data()} fallback={api.loading() ? <div class="view"><Spinner /></div> : <div class="view"><ErrorBox message={api.error()} onRetry={api.refetch} /></div>}>
      <div class={`view tasks-view ${view() === 'board' ? 'is-board' : ''}`}>
        <div class="page-head"><div><h1>任务</h1></div></div>

        <section class="card artlib-bar tasks-toolbar" aria-label="任务筛选与展现方式">
          {/* Mobile-only compact filter bar (hidden ≥641px): toggle + active-filter summary.
              The three filter rows below remain the single source of truth and are always
              expanded on desktop. */}
          <div class="tasks-filter-compact">
            <button type="button" class="tasks-filter-toggle" data-testid="tasks-filter-toggle"
              aria-expanded={filtersOpen()} aria-controls="tasks-filter-panel"
              title={filtersOpen() ? '收起任务状态 / 工作流类型 / 项目筛选' : '展开任务状态 / 工作流类型 / 项目筛选'}
              onClick={() => setFiltersOpen((v) => !v)}>
              <span class="tasks-filter-toggle-label">筛选 <span class={`tasks-filter-toggle-count ${activeFilterChips().length > 0 ? 'is-active' : ''}`}>{activeFilterChips().length}</span></span>
              <Icon name={filtersOpen() ? 'ChevronUp' : 'ChevronDown'} size={15} class="tasks-filter-toggle-chev" />
            </button>
            <Show when={activeFilterChips().length > 0}>
              <div class="tasks-active-summary" data-testid="tasks-active-summary" role="group" aria-label="当前已选筛选条件">
                <div class="tasks-active-chips">
                  <For each={activeFilterChips()}>
                    {(c, i) => (
                      <>
                        <Show when={i() > 0}><span class="tasks-active-sep" aria-hidden="true">·</span></Show>
                        <button type="button" class={`tasks-active-chip is-${c.key}`} onClick={c.clear}
                          aria-label={`取消筛选：${c.label}`} title={`点此取消「${c.label}」`}>
                          <span class="tasks-active-chip-label">{c.label}</span><Icon name="X" size={11} />
                        </button>
                      </>
                    )}
                  </For>
                </div>
                <button type="button" class="tasks-active-clear" onClick={clearFilters}>清空</button>
              </div>
            </Show>
          </div>
          <div class="tasks-filter-panel" id="tasks-filter-panel" classList={{ 'is-open': filtersOpen() }}>
            <div class="filter-row tasks-filter-row" role="group" aria-label="按状态筛选">
              <span class="tasks-wf-filter-label"><Icon name="ListTodo" size={13} /> 任务状态</span>
              <For each={filters()}>
                {([key, label, count]) => (
                  <button type="button" class={`filter-pill ${filter() === key ? 'is-on' : ''}`} aria-pressed={filter() === key} onClick={() => setFilter(key)}>
                    {label}<span>{count}</span>
                  </button>
                )}
              </For>
            </div>
            <div class="filter-row tasks-wf-filter-row" role="group" aria-label="按工作流类型筛选">
              <span class="tasks-wf-filter-label"><Icon name="Workflow" size={13} /> 工作流类型</span>
              <For each={wfFilters()}>
                {([key, label, count]) => (
                  <button type="button" class={`filter-pill wf-filter-pill wf-${key === 'all' ? 'all' : key} ${wfFilter() === key ? 'is-on' : ''}`}
                    aria-pressed={wfFilter() === key} onClick={() => setWfFilter(key)}>
                    {label}<span>{count}</span>
                  </button>
                )}
              </For>
            </div>
            <Show when={projectFilters().length > 2}>
              <div class="filter-row tasks-wf-filter-row tasks-project-filter-row" role="group" aria-label="按项目筛选">
                <span class="tasks-wf-filter-label"><Icon name="Blocks" size={13} /> 项目</span>
                <For each={projectFilters()}>
                  {([key, label, count]) => (
                    <button type="button" class={`filter-pill project-filter-pill ${projectFilter() === key ? 'is-on' : ''}`}
                      aria-pressed={projectFilter() === key} onClick={() => setProjectFilter(key)}>
                      {label}<span>{count}</span>
                    </button>
                  )}
                </For>
              </div>
            </Show>
          </div>
          <div class="artlib-bar-row">
            <div class="artlib-search">
              <Icon name="Search" size={15} />
              <input type="search" placeholder="搜索任务编号 / 标题 / 发起人 / 项目…" value={query()} onInput={(e) => setQuery(e.currentTarget.value)} aria-label="搜索任务" />
              <Show when={query()}>
                <button type="button" class="artlib-search-x" aria-label="清空搜索" onClick={() => setQuery('')}><Icon name="X" size={13} /></button>
              </Show>
            </div>
            <div class="artlib-field">
              <span>排序</span>
              <SelectMenu value={sort()} onChange={changeSort} options={SORTS.map((s) => ({ value: s.id, label: s.label }))} ariaLabel="排序方式" />
            </div>
            <div class="artlib-viewswitch" role="group" aria-label="展现形式">
              <For each={VIEWS}>
                {(v) => (
                  <button type="button" class={view() === v.id ? 'is-on' : ''} aria-pressed={view() === v.id}
                    aria-label={v.label} onClick={() => changeView(v.id)}>
                    <Icon name={v.icon} size={15} /><span>{v.label}</span>
                  </button>
                )}
              </For>
            </div>
          </div>
          <Show when={view() === 'group'}>
            <div class="tasks-groupby-row" role="group" aria-label="分组方式">
              <span class="tasks-wf-filter-label"><Icon name="ListTree" size={13} /> 分组方式</span>
              <For each={GROUP_BYS}>
                {(g) => (
                  <button type="button" class={`filter-pill groupby-pill ${groupBy() === g.id ? 'is-on' : ''}`} aria-pressed={groupBy() === g.id}
                    onClick={() => { setGroupBy(g.id); savePref(GROUP_BY_KEY, g.id); }}>
                    {g.label}
                  </button>
                )}
              </For>
            </div>
          </Show>
          <div class="artlib-bar-meta">
            <span>
              <Show when={hasFilter()} fallback={<><b>{visible().length}</b> 个任务</>}>
                <b>{visible().length}</b> / {tasks().length} 个任务（已筛选）
              </Show>
              <Show when={filter() === 'attention' && visible().length === 0 && !query().trim()}>
                <span class="artlib-dot">·</span> 当前没有需要你处理的任务
              </Show>
            </span>
            <Show when={hasFilter()}>
              <button type="button" class="artlib-clear" onClick={clearFilters}><Icon name="X" size={12} /> 清空筛选</button>
            </Show>
          </div>
        </section>

        <Show when={view() === 'board' || visible().length > 0} fallback={
          <Panel class="tasks-empty-panel">
            <EmptyState icon={<Icon name="Sparkles" size={20} />} title={query().trim() ? '没有匹配的任务' : filter() === 'all' ? '还没有任务' : '这个筛选下没有任务'}
              action={hasFilter() ? <div class="empty-actions"><button type="button" class="btn btn-primary" onClick={clearFilters}><Icon name="X" size={14} /> 清空筛选</button></div> : undefined}>
              {query().trim() || filter() !== 'all' ? '换个筛选条件或关键词试试；需要发起新任务时，请点击「新建任务」。' : '点击「新建任务」写清目标，Puck 就会按工作流开始执行。'}
            </EmptyState>
          </Panel>
        }>
          <Show when={view() === 'list'}>
            <Panel class="tasks-panel">
              <div class="task-list">
                <div class="task-list-head" aria-hidden="true"><span>任务编号</span><span>流程类型</span><span>所属项目</span><span>状态</span><span>提示</span></div>
                <For each={visible()}>{(t) => <TaskRow task={t} navigate={props.navigate} />}</For>
              </div>
            </Panel>
          </Show>

          <Show when={view() === 'board'}>
            <Show when={showFlowBoard()}>
              <div class="task-flow-head">
                <div class="task-flow-heading">
                  <span class="task-flow-title"><Icon name="Columns3" size={14} /> 流程看板</span>
                  <span class="task-flow-sub">{filter() === 'all' ? '进行中 / 待签收 / 需处理' : `仅显示「${flowFilterLabel()}」`}</span>
                </div>
                <div class="task-flow-head-right">
                  <span class="task-flow-total">共 {flowTotal()} 个</span>
                  <button type="button" class="text-link task-flow-list-link" onClick={() => changeView('list')}><Icon name="List" size={13} /> 列表查看</button>
                </div>
              </div>
              <div class={`task-flow-board ${flowCols().length === 1 ? 'is-focused' : ''}`} role="group" aria-label="流程看板">
                <For each={flowCols()}>
                  {(col) => (
                    <section class={`task-board-col card is-${col.tone}`} aria-label={`${col.label}任务`}>
                      <header class="task-board-head">
                        <span class="task-board-title"><span class={`task-board-ico is-${col.tone}`}><Icon name={col.icon} size={14} /></span>{col.label}</span>
                        <span class="count-chip">{col.items.length} 个</span>
                      </header>
                      <Show when={col.items.length > 0} fallback={
                        <div class="task-board-empty">
                          <span class="task-board-empty-ico"><Icon name={col.icon} size={18} /></span>
                          <b>暂无任务</b>
                          <span class="task-board-empty-hint">{FLOW_EMPTY_HINT[col.key] || '这里还没有任务。'}</span>
                        </div>
                      }>
                        <div class="task-board-list">
                          <For each={col.items}>{(t) => <TaskCard task={t} navigate={props.navigate} compact />}</For>
                        </div>
                      </Show>
                    </section>
                  )}
                </For>
              </div>
            </Show>

            <Show when={showEndedTray()}>
              <section class="task-ended-panel" aria-label="已结束任务">
                <header class="task-ended-head">
                  <div class="task-ended-heading">
                    <span class="task-ended-ico"><Icon name="History" size={16} /></span>
                    <div class="task-ended-headtext">
                      <h2>已结束任务</h2>
                      <span class="task-ended-sub">已签收 / 已停止的任务收在这里，共 {endedTotal()} 个；超过 {archiveDays()} 天会自动移入已归档</span>
                    </div>
                  </div>
                  <div class="task-ended-head-right">
                    <div class="task-ended-tabs" role="tablist" aria-label="已结束任务状态">
                      <For each={endedTabs()}>
                        {(tab) => (
                          <button type="button" role="tab" class={`task-ended-tab is-${tab.tone} ${activeEndedTab() === tab.key ? 'is-on' : ''}`}
                            data-status={tab.key} aria-selected={activeEndedTab() === tab.key} onClick={() => selectEndedTab(tab.key)}>
                            <Icon name={tab.icon} size={13} /><span>{tab.label}</span><em>{tab.count}</em>
                          </button>
                        )}
                      </For>
                    </div>
                    <Show when={endedItems().length > ENDED_PAGE_SIZE}>
                      <span class="task-ended-foot-note">当前显示 {endedVisible().length} / {endedItems().length} 个</span>
                      <button type="button" class="task-ended-more" data-testid="task-ended-toggle" aria-expanded={endedExpanded()} aria-controls="task-ended-grid"
                        title={`当前显示 ${endedVisible().length} / ${endedItems().length} 个${endedCurrent()?.label || ''}任务`}
                        onClick={() => setEndedExpanded((v) => !v)}>
                        <Show when={endedExpanded()} fallback={<><Icon name="ChevronDown" size={14} /> 展开其余 {endedRemaining()} 个</>}>
                          <Icon name="ChevronUp" size={14} /> 收起
                        </Show>
                      </button>
                    </Show>
                  </div>
                </header>
                <Show when={endedItems().length > 0} fallback={
                  <div class="task-ended-empty" role="status">
                    <span class="task-ended-empty-ico"><Icon name={endedCurrent()?.icon || 'History'} size={18} /></span>
                    <div><b>还没有{endedCurrent()?.label || ''}的任务</b><span>{endedEmptyHint()}</span></div>
                  </div>
                }>
                  <div class="task-ended-grid" id="task-ended-grid" role="tabpanel" aria-label={`${endedCurrent()?.label || ''}任务`}>
                    <For each={endedVisible()}>{(t) => <TaskCard task={t} navigate={props.navigate} compact />}</For>
                  </div>
                </Show>
              </section>
            </Show>
          </Show>

          <Show when={view() === 'group'}>
            <div class="task-groups">
              <For each={grouped()}>
                {(g) => (
                  <section class={`task-group-card tone-${g.tone || 'slate'}`} aria-label={`${g.label} 分组`}>
                    <button type="button" class="task-group-head" aria-expanded={!groupCollapsed(g.key)} onClick={() => toggleGroup(g.key)}>
                      <span class="task-group-chev"><Icon name={groupCollapsed(g.key) ? 'ChevronRight' : 'ChevronDown'} size={16} /></span>
                      <span class={`task-group-icon is-${g.tone || 'slate'}`}><Icon name={g.icon} size={16} /></span>
                      <span class="task-group-title"><b>{g.label}</b><Show when={g.sub}><em>{g.sub}</em></Show></span>
                      <span class="task-group-count">{g.items.length}</span>
                      <span class="task-group-hint">{groupCollapsed(g.key) ? '展开' : '收起'}</span>
                    </button>
                    <Show when={!groupCollapsed(g.key)}>
                      <div class="task-group-list">
                        <For each={g.items}>{(t) => <TaskRow task={t} navigate={props.navigate} />}</For>
                      </div>
                    </Show>
                  </section>
                )}
              </For>
            </div>
          </Show>
        </Show>
      </div>
    </Show>
  );
}
