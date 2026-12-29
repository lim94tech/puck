// 总览：先看「需要你处理」，再看任务状态、项目进度、最近动态与用量。
import { createMemo, For, Show } from 'solid-js';
import { Icon } from '../components/icons.jsx';
import { ErrorBox, Panel, Spinner } from '../components/ui.jsx';
import { fmtCost, fmtInt, fmtRelative, fmtTokens, taskHref, useApi } from '../lib/api.js';
import { ActivityFeed } from './tasks.jsx';

const TODO_ICON = { input: 'MessageCircle', signoff: 'BadgeCheck', failed: 'TriangleAlert' };
const ROLE_LABEL = { builder: 'Builder', reviewer: 'Reviewer', tester: 'Tester', main: '主 Agent' };

export function Dashboard(props) {
  const api = useApi('/api/overview', props.tick);
  const todosApi = useApi('/api/todos', props.tick);
  const tasksApi = useApi('/api/tasks', props.tick);
  const data = () => api.data();
  const d = () => data() || {};
  const c = () => d().counts || {};
  const allTasks = () => tasksApi.data()?.tasks || [];
  const todos = () => todosApi.data()?.todos || [];
  const groupName = () => { const g = typeof props.activeGroup === 'function' ? props.activeGroup() : props.activeGroup; return g?.name || '当前工作空间'; };
  const groupId = () => { const g = typeof props.activeGroup === 'function' ? props.activeGroup() : props.activeGroup; return g?.id || ''; };
  const todoCount = () => todosApi.data()?.counts?.total ?? c().todo ?? 0;
  const cancelledCount = () => allTasks().filter((t) => t.status === 'cancelled').length;
  const archivedCount = () => c().archived ?? allTasks().filter((t) => t.status === 'archived').length;
  // 归档 / 已停止的任务不再参与交付完成度与项目进度统计（不是 active，也不是 attention）。
  const effectiveTotal = () => Math.max(0, (c().total || 0) - cancelledCount() - archivedCount());
  const donePct = () => effectiveTotal() > 0 ? Math.round(((c().done || 0) / effectiveTotal()) * 100) : 0;

  const statusItems = () => [
    { key: 'active', label: '进行中', count: c().active || 0, tone: 'blue', path: '/tasks?status=active', icon: 'LoaderCircle' },
    { key: 'signoff', label: '待签收', count: c().awaiting_signoff || 0, tone: 'indigo', path: '/tasks?status=awaiting_signoff', icon: 'BadgeCheck' },
    { key: 'attention', label: '需处理', count: (c().needs_input || 0) + (c().failed || 0), tone: 'amber', path: '/tasks?status=attention', icon: 'TriangleAlert' },
    { key: 'done', label: '已签收', count: c().done || 0, tone: 'green', path: '/tasks?status=done', icon: 'CircleCheck' },
  ];

  const projectStats = createMemo(() => {
    const map = new Map();
    for (const t of allTasks()) {
      if (t.status === 'cancelled' || t.status === 'archived') continue;
      const pid = t.projectId || '';
      if (!pid) continue;
      if (!map.has(pid)) map.set(pid, { id: pid, name: t.projectName || '未命名项目', total: 0, done: 0, active: 0, awaiting: 0, attention: 0 });
      const p = map.get(pid); p.total += 1;
      if (t.status === 'done') p.done += 1;
      else if (['queued', 'building', 'reviewing', 'testing'].includes(t.status)) p.active += 1;
      else if (t.status === 'awaiting_signoff') p.awaiting += 1;
      else if (['failed', 'needs_input'].includes(t.status)) p.attention += 1;
    }
    return [...map.values()].sort((a, b) => b.total - a.total || a.name.localeCompare(b.name, 'zh-Hans-CN'));
  });
  const unassignedCount = () => allTasks().filter((t) => !t.projectId && t.status !== 'cancelled' && t.status !== 'archived').length;
  const usage = () => d().usage || {};
  const usageRoles = () => [...(usage().byRole || [])].sort((a, b) => (b.totalTokens || 0) - (a.totalTokens || 0));
  const usagePct = (tokens) => (usage().totalTokens || 0) > 0 ? Math.round(((tokens || 0) / usage().totalTokens) * 100) : 0;

  function openTodo(t) {
    let href = taskHref(t.code || t.id, t.group_id || groupId());
    href += `${href.includes('?') ? '&' : '?'}fromTodo=1`;
    props.navigate(href);
  }

  return (
    <Show when={data()} fallback={api.loading() ? <div class="view"><Spinner /></div> : <div class="view"><ErrorBox message={api.error()} onRetry={api.refetch} /></div>}>
      <div class="view dashboard-view home-view">
        <header class="dash-head">
          <div>
            <h1>总览</h1>
            <p class="home-sub">当前工作空间「{groupName()}」· {c().total || 0} 个任务 · {todoCount()} 项待办</p>
          </div>
        </header>

        <div class="home-top">
          <Panel class="home-todos-card">
            <div class="card-head">
              <div><h2><Icon name="CircleDot" size={15} /> 需要你处理 <span class="home-count">{todoCount()}</span></h2><span class="sub">待你确认、待签收或待处理</span></div>
              <button type="button" class="text-link" onClick={() => props.navigate('/todos')}>全部待办 <Icon name="ChevronRight" size={14} /></button>
            </div>
            <Show when={todos().length > 0} fallback={todosApi.loading() ? <div class="home-loading"><Spinner label="读取待办…" /></div> : <div class="home-empty"><span class="home-empty-ico"><Icon name="CircleCheck" size={19} /></span><div><b>现在没有需要你处理的事</b><span>任务都在自动推进或已完成，有新的待办会出现在这里。</span></div></div>}>
              <div class="home-todo-list">
                <For each={todos().slice(0, 3)}>{(t) => (
                  <button type="button" class={`home-todo is-${t.todoKind || 'input'}`} onClick={() => openTodo(t)}>
                    <span class={`todo-kind is-${t.todoKind || 'input'}`}><Icon name={TODO_ICON[t.todoKind] || 'MessageCircle'} size={12} />{t.todoKindLabel || '待你确认'}</span>
                    <span class="home-todo-main"><b>{t.title}</b><em>{t.todoHeadline}</em></span>
                    <span class="home-todo-meta"><span class="mono">{t.code}</span><Show when={t.projectName}> · {t.projectName}</Show><Show when={t.updated_at}> · {fmtRelative(t.updated_at)}</Show></span>
                    <Icon name="ChevronRight" size={15} class="home-todo-chev" />
                  </button>
                )}</For>
              </div>
            </Show>
          </Panel>

          <Panel class="home-status-card">
            <div class="card-head"><div><h2>任务状态</h2></div><button type="button" class="text-link" onClick={() => props.navigate('/tasks')}>全部任务 <Icon name="ChevronRight" size={14} /></button></div>
            <div class="home-status-grid">
              <For each={statusItems()}>{(x) => (
                <button type="button" class={`home-status-item is-${x.tone}`} onClick={() => props.navigate(x.path)}>
                  <span class="home-status-ico"><Icon name={x.icon} size={14} /></span>
                  <span class="home-status-num">{x.count}</span>
                  <span class="home-status-label">{x.label}</span>
                </button>
              )}</For>
            </div>
            <div class="home-progress">
              <div class="home-progress-head"><span>交付完成度</span><b>{donePct()}%</b></div>
              <div class="home-progress-bar" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow={donePct()}><span style={{ width: `${donePct()}%` }} /></div>
              <div class="home-progress-foot"><span><b>{c().done || 0}</b> 个已签收</span><span>共 <b>{effectiveTotal()}</b> 个未停止任务</span></div>
            </div>
          </Panel>
        </div>

        <div class="home-columns">
          <div class="home-col">
            <Panel class="home-projects-card">
              <div class="card-head">
                <div><h2>项目进度</h2><span class="sub">按项目查看任务完成情况</span></div>
                <button type="button" class="text-link" onClick={() => props.navigate('/projects')}>全部项目 <Icon name="ChevronRight" size={14} /></button>
              </div>
              <Show when={tasksApi.data()} fallback={<div class="home-loading"><Spinner label="读取项目进度…" /></div>}>
                <Show when={projectStats().length > 0} fallback={<div class="home-empty is-compact"><span class="home-empty-ico"><Icon name="Blocks" size={17} /></span><div><b>还没有归属项目的任务</b><span>可在「项目」中维护项目与代码库，新任务会自动归属。</span></div></div>}>
                  <div class="home-project-list">
                    <For each={projectStats()}>{(p) => {
                      const pctDone = () => p.total ? Math.round((p.done / p.total) * 100) : 0;
                      return (
                        <button type="button" class="home-project-row" onClick={() => props.navigate(`/projects/${encodeURIComponent(p.id)}`)}>
                          <span class="home-project-ico"><Icon name="Blocks" size={16} /></span>
                          <span class="home-project-main">
                            <b>{p.name}</b>
                            <span>{p.total} 个任务 · {p.done} 已签收{ p.awaiting ? ` · ${p.awaiting} 待签收` : ''}{ p.active ? ` · ${p.active} 进行中` : ''}{ p.attention ? ` · ${p.attention} 需处理` : ''}</span>
                          </span>
                          <span class="home-project-bar" title={`${p.done} / ${p.total} 已签收`}><span style={{ width: `${pctDone()}%` }} /></span>
                          <span class="home-project-pct">{pctDone()}%</span>
                          <Icon name="ChevronRight" size={14} class="home-project-chev" />
                        </button>
                      );
                    }}</For>
                  </div>
                </Show>
                <Show when={unassignedCount() > 0}>
                  <button type="button" class="home-unassigned" onClick={() => props.navigate('/tasks')}>
                    <Icon name="Blocks" size={13} /><span>未归属项目 <b>{unassignedCount()}</b> 个任务</span><em>可在任务详情指定项目</em><Icon name="ChevronRight" size={13} />
                  </button>
                </Show>
              </Show>
            </Panel>

            <Panel class="home-usage-card">
              <div class="card-head"><div><h2>用量概览</h2><span class="sub">当前工作空间累计消耗</span></div><button type="button" class="text-link" onClick={() => props.navigate('/usage')}>用量明细 <Icon name="ChevronRight" size={14} /></button></div>
              <div class="home-usage-nums">
                <div><span>总 Token</span><b title={fmtInt(usage().totalTokens)}>{fmtTokens(usage().totalTokens)}</b></div>
                <div><span>估算成本</span><b title={fmtCost(usage().costUsd, usage().costCny)}>{fmtCost(usage().costUsd, usage().costCny)}</b></div>
                <div><span>运行次数</span><b>{fmtInt(usage().runs)}</b></div>
              </div>
              <Show when={usageRoles().length > 0}>
                <div class="home-role-list">
                  <For each={usageRoles()}>{(r) => (
                    <div class="home-role-row">
                      <span class={`role-dot is-${r.role}`} /><b>{ROLE_LABEL[r.role] || r.role}</b>
                      <span class="home-role-tokens">{fmtTokens(r.totalTokens)}</span>
                      <span class="home-role-bar"><span style={{ width: `${Math.max(2, usagePct(r.totalTokens))}%` }} /></span>
                      <span class="home-role-pct">{usagePct(r.totalTokens)}%</span>
                    </div>
                  )}</For>
                </div>
              </Show>
            </Panel>
          </div>

          <div class="home-col">
            <Panel class="home-activity-card">
              <div class="card-head"><div><h2>最近动态</h2><span class="sub">来自任务的最新进展</span></div></div>
              <ActivityFeed items={(d().activity || []).slice(0, 8)} compact empty="还没有动态" onClickTask={(code) => props.navigate(taskHref(code, groupId()))} />
            </Panel>
          </div>
        </div>
      </div>
    </Show>
  );
}
