// 定时任务：列表（左侧任务 + 右侧详情与分页执行记录） + 独立整页编辑器（/schedules/new、/schedules/:id/edit）。
// 定时执行不生成任务卡片：每次运行作为执行记录留在当前任务的详情里，默认每页 8 条。
import { createEffect, createMemo, createSignal, For, Show } from 'solid-js';
import { Icon } from '../components/icons.jsx';
import { EmptyState, ErrorBox, Markdown, PageHead, Panel, SelectMenu, Spinner, Toggle } from '../components/ui.jsx';
import { deleteJson, executorLabel, fmtInt, getJson, postJson, putJson, roleLabel, taskHref, useApi } from '../lib/api.js';
import { TraceDrawer } from './trace.jsx';

const PRESET_ICON = { ai_news: 'Newspaper', weekly_report: 'ClipboardList', follow_up: 'BellRing', custom: 'CalendarClock' };
const WORKFLOWS = [
  ['answer', '快速问答 / 调研'], ['doc', '文档 / 方案'], ['standard', '标准交付'], ['review', '评审 / 巡检'],
];
const WORKFLOW_LABEL = Object.fromEntries(WORKFLOWS);
const RULE_KINDS = [
  ['daily', '每天'], ['workdays', '每个工作日'], ['weekly', '每周固定日'],
  ['weekly_last_workday', '每周最后一个工作日'], ['cron', '自定义 Cron'],
];
const WEEKDAYS = [['1', '周一'], ['2', '周二'], ['3', '周三'], ['4', '周四'], ['5', '周五'], ['6', '周六'], ['7', '周日']];
const WINDOWS = [
  ['last_24h', '过去 24 小时'], ['last_7d', '过去 7 天'], ['this_week', '本周一至触发时刻'],
  ['last_calendar_week', '上一个自然周'], ['none', '不注入统计数据'],
];
const WINDOW_LABEL = Object.fromEntries(WINDOWS);
const TIME_RE = /^([01]?\d|2[0-3]):[0-5]\d$/;

function tplRuleLabel(t) {
  const time = t?.timeOfDay || '';
  switch (t?.ruleKind) {
    case 'daily': return `每天 ${time}`;
    case 'workdays': return `每个工作日 ${time}`;
    case 'weekly': return `每${(WEEKDAYS.find(([v]) => Number(v) === Number(t.weekday || 1)) || ['', '周一'])[1]} ${time}`;
    case 'weekly_last_workday': return `每周最后一个工作日 ${time}`;
    case 'cron': return `Cron ${t.cronExpr || ''}`;
    default: return '';
  }
}

function ruleLabelFrom(kind, time, weekday, cron) {
  switch (kind) {
    case 'daily': return `每天 ${time || '--:--'}`;
    case 'workdays': return `每个工作日 ${time || '--:--'}`;
    case 'weekly': return `每${(WEEKDAYS.find(([v]) => v === String(weekday || 1)) || ['', '周一'])[1]} ${time || '--:--'}`;
    case 'weekly_last_workday': return `每周最后一个工作日 ${time || '--:--'}`;
    case 'cron': return `Cron ${cron || '…'}`;
    default: return '';
  }
}

function countdownText(ts) {
  const ms = Number(ts) - Date.now();
  if (!Number.isFinite(ms)) return '';
  if (ms <= 0) return '即将触发';
  const m = Math.max(1, Math.round(ms / 60000));
  if (m < 60) return `${m} 分钟后`;
  const h = Math.round(m / 60);
  if (h < 48) return `${h} 小时后`;
  return `${Math.round(h / 24)} 天后`;
}

function runIcon(status) {
  return ({ running: 'LoaderCircle', waiting_input: 'MessageCircle', done: 'CircleCheck', failed: 'TriangleAlert', skipped: 'CircleMinus', cancelled: 'Square' })[status] || 'Clock3';
}

function firstLine(text, max = 130) {
  const line = String(text || '').replace(/\*\*/g, '').split('\n').map((x) => x.trim()).find(Boolean) || '';
  return line.length > max ? `${line.slice(0, max - 1)}…` : line;
}

function execReasoning(ar) {
  if (!ar?.metaCaptured) return '未记录';
  return ar.reasoning || '默认';
}

function execNames(ar, key) {
  if (!ar?.metaCaptured) return '未记录';
  const v = ar?.[key];
  if (!Array.isArray(v)) return '未记录';
  return v.length ? v.join('、') : '无';
}

function durationText(ms) {
  if (ms == null || !Number.isFinite(Number(ms))) return '';
  const s = Math.max(0, Number(ms) / 1000);
  if (s < 1) return '<1s';
  if (s < 60) return `${Math.round(s)}s`;
  return `${Math.floor(s / 60)}m ${String(Math.round(s % 60)).padStart(2, '0')}s`;
}

function defaultsFor(preset) {
  const window = preset === 'ai_news' ? 'last_24h' : preset === 'weekly_report' ? 'last_7d' : 'none';
  return {
    window, autoSignoff: preset !== 'follow_up', scope: 'all',
    staleHours: 3, notifyWhenEmpty: false, maxItems: 6,
  };
}

function TemplateCard(props) {
  const t = () => props.tpl;
  return (
    <button type="button" class={`sched-template is-${t().preset} ${props.selected ? 'is-selected' : ''}`} onClick={() => props.onClick?.(t())}
      aria-label={`${props.selected ? '当前场景' : '使用模板'} ${t().name}`} aria-pressed={props.selected ? 'true' : undefined}>
      <span class={`sched-template-icon is-${t().preset}`}><Icon name={t().icon || 'CalendarClock'} size={19} /></span>
      <span class="sched-template-body">
        <span class="sched-template-head"><b>{t().name}</b><em>{tplRuleLabel(t())}</em></span>
        <span class="sched-template-desc">{t().desc}</span>
        <span class="sched-template-foot">
          <span class="sched-template-tags"><For each={t().tags || []}>{(tag) => <i>{tag}</i>}</For></span>
          <span class="sched-template-use">{props.selected ? '已选择' : '使用'} <Icon name={props.selected ? 'Check' : 'ArrowRight'} size={13} /></span>
        </span>
      </span>
    </button>
  );
}

