// 执行中：把正在跑的普通任务与定时任务单独列出，直接展示当前 Agent / CLI / 模型 /
// 思考强度 / MCP / Skills，并可一键打开执行过程（trace），不必再进任务列表逐层查找。
import { createSignal, For, Show } from 'solid-js';
import { Icon } from '../components/icons.jsx';
import { EmptyState, ErrorBox, PageHead, Spinner, StatusPill } from '../components/ui.jsx';
import { executorLabel, fmtInt, fmtRelative, roleLabel, taskHref, useApi } from '../lib/api.js';
import { TraceDrawer } from './trace.jsx';

function metaOf(ar) {
  const m = ar?.meta || {};
  return {
    executor: ar?.executor ?? m.executor ?? '',
    model: ar?.model ?? m.model ?? '',
    reasoning: ar?.reasoning ?? m.reasoning ?? null,
    mcpServers: ar?.mcpServers ?? m.mcpServers ?? null,
    skills: ar?.skills ?? m.skills ?? null,
    toolCalls: ar?.toolCalls ?? m.toolCalls ?? null,
    thoughtChars: ar?.thoughtChars ?? m.thoughtChars ?? null,
    metaCaptured: ar?.metaCaptured ?? m.metaCaptured ?? false,
    contextPct: ar?.context_pct ?? ar?.contextPct ?? null,
  };
}

function listText(ar, key) {
  const m = metaOf(ar);
  if (!m.metaCaptured) return '未记录';
  const v = m[key];
  if (!Array.isArray(v)) return '未记录';
  return v.length ? v.join('、') : '无';
}

function reasoningText(ar) {
  const m = metaOf(ar);
  if (!m.metaCaptured) return '未记录';
  return m.reasoning || '默认';
}

function durationText(ms) {
  if (ms == null || !Number.isFinite(Number(ms)) || Number(ms) < 0) return '—';
  const s = Math.max(0, Number(ms) / 1000);
  if (s < 60) return `${Math.round(s)}s`;
  const m = Math.floor(s / 60);
  return `${m}m ${String(Math.round(s % 60)).padStart(2, '0')}s`;
}

function activeDuration(ar) {
  if (!ar?.started_at) return null;
  return Math.max(0, Date.now() - Number(ar.started_at));
}

function ExecLine(props) {
  const ar = () => props.run;
  return (
    <div class="runpage-exec">
      <div class="runpage-exec-head">
        <span class="runpage-role"><Icon name="Bot" size={12} /> {roleLabel(ar().role)}</span>
        <span class="runpage-chip">{executorLabel(metaOf(ar()).executor)}</span>
        <Show when={metaOf(ar()).model}><span class="runpage-chip mono">{metaOf(ar()).model}</span></Show>
        <span class="runpage-chip">思考强度 {reasoningText(ar())}</span>
        <span class="runpage-chip">{metaOf(ar()).toolCalls == null ? '工具 —' : `工具 ${metaOf(ar()).toolCalls} 次`}</span>
        <span class="runpage-chip">思考 {fmtInt(metaOf(ar()).thoughtChars || 0)} 字</span>
        <Show when={metaOf(ar()).contextPct != null}><span class="runpage-chip">上下文 {Number(metaOf(ar()).contextPct).toFixed(1)}%</span></Show>
      </div>
      <div class="runpage-env">
        <span title="本次会话挂载的 MCP；实际调用见执行过程高亮"><b>已挂载 MCP</b>：{listText(ar(), 'mcpServers')}</span>
        <span title="本次会话可用的 Skills；实际调用见执行过程高亮"><b>可用 Skills</b>：{listText(ar(), 'skills')}</span>
      </div>
    </div>
  );
}

