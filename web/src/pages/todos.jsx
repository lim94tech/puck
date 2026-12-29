// 待办：需要人参与的任务及其具体内容。数据来自 /api/todos（待签收 / 待你确认 / 待处理）。
import { createMemo, createSignal, For, Show } from 'solid-js';
import { Icon } from '../components/icons.jsx';
import { EmptyState, ErrorBox, Markdown, PageHead, Spinner } from '../components/ui.jsx';
import { fmtRelative, taskHref, useApi } from '../lib/api.js';

const TODO_KINDS = {
  input: { label: '待你确认', icon: 'MessageCircle', hint: '回复或确认后任务才能继续' },
  signoff: { label: '待签收', icon: 'BadgeCheck', hint: '验收并签收交付物' },
  failed: { label: '待处理', icon: 'AlertTriangle', hint: '任务失败，等待你重试或处理' },
};
const DELIVERABLE_TYPE = { git_branch: 'Git 分支' };
const KIND_FILTERS = [
  { id: 'all', label: '全部待办' },
  { id: 'input', label: '待你确认' },
  { id: 'signoff', label: '待签收' },
  { id: 'failed', label: '待处理' },
];

export function TodosView(props) {
  const api = useApi('/api/todos', props.tick);
  const data = () => api.data() || {};
  const todos = () => data().todos || [];
  const counts = () => data().counts || {};
  const [filter, setFilter] = createSignal('all');
  const visible = createMemo(() => filter() === 'all' ? todos() : todos().filter((t) => t.todoKind === filter()));
  const filterCount = (id) => id === 'all' ? (counts().total || 0) : (counts()[id] || 0);
  const kindMeta = (k) => TODO_KINDS[k] || TODO_KINDS.input;
  function openTodo(t) {
    let href = taskHref(t.code || t.id, t.group_id);
    href += `${href.includes('?') ? '&' : '?'}fromTodo=1`;
    props.navigate(href);
  }

  return (
    <div class="view todos-view">
      <PageHead title="待办" desc="待你确认、待签收、待处理的任务。" />
      <Show when={api.loading() && !api.data()}><Spinner label="读取待办…" /></Show>
      <Show when={api.error()}><ErrorBox message={api.error()} onRetry={api.refetch} /></Show>
      <Show when={api.data()}>
        <div class="todo-filter-row">
          <div class="todo-filter-pills" role="group" aria-label="待办类型筛选">
            <For each={KIND_FILTERS}>{(f) => (
              <button type="button" class={`filter-pill ${filter() === f.id ? 'is-on' : ''}`} aria-pressed={filter() === f.id} onClick={() => setFilter(f.id)}>
                {f.label}<span>{filterCount(f.id)}</span>
              </button>
            )}</For>
          </div>
          <span class="todo-filter-count"><b>{visible().length}</b> 项待办</span>
        </div>

        <Show when={todos().length > 0} fallback={
          <EmptyState icon={<Icon name="CircleCheck" size={30} />} title="没有待办事项">
            现在没有需要你参与的任务。任务需要你确认、签收或处理时会出现在这里。
          </EmptyState>
        }>
          <Show when={visible().length > 0} fallback={<EmptyState icon={<Icon name="CircleCheck" size={26} />} title="这个类型下没有待办">切换到其他类型或查看全部待办。</EmptyState>}>
            <div class="todo-list">
              <For each={visible()}>{(t) => {
                const meta = () => kindMeta(t.todoKind);
                const qs = () => t.todoQuestions || [];
                return (
                  <article class={`todo-item is-${t.todoKind || 'input'}`}>
                    <div class="todo-item-head">
                      <span class={`todo-kind is-${t.todoKind || 'input'}`}><Icon name={meta().icon} size={12} />{t.todoKindLabel || meta().label}</span>
                      <span class="todo-code mono">{t.code}</span>
                      <Show when={t.workflowLabel}><span class={`task-wf task-wf wf-${t.workflow || 'standard'}`}><Icon name="Workflow" size={11} />{t.workflowLabel}</span></Show>
                      <Show when={t.projectName}><span class="task-project-tag"><Icon name="Blocks" size={11} />{t.projectName}</span></Show>
                      <span class="todo-updated"><Icon name="Clock3" size={11} /> {fmtRelative(t.updated_at)}更新</span>
                    </div>
                    <button type="button" class="todo-title-btn" onClick={() => openTodo(t)}>{t.title}</button>
                    <div class="todo-meta">
                      <span><Icon name="User" size={12} /> {t.requester_name || '—'} 发起</span>
                      <Show when={t.todoStageTitle}><span><Icon name="Layers" size={12} /> 当前阶段：{t.todoStageTitle}</span></Show>
                      <span class="todo-hint"><Icon name="Info" size={12} /> {meta().hint}</span>
                    </div>

                    <div class="todo-ask">
                      <div class="todo-ask-label"><Icon name="MessageCircle" size={13} /> 需要你做</div>
                      <Show when={t.todoKind === 'input'}>
                        <Show when={qs().length > 0} fallback={<div class="todo-headline">{t.todoHeadline}</div>}>
                          <For each={qs()}>{(q) => (
                            <div class="todo-question">
                              <div class="todo-q-head">
                                <span class="todo-q-kind">{q.kindLabel}</span>
                                <Show when={q.stageTitle}><span class="todo-q-stage">{q.stageTitle}</span></Show>
                              </div>
                              <div class="todo-q-text">{q.question}</div>
                              <Show when={(q.options || []).length > 0}>
                                <div class="todo-q-options"><span>可回复：</span><For each={q.options}>{(op) => <span class="todo-option">{typeof op === 'string' ? op : JSON.stringify(op)}</span>}</For></div>
                              </Show>
                            </div>
                          )}</For>
                        </Show>
                      </Show>
                      <Show when={t.todoKind === 'signoff'}>
                        <Show when={t.todoSummary}><div class="todo-summary"><Markdown>{t.todoSummary}</Markdown></div></Show>
                        <Show when={(t.todoDeliverables || []).length > 0}>
                          <div class="todo-deliv-row">
                            <For each={(t.todoDeliverables || []).slice(0, 6)}>{(d) => {
                              const base = DELIVERABLE_TYPE[d.type] || d.type || '交付';
                              const extra = d.label && d.label !== base ? d.label : (d.title && d.title !== base ? d.title : '');
                              return <span class="todo-deliv-chip"><Icon name="PackageCheck" size={11} /> {base}{extra ? ` · ${extra}` : ''}</span>;
                            }}</For>
                          </div>
                        </Show>
                      </Show>
                      <Show when={t.todoKind === 'failed'}>
                        <div class="todo-error">{t.todoError || t.todoHeadline || '任务执行失败'}</div>
                      </Show>
                    </div>
                    <div class="todo-foot">
                      <span class="todo-foot-note"><Icon name="ArrowUpRight" size={12} /> 点标题或「去处理」打开任务详情，查看完整上下文并完成确认</span>
                      <button type="button" class="btn btn-primary btn-sm" onClick={() => openTodo(t)}>去处理 <Icon name="ArrowRight" size={14} /></button>
                    </div>
                  </article>
                );
              }}</For>
            </div>
          </Show>
        </Show>
      </Show>
    </div>
  );
}