// ---------------------------------------------------------------------------
// 整页编辑器（新建 / 编辑）
// ---------------------------------------------------------------------------
export function ScheduleEditorView(props) {
  const isEdit = () => Boolean(props.scheduleId);
  const api = useApi('/api/schedules', 0);
  const data = () => api.data() || {};
  const groups = () => data().groups || [];
  const templates = () => data().templates || [];
  const [initialized, setInitialized] = createSignal(false);
  const [loadErr, setLoadErr] = createSignal('');
  const [preset, setPreset] = createSignal('custom');

  const [name, setName] = createSignal('');
  const [description, setDescription] = createSignal('');
  const [ruleKind, setRuleKind] = createSignal('daily');
  const [timeOfDay, setTimeOfDay] = createSignal('09:00');
  const [weekday, setWeekday] = createSignal('1');
  const [cronExpr, setCronExpr] = createSignal('');
  const [groupId, setGroupId] = createSignal('default');
  const [projectId, setProjectId] = createSignal('');
  const [workflow, setWorkflow] = createSignal('answer');
  const [prompt, setPrompt] = createSignal('');
  const [outputTemplate, setOutputTemplate] = createSignal('');
  const [titleTemplate, setTitleTemplate] = createSignal('');
  const [options, setOptions] = createSignal(defaultsFor('custom'));
  const [enabled, setEnabled] = createSignal(true);
  const [saving, setSaving] = createSignal(false);
  const [err, setErr] = createSignal('');
  const [preview, setPreview] = createSignal(null);
  const [initialSnap, setInitialSnap] = createSignal('');
  const [initialNextRun, setInitialNextRun] = createSignal('');
  const setOpt = (key, value) => setOptions({ ...options(), [key]: value });

  const reminder = () => preset() === 'follow_up';
  const groupName = () => groups().find((g) => g.id === groupId())?.name || groupId();
  const sceneName = () => templates().find((t) => t.preset === preset())?.name || '自定义任务';
  const sceneDesc = () => templates().find((t) => t.preset === preset())?.desc || '';
  const currentRuleLabel = () => ruleLabelFrom(ruleKind(), timeOfDay(), weekday(), cronExpr());
  const groupOptions = () => groups().map((g) => ({ value: g.id, label: g.name }));
  const workflowOptions = () => WORKFLOWS.filter(([v]) => v !== 'auto').map(([value, label]) => ({ value, label }));
  const ruleOptions = () => RULE_KINDS.map(([value, label]) => ({ value, label }));
  const weekdayOptions = () => WEEKDAYS.map(([value, label]) => ({ value, label }));
  const windowOptions = () => WINDOWS.map(([value, label]) => ({ value, label }));
  const scopeOptions = () => [{ value: 'all', label: '全部工作空间' }, { value: 'group', label: '仅所选工作空间' }];

  const projectsApi = useApi(() => (groupId() ? `/api/projects?group=${encodeURIComponent(groupId())}` : ''), 0);
  const projects = () => projectsApi.data()?.projects || [];
  const projectOptions = () => [{ value: '', label: '不指定项目' }, ...projects().map((p) => ({ value: p.id, label: p.name }))];

  function payload() {
    const rem = reminder();
    return {
      ...(props.scheduleId ? { id: props.scheduleId } : {}),
      name: name().trim(), description: description().trim(), preset: preset(),
      ruleKind: ruleKind(), timeOfDay: timeOfDay().trim(),
      weekday: ruleKind() === 'weekly' ? Number(weekday()) : null,
      cronExpr: ruleKind() === 'cron' ? cronExpr().trim() : '',
      groupId: groupId(), projectId: rem ? '' : projectId(),
      workflow: rem ? '' : workflow(),
      prompt: rem ? '' : prompt(),
      outputTemplate: rem ? '' : outputTemplate(),
      titleTemplate: rem ? '' : titleTemplate(),
      options: {
        window: rem ? 'none' : options().window,
        autoSignoff: !rem,
        scope: options().scope || 'all',
        staleHours: Number(options().staleHours) || 3,
        notifyWhenEmpty: Boolean(options().notifyWhenEmpty),
        maxItems: Number(options().maxItems) || 6,
      },
      enabled: enabled(),
    };
  }

  function initFrom(s, tpl, gs) {
    const p = s?.preset || tpl?.preset || 'custom';
    const opts = { ...defaultsFor(p), ...(tpl?.options || {}), ...(s?.options || {}) };
    setPreset(p);
    setName(s?.name || tpl?.name || '');
    setDescription(s?.description || tpl?.desc || '');
    setRuleKind(s?.ruleKind || tpl?.ruleKind || 'daily');
    setTimeOfDay(s?.timeOfDay || tpl?.timeOfDay || '09:00');
    setWeekday(String(s?.weekday || tpl?.weekday || 1));
    setCronExpr(s?.cronExpr || '');
    setGroupId(s?.groupId || gs[0]?.id || 'default');
    setProjectId(s?.projectId || '');
    const wf = s?.workflow || tpl?.workflow || 'answer';
    setWorkflow(WORKFLOWS.some(([v]) => v === wf) ? wf : 'answer');
    setPrompt(s?.prompt ?? tpl?.prompt ?? '');
    setOutputTemplate(s?.outputTemplate ?? tpl?.outputTemplate ?? '');
    setTitleTemplate(s?.titleTemplate ?? tpl?.titleTemplate ?? '');
    setOptions(opts);
    setEnabled(s ? Boolean(s.enabled) : true);
    setPreview(null);
    setErr('');
    setInitialNextRun(s?.nextRunLabel || '');
    setInitialized(true);
    // snapshot after signals are set
    setTimeout(() => setInitialSnap(JSON.stringify(payload())), 0);
  }

  let lastInitKey = '';
  createEffect(() => {
    const d = api.data();
    if (!d) return;
    const key = `${props.scheduleId || 'new'}:${props.templateKey || ''}`;
    if (lastInitKey === key) return;
    lastInitKey = key;
    if (props.scheduleId) {
      const s = (d.schedules || []).find((x) => x.id === props.scheduleId);
      if (!s) { setLoadErr('定时任务不存在或已删除'); setInitialized(false); return; }
      initFrom(s, null, d.groups || []);
    } else {
      const tpl = (d.templates || []).find((t) => t.preset === (props.templateKey || 'custom')) || (d.templates || []).find((t) => t.preset === 'custom');
      initFrom(null, tpl, d.groups || []);
    }
    setLoadErr('');
  });

  function selectScene(tpl) {
    if (isEdit()) return;
    initFrom(null, tpl, groups());
    lastInitKey = `${props.scheduleId || 'new'}:${props.templateKey || ''}`;
  }

  function validate(p) {
    if (!p.name) return '请填写定时任务名称';
    if (p.ruleKind !== 'cron' && !TIME_RE.test(p.timeOfDay)) return '时间格式应为 HH:MM（例如 09:00）';
    if (p.ruleKind === 'cron' && !p.cronExpr) return '请填写 Cron 表达式（分 时 日 月 周）';
    if (!reminder() && !p.prompt.trim()) return '请填写要交给 Agent 的执行指令';
    if (!p.groupId) return '请选择工作空间';
    return '';
  }

  const dirty = () => Boolean(initialSnap()) && JSON.stringify(payload()) !== initialSnap();

  function cancel() {
    if (dirty() && typeof window !== 'undefined' && !window.confirm('放弃未保存的修改？')) return;
    props.navigate?.('/schedules');
  }

  async function save() {
    if (saving()) return;
    const p = payload();
    const msg = validate(p);
    if (msg) { setErr(msg); return; }
    setSaving(true); setErr('');
    try {
      let r;
      if (isEdit()) r = await putJson(`/api/schedules/${encodeURIComponent(props.scheduleId)}`, p);
      else r = await postJson('/api/schedules', p);
      props.toast?.(isEdit() ? `已保存定时任务「${r.schedule?.name || p.name}」` : `已创建定时任务「${r.schedule?.name || p.name}」`);
      props.navigate?.('/schedules');
    } catch (e) { setErr(e?.message || '保存失败'); }
    finally { setSaving(false); }
  }

  async function doPreview() {
    if (preview()?.loading) return;
    const p = payload();
    const msg = validate(p);
    if (msg) { setErr(msg); return; }
    setErr('');
    setPreview({ loading: true });
    try {
      const r = await postJson('/api/schedules/preview', p);
      setPreview({ loading: false, ...r });
    } catch (e) { setPreview({ loading: false, error: e?.message || '预览失败' }); }
  }

  function onGroupChange(v) {
    setGroupId(v);
    setProjectId('');
  }

  return (
    <div class="view schedule-editor-view">
      <button type="button" class="sched-back-link" onClick={cancel}>
        <Icon name="ArrowLeft" size={14} /> 返回定时任务
      </button>
      <Show when={api.loading() && !api.data()}>
        <Spinner label="读取定时任务配置…" />
      </Show>
      <Show when={api.error()}>
        <ErrorBox message={api.error()} onRetry={api.refetch} />
      </Show>
      <Show when={api.data()}>
        <Show when={!loadErr()} fallback={
          <div>
            <ErrorBox message={loadErr()} />
            <button type="button" class="btn btn-ghost" onClick={() => props.navigate?.('/schedules')}>返回定时任务</button>
          </div>
        }>
          <PageHead eyebrow="定时任务" title={isEdit() ? `编辑 · ${name() || '定时任务'}` : '新建定时任务'}
            desc="按北京时间触发；保存后立即生效。执行结果会直接列在定时任务下方的「执行记录」里，不生成任务卡片，也不进入待办/已归档。">
            <button type="button" class="btn btn-ghost" onClick={cancel} disabled={saving()}>取消</button>
            <button type="button" class="btn btn-primary" onClick={save} disabled={saving() || !initialized()}>
              <Show when={saving()} fallback={<Icon name="Save" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show>
              {isEdit() ? '保存修改' : '创建定时任务'}
            </button>
          </PageHead>

          <Show when={initialized()}>
            <div class="sched-editor-layout">
              <div class="sched-editor-main">
                <Show when={!isEdit()}>
                  <Panel class="sched-scene-panel">
                    <div class="card-head"><div><h2>选择场景</h2><span class="sub">模板会预填触发规则、指令与固定输出模板；选择后仍可修改。</span></div></div>
                    <div class="sched-template-grid sched-scene-grid">
                      <For each={templates()}>
                        {(t) => <TemplateCard tpl={t} selected={preset() === t.preset} onClick={selectScene} />}
                      </For>
                    </div>
                  </Panel>
                </Show>

                <Panel class="sched-form-panel">
                  <div class="card-head"><div><h2>基本信息</h2></div></div>
                  <div class="sched-form-body">
                    <div class="field-row two">
                      <div class="field">
                        <label for="sched-name">名称</label>
                        <input id="sched-name" type="text" maxlength="80" placeholder="例如：每日 AI 资讯日报" value={name()} onInput={(e) => setName(e.currentTarget.value)} />
                      </div>
                      <div class="field">
                        <label for="sched-desc">说明 <span class="optional">可选</span></label>
                        <input id="sched-desc" type="text" maxlength="300" placeholder="一句话说明这个定时任务做什么" value={description()} onInput={(e) => setDescription(e.currentTarget.value)} />
                      </div>
                    </div>
                  </div>
                </Panel>

                <Panel class="sched-form-panel">
                  <div class="card-head"><div><h2>触发规则</h2><span class="sub">北京时间（Asia/Shanghai） · 法定节假日与调休按国务院日历计算</span></div></div>
                  <div class="sched-form-body">
                    <div class={`field-row ${ruleKind() === 'daily' || ruleKind() === 'workdays' || ruleKind() === 'weekly' ? 'three' : 'two'}`}>
                      <div class="field">
                        <label>触发频率</label>
                        <SelectMenu value={ruleKind()} onChange={setRuleKind} options={ruleOptions()} title="触发频率" ariaLabel="触发频率" />
                      </div>
                      <Show when={ruleKind() !== 'cron'}>
                        <div class="field">
                          <label for="sched-time">触发时间</label>
                          <input id="sched-time" class="mono sched-time-input" type="text" inputmode="numeric" maxlength="5" placeholder="09:00" value={timeOfDay()} onInput={(e) => setTimeOfDay(e.currentTarget.value)} />
                        </div>
                      </Show>
                      <Show when={ruleKind() === 'weekly'}>
                        <div class="field">
                          <label>星期</label>
                          <SelectMenu value={weekday()} onChange={setWeekday} options={weekdayOptions()} title="星期" ariaLabel="星期" />
                        </div>
                      </Show>
                      <Show when={ruleKind() === 'cron'}>
                        <div class="field">
                          <label for="sched-cron">Cron 表达式（分 时 日 月 周）</label>
                          <input id="sched-cron" class="mono" type="text" placeholder="30 9 * * 1-5" value={cronExpr()} onInput={(e) => setCronExpr(e.currentTarget.value)} />
                        </div>
                      </Show>
                    </div>
                    <p class="field-hint sched-rule-hint">
                      <Show when={ruleKind() === 'weekly_last_workday'}>按国务院节假日安排（含调休补班）判断当周最后一个工作日；若整周放假则跳过。</Show>
                      <Show when={ruleKind() === 'workdays'}>按国务院节假日安排（含调休补班）跳过法定节假日与周末。</Show>
                      <Show when={ruleKind() === 'cron'}>Cron 按字面星期/日期匹配，不套用节假日日历；示例：<code>30 9 * * 1-5</code> 工作日 09:30。</Show>
                      <Show when={ruleKind() === 'weekly'}>每周固定星期触发，不跳过法定节假日。</Show>
                      <Show when={ruleKind() === 'daily'}>每天触发（含周末与节假日）。</Show>
                    </p>
                  </div>
                </Panel>

                <Panel class="sched-form-panel">
                  <div class="card-head"><div><h2>{reminder() ? '提醒设置' : '执行内容'}</h2></div></div>
                  <div class="sched-form-body">
                    <div class="field-row two">
                      <div class="field">
                        <label>工作空间</label>
                        <SelectMenu value={groupId()} onChange={onGroupChange} options={groupOptions()} title="工作空间" ariaLabel="工作空间" />
                        <span class="field-hint">{reminder() ? '提醒范围可在下方选择全部工作空间或仅所选工作空间。' : '执行结果与交付物会归属到该工作空间。'}</span>
                      </div>
                      <Show when={!reminder()}>
                        <div class="field">
                          <label>所属项目 <span class="optional">可选</span></label>
                          <SelectMenu value={projectId()} onChange={setProjectId} options={projectOptions()} title="所属项目" ariaLabel="所属项目" />
                        </div>
                      </Show>
                      <Show when={reminder()}>
                        <div class="field">
                          <label>巡检范围</label>
                          <SelectMenu value={options().scope || 'all'} onChange={(v) => setOpt('scope', v)} options={scopeOptions()} title="巡检范围" ariaLabel="巡检范围" />
                        </div>
                      </Show>
                    </div>

                    <Show when={!reminder()}>
                      <div class="field-row two">
                        <div class="field">
                          <label>执行工作流</label>
                          <SelectMenu value={workflow()} onChange={setWorkflow} options={workflowOptions()} title="执行工作流" ariaLabel="执行工作流" />
                          <span class="field-hint">定时任务会自动完成并归档，仅支持无需人工确认的工作流。</span>
                        </div>
                        <div class="field">
                          <label>统计窗口</label>
                          <SelectMenu value={options().window || 'none'} onChange={(v) => setOpt('window', v)} options={windowOptions()} title="统计窗口" ariaLabel="统计窗口" />
                          <span class="field-hint">用于 <code>{'{{window_start}}'}</code> / <code>{'{{window_end}}'}</code> 与数据注入；周报场景注入平台任务/待办/运行统计数据。</span>
                        </div>
                      </div>

                      <div class="field">
                        <label for="sched-title-tpl">任务标题模板</label>
                        <input id="sched-title-tpl" type="text" maxlength="120" placeholder="{{schedule_name}} · {{date}}" value={titleTemplate()} onInput={(e) => setTitleTemplate(e.currentTarget.value)} />
                        <span class="field-hint">固定标题不会随进展被 AI 改写；支持 <code>{'{{date}}'}</code>、<code>{'{{date_compact}}'}</code>、<code>{'{{week_start}}'}</code>、<code>{'{{week_end}}'}</code>、<code>{'{{schedule_name}}'}</code>、<code>{'{{owner_name}}'}</code>。</span>
                      </div>

                      <div class="field">
                        <label for="sched-prompt">执行指令（交给 Agent 的提示词）</label>
                        <textarea id="sched-prompt" rows={9} placeholder="例如：检索过去 24 小时的 AI 行业资讯并按模板写入 answer.md" value={prompt()} onInput={(e) => setPrompt(e.currentTarget.value)} />
                        <span class="field-hint">可用变量：<code>{'{{date}}'}</code>、<code>{'{{date_compact}}'}</code>、<code>{'{{window_start}}'}</code>、<code>{'{{window_end}}'}</code>、<code>{'{{week_start}}'}</code>、<code>{'{{week_end}}'}</code>、<code>{'{{schedule_name}}'}</code>、<code>{'{{owner_name}}'}</code>、<code>{'{{data}}'}</code>。</span>
                      </div>

                      <div class="field">
                        <label for="sched-output-tpl">固定输出模板 <span class="optional">作为必须遵守的结构注入</span></label>
                        <textarea id="sched-output-tpl" class="sched-template-textarea" rows={11} placeholder="**【值班问题】**&#10;暂无&#10;&#10;**【本周工作】**&#10;-专项&#10;1. **项目名**&#10;   a. 事项，结果/阶段，下一步&#10;&#10;-非专项&#10;1. **平台/职责**&#10;   a. 事项，结果/阶段&#10;&#10;**【下周计划】**&#10;1. 可交付事项" value={outputTemplate()} onInput={(e) => setOutputTemplate(e.currentTarget.value)} />
                        <span class="field-hint">每次运行都会把模板附在指令末尾；可编辑模板内容，但建议保留稳定的章节结构。</span>
                      </div>
                    </Show>

                    <Show when={reminder()}>
                      <p class="field-hint sched-reminder-intro">平台直接检查并记录：待你签收、待你确认/回复、失败待处理、运行中卡住的任务；不调用模型，速度快、结果确定。</p>
                      <div class="field-row three">
                        <div class="field">
                          <label for="sched-stale">卡住阈值（小时）</label>
                          <input id="sched-stale" type="number" min="1" max="168" value={options().staleHours ?? 3} onInput={(e) => setOpt('staleHours', Number(e.currentTarget.value))} />
                          <span class="field-hint">运行中任务超过该时长无更新则提醒。</span>
                        </div>
                        <div class="field">
                          <label for="sched-max">每类最多展示（条）</label>
                          <input id="sched-max" type="number" min="1" max="20" value={options().maxItems ?? 6} onInput={(e) => setOpt('maxItems', Number(e.currentTarget.value))} />
                          <span class="field-hint">超出部分合并为「另有 N 项」。</span>
                        </div>
                        <div class="field">
                          <label>当前巡检范围</label>
                          <div class="sched-readonly-box"><Icon name="Search" size={13} />{(options().scope || 'all') === 'group' ? `仅 ${groupName()}` : '全部工作空间'}</div>
                        </div>
                      </div>
                      <div class="toggle-block">
                        <Toggle checked={Boolean(options().notifyWhenEmpty)} onChange={(v) => setOpt('notifyWhenEmpty', v)} label="没有待跟进事项时也发一条确认" hint="关闭时：没有事项就不打扰（执行记录仍会记为已完成）。" />
                      </div>
                    </Show>
                  </div>
                </Panel>

                <Panel class="sched-form-panel">
                  <div class="card-head"><div><h2>状态</h2></div></div>
                  <div class="sched-form-body">
                    <Toggle checked={enabled()} onChange={setEnabled} label="启用此定时任务" hint="暂停后保留配置与执行记录；重新启用会从下一个触发点开始。" />
                  </div>
                </Panel>

                <Show when={err()}><div class="form-warn" role="alert"><Icon name="AlertTriangle" size={14} /> {err()}</div></Show>
              </div>

              <aside class="sched-editor-side" aria-label="配置摘要与预览">
                <div class="card sched-side-card">
                  <div class="sched-side-scene">
                    <span class={`sched-template-icon is-${preset()}`}><Icon name={PRESET_ICON[preset()] || 'CalendarClock'} size={19} /></span>
                    <div><b>{sceneName()}</b><em>{reminder() ? '平台提醒 · 不调用模型' : `Agent 任务 · ${WORKFLOW_LABEL[workflow()] || workflow()}`}</em></div>
                  </div>
                  <dl class="sched-side-dl">
                    <div><dt>触发规则</dt><dd>{currentRuleLabel()}</dd></div>
                    <div><dt>时区</dt><dd>北京时间（Asia/Shanghai）</dd></div>
                    <div><dt>下次触发</dt><dd>{preview()?.nextRunLabel || initialNextRun() || '保存后按规则计算'}</dd></div>
                    <div><dt>工作空间</dt><dd>{groupName()}</dd></div>
                    <div><dt>落点</dt><dd>执行记录（不生成任务卡片）</dd></div>
                    <Show when={!reminder()}><div><dt>统计窗口</dt><dd>{WINDOW_LABEL[options().window] || '不注入统计数据'}</dd></div></Show>
                  </dl>
                  <div class="sched-side-actions">
                    <button type="button" class="btn btn-soft" onClick={doPreview} disabled={Boolean(preview()?.loading) || saving()}>
                      <Show when={preview()?.loading} fallback={<Icon name="Eye" size={14} />}><Icon name="LoaderCircle" size={14} class="spin" /></Show>
                      {reminder() ? '预览提醒内容' : '预览生成指令'}
                    </button>
                    <button type="button" class="btn btn-primary" onClick={save} disabled={saving()}>
                      <Show when={saving()} fallback={<Icon name="Save" size={14} />}><Icon name="LoaderCircle" size={14} class="spin" /></Show>
                      {isEdit() ? '保存修改' : '创建定时任务'}
                    </button>
                  </div>
                  <Show when={preview() && !preview().loading}>
                    <Show when={preview().error} fallback={
                      <div class="sched-preview-box" role="status">
                        <Show when={preview().mode === 'reminder'} fallback={
                          <>
                            <div class="sched-preview-label">标题：{preview().title}</div>
                            <pre>{preview().prompt}</pre>
                          </>
                        }>
                          <Show when={preview().empty} fallback={
                            <>
                              <div class="sched-preview-label">提醒预览（不会触发执行）</div>
                              <Markdown>{preview().digest}</Markdown>
                            </>
                          }>
                            <div class="sched-preview-empty"><Icon name="CircleCheck" size={15} /> 当前没有待跟进事项；按「无事项不打扰」设置，本次不会记录提醒内容。</div>
                          </Show>
                        </Show>
                      </div>
                    }>
                      <div class="form-warn"><Icon name="AlertTriangle" size={14} /> {preview().error}</div>
                    </Show>
                  </Show>
                  <p class="sched-side-note"><Icon name="Info" size={13} /> 执行结果直接列在定时任务下方的「执行记录」中；不创建任务卡片，不进入待办 / 任务 / 已归档，也不占产物库。</p>
                </div>
              </aside>
            </div>
          </Show>
        </Show>
      </Show>
    </div>
  );
}
// ---------------------------------------------------------------------------
// 列表页：左侧任务列表 + 右侧任务详情与分页执行记录
// ---------------------------------------------------------------------------
const RUNS_PAGE = 8;
const RUN_FILTERS = [
  ['done', '已完成'], ['failed', '失败'], ['skipped', '已跳过'], ['cancelled', '已停止'],
  ['waiting_input', '等待确认'], ['running', '运行中'],
];
const LIST_FILTERS = [['all', '全部'], ['on', '启用'], ['off', '暂停']];

function pagerItems(page, pages) {
  if (pages <= 7) return Array.from({ length: pages }, (_, i) => i + 1);
  const picks = [...new Set([1, pages, page - 1, page, page + 1])]
    .filter((p) => p >= 1 && p <= pages).sort((a, b) => a - b);
  const out = [];
  let prev = 0;
  for (const p of picks) {
    if (prev && p - prev > 1) out.push(`gap-${p}`);
    out.push(p);
    prev = p;
  }
  return out;
}

export function SchedulesView(props) {
  const api = useApi('/api/schedules', props.tick || 0);
  const data = () => api.data() || {};
  const schedules = () => data().schedules || [];
  const stats = () => data().stats || {};
  const nextSchedule = () => schedules().find((s) => s.id === stats().nextScheduleId) || null;

  const [selectedId, setSelectedId] = createSignal(null);
  const [listFilter, setListFilter] = createSignal('all');
  const [mobileDetail, setMobileDetail] = createSignal(false);
  const [busy, setBusy] = createSignal('');
  const [deleteTarget, setDeleteTarget] = createSignal(null);
  const [deleteBusy, setDeleteBusy] = createSignal('');

  const [runs, setRuns] = createSignal([]);
  const [runsTotal, setRunsTotal] = createSignal(0);
  const [runsCounts, setRunsCounts] = createSignal({});
  const [runsPage, setRunsPage] = createSignal(1);
  const [runsStatus, setRunsStatus] = createSignal('');
  const [runsNonce, setRunsNonce] = createSignal(0);
  const [runsLoading, setRunsLoading] = createSignal(false);
  const [runsError, setRunsError] = createSignal('');
  const [expandedRun, setExpandedRun] = createSignal(null);
  const [execRun, setExecRun] = createSignal(null);
  const [execGroup, setExecGroup] = createSignal('');

  const total = () => Number(stats().total ?? schedules().length);
  const enabledCount = () => Number(stats().enabled ?? 0);
  const failed24h = () => Number(stats().failed24h ?? 0);
  const filteredSchedules = createMemo(() => {
    const f = listFilter();
    if (f === 'on') return schedules().filter((s) => s.enabled);
    if (f === 'off') return schedules().filter((s) => !s.enabled);
    return schedules();
  });
  const selected = createMemo(() => schedules().find((s) => s.id === selectedId()) || null);
  const runsPages = () => Math.max(1, Math.ceil(runsTotal() / RUNS_PAGE));
  const modeLabel = () => {
    const s = selected();
    if (!s) return '';
    return s.mode === 'reminder' ? '平台提醒' : (WORKFLOW_LABEL[s.workflow] || '快速问答 / 调研');
  };
  const scopeInfo = () => {
    const s = selected();
    if (!s) return { k: '', v: '', sub: '' };
    const opts = s.options || {};
    if (s.mode === 'reminder') {
      return {
        k: '巡检范围',
        v: opts.scope === 'group' ? '仅所选工作空间' : '全部工作空间',
        sub: `卡住阈值 ${Number(opts.staleHours) || 3} 小时`,
      };
    }
    return { k: '统计窗口', v: WINDOW_LABEL[opts.window] || '不注入统计数据', sub: '结果记入执行记录' };
  };

  function resetRunsView() {
    setDeleteTarget(null);
    setExpandedRun(null);
    setExecRun(null);
    setExecGroup('');
    setRunsPage(1);
    setRunsStatus('');
    setRuns([]);
    setRunsTotal(0);
    setRunsCounts({});
  }

  function selectSchedule(id, opts = {}) {
    setDeleteTarget(null);
    if (selectedId() !== id) {
      resetRunsView();
      setSelectedId(id);
    }
    if (opts.openMobile) setMobileDetail(true);
  }

  function changeListFilter(f) {
    setListFilter(f);
    const list = schedules().filter((s) => f === 'all' || (f === 'on' ? s.enabled : !s.enabled));
    if (list.length && !list.some((s) => s.id === selectedId())) selectSchedule(list[0].id);
    if (!list.length) setMobileDetail(false);
  }

  // Keep a valid selection when tasks load / change / are deleted.
  createEffect(() => {
    const list = schedules();
    if (!list.length) {
      setSelectedId(null);
      setMobileDetail(false);
      setRuns([]);
      setRunsTotal(0);
      setRunsCounts({});
      return;
    }
    const cur = selectedId();
    if (!cur || !list.some((s) => s.id === cur)) {
      const next = filteredSchedules()[0] || list[0];
      if (next && next.id !== cur) {
        resetRunsView();
        setSelectedId(next.id);
      }
    }
  });

  // Load one page of runs for the selected task.
  let runsSeq = 0;
  let lastRunsId = '';
  createEffect(() => {
    const id = selectedId();
    const page = runsPage();
    const status = runsStatus();
    runsNonce();
    if (!id) {
      runsSeq++;
      setRuns([]); setRunsTotal(0); setRunsCounts({}); setRunsLoading(false); setRunsError('');
      lastRunsId = '';
      return;
    }
    if (lastRunsId !== id) {
      lastRunsId = id;
      setRuns([]); setRunsTotal(0); setRunsCounts({});
    }
    const seq = ++runsSeq;
    setRunsLoading(true); setRunsError('');
    const offset = (page - 1) * RUNS_PAGE;
    let url = `/api/schedules/${encodeURIComponent(id)}/runs?limit=${RUNS_PAGE}&offset=${offset}`;
    if (status) url += `&status=${encodeURIComponent(status)}`;
    getJson(url).then((r) => {
      if (seq !== runsSeq) return;
      const total = Number(r.total ?? (r.runs?.length || 0));
      const pages = Math.max(1, Math.ceil(total / RUNS_PAGE));
      if (page > pages) { setRunsPage(pages); return; }
      setRuns(r.runs || []);
      setRunsTotal(total);
      setRunsCounts(r.statusCounts || {});
      setRunsLoading(false);
    }).catch((e) => {
      if (seq !== runsSeq) return;
      setRunsError(e?.message || '读取执行记录失败');
      setRunsLoading(false);
    });
  });

  // Auto-refresh records when the list poll sees a new run / status change.
  let autoId = '';
  let autoSig = '';
  createEffect(() => {
    const s = selected();
    if (!s) { autoId = ''; autoSig = ''; return; }
    const sig = `${s.runCount}|${s.running ? 1 : 0}|${s.lastStatus}|${s.lastRun?.id || ''}`;
    if (autoId !== s.id) { autoId = s.id; autoSig = sig; return; }
    if (sig === autoSig) return;
    autoSig = sig;
    setRunsNonce((n) => n + 1);
  });

  function goPage(p) {
    const target = Math.min(Math.max(1, p), runsPages());
    if (target === runsPage()) return;
    setExpandedRun(null);
    setRunsPage(target);
  }

  function onStatusChange(value) {
    setExpandedRun(null);
    setRunsPage(1);
    setRunsStatus(value || '');
  }

  function refreshRuns() {
    api.refetch();
    setRunsNonce((n) => n + 1);
  }

  async function toggle(s, enabled) {
    if (busy()) return;
    setBusy(`toggle:${s.id}`);
    try {
      await putJson(`/api/schedules/${encodeURIComponent(s.id)}`, { enabled });
      props.toast?.(`已${enabled ? '启用' : '暂停'}「${s.name}」`);
      api.refetch();
    } catch (e) { props.toast?.(e?.message || '操作失败', 'error'); }
    finally { setBusy(''); }
  }

  async function runNow(s) {
    if (busy()) return;
    setBusy(`run:${s.id}`);
    try {
      const r = await postJson(`/api/schedules/${encodeURIComponent(s.id)}/run`);
      const run = r.run || {};
      if (run.status === 'failed') props.toast?.(`运行失败：${run.error || '未知错误'}`, 'error');
      else if (run.status === 'skipped') props.toast?.(`已跳过：${run.error || ''}`, 'error');
      else props.toast?.(`已触发「${s.name}」`);
      const same = selectedId() === s.id;
      if (!same) {
        resetRunsView();
        setSelectedId(s.id);
      } else {
        setDeleteTarget(null);
        setExpandedRun(null);
        setRunsPage(1);
        setRunsStatus('');
      }
      if (run.id) setExpandedRun(run.id);
      api.refetch();
      setRunsNonce((n) => n + 1);
    } catch (e) { props.toast?.(e?.message || '触发失败', 'error'); }
    finally { setBusy(''); }
  }

  async function confirmDelete(s) {
    if (deleteBusy()) return;
    setDeleteBusy(s.id);
    try {
      await deleteJson(`/api/schedules/${encodeURIComponent(s.id)}`);
      props.toast?.(`已删除定时任务「${s.name}」`);
      setDeleteTarget(null);
      setExpandedRun(null);
      setMobileDetail(false);
      api.refetch();
    } catch (e) { props.toast?.(e?.message || '删除失败', 'error'); }
    finally { setDeleteBusy(''); }
  }

  function openTask(run) {
    props.navigate?.(taskHref(run.taskCode, run.taskGroupId || run.taskGroupSlug));
  }

  function openExecution(agentRun, scheduleRun) {
    setExecGroup(scheduleRun?.taskGroupSlug || scheduleRun?.taskGroupId || '');
    setExecRun(agentRun);
  }

  function statusOptions() {
    const c = runsCounts();
    const list = [{ value: '', label: `全部状态（${c.all ?? runsTotal()}）` }];
    for (const [value, label] of RUN_FILTERS) {
      const n = Number(c[value] || 0);
      if (n > 0 || runsStatus() === value) list.push({ value, label: `${label}（${n}）` });
    }
    return list;
  }

  return (
    <div class="view schedules-view">
      <PageHead title="定时任务" desc="按北京时间自动执行。每次执行只记在任务的执行记录里，不生成任务卡片。">
        <button type="button" class="btn btn-primary" onClick={() => props.navigate?.('/schedules/new')}>
          <Icon name="Plus" size={15} /> 新建定时任务
        </button>
      </PageHead>

      <Show when={api.loading() && !api.data()}><Spinner label="读取定时任务…" /></Show>
      <Show when={api.error()}><ErrorBox message={api.error()} onRetry={api.refetch} /></Show>

      <Show when={api.data()}>
        <div class="sched-summary" aria-label="定时任务概览">
          <div class="sched-summary-left">
            <span class="sched-summary-total"><Icon name="Layers" size={14} /> <b>{total()}</b> 个任务</span>
            <span class="sched-summary-on"><i /> {enabledCount()} 个启用</span>
          </div>
          <Show when={nextSchedule()} fallback={<span class="sched-summary-none"><Icon name="CalendarClock" size={14} /> 暂无启用中的任务</span>}>
            <span class="sched-summary-next">
              <span class="sched-summary-next-ico"><Icon name="CalendarClock" size={15} /></span>
              <span class="sched-summary-next-text"><em>下次触发</em><b>{nextSchedule().name}</b></span>
              <span class="sched-summary-when">{nextSchedule().nextRunLabel}<small> · {countdownText(nextSchedule().nextRunAt)}</small></span>
            </span>
          </Show>
          <div class="sched-summary-right">
            <span><Icon name="Play" size={12} /> 今日已运行 <b>{Number(stats().todayRuns ?? 0)}</b></span>
            <span class={failed24h() > 0 ? 'is-warn' : ''}><Icon name="TriangleAlert" size={12} /> 近 24h 异常 <b>{failed24h()}</b></span>
          </div>
        </div>

        <Show when={schedules().length > 0} fallback={
          <div class="sched-empty">
            <EmptyState icon={<Icon name="CalendarClock" size={30} />} title="还没有定时任务"
              action={<button type="button" class="btn btn-primary btn-sm" onClick={() => props.navigate?.('/schedules/new')}><Icon name="Plus" size={14} /> 新建定时任务</button>}>
              支持 AI 行业资讯日报、个人工作周报、待跟进提醒模板，也可以自定义规则与指令；保存后到点自动执行。
            </EmptyState>
          </div>
        }>
          <div class={`sched-workspace ${mobileDetail() ? 'is-mobile-detail' : ''}`}>
            <aside class="sched-list-pane" aria-label="定时任务列表">
              <div class="sched-list-head">
                <div class="sched-list-title">任务 <em>{filteredSchedules().length}</em></div>
                <div class="sched-list-filter" role="tablist" aria-label="筛选定时任务">
                  <For each={LIST_FILTERS}>
                    {([value, label]) => {
                      const n = () => value === 'all' ? schedules().length : value === 'on' ? schedules().filter((s) => s.enabled).length : schedules().filter((s) => !s.enabled).length;
                      return (
                        <button type="button" role="tab" aria-selected={listFilter() === value} class={listFilter() === value ? 'is-on' : ''} onClick={() => changeListFilter(value)}>
                          {label}<em>{n()}</em>
                        </button>
                      );
                    }}
                  </For>
                </div>
              </div>
              <div class="sched-task-list">
                <For each={filteredSchedules()}>
                  {(s) => (
                    <button type="button" class={`sched-task ${selectedId() === s.id ? 'is-active' : ''} ${s.enabled ? '' : 'is-paused'}`}
                      onClick={() => selectSchedule(s.id, { openMobile: true })} aria-current={selectedId() === s.id ? 'true' : undefined} data-testid={`schedule-row-${s.id}`}>
                      <span class={`sched-icon is-${s.preset}`}><Icon name={PRESET_ICON[s.preset] || 'CalendarClock'} size={18} /></span>
                      <span class="sched-task-body">
                        <span class="sched-task-top">
                          <b>{s.name}</b>
                          <Show when={s.running}><span class="sched-task-live"><Icon name="LoaderCircle" size={11} class="spin" /> 运行中</span></Show>
                          <Show when={!s.running && !s.enabled}><span class="sched-task-off">暂停</span></Show>
                        </span>
                        <span class="sched-task-rule">{s.ruleLabel}</span>
                        <span class="sched-task-next">
                          <Show when={s.enabled} fallback="启用后按规则触发">
                            <Icon name="Clock3" size={11} /> 下次 {s.nextRunLabel} <em>· {countdownText(s.nextRunAt)}</em>
                          </Show>
                        </span>
                      </span>
                    </button>
                  )}
                </For>
                <Show when={filteredSchedules().length === 0}>
                  <div class="sched-list-empty">该筛选下没有任务</div>
                </Show>
              </div>
            </aside>

            <section class="sched-detail-pane" aria-label="定时任务详情">
              <Show when={selected()} fallback={<div class="sched-detail-empty"><Icon name="CalendarClock" size={26} /><p>选择左侧任务查看详情与执行记录</p></div>}>
                <button type="button" class="sched-mobile-back" onClick={() => setMobileDetail(false)}><Icon name="ArrowLeft" size={15} /> 返回任务列表</button>
                <div class="sched-detail-top">
                  <span class={`sched-icon is-${selected().preset}`}><Icon name={PRESET_ICON[selected().preset] || 'CalendarClock'} size={21} /></span>
                  <div class="sched-detail-title">
                    <div class="sched-detail-name">
                      <h2>{selected().name}</h2>
                      <span class={`sched-state ${selected().running ? 'is-running' : selected().enabled ? 'is-on' : 'is-paused'}`}>
                        <Show when={selected().running}><Icon name="LoaderCircle" size={11} class="spin" /></Show>
                        {selected().running ? '运行中' : selected().enabled ? '已启用' : '已暂停'}
                      </span>
                      <span class={`sched-tag ${selected().mode === 'reminder' ? 'is-reminder' : ''}`}>
                        <Icon name={selected().mode === 'reminder' ? 'BellRing' : 'Workflow'} size={11} /> {modeLabel()}
                      </span>
                      <Show when={selected().preset !== 'custom' && selected().presetName !== selected().name}><span class="sched-tag is-soft">{selected().presetName}</span></Show>
                    </div>
                    <Show when={selected().description}><p class="sched-detail-desc">{selected().description}</p></Show>
                  </div>
                  <div class="sched-detail-switch">
                    <span>{selected().enabled ? '启用中' : '已暂停'}</span>
                    <button type="button" role="switch" aria-checked={Boolean(selected().enabled)} aria-label={`${selected().enabled ? '暂停' : '启用'} ${selected().name}`}
                      class={`switch ${selected().enabled ? 'is-on' : ''}`} disabled={busy() === `toggle:${selected().id}`} onClick={() => toggle(selected(), !selected().enabled)}><span /></button>
                  </div>
                </div>
                <div class="sched-detail-actions">
                  <button type="button" class="btn btn-primary btn-sm" disabled={Boolean(selected().running) || busy() === `run:${selected().id}`} onClick={() => runNow(selected())} title={selected().running ? '当前有运行中的执行' : '立即按当前配置执行一次'}>
                    <Show when={busy() === `run:${selected().id}`} fallback={<Icon name="Play" size={13} />}><Icon name="LoaderCircle" size={13} class="spin" /></Show>
                    立即运行
                  </button>
                  <button type="button" class="btn btn-ghost btn-sm" onClick={() => props.navigate?.(`/schedules/${encodeURIComponent(selected().id)}/edit`)}><Icon name="Pencil" size={13} /> 编辑</button>
                  <span class="sched-actions-spacer" />
                  <button type="button" class="btn btn-ghost btn-sm sched-del-text" onClick={() => setDeleteTarget(deleteTarget() === selected().id ? null : selected().id)}><Icon name="Trash2" size={13} /> 删除</button>
                </div>

                <div class="sched-info-grid">
                  <div class="sched-info is-next">
                    <span class="sched-info-k"><Icon name="CalendarClock" size={12} /> 下次触发</span>
                    <b class="sched-info-v">{selected().enabled ? selected().nextRunLabel : '已暂停'}</b>
                    <small>{selected().enabled ? countdownText(selected().nextRunAt) : '启用后按规则触发'}</small>
                  </div>
                  <div class="sched-info">
                    <span class="sched-info-k">触发规则</span>
                    <b class="sched-info-v">{selected().ruleLabel}</b>
                    <small>北京时间</small>
                  </div>
                  <div class="sched-info">
                    <span class="sched-info-k">{scopeInfo().k}</span>
                    <b class="sched-info-v">{scopeInfo().v}</b>
                    <small>{scopeInfo().sub}</small>
                  </div>
                  <div class="sched-info">
                    <span class="sched-info-k">工作空间</span>
                    <b class="sched-info-v">{selected().groupName || selected().groupId}</b>
                    <small>{selected().projectName ? `项目 · ${selected().projectName}` : '不指定项目'}</small>
                  </div>
                </div>

                <Show when={deleteTarget() === selected().id}>
                  <div class="sched-delete-confirm" role="alertdialog" aria-label="确认删除定时任务">
                    <div><b>删除「{selected().name}」？</b><span>执行记录会一并删除，此操作不可恢复；若只是暂时不想运行，可改为暂停。</span></div>
                    <div class="sched-delete-actions">
                      <button type="button" class="btn btn-ghost btn-sm" onClick={() => setDeleteTarget(null)} disabled={deleteBusy() === selected().id}>取消</button>
                      <button type="button" class="btn btn-danger btn-sm" onClick={() => confirmDelete(selected())} disabled={deleteBusy() === selected().id}>
                        <Show when={deleteBusy() === selected().id} fallback={<Icon name="Trash2" size={13} />}><Icon name="LoaderCircle" size={13} class="spin" /></Show> 删除
                      </button>
                    </div>
                  </div>
                </Show>

                <section class="sched-records" aria-label="执行记录">
                  <div class="sched-records-head">
                    <div class="sched-records-title">
                      <h3><Icon name="History" size={15} /> 执行记录</h3>
                      <span class="sched-records-count">共 {selected().runCount} 次执行</span>
                      <Show when={runsStatus()}><span class="sched-records-filtered">当前筛选 {runsTotal()} 条</span></Show>
                    </div>
                    <div class="sched-records-tools">
                      <SelectMenu value={runsStatus()} onChange={onStatusChange} options={statusOptions} title="按状态筛选" ariaLabel="按状态筛选执行记录" />
                      <button type="button" class="icon-btn sched-refresh" title="刷新执行记录" aria-label="刷新执行记录" onClick={refreshRuns}>
                        <Icon name="RefreshCw" size={14} class={runsLoading() ? 'spin' : ''} />
                      </button>
                    </div>
                  </div>
                  <Show when={runsError()}>
                    <div class="run-error"><Icon name="AlertTriangle" size={12} /> {runsError()} <button type="button" class="link-btn" onClick={refreshRuns}>重试</button></div>
                  </Show>
                  <Show when={runs().length > 0} fallback={
                    <Show when={!runsLoading()} fallback={<div class="sched-records-loading"><Spinner label="读取执行记录…" /></div>}>
                      <div class="sched-records-empty">
                        <span class="sched-records-empty-ico"><Icon name="History" size={20} /></span>
                        <Show when={runsStatus()} fallback={<><b>还没有执行记录</b><span>到下个触发时间或点击「立即运行」后，结果会出现在这里。</span></>}>
                          <><b>没有符合条件的执行记录</b><span>换一个状态筛选试试。</span></>
                        </Show>
                      </div>
                    </Show>
                  }>
                    <div class={`srun-list ${runsLoading() ? 'is-loading' : ''}`}>
                      <For each={runs()}>
                        {(r) => {
                          const open = () => expandedRun() === r.id;
                          const summary = () => firstLine(r.result || r.error || (r.status === 'running' ? '正在执行…' : ''));
                          return (
                            <article class={`srun is-${r.status} ${open() ? 'is-open' : ''}`}>
                              <button type="button" class="srun-summary" aria-expanded={open()} onClick={() => setExpandedRun(open() ? null : r.id)}>
                                <span class={`srun-ico is-${r.status}`}><Icon name={runIcon(r.status)} size={15} class={r.status === 'running' ? 'spin' : ''} /></span>
                                <span class="srun-main">
                                  <span class="srun-top">
                                    <b class="srun-time">{r.scheduledForLabel}</b>
                                    <span class="srun-trigger">{r.triggerLabel}</span>
                                    <span class={`srun-status is-${r.status}`}>{r.statusLabel}</span>
                                    <Show when={r.durationMs != null}><span class="srun-dur">{durationText(r.durationMs)}</span></Show>
                                  </span>
                                  <span class="srun-line">{summary() || (open() ? '' : '点击展开查看结果')}</span>
                                </span>
                                <Icon name="ChevronDown" size={15} class={`srun-chev ${open() ? 'is-open' : ''}`} />
                              </button>
                              <Show when={open()}>
                                <div class="srun-detail">
                                  <Show when={r.error}><div class="run-error"><Icon name="AlertTriangle" size={12} /> {r.error}</div></Show>
                                  <Show when={r.result}><div class="run-md"><Markdown>{r.result}</Markdown></div></Show>
                                  <Show when={r.artifacts?.length}>
                                    <div class="run-artifacts">
                                      <span class="run-artifacts-label">交付物</span>
                                      <For each={r.artifacts}>
                                        {(a) => (
                                          <span class="run-art">
                                            <a href={a.previewUrl} target="_blank" rel="noreferrer"><Icon name="FileText" size={12} /> {a.name}</a>
                                            <a class="run-dl" href={a.downloadUrl}><Icon name="Download" size={12} /> 下载</a>
                                          </span>
                                        )}
                                      </For>
                                    </div>
                                  </Show>
                                  <Show when={r.executionRuns?.length} fallback={
                                    <Show when={r.status === 'running'}>
                                      <div class="srun-exec-empty"><Icon name="LoaderCircle" size={12} class="spin" /> Agent 启动中，执行过程稍后出现…</div>
                                    </Show>
                                  }>
                                    <div class="srun-exec">
                                      <div class="srun-exec-head">
                                        <span><Icon name="Activity" size={13} /> 执行过程</span>
                                        <em>共 {r.executionRuns.length} 次 Agent 运行 · 思考链 / 工具调用 / MCP / Skill</em>
                                      </div>
                                      <For each={r.executionRuns}>
                                        {(ar) => (
                                          <div class="srun-exec-row">
                                            <div class="srun-exec-main">
                                              <div class="srun-exec-line">
                                                <span class="srun-exec-role">{roleLabel(ar.role)}</span>
                                                <span class="srun-exec-chip">{executorLabel(ar.executor)}</span>
                                                <Show when={ar.model}><span class="srun-exec-chip mono">{ar.model}</span></Show>
                                                <span class="srun-exec-chip">思考强度 {execReasoning(ar)}</span>
                                                <span class="srun-exec-chip">{ar.toolCalls == null ? '工具 —' : `工具 ${ar.toolCalls} 次`}</span>
                                                <span class="srun-exec-chip">思考 {fmtInt(ar.thoughtChars || 0)} 字</span>
                                              </div>
                                              <div class="srun-exec-env">
                                                <span title="本次会话挂载的 MCP；实际调用见执行过程高亮"><b>已挂载 MCP</b>：{execNames(ar, 'mcpServers')}</span>
                                                <span title="本次会话可用的 Skills；实际调用见执行过程高亮"><b>可用 Skills</b>：{execNames(ar, 'skills')}</span>
                                              </div>
                                            </div>
                                            <button type="button" class="btn btn-ghost btn-sm srun-exec-btn" onClick={() => openExecution(ar, r)}>
                                              <Icon name="Activity" size={13} /> 查看执行过程
                                            </button>
                                          </div>
                                        )}
                                      </For>
                                    </div>
                                  </Show>
                                  <div class="run-foot">
                                    <span>计划 {r.scheduledForLabel} · 开始 {r.startedAtLabel}{r.finishedAtLabel ? ` · 结束 ${r.finishedAtLabel}` : ''}{r.durationMs != null ? ` · 耗时 ${durationText(r.durationMs)}` : ''}{r.requesterName ? ` · 发起人 ${r.requesterName}` : ''}</span>
                                    <Show when={r.taskCode && ['waiting_input', 'failed'].includes(r.status)}>
                                      <button type="button" class="btn btn-ghost btn-sm" onClick={() => openTask(r)}><Icon name="MessageCircle" size={13} /> 去处理</button>
                                    </Show>
                                  </div>
                                </div>
                              </Show>
                            </article>
                          );
                        }}
                      </For>
                    </div>
                    <div class="srun-pager">
                      <span class="srun-pager-info">共 {runsTotal()} 条 · 每页 {RUNS_PAGE} 条 · 第 {runsPage()} / {runsPages()} 页</span>
                      <Show when={runsPages() > 1}>
                        <div class="srun-pager-btns" role="navigation" aria-label="执行记录分页">
                          <button type="button" class="pager-btn" aria-label="上一页" disabled={runsPage() <= 1} onClick={() => goPage(runsPage() - 1)}><Icon name="ChevronLeft" size={14} /></button>
                          <For each={pagerItems(runsPage(), runsPages())}>
                            {(it) => typeof it === 'number'
                              ? <button type="button" class={`pager-btn ${it === runsPage() ? 'is-on' : ''}`} aria-current={it === runsPage() ? 'page' : undefined} onClick={() => goPage(it)}>{it}</button>
                              : <span class="pager-gap">…</span>}
                          </For>
                          <button type="button" class="pager-btn" aria-label="下一页" disabled={runsPage() >= runsPages()} onClick={() => goPage(runsPage() + 1)}><Icon name="ChevronRight" size={14} /></button>
                        </div>
                      </Show>
                    </div>
                  </Show>
                </section>
              </Show>
            </section>
          </div>
        </Show>
      </Show>
      <Show when={execRun()}>
        {(run) => <TraceDrawer run={run} group={execGroup()} onClose={() => setExecRun(null)} />}
      </Show>
    </div>
  );
}