export function RunningView(props) {
  const api = useApi('/api/running', props.tick);
  const data = () => api.data() || {};
  const tasks = () => data().tasks || [];
  const scheduleRuns = () => data().scheduleRuns || [];
  const [execRun, setExecRun] = createSignal(null);
  const [execGroup, setExecGroup] = createSignal('');

  function openTrace(run, group) {
    setExecGroup(group || '');
    setExecRun(run);
  }

  return (
    <div class="view running-view">
      <PageHead title="执行中" desc="正在运行的普通任务与定时任务。直接看当前由谁执行、用什么 CLI / 模型 / 思考强度，并可一键打开执行过程。">
        <button type="button" class="btn btn-ghost btn-sm" onClick={() => api.refetch()}>
          <Icon name="RefreshCw" size={14} class={api.loading() ? 'spin' : ''} /> 刷新
        </button>
      </PageHead>

      <Show when={api.error() && !api.data()}>
        <ErrorBox message={api.error()} onRetry={api.refetch} />
      </Show>
      <Show when={api.loading() && !api.data()}>
        <Spinner label="读取执行中的任务…" />
      </Show>

      <Show when={api.data()}>
        <div class="runpage-summary">
          <span><Icon name="LoaderCircle" size={14} class={tasks().length + scheduleRuns().length > 0 ? 'spin' : ''} /> <b>{tasks().length}</b> 个普通任务执行中</span>
          <span><Icon name="CalendarClock" size={14} /> <b>{scheduleRuns().length}</b> 个定时任务执行中</span>
        </div>

        <Show when={tasks().length + scheduleRuns().length > 0} fallback={
          <div class="card runpage-empty">
            <EmptyState icon={<Icon name="Activity" size={20} />} title="当前没有执行中的任务">
              有新任务开始执行时，会实时出现在这里；已完成的进入任务列表与产物库。
            </EmptyState>
          </div>
        }>
          <Show when={tasks().length > 0}>
            <section class="runpage-section" aria-label="普通任务执行中">
              <div class="runpage-section-head"><h2><Icon name="ListTodo" size={15} /> 普通任务</h2><span>{tasks().length} 个</span></div>
              <div class="runpage-list">
                <For each={tasks()}>
                  {(t) => {
                    const ar = () => t.activeRun;
                    return (
                      <article class="runpage-card">
                        <div class="runpage-card-head">
                          <span class="task-code">{t.code}</span>
                          <span class={`task-wf wf-${t.workflow || 'standard'}`}><Icon name="Workflow" size={12} />{t.workflowLabel || t.workflow || '标准交付'}</span>
                          <StatusPill status={t.status} label={t.statusLabel} size="sm" />
                          <Show when={ar()?.started_at}><span class="runpage-elapsed"><Icon name="Clock3" size={12} /> 已执行 {durationText(activeDuration(ar()))}</span></Show>
                        </div>
                        <h2 class="runpage-title"><a href={taskHref(t.code, t.group_id)} onClick={(e) => { e.preventDefault(); props.navigate?.(taskHref(t.code, t.group_id)); }}>{t.title}</a></h2>
                        <div class="runpage-sub">
                          <span><Icon name="User" size={12} /> {t.requester_name || '—'} 发起</span>
                          <span><Icon name="Blocks" size={12} /> {t.projectName || '未归属项目'}</span>
                          <span><Icon name="History" size={12} /> {fmtRelative(t.updated_at)}更新</span>
                        </div>
                        <Show when={ar()} fallback={<div class="runpage-wait"><Icon name="LoaderCircle" size={13} class="spin" /> 等待 Agent 启动（{t.statusLabel || t.status}）…</div>}>
                          {(run) => (
                            <>
                              <ExecLine run={run()} />
                              <div class="runpage-actions">
                                <button type="button" class="btn btn-primary btn-sm" onClick={() => openTrace(run(), t.group_id)}><Icon name="Activity" size={13} /> 查看执行过程</button>
                                <button type="button" class="btn btn-ghost btn-sm" onClick={() => props.navigate?.(taskHref(t.code, t.group_id))}>任务详情 <Icon name="ChevronRight" size={13} /></button>
                              </div>
                            </>
                          )}
                        </Show>
                      </article>
                    );
                  }}
                </For>
              </div>
            </section>
          </Show>

          <Show when={scheduleRuns().length > 0}>
            <section class="runpage-section" aria-label="定时任务执行中">
              <div class="runpage-section-head"><h2><Icon name="CalendarClock" size={15} /> 定时任务</h2><span>{scheduleRuns().length} 个</span></div>
              <div class="runpage-list">
                <For each={scheduleRuns()}>
                  {(r) => (
                    <article class="runpage-card is-schedule">
                      <div class="runpage-card-head">
                        <span class="task-code is-schedule">定时任务</span>
                        <span class="runpage-schedule-name">{r.scheduleName || '定时任务'}</span>
                        <StatusPill status="building" label={r.statusLabel || '运行中'} size="sm" />
                        <Show when={r.startedAt}><span class="runpage-elapsed"><Icon name="Clock3" size={12} /> 已执行 {durationText(activeDuration({ started_at: r.startedAt }))}</span></Show>
                      </div>
                      <h2 class="runpage-title"><a href="#/schedules" onClick={(e) => { e.preventDefault(); props.navigate?.('/schedules'); }}>{r.taskTitle || r.scheduleName || '定时任务执行'}</a></h2>
                      <div class="runpage-sub">
                        <span><Icon name="CalendarClock" size={12} /> {r.scheduleName || '定时任务'}</span>
                        <span><Icon name="User" size={12} /> {r.requesterName || '—'} 发起</span>
                        <span><Icon name="Zap" size={12} /> {r.triggerLabel || '定时触发'} · 计划 {r.scheduledForLabel || '—'}</span>
                      </div>
                      <Show when={r.executionRuns?.length} fallback={<div class="runpage-wait"><Icon name="LoaderCircle" size={13} class="spin" /> Agent 启动中，执行过程稍后出现…</div>}>
                        <For each={r.executionRuns}>
                          {(ar) => (
                            <>
                              <ExecLine run={ar} />
                              <div class="runpage-actions">
                                <button type="button" class="btn btn-primary btn-sm" onClick={() => openTrace(ar, r.taskGroupSlug || r.taskGroupId)}><Icon name="Activity" size={13} /> 查看执行过程</button>
                                <button type="button" class="btn btn-ghost btn-sm" onClick={() => props.navigate?.('/schedules')}>定时任务执行记录 <Icon name="ChevronRight" size={13} /></button>
                              </div>
                            </>
                          )}
                        </For>
                      </Show>
                    </article>
                  )}
                </For>
              </div>
            </section>
          </Show>
        </Show>
      </Show>

      <Show when={execRun()}>
        {(run) => <TraceDrawer run={run} group={execGroup()} onClose={() => setExecRun(null)} />}
      </Show>
    </div>
  );
}
