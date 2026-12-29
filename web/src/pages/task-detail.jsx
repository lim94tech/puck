// 任务详情：概览 / 运行记录 / 会话结构 / 交付物。
import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import { Icon } from '../components/icons.jsx';
import {
  ContextBar, EmptyState, ErrorBox, Markdown, Modal, Panel, RoleBadge, Spinner, StageRail, StatusPill, TinyVerdict, fileIcon, kindLabel,
} from '../components/ui.jsx';
import { ArtifactViewer, needsRawPreview } from '../components/artifact-viewer.jsx';
import { RunsTab } from './trace.jsx';
import { VerifyTab } from './verify-tab.jsx';
import { ActivityFeed, OUTCOME_META } from './tasks.jsx';
import {
  archivedAtOf, archivedFromOf, fmtDateTime, fmtDuration, fmtRelative, fmtSize, fmtTime, fmtTokens, getJson, kindLabelOfInput, postJson, previewHref, stripHarnessReminders, withGroup,
  ROLE_META, STATUS_META, taskUsageOf, useApi,
} from '../lib/api.js';

// ===========================================================================
// Task detail
// ===========================================================================
const TABS = [
  { key: 'overview', label: '概览' },
  { key: 'sessions', label: '会话' },
  { key: 'verify', label: '验证' },
  { key: 'artifacts', label: '产物', countKey: 'artifacts' },
];
const VALID_TABS = TABS.map((t) => t.key);
// 最近动态 is a preview, not the full audit trail: 3 newest entries keep the main column
// balanced with the sidebar on every tab (see the section at the end of task-detail-main).
const MAIN_ACTIVITY_LIMIT = 3;
const WF_SHORT_LABEL = { standard: '标准交付', dev: '开发', review: '评审 / 巡检', doc: '文档 / 方案 / 操作', answer: '快速问答 / 调研', diagnose: '定位 / 排查' };
const DELIVERABLE_TYPE_LABEL = { git_branch: 'Git 分支' };
const deliverableTypeLabel = (d) => d?.label || DELIVERABLE_TYPE_LABEL[d?.type] || d?.type || '交付要求';

function ProjectPicker(props) {
  const [open, setOpen] = createSignal(false);
  let root;
  const onDoc = (e) => { if (root && !root.contains(e.target)) setOpen(false); };
  const onKey = (e) => { if (e.key === 'Escape') setOpen(false); };
  onMount(() => { document.addEventListener('mousedown', onDoc); document.addEventListener('keydown', onKey); });
  onCleanup(() => { document.removeEventListener('mousedown', onDoc); document.removeEventListener('keydown', onKey); });
  const label = () => props.projects.find((p) => p.id === props.value)?.name || '未归属 / 不指定';
  function pick(id) { setOpen(false); if ((id || '') !== (props.value || '')) props.onPick(id); }
  return (
    <div class="project-picker" ref={(el) => { root = el; }}>
      <button type="button" class={`project-picker-trigger ${open() ? 'is-open' : ''}`} aria-haspopup="listbox" aria-expanded={open()}
        disabled={props.busy} onClick={() => setOpen(!open())} aria-label="任务所属项目">
        <span class="project-picker-value">{label()}</span>
        <Icon name={open() ? 'ChevronUp' : 'ChevronDown'} size={14} />
      </button>
      <Show when={open()}>
        <div class="project-picker-menu" role="listbox" aria-label="任务所属项目选项">
          <button type="button" role="option" aria-selected={!props.value} class={`project-picker-option ${!props.value ? 'is-on' : ''}`} onClick={() => pick('')}>
            <span class="project-picker-opt-main"><span class="project-picker-opt-name">未归属 / 不指定</span></span>
            <Show when={!props.value}><Icon name="Check" size={13} /></Show>
          </button>
          <For each={props.projects}>{(p) => (
            <button type="button" role="option" aria-selected={props.value === p.id} class={`project-picker-option ${props.value === p.id ? 'is-on' : ''}`} onClick={() => pick(p.id)}>
              <span class="project-picker-opt-main"><span class="project-picker-opt-name">{p.name}</span><em>{p.e2eMode === 'deploy' ? '测试环境部署后验收' : '本地全栈联调'}</em></span>
              <Show when={props.value === p.id}><Icon name="Check" size={13} /></Show>
            </button>
          )}</For>
        </div>
      </Show>
    </div>
  );
}

function WorkflowPicker(props) {
  const [open, setOpen] = createSignal(false);
  let root;
  const onDoc = (e) => { if (root && !root.contains(e.target)) setOpen(false); };
  const onKey = (e) => { if (e.key === 'Escape') setOpen(false); };
  onMount(() => { document.addEventListener('mousedown', onDoc); document.addEventListener('keydown', onKey); });
  onCleanup(() => { document.removeEventListener('mousedown', onDoc); document.removeEventListener('keydown', onKey); });
  const label = () => WF_SHORT_LABEL[props.value] || props.value || '—';
  const roleText = (w) => (w.roles || []).map((r) => ({ builder: 'Builder', reviewer: 'Reviewer', tester: 'Tester' }[r] || r)).join(' → ') || w.id;
  function pick(id) { setOpen(false); if (id && id !== props.value) props.onPick(id); }
  return (
    <div class="project-picker workflow-picker" ref={(el) => { root = el; }}>
      <button type="button" class={`project-picker-trigger ${open() ? 'is-open' : ''}`} aria-haspopup="listbox" aria-expanded={open()}
        disabled={props.busy} onClick={() => setOpen(!open())} aria-label="任务流程类型">
        <span class="project-picker-value">{label()}</span>
        <Icon name={open() ? 'ChevronUp' : 'ChevronDown'} size={14} />
      </button>
      <Show when={open()}>
        <div class="project-picker-menu" role="listbox" aria-label="任务流程类型选项">
          <For each={props.workflows}>{(w) => (
            <button type="button" role="option" aria-selected={props.value === w.id} class={`project-picker-option ${props.value === w.id ? 'is-on' : ''}`} onClick={() => pick(w.id)}>
              <span class="project-picker-opt-main"><span class="project-picker-opt-name">{WF_SHORT_LABEL[w.id] || w.name || w.id}</span><em>{roleText(w)}</em></span>
              <Show when={props.value === w.id}><Icon name="Check" size={13} /></Show>
            </button>
          )}</For>
        </div>
      </Show>
    </div>
  );
}

function taskBranchList(d) {
  const out = [];
  const seen = new Set();
  for (const del of (d?.stageEngine?.deliverables || [])) {
    if (del.type !== 'git_branch') continue;
    const ev = del.evidence;
    const arr = Array.isArray(ev?.branches) ? ev.branches : (ev?.branch ? [ev] : (Array.isArray(del.value) ? del.value : (del.value?.branch ? [del.value] : [])));
    for (const b of arr) {
      const repo = b.repo || ''; const branch = b.branch || ''; const head = b.head || '';
      const key = repo + '|' + branch + '|' + head;
      if (seen.has(key)) continue;
      seen.add(key); out.push({ repo, branch, head });
    }
  }
  return out;
}

function DeployGateCard(props) {
  const branches = () => props.branches || [];
  const initDeploy = () => props.deploy || {};
  const initCommits = () => {
    const map = {};
    for (const b of branches()) {
      const hit = (initDeploy().commits || []).find((c) => c.repo === (b.repo || ''));
      map[b.repo + '|' + b.branch] = hit?.commit || b.head || '';
    }
    return map;
  };
  const [url, setUrl] = createSignal(initDeploy().url || '');
  const [accountNote, setAccountNote] = createSignal(initDeploy().accountNote || '');
  const [note, setNote] = createSignal(initDeploy().note || '');
  const [commits, setCommits] = createSignal(initCommits());
  const [busy, setBusy] = createSignal(false);
  const [err, setErr] = createSignal(null);
  async function submit() {
    if (!url().trim()) { setErr('请填写测试环境 URL（http/https）'); return; }
    setBusy(true); setErr(null);
    try {
      const list = branches().map((b) => ({ repo: b.repo || '', branch: b.branch || '', commit: (commits()[b.repo + '|' + b.branch] || b.head || '').trim() }));
      await postJson(withGroup(`/api/tasks/${encodeURIComponent(props.code)}/deploy-confirm`, props.group), { url: url().trim(), commits: list, accountNote: accountNote().trim(), note: note().trim() });
      props.toast('已确认部署，Tester 将进入测试环境 E2E 验收');
      props.refresh();
    } catch (e) { setErr(e?.message || '部署确认失败'); setBusy(false); }
  }
  return (
    <div class="deploy-gate-card">
      <div class="deploy-gate-head">
        <span class="deploy-gate-icon"><Icon name="Server" size={18} /></span>
        <div>
          <h2>部署到测试环境（你）</h2>
          <p>请人工把本轮交付 commit 部署到专用测试环境（只测试环境/测试数据，不合 master、不碰生产）；部署完成后在下方确认，Tester 会去该环境做真实交互验收。</p>
        </div>
        <span class="deploy-gate-badge">等待你确认</span>
      </div>
      <div class="deploy-gate-body">
        <div class="deploy-branches">
          <div class="deploy-label">部署清单 <span class="optional">（来自已核验的交付分支；默认填当前 HEAD，必须与交付 / 实际部署一致）</span></div>
          <Show when={branches().length > 0} fallback={<div class="muted-note">还没有已核验的 git 分支交付证据；请按任务实际交付部署。</div>}>
            <For each={branches()}>{(b) => {
              const key = b.repo + '|' + b.branch;
              return (
                <div class="deploy-branch-row">
                  <div class="deploy-branch-name"><b>{b.repo || '(workspace)'}</b><span class="mono">{b.branch}</span></div>
                  <div class="deploy-branch-commit"><span class="deploy-head mono" title={`交付 HEAD ${b.head}`}>HEAD {String(b.head || '').slice(0, 12)}</span><input type="text" class="mono" placeholder="部署的 commit sha" value={commits()[key] || ''} onInput={(e) => setCommits({ ...commits(), [key]: e.currentTarget.value })} /></div>
                </div>
              );
            }}</For>
          </Show>
        </div>
        <div class="field-row two">
          <div class="field"><label>测试环境 URL <span class="optional">必须是项目 allowedHosts 中的测试域名</span></label><input type="text" class="mono" placeholder="https://test.example.com/" value={url()} onInput={(e) => setUrl(e.currentTarget.value)} /></div>
          <div class="field"><label>测试账号 / 登录说明 <span class="optional">不会写入验收证据</span></label><input type="text" placeholder="例如：测试账号见群公告 / 无需登录" value={accountNote()} onInput={(e) => setAccountNote(e.currentTarget.value)} /></div>
        </div>
        <div class="field"><label>备注 / 数据范围与清理约定 <span class="optional">可选</span></label><input type="text" placeholder="例如：数据用 puck-test-xxx- 前缀；结束清理测试任务" value={note()} onInput={(e) => setNote(e.currentTarget.value)} /></div>
        <Show when={err()}><div class="form-warn"><Icon name="AlertTriangle" size={14} /> {err()}</div></Show>
        <div class="deploy-gate-actions">
          <span class="deploy-gate-hint"><Icon name="Info" size={13} /> 部署完成后点确认；Tester 会重新在测试环境跑本轮 E2E。若本次无需 E2E，可在任务回复中说明「豁免 E2E」。</span>
          <button type="button" class="btn btn-primary" onClick={submit} disabled={busy()}>
            <Show when={busy()} fallback={<Icon name="Check" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show> 我已部署，确认环境信息
          </button>
        </div>
      </div>
    </div>
  );
}

export function TaskDetailView(props) {
  const api = useApi(() => withGroup(`/api/tasks/${encodeURIComponent(props.code)}`, props.group), props.tick);
  const data = () => api.data();
  const d = () => data() || {};
  const [tab, setTab] = createSignal(VALID_TABS.includes(props.initialTab) ? props.initialTab : 'overview');
  const [busy, setBusy] = createSignal(null);
  const [returnOpen, setReturnOpen] = createSignal(false);
  const [returnReason, setReturnReason] = createSignal('');
  const [reopenOpen, setReopenOpen] = createSignal(false);
  const [reopenReason, setReopenReason] = createSignal('');
  const [signoffOpen, setSignoffOpen] = createSignal(false);
  const [archiveOpen, setArchiveOpen] = createSignal(false);
  const [artifactFocus, setArtifactFocus] = createSignal(null);
  const [runsOpen, setRunsOpen] = createSignal(false);
  const [runFocusId, setRunFocusId] = createSignal(null);
  const focusRun = () => runs().find((r) => r.id === runFocusId()) || null;
  const runsModalList = () => runFocusId() ? (focusRun() ? [focusRun()] : []) : runs();
  const openRun = (id) => { setRunFocusId(id || null); setRunsOpen(true); };
  const closeRuns = () => { setRunsOpen(false); setRunFocusId(null); };

  const task = () => d().task || {};
  const archived = () => task().status === 'archived';
  const archivedAt = () => archivedAtOf(task());
  const archivedFrom = () => archivedFromOf(task());
  createEffect(() => {
    if (archived() && archiveOpen()) setArchiveOpen(false);
    if (task().status !== 'awaiting_signoff' && signoffOpen()) setSignoffOpen(false);
    if (archived() && reopenOpen()) setReopenOpen(false);
    if (task().status !== 'done' && reopenOpen() && busy() !== 'reopen') setReopenOpen(false);
  });
  const groupId = () => props.group || task().group_id || '';;
  // Archived tasks are read-only: backend already cancels in-flight runs; keep the UI
  // honest even if a stale "running" row is still present in a snapshot (no spinners).
  const runs = () => {
    const list = d().runs || [];
    return archived() ? list.map((r) => (r.status === 'running' ? { ...r, status: 'cancelled' } : r)) : list;
  };
  const events = () => d().events || [];
  const inputs = () => d().inputs || [];
  const artifacts = () => d().artifacts || [];
  const deliverableList = () => artifacts().filter((a) => a.category === 'deliverable');
  const verificationList = () => artifacts().filter((a) => a.category === 'verification');
  const settings = () => d().settings || {};
  const wfSpec = () => d().workflowSpec || {};
  const wfGates = () => wfSpec().gates || {};
  const pendingInputs = () => inputs().filter((i) => i.status === 'pending');
  const isRunning = () => ['queued', 'building', 'reviewing', 'testing'].includes(task().status);
  const currentStage = () => (d().stageEngine?.stages || []).find((s) => s.status === 'running');
  const taskUsage = createMemo(() => taskUsageOf(d()));
  const projects = () => d().projects || [];
  const deployStage = () => (d().stageEngine?.stages || []).find((s) => s.mode === 'deploy_gate' && s.status !== 'passed');
  const deployWaiting = () => task().e2eMode === 'deploy' && deployStage() && deployStage().status === 'blocked';
  const deployBranches = () => taskBranchList(d());
  const [projectBusy, setProjectBusy] = createSignal(false);
  const workflows = () => (d().workflows || []).filter((w) => w.id !== 'auto');
  const [wfChangeOpen, setWfChangeOpen] = createSignal(false);
  const [wfTarget, setWfTarget] = createSignal('');
  const [wfChanging, setWfChanging] = createSignal(false);
  const [wfChangeError, setWfChangeError] = createSignal('');
  const [replyText, setReplyText] = createSignal('');
  function pickWorkflow(id) {
    if (archived()) return;
    const cur = task().workflow || 'standard';
    if (!id || id === cur) return;
    setWfTarget(id);
    setWfChangeError('');
    setWfChangeOpen(true);
  }
  async function confirmWorkflowChange() {
    const target = wfTarget();
    const cur = task().workflow || 'standard';
    if (!target || target === cur || wfChanging()) return;
    setWfChanging(true); setWfChangeError('');
    try {
      await postJson(withGroup(`/api/tasks/${encodeURIComponent(task().code)}/workflow`, groupId()), { workflow: target });
      props.toast(`已切换为「${WF_SHORT_LABEL[target] || target}」，正在取消当前运行并重新开始`);
      setWfChangeOpen(false);
      api.refetch();
    } catch (e) { setWfChangeError(e?.message || '修改任务类型失败'); }
    finally { setWfChanging(false); }
  }
  async function changeProject(pid) {
    if (archived()) return;
    setProjectBusy(true);
    try {
      await postJson(withGroup(`/api/tasks/${encodeURIComponent(task().code)}/project`, groupId()), { projectId: pid || '' });
      props.toast(pid ? '已更新任务所属项目' : '已取消项目归属');
      api.refetch();
    } catch (e) { props.toast(e?.message || '更新项目失败', 'error'); }
    finally { setProjectBusy(false); }
  }

  async function doAction(action, payload = {}) {
    if (archived()) return;
    setBusy(action);
    try {
      await postJson(withGroup(`/api/tasks/${encodeURIComponent(task().code)}/actions`, groupId()), { action, ...payload });
      if (action === 'signoff') { props.toast('已签收交付'); setSignoffOpen(false); }
      else if (action === 'stop') props.toast('已停止任务');
      else if (action === 'retry') props.toast('已重新开始任务');
      else if (action === 'return') { props.toast('已退回，Builder 将按反馈修订'); setReturnOpen(false); setReturnReason(''); }
      else if (action === 'reopen') { props.toast('已重新打开任务，Builder 将按反馈修订并重新交付'); setReopenOpen(false); setReopenReason(''); }
      else if (action === 'archive') { props.toast('任务已归档，仅保留过程记录与交付物'); setArchiveOpen(false); }
      api.refetch();
    } catch (e) { props.toast(e?.message || '操作失败', 'error'); }
    finally { setBusy(null); }
  }

  // diagnose「是否跟进修复」人工门：后端把当前诊断状态下可选的答复文本放在 decision.options，
  // 这里直接把每个 option 渲染成按钮，点击即以 `{action:"answer", text}` 提交并推进任务。
  async function answerDecision(text) {
    const answer = String(text || '').trim();
    if (!answer || archived() || busy()) return;
    setBusy('answer:' + answer);
    try {
      const r = await postJson(withGroup(`/api/tasks/${encodeURIComponent(task().id || task().code)}/actions`, groupId()), { action: 'answer', text: answer });
      props.toast?.(r?.ack || `已提交：${answer}`);
      setReplyText('');
      api.refetch();
      props.refresh?.();
    } catch (e) { props.toast?.(e?.message || '提交答复失败', 'error'); }
    finally { setBusy(null); }
  }

  const tabCount = (key) => {
    if (key === 'runs') return runs().length;
    if (key === 'artifacts') return artifacts().length;
    return 0;
  };
  // Switching tabs from the "需要你做" banner / overview links should bring the tab strip
  // and its new content into view (on phones the tabs sit below the long handoff summary).
  const revealTabs = () => requestAnimationFrame(() => {
    const el = document.querySelector('.view.detail-view .task-tabs');
    if (!el) return;
    const rect = el.getBoundingClientRect();
    if (rect.top > 70) {
      const reduce = window.matchMedia?.('(prefers-reduced-motion: reduce)')?.matches;
      window.scrollTo({ top: Math.max(0, rect.top + window.scrollY - 64), behavior: reduce ? 'auto' : 'smooth' });
    }
  });
  const openTab = (key) => { setTab(key); revealTabs(); };
  const openArtifact = (id) => { setArtifactFocus(id); openTab('artifacts'); };
  const statusLabelOf = (st) => d().labels?.[st] || STATUS_META[st]?.label || st || '—';
  const statusLabel = () => statusLabelOf(task().status);
  const wfShort = () => task().workflowLabel || WF_SHORT_LABEL[task().workflow || 'standard'] || task().workflow || '标准交付';
  const wfFull = () => task().workflowName || wfSpec().name || wfShort();
  const outcomeMeta = () => OUTCOME_META[task().outcome || ''] || null;
  // ---- two-column detail: right-side key properties / progress / quick links ----
  const stageList = () => d().stageEngine?.stages || [];
  const passedStages = () => stageList().filter((x) => x.status === 'passed').length;
  // A skipped branch stage (diagnose no-fix) is "未触发": it is neither done nor pending, so it
  // stays out of the progress denominator and never keeps the task looking stuck.
  const skippedStages = () => stageList().filter((x) => x.status === 'skipped').length;
  const countedStages = () => Math.max(0, stageList().length - skippedStages());
  const stagePercent = () => countedStages() ? Math.round((passedStages() / countedStages()) * 100) : 0;
  const activeStage = () => {
    const inFlight = stageList().find((x) => ['running', 'blocked'].includes(x.status));
    if (inFlight) return inFlight;
    const pending = stageList().find((x) => x.status === 'pending');
    if (pending) return pending;
    const last = stageList()[stageList().length - 1] || null;
    // A finished no-fix diagnosis ends with skipped fix-branch stages: default the detail
    // panel to the last stage that actually ran instead of a 未触发 branch stage.
    if (last && last.status === 'skipped') return [...stageList()].reverse().find((x) => x.status === 'passed') || last;
    return last;
  };
  const archivedStage = () => [...stageList()].reverse().find((x) => x.status === 'passed') || stageList()[stageList().length - 1] || null;
  const activeStageLabel = () => {
    if (archived()) return stageList().length ? `已归档 · 归档前完成 ${passedStages()} / ${countedStages()} 个阶段${skippedStages() > 0 ? `（已跳过 ${skippedStages()} 个未触发）` : ''}` : '任务已归档，没有阶段记录';
    if (skippedStages() > 0 && passedStages() === countedStages()) return `已完成 ${passedStages()} / ${countedStages()} 个阶段 · 已跳过 ${skippedStages()} 个未触发阶段`;
    const st = activeStage();
    if (!st) return '尚未开始';
    return ({ running: '执行中', blocked: '等待你处理', pending: '待执行', passed: '已通过', skipped: '未触发', failed: '失败' }[st.status] || st.status) + ' · ' + (st.title || '');
  };
  const [stageDetailId, setStageDetailId] = createSignal(null);
  const detailStage = () => stageList().find((x) => x.id === stageDetailId()) || (archived() ? archivedStage() : activeStage());
  const stageStateLabel = (st) => archived()
    ? ({ passed: '已通过', failed: '未通过', blocked: '已关闭', running: '已停止', cancelled: '已停止', pending: '未执行', skipped: '未触发' }[st] || st)
    : ({ pending: '待执行', running: '执行中', passed: '已通过', blocked: '待人工', failed: '失败', skipped: '未触发' }[st] || st);
  const stageStateClass = (st) => archived()
    ? (st === 'passed' ? 'passed' : st === 'failed' ? 'failed' : st === 'skipped' ? 'skipped' : 'blocked')
    : st;
  const verifyGate = () => d().verify?.report?.gate || null;
  const verifyBrief = () => { if (d().verify?.e2e?.waived) return '已豁免'; const g = verifyGate(); if (!g) return '未提交'; if (g.pass) return '通过'; return g.verdict === 'INVALID' ? '报告无效' : (g.verdict || '未通过'); };
  const currentProject = () => projects().find((x) => x.id === task().projectId) || d().project || null;
  const stageDeliverables = () => (d().stageEngine?.deliverables || []);
  const verifiedDeliverables = () => stageDeliverables().filter((x) => x.status === 'verified').length;
  // Verification/quality gates only exist when the task's workflow actually has a Tester (or
  // deploy gate / E2E requirement); doc/answer/review-only tasks hide those tabs and panels.
  const gateEnabled = (key) => { const g = wfGates(); if (g[key] !== undefined) return Boolean(g[key]); return settings()[key] !== false; };
  const verifyVisible = () => {
    const v = d().verify || {};
    const hasVerifyData = (v.envs || []).length > 0 || (v.runs || []).length > 0 || Boolean(v.report?.exists) || Boolean(v.report?.gate);
    // diagnose 的 Tester（回归验收）只在选择「跟进修复」后执行；无需修复 / 未定位结案时修复段
    // 阶段为 skipped，本来就不会有验证数据——不显示一个空的「验证」tab。选择修复分支后
    // skippedTester 为 false，验证 tab / 侧栏入口照常显示。
    const skippedTester = stageList().some((x) => x.status === 'skipped' && (x.role === 'tester' || x.mode === 'deploy_gate'));
    if (skippedTester && !hasVerifyData) return false;
    if (v.e2e?.required) return true;
    if (hasVerifyData) return true;
    if (gateEnabled('tester')) return true;
    return stageList().some((x) => x.role === 'tester' || x.mode === 'deploy_gate');
  };
  const visibleTabs = () => TABS.filter((t) => t.key !== 'verify' || verifyVisible());
  const checkRolesLabel = () => { const out = []; if (gateEnabled('reviewer')) out.push('Reviewer'); if (gateEnabled('tester')) out.push('Tester'); return out.join(' / '); };
  createEffect(() => { if (tab() === 'verify' && data() && !verifyVisible()) setTab('overview'); });
  const recentDeliverables = () => deliverableList().slice(0, 3);
  const fromProjectName = () => { if (!props.fromProject) return ''; return projects().find((x) => x.id === props.fromProject)?.name || currentProject()?.name || ''; };
  const backLabel = () => props.fromArchived ? '返回已归档' : props.fromProject ? (fromProjectName() ? `返回项目「${fromProjectName()}」` : '返回项目') : props.fromTodo ? '返回待办' : '全部任务';
  const goBack = () => { if (props.fromArchived) props.navigate('/archived'); else if (props.fromProject) props.navigate(`/projects/${encodeURIComponent(props.fromProject)}`); else if (props.fromTodo) props.navigate('/todos'); else props.navigate('/tasks'); };
  // ---- explicit "what do I need to do" banner (esp. when arriving from 待办) ----
  const needsMyAction = () => !archived() && ['awaiting_signoff', 'needs_input', 'failed'].includes(task().status);
  const openDecisions = () => (d().stageEngine?.decisions || []).filter((x) => x.status === 'open');
  const decisionKindLabel = (k) => ({ deploy_gate: '部署确认', requirement_gate: '需求确认', gate: '方案确认', question: '需要你回答', escalation: '升级确认', blocked: '环境阻塞', fix_decision: '是否跟进修复' }[k] || '需要你确认');
  const decisionOptions = (x) => { try { const v = Array.isArray(x?.options) ? x.options : JSON.parse(x?.options || '[]'); return Array.isArray(v) ? v : []; } catch { return []; } };
  // stageEngine.decisions are raw rows (no stage_title): resolve the gate title from the stage list.
  const decisionStageTitle = (dec) => dec?.stage_title || dec?.stageTitle || (stageList().find((s) => s.id === dec?.stage_id || s.id === dec?.stageId)?.title || '');
  const decisionOptionText = (op) => (typeof op === 'string' ? op : String(op?.text || op?.label || JSON.stringify(op)));
  const actionSummary = () => stripHarnessReminders(task().test_summary || task().builder_summary || '').trim();
  const actionTitle = () => task().status === 'awaiting_signoff' ? '验收并签收交付' : task().status === 'failed' ? '任务执行失败，请你重试或处理' : (deployWaiting() ? '部署到测试环境，并确认环境信息' : '确认并回复，任务才能继续');
  const actionIcon = () => task().status === 'awaiting_signoff' ? 'BadgeCheck' : task().status === 'failed' ? 'AlertTriangle' : 'MessageCircle';
  const scrollToDeploy = () => { document.querySelector('.deploy-gate-card')?.scrollIntoView({ behavior: 'smooth', block: 'center' }); };
  const focusReply = () => {
    const el = document.getElementById('task-reply-input');
    if (!el) return;
    el.scrollIntoView({ behavior: 'smooth', block: 'center' });
    el.focus();
  };

  return (
    <Show when={data()} fallback={
      api.loading() ? <div class="view"><Spinner /></div> : (
        <div class="view">
          <ErrorBox message={api.error()} onRetry={api.refetch} />
          <div style={{ 'margin-top': '16px' }}><button type="button" class="btn btn-ghost" onClick={() => props.navigate(props.fromArchived ? '/archived' : '/tasks')}><Icon name="ArrowLeft" size={15} /> {props.fromArchived ? '返回已归档' : '返回任务'}</button></div>
        </div>
      )
    }>
      <div class={`view detail-view ${archived() ? 'is-archived' : ''}`}>
        <Show when={props.fromArchived}>
          <button type="button" class="task-back-link" data-testid="task-back-archived" onClick={goBack}>
            <Icon name="ArrowLeft" size={14} /> {backLabel()}
          </button>
        </Show>
        <Show when={!props.fromArchived}>
          <button type="button" class="task-back-link task-back-mobile" onClick={goBack}>
            <Icon name="ArrowLeft" size={14} /> {backLabel()}
          </button>
        </Show>
        <div class="task-head">
          <div class="task-head-main">
            <div class="eyebrow">
              <span class="eyebrow-code">{task().code}</span> <span class="sep">·</span>
              <Show when={archived()} fallback={statusLabel()}>
                <span class="eyebrow-status"><StatusPill status={task().status} label={statusLabel()} size="sm" /></span>
              </Show>
              <span class={`task-wf task-wf-lg wf-${task().workflow || 'standard'}`} title={`工作流：${wfFull()}`}>
                <Icon name="Workflow" size={13} />{wfShort()}
              </span>
              <Show when={task().scheduleId || task().schedule_id}>
                <button type="button" class="task-schedule-tag" title={`来自定时任务${task().scheduleName ? `：${task().scheduleName}` : ''}`} onClick={() => props.navigate?.('/schedules')}>
                  <Icon name="CalendarClock" size={12} /> 定时任务{task().scheduleName ? ` · ${task().scheduleName}` : ''}
                </button>
              </Show>
              <Show when={outcomeMeta()}>
                <span class={`task-outcome task-outcome-lg is-${outcomeMeta().tone}`} title={`诊断结论：${outcomeMeta().label}`}>
                  <Icon name={outcomeMeta().icon} size={12} />{outcomeMeta().label}
                </span>
              </Show>
              <Show when={task().projectId || task().projectSource === 'pending' || ['dev', 'standard', 'diagnose'].includes(task().workflow || 'standard')}>
                <span class={`task-project-tag ${task().e2eMode === 'deploy' ? 'is-deploy' : task().e2eMode === 'local' ? 'is-local' : task().projectSource === 'pending' ? 'is-pending' : 'is-none'}`}
                  title={task().projectId ? `所属项目：${task().projectName}` : '未归属项目，可在下方项目下拉中选择'}>
                  <Icon name="Blocks" size={12} />{task().projectName || (task().projectSource === 'pending' ? '识别中…' : '未归属项目')}
                </span>
              </Show>
            </div>
            <div class="task-title-row">
              <h1>{task().title}</h1>
              <Show when={String(task().titleSource || '').startsWith('ai')}>
                <span class="task-title-ai" title="AI 根据任务内容与进展提炼，会随进展和迭代自动更新">
                  <Icon name="Sparkles" size={11} /> AI 提炼
                </span>
              </Show>
            </div>
          </div>
          <div class="task-head-actions">
            <Show when={isRunning() && !archived()}>
              <button type="button" class="btn btn-ghost btn-stop" onClick={() => doAction('stop')} disabled={Boolean(busy())}>
                <Show when={busy() === 'stop'} fallback={<Icon name="Square" size={14} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show> 停止任务
              </button>
            </Show>
            <Show when={task().status === 'needs_input' && !archived()}>
              <button type="button" class="btn btn-primary" onClick={() => doAction('retry')} disabled={Boolean(busy())}>
                <Show when={busy() === 'retry'} fallback={<Icon name="RotateCcw" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show> 重试
              </button>
            </Show>
            <Show when={task().status === 'done' && !archived()}>
              <button type="button" class="btn btn-ghost" data-testid="task-reopen-btn" onClick={() => setReopenOpen(true)} disabled={Boolean(busy())}>
                <Icon name="Undo2" size={15} /> 重新打开任务
              </button>
            </Show>
            <Show when={!archived()}>
              <button type="button" class="btn btn-ghost btn-archive" data-testid="task-archive-btn" onClick={() => setArchiveOpen(true)} disabled={Boolean(busy())}>
                <Icon name="Archive" size={15} /> 归档任务
              </button>
            </Show>
          </div>
        </div>

        <Show when={archived()}>
          <section class="archive-banner" data-testid="archive-banner" role="status" aria-label="任务已归档">
            <span class="archive-banner-ico"><Icon name="Archive" size={20} /></span>
            <div class="archive-banner-main">
              <div class="archive-banner-head">
                <b>任务已归档</b>
                <span class="archive-banner-pill"><Icon name="LockKeyhole" size={11} /> 只读留档</span>
              </div>
              <p>仅保留过程记录与交付物，不可再继续执行：不能签收、退回、重试、回复、修改流程类型或所属项目。</p>
              <div class="archive-banner-meta">
                <span><Icon name="Clock3" size={12} /> 归档于 {fmtDateTime(archivedAt())}</span>
                <Show when={archivedFrom()}>
                  <span><Icon name="History" size={12} /> 归档前状态：{statusLabelOf(archivedFrom())}</span>
                </Show>
              </div>
            </div>
          </section>
        </Show>

        <Show when={needsMyAction()}>
          <section class={`task-action-banner is-${task().status === 'awaiting_signoff' ? 'signoff' : task().status === 'failed' ? 'failed' : 'input'}`} aria-label="需要你做">
            <div class="task-action-head">
              <span class="task-action-icon"><Icon name={actionIcon()} size={19} /></span>
              <div class="task-action-titlewrap"><span class="task-action-kicker">需要你做</span><b class="task-action-title">{actionTitle()}</b></div>
              <div class="task-action-btns">
                <Show when={task().status === 'awaiting_signoff'}>
                  <button type="button" class="btn btn-ghost btn-sm" onClick={() => openTab('artifacts')}><Icon name="FileText" size={14} /> 看交付产物</button>
                  <button type="button" class="btn btn-ghost btn-sm" onClick={() => setReturnOpen(true)} disabled={Boolean(busy())}><Icon name="Undo2" size={14} /> 退回修改</button>
                  <button type="button" class="btn btn-primary btn-sm" onClick={() => setSignoffOpen(true)} disabled={Boolean(busy())}>
                    <Show when={busy() === 'signoff'} fallback={<Icon name="Check" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show> 签收交付
                  </button>
                </Show>
                <Show when={task().status === 'needs_input'}>
                  <Show when={deployWaiting()} fallback={<button type="button" class="btn btn-primary btn-sm" onClick={focusReply}><Icon name="MessageCircle" size={14} /> 去回复</button>}>
                    <button type="button" class="btn btn-primary btn-sm" onClick={scrollToDeploy}><Icon name="Server" size={14} /> 填写部署确认</button>
                  </Show>
                </Show>
                <Show when={task().status === 'failed'}>
                  <button type="button" class="btn btn-primary btn-sm" onClick={() => doAction('retry')} disabled={Boolean(busy())}><Icon name="RotateCcw" size={14} /> 重试任务</button>
                </Show>
              </div>
            </div>
            <Show when={task().status === 'awaiting_signoff'}>
              <div class="task-action-body">
                <Show when={actionSummary()} fallback={<p>交付物已生成，请验收后签收。</p>}>
                  <div class="task-action-summary"><Markdown>{actionSummary()}</Markdown></div>
                </Show>
                <div class="task-action-footnote"><Icon name="Info" size={12} /> 交付物 {deliverableList().length} 个 · 验收记录 {verificationList().length} 份 · 交付要求 {verifiedDeliverables()} 项已核验。确认无误后点「签收交付」；有问题就「退回修改」。</div>
              </div>
            </Show>
            <Show when={task().status === 'needs_input'}>
              <div class="task-action-body">
                <Show when={deployWaiting()} fallback={
                  <Show when={openDecisions().length > 0} fallback={<p>任务正在等你确认或回复；请在下方填写回复。</p>}>
                    <For each={openDecisions()}>{(dec) => {
                      const isFixDecision = () => dec.kind === 'fix_decision';
                      const fixOptions = () => decisionOptions(dec).filter((op) => decisionOptionText(op).trim());
                      return (
                        <div class={`task-action-question ${isFixDecision() ? 'is-fix-decision' : ''}`}>
                          <div class="task-action-qhead"><span class="task-action-qkind">{decisionKindLabel(dec.kind)}</span><Show when={decisionStageTitle(dec)}><span class="task-action-qstage">{decisionStageTitle(dec)}</span></Show></div>
                          <div class="task-action-qtext">{dec.question}</div>
                          <Show when={isFixDecision()} fallback={
                            <Show when={decisionOptions(dec).length > 0}><div class="task-action-qopts"><span>可回复：</span><For each={decisionOptions(dec)}>{(op) => <span class="todo-option">{decisionOptionText(op)}</span>}</For></div></Show>
                          }>
                            <Show when={fixOptions().length > 0} fallback={<div class="task-action-qhint"><Icon name="Info" size={12} /> 请在下方「回复 / 补充说明」中填写你的决定。</div>}>
                              <div class="task-action-choices" role="group" aria-label="选择是否跟进修复">
                                <For each={fixOptions()}>{(op) => {
                                  const text = decisionOptionText(op);
                                  const sending = () => busy() === 'answer:' + text;
                                  return (
                                    <button type="button" class="btn btn-primary btn-sm task-action-choice" disabled={Boolean(busy()) || archived()} onClick={() => answerDecision(text)}>
                                      <Show when={sending()} fallback={<Icon name="Check" size={14} />}><Icon name="LoaderCircle" size={14} class="spin" /></Show>
                                      {text}
                                    </button>
                                  );
                                }}</For>
                              </div>
                              <div class="task-action-qhint"><Icon name="Info" size={12} /> 点击选项即提交你的决定并继续推进任务；需要修复会进入修复段，无需跟进则直接结案，补充信息会继续定位。</div>
                            </Show>
                          </Show>
                        </div>
                      );
                    }}</For>
                  </Show>
                }>
                  <p>请把本轮交付的 commit 部署到专用测试环境，然后在下方「部署到测试环境（你）」卡片确认测试环境 URL 与逐 repo commit。</p>
                </Show>
                <div class="task-action-reply">
                  <label for="task-reply-input">回复 / 补充说明</label>
                  <div class="task-action-reply-row">
                    <textarea id="task-reply-input" rows={2} placeholder="输入你的确认、修改意见或补充信息；提交后会作为任务输入继续推进…" value={replyText()}
                      onInput={(e) => setReplyText(e.currentTarget.value)} />
                    <button type="button" class="btn btn-primary btn-sm" disabled={!replyText().trim() || Boolean(busy())} onClick={() => answerDecision(replyText())}>
                      <Show when={busy() === 'answer:' + replyText().trim()} fallback={<Icon name="Send" size={14} />}><Icon name="LoaderCircle" size={14} class="spin" /></Show> 发送回复
                    </button>
                  </div>
                </div>
              </div>
            </Show>
            <Show when={task().status === 'failed'}>
              <div class="task-action-body"><div class="task-action-error">{task().error || actionSummary() || '任务执行失败'}</div></div>
            </Show>
          </section>
        </Show>

        <div class="task-detail-grid">
        <div class="task-detail-main">
        <div class="stage-card">
          <StageRail task={task()} settings={settings()} roles={d().workflowSpec?.roles} stages={d().stageEngine?.stages || []} selectedKey={detailStage()?.id || ''} onSelect={(key) => setStageDetailId(key)} />
          <Show when={archived()}>
            <div class="stage-live stage-archived"><Icon name="Archive" size={14} /><span>任务已归档，执行已停止；以下为归档前的过程记录。</span></div>
          </Show>
          <Show when={isRunning()}>
            <div class="stage-live">
              <span class="live-dot"><span /> 执行中</span>
              <span>{currentStage()?.title || (task().stage === 'builder' ? 'Builder 正在产出交付物' : task().stage === 'reviewer' ? 'Reviewer 正在独立审核' : task().stage === 'tester' ? 'Tester 正在验收' : '准备执行')}</span>
              <Show when={pendingInputs().length > 0}><span class="pending-note"><Icon name="MessageCircle" size={13} /> {pendingInputs().length} 条补充待纳入</span></Show>
            </div>
          </Show>
          <Show when={task().status === 'awaiting_signoff'}>
            <div class="stage-live stage-ready"><span class="live-dot is-amber"><span /> 待你签收</span><span>交付物已生成，等你验收。</span></div>
          </Show>
          <Show when={task().status === 'needs_input'}>
            <div class="stage-live stage-ready"><span class="live-dot is-amber"><span /> 需要你确认</span><span>Puck 正在等你回答，请在任务页回复。</span></div>
          </Show>
          <Show when={task().status === 'failed'}>
            <div class="stage-live stage-failed"><Icon name="AlertTriangle" size={14} /><span>{task().error || '任务执行失败'}</span></div>
          </Show>
          <Show when={detailStage()}>
            {(st) => (
              <div class="stage-inline-detail" aria-label="阶段执行详情">
                <div class="stage-inline-head">
                  <span class="stage-inline-kicker"><Icon name="ListTree" size={13} /> 阶段执行</span>
                  <b class="stage-inline-name">{st().title}</b>
                  <span class={`se-status is-${stageStateClass(st().status)}`}>{stageStateLabel(st().status)}</span>
                  <Show when={st().verdict}><span class={`se-verdict is-${String(st().verdict).toLowerCase()}`}>{st().verdict}</span></Show>
                  <span class="se-attempt">{st().status === 'skipped' ? '未进入该分支' : (st().attempt_count > 0 ? `第 ${st().attempt_count} 次${st().max_attempts > 0 ? ` / 上限 ${st().max_attempts}` : ''}` : '尚未尝试')}</span>
                  <span class="stage-inline-role">{st().role === 'human' ? '人工门' : (ROLE_META[st().role]?.label || st().role)}</span>
                  <span class="stage-inline-hint">点上方任一阶段切换</span>
                </div>
                <Show when={st().detail}><div class="stage-inline-desc">{st().detail}</div></Show>
                <Show when={stripHarnessReminders(st().summary) && !(task().status === 'awaiting_signoff' && stripHarnessReminders(st().summary).trim() === actionSummary())}><div class="stage-inline-summary"><Markdown>{stripHarnessReminders(st().summary).slice(0, 700)}</Markdown></div></Show>
                <Show when={(st().attempts || []).length > 0}>
                  <details class="stage-inline-attempts">
                    <summary>尝试记录 · {st().attempts.length} 条 <span>展开查看每次尝试的时间 / 结论 / 摘要</span></summary>
                    <div class="se-attempts">
                      <For each={st().attempts}>
                        {(a) => (
                          <div class="se-attempt-row">
                            <div class="se-attempt-head">
                              <b>#{a.attempt_no} · {a.status}{a.verdict ? ` · ${a.verdict}` : ''}</b>
                              <span>{fmtDateTime(a.started_at)} → {a.ended_at ? fmtDateTime(a.ended_at) : (archived() ? '已停止' : '进行中')}</span>
                            </div>
                            <Show when={stripHarnessReminders(a.summary)}><div class="se-attempt-summary"><Markdown>{stripHarnessReminders(a.summary).slice(0, 700)}</Markdown></div></Show>
                          </div>
                        )}
                      </For>
                    </div>
                  </details>
                </Show>
                <Show when={stageDeliverables().length > 0}>
                  <details class="stage-inline-deliverables">
                    <summary>交付要求 · {stageDeliverables().filter((d) => d.status === 'verified').length} / {stageDeliverables().length} 已验证 <span>由引擎按类型真实核验</span></summary>
                    <div class="se-deliverables">
                      <For each={stageDeliverables()}>
                        {(d) => (
                          <div class={`se-deliv is-${d.status}`}>
                            <span class="se-deliv-mark">{d.status === 'verified' ? '✓' : '✗'}</span>
                            <div class="se-deliv-main">
                              <div class="se-deliv-title">
                                <b>{deliverableTypeLabel(d)}</b>
                                <span class="se-deliv-type">{d.type}</span>
                                <span class={`se-deliv-status is-${d.status}`}>{({ verified: '已验证', invalid: '校验未通过', missing: '未提交', pending: '待校验' }[d.status] || d.status)}</span>
                                <Show when={d.attempt_no}><span class="se-deliv-type">第 {d.attempt_no} 次尝试</span></Show>
                              </div>
                              <Show when={d.title || d.detail}><div class="se-deliv-detail">{d.detail || d.title}</div></Show>
                              <Show when={d.url && /^https?:/.test(d.url)}><a class="se-deliv-link" href={d.url} target="_blank" rel="noreferrer">{d.url}</a></Show>
                            </div>
                          </div>
                        )}
                      </For>
                    </div>
                  </details>
                </Show>
              </div>
            )}
          </Show>
        </div>

        <Show when={deployWaiting() && !archived()}>
          <DeployGateCard code={task().code} group={props.group || ''} branches={deployBranches()} deploy={task().e2eDeploy || {}} toast={props.toast} refresh={api.refetch} />
        </Show>

        <div class="tabs task-tabs" role="tablist" aria-label="任务详情">
          <For each={visibleTabs()}>
            {(t) => (
              <button type="button" role="tab" aria-selected={tab() === t.key} class={`tab ${tab() === t.key ? 'is-on' : ''}`} onClick={() => setTab(t.key)}>
                <span class="tab-label">{t.label}</span>
                <Show when={t.countKey}><span class="tab-count" aria-label={`${tabCount(t.countKey)} 条`}>{tabCount(t.countKey)}</span></Show>
              </button>
            )}
          </For>
        </div>

        <Show when={tab() === 'overview'}>
          <OverviewTab data={d()} navigate={props.navigate} onOpenTab={openTab} onOpenArtifact={openArtifact} checkLabel={checkRolesLabel} />
        </Show>
        <Show when={tab() === 'sessions'}>
          <SessionsTab data={d()} navigate={props.navigate} />
        </Show>
        <Show when={tab() === 'verify'}>
          <VerifyTab data={d()} refresh={api.refetch} toast={props.toast} readOnly={archived()} />
        </Show>
        <Show when={tab() === 'artifacts'}>
          <ArtifactsTab task={task()} group={groupId()} deliverables={deliverableList()} verifications={verificationList()} focusId={artifactFocus()} />
        </Show>
        {/* Round-2: 最近动态 used to live in the 306px sidebar and rendered 8 items on every
            tab, so the sidebar (always ≥ ~1450px) stretched 产物 / 会话 / 验证 and pinned
            the document to ~1860px, leaving 300–580px of empty canvas under the main column
            (and up to 850px on short tasks). It now closes the main column instead: below the
            active tab, capped to the 3 newest entries (no nested scroll). The sidebar ends at
            or above the main column on every tab, while all sidebar cards stay reachable. */}
        <section class="task-side-card task-side-activity task-main-activity" data-testid="task-main-activity">
          <div class="task-side-head">
            <h2>最近动态</h2>
            <span class="task-side-count" title={events().length > MAIN_ACTIVITY_LIMIT ? `共 ${events().length} 条，显示最近 ${MAIN_ACTIVITY_LIMIT} 条` : undefined}>
              {events().length > MAIN_ACTIVITY_LIMIT ? `最近 ${MAIN_ACTIVITY_LIMIT} / ${events().length}` : events().length}
            </span>
          </div>
          <ActivityFeed items={events().slice(0, MAIN_ACTIVITY_LIMIT)} compact readOnly={archived()} empty="任务刚刚创建，还没有动态" />
        </section>
        </div>{/* /task-detail-main */}

        <aside class="task-detail-side" aria-label="任务关键信息与快捷入口">
          <section class="task-side-card task-side-props">
            <h2>任务属性</h2>
            <div class="task-prop"><span>状态</span><div class="task-prop-value"><StatusPill status={task().status} label={statusLabel()} size="sm" /></div></div>
            <Show when={outcomeMeta()}>
              <div class="task-prop"><span>诊断结论</span><div class="task-prop-value"><span class={`task-outcome is-${outcomeMeta().tone}`} title={`诊断结论：${outcomeMeta().label}`}><Icon name={outcomeMeta().icon} size={12} />{outcomeMeta().label}</span></div></div>
            </Show>
            <div class="task-prop"><span>流程类型</span><div class="task-prop-value">
              <Show when={!archived()} fallback={<span class="task-prop-ro"><Icon name="Workflow" size={12} /> {wfShort()}</span>}>
                <WorkflowPicker value={task().workflow || 'standard'} workflows={workflows()} busy={Boolean(busy()) || wfChanging()} onPick={pickWorkflow} />
              </Show>
            </div></div>
            <div class="task-prop"><span>所属项目</span><div class="task-prop-value">
              <Show when={!archived()} fallback={<span class="task-prop-ro"><Icon name="Blocks" size={12} /> {currentProject()?.name || task().projectName || '未归属 / 不指定'}</span>}>
                <ProjectPicker value={task().projectId || ''} projects={projects()} busy={projectBusy()} onPick={(id) => changeProject(id)} />
              </Show>
            </div></div>
            <Show when={task().scheduleId || task().schedule_id}>
              <div class="task-prop"><span>来源</span><div class="task-prop-value">
                <button type="button" class="task-prop-link" title="由定时任务自动创建；点击查看定时任务" onClick={() => props.navigate?.('/schedules')}>
                  <Icon name="CalendarClock" size={12} /> {task().scheduleName || '定时任务'}
                </button>
              </div></div>
            </Show>
            <div class="task-prop"><span>发起人</span><span class="task-prop-text">{task().requester_name || '—'}</span></div>
            <div class="task-prop"><span>创建时间</span><span class="task-prop-text">{fmtDateTime(task().created_at)}</span></div>
            <div class="task-prop"><span>更新时间</span><span class="task-prop-text">{fmtRelative(task().updated_at)}</span></div>
            <Show when={archived()}>
              <div class="task-prop"><span>归档时间</span><span class="task-prop-text">{fmtDateTime(archivedAt())}</span></div>
              <Show when={archivedFrom()}>
                <div class="task-prop"><span>归档前状态</span><span class="task-prop-text">{statusLabelOf(archivedFrom())}</span></div>
              </Show>
            </Show>
          </section>

          <section class="task-side-card">
            <div class="task-side-head"><h2>阶段进度</h2><span class="task-side-count">{passedStages()} / {countedStages()}<Show when={skippedStages() > 0}><em class="task-side-skipped-num"> · 已跳过 {skippedStages()}</em></Show></span></div>
            <Show when={stageList().length > 0} fallback={<div class="muted-note">尚未生成阶段计划。</div>}>
              <div class="task-progress" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow={stagePercent()}><span style={{ width: `${stagePercent()}%` }} /></div>
              <div class="task-side-stage">{activeStageLabel()}</div>
              <Show when={skippedStages() > 0}>
                <div class="task-side-skipped"><Icon name="CircleMinus" size={12} /> 修复段未触发（未选择跟进修复），已跳过 {skippedStages()} 个阶段，不计入进度</div>
              </Show>
              <div class="task-side-links">
                <Show when={verifyVisible()}>
                  <button type="button" onClick={() => openTab('verify')}><Icon name="ShieldCheck" size={14} /> 验证 <span>{verifyBrief()}</span><Icon name="ChevronRight" size={13} /></button>
                </Show>
                <button type="button" onClick={() => openTab('artifacts')}><Icon name="FileText" size={14} /> 产物 <span>{artifacts().length}</span><Icon name="ChevronRight" size={13} /></button>
              </div>
            </Show>
          </section>

          <section class="task-side-card task-side-runs">
            <div class="task-side-head"><h2><Icon name="Activity" size={13} /> 运行记录</h2><span class="task-side-count">{runs().length}</span></div>
            <Show when={runs().length > 0} fallback={<div class="muted-note task-side-none">还没有运行记录</div>}>
              <div class="task-side-run-list">
                <For each={[...runs()].reverse().slice(0, 4)}>{(r) => {
                  const rlabel = () => ROLE_META[r.role]?.label || r.role || 'Agent';
                  const st = () => archived()
                    ? ({ succeeded: '完成', failed: '失败', cancelled: '已取消', running: '已停止' }[r.status] || r.status || '已停止')
                    : ({ succeeded: '完成', failed: '失败', cancelled: '已取消', running: '运行中' }[r.status] || r.status || '运行中');
                  const dur = () => Math.max(0, (r.ended_at || (archived() ? (archivedAt() || r.started_at || 0) : Date.now())) - (r.started_at || 0));
                  return (
                    <button type="button" class="task-side-run" onClick={() => openRun(r.id)} title="查看这次运行的输入输出与详细过程">
                      <span class={`task-side-run-ico is-${r.role || 'other'}`}><Icon name={r.role === 'reviewer' ? 'ShieldCheck' : r.role === 'tester' ? 'BadgeCheck' : 'Wrench'} size={13} /></span>
                      <span class="task-side-run-main">
                        <span class="task-side-run-title"><b>{rlabel()}</b><i class={`is-${r.status || 'running'}`}>{st()}</i></span>
                        <span class="task-side-run-sub">{kindLabelOfInput(r.input_kind)} · {fmtDuration(dur())}{r.error ? ' · 有错误' : ''}</span>
                      </span>
                      <span class="task-side-run-time">{fmtTime(r.started_at, true)}</span>
                    </button>
                  );
                }}</For>
              </div>
              <button type="button" class="task-side-runs-all" onClick={() => openRun(null)}>
                <span class="task-side-runs-all-label"><Icon name="List" size={13} /> 查看全部运行记录</span>
                <span class="task-side-runs-all-count">{runs().length} 条 <Icon name="ChevronRight" size={12} /></span>
              </button>
            </Show>
          </section>

          <section class="task-side-card">
            <div class="task-side-head"><h2>交付与产物</h2><span class="task-side-count">{artifacts().length}</span></div>
            <div class="task-side-stats">
              <div><b>{deliverableList().length}</b><span>交付物</span></div>
              <div><b>{verificationList().length}</b><span>验收记录</span></div>
              <div><b>{verifiedDeliverables()}</b><span>交付要求</span></div>
            </div>
            <Show when={recentDeliverables().length > 0} fallback={<div class="muted-note task-side-none">还没有交付产物</div>}>
              <For each={recentDeliverables()}>{(a) => (
                <button type="button" class="task-side-artifact" onClick={() => openArtifact(a.id)} title={a.title || a.name || a.id}>
                  <Icon name="FileText" size={13} /><span>{a.title || a.name || a.id}</span>
                </button>
              )}</For>
            </Show>
            <button type="button" class="link-btn task-side-more" onClick={() => openTab('artifacts')}>查看全部产物 <Icon name="ChevronRight" size={12} /></button>
          </section>

        </aside>
        </div>{/* /task-detail-grid */}

        <Show when={runsOpen()}>
          <Modal title={runFocusId() ? `运行详情 · ${ROLE_META[focusRun()?.role]?.label || focusRun()?.role || ''}` : `运行记录 · ${task().code}`}
            subtitle={runFocusId() ? `${kindLabelOfInput(focusRun()?.input_kind)} · ${fmtDuration(Math.max(0, (focusRun()?.ended_at || Date.now()) - (focusRun()?.started_at || 0)))}；下方是这次运行的输入 / 输出，可继续打开思考过程与工具调用。` : `共 ${runs().length} 次运行；展开任意一条查看输入/输出，或继续查看思考过程与工具调用。`}
            onClose={closeRuns} width={1120}>
            <Show when={runFocusId()}>
              <div class="run-focus-toolbar"><button type="button" class="link-btn" onClick={() => setRunFocusId(null)}><Icon name="List" size={13} /> 查看全部运行记录（{runs().length}）<Icon name="ChevronRight" size={12} /></button></div>
            </Show>
            <RunsTab runs={runsModalList()} usage={taskUsage()} group={groupId()} />
          </Modal>
        </Show>

        <Show when={returnOpen()}>
          <Modal title={`退回 ${task().code}`} subtitle={`说明需要修改的地方；Builder 会在同一会话里修订${checkRolesLabel() ? `，随后重新经过 ${checkRolesLabel()}` : '，然后重新交付'}。`} onClose={() => setReturnOpen(false)}>
            <div class="field">
              <label>退回原因</label>
              <textarea autofocus rows={4} placeholder="例如：第 3 页缺少数据来源；把客户名称改为化名…" value={returnReason()} onInput={(e) => setReturnReason(e.currentTarget.value)} />
            </div>
            <div class="modal-actions">
              <button type="button" class="btn btn-ghost" onClick={() => setReturnOpen(false)}>取消</button>
              <button type="button" class="btn btn-primary" disabled={!returnReason().trim() || Boolean(busy())} onClick={() => doAction('return', { reason: returnReason() })}>
                <Show when={busy() === 'return'} fallback={<Icon name="Undo2" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show> 确认退回
              </button>
            </div>
          </Modal>
        </Show>

        <Show when={reopenOpen()}>
          <Modal title={`重新打开任务 · ${task().code}`} subtitle="签收后仍可迭代：Builder 会在原任务内按你的反馈修订，重新经过审核 / 验收并重新交付，需要你再次签收。"
            onClose={() => { if (busy() !== 'reopen') setReopenOpen(false); }} width={600}>
            <div class="field">
              <label>需要修改的内容</label>
              <textarea autofocus rows={4} placeholder="例如：测试环境里的集群配置有误，应改为正确值；同步更新配置、单测与文档。" value={reopenReason()} onInput={(e) => setReopenReason(e.currentTarget.value)} />
            </div>
            <div class="form-note"><Icon name="Info" size={14} /><span>重新打开会清除签收状态，任务回到修订流程；已有交付物与历史记录保留。</span></div>
            <div class="modal-actions">
              <button type="button" class="btn btn-ghost" disabled={busy() === 'reopen'} onClick={() => setReopenOpen(false)}>取消</button>
              <button type="button" class="btn btn-primary" data-testid="task-reopen-confirm" disabled={!reopenReason().trim() || Boolean(busy())} onClick={() => doAction('reopen', { reason: reopenReason() })}>
                <Show when={busy() === 'reopen'} fallback={<Icon name="Undo2" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show> 重新打开并修订
              </button>
            </div>
          </Modal>
        </Show>

        <Show when={signoffOpen()}>
          <Modal title={`签收交付 · ${task().code}`} subtitle="签收后任务将标记为「已签收」。请先确认已查看交付物与验收记录；如有问题请先退回修改。"
            onClose={() => { if (busy() !== 'signoff') setSignoffOpen(false); }} width={480}>
            <div class="confirm-text"><b>{task().title}</b><br />交付物 {deliverableList().length} 个 · 验收记录 {verificationList().length} 份 · 交付要求 {verifiedDeliverables()} 项已核验。</div>
            <div class="form-note"><Icon name="Info" size={14} /><span>确认签收后，任务不再等待你的确认；已签收任务会按当前工作空间的归档周期进入自动归档。签收前请先核对以上内容，避免误触。</span></div>
            <div class="modal-actions">
              <span class="modal-note"><Icon name="Check" size={13} /> 签收即确认交付验收通过</span>
              <div class="modal-actions-right">
                <button type="button" class="btn btn-ghost" disabled={busy() === 'signoff'} onClick={() => setSignoffOpen(false)}>取消</button>
                <button type="button" class="btn btn-primary" disabled={Boolean(busy())} onClick={() => doAction('signoff')}>
                  <Show when={busy() === 'signoff'} fallback={<Icon name="Check" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show> 确认签收
                </button>
              </div>
            </div>
          </Modal>
        </Show>

        <Show when={wfChangeOpen()}>
          <Modal title={`修改任务类型 · ${task().code}`}
            subtitle="修改后将取消当前运行、归档旧会话，并按新类型创建新的 Session 与 Run 重新开始；已有运行记录与产物保留。"
            onClose={() => { if (!wfChanging()) setWfChangeOpen(false); }} width={620}>
            <div class="wf-change-list" role="listbox" aria-label="任务类型">
              <For each={workflows()}>{(w) => (
                <button type="button" role="option" aria-selected={wfTarget() === w.id} aria-label={`任务类型 ${WF_SHORT_LABEL[w.id] || w.name || w.id}`}
                  class={`wf-change-opt ${wfTarget() === w.id ? 'is-on' : ''}`} onClick={() => setWfTarget(w.id)}>
                  <span class="wf-change-radio"><Show when={wfTarget() === w.id}><Icon name="Check" size={11} strokeWidth={3} /></Show></span>
                  <span class="wf-change-main">
                    <span class="wf-change-name">{WF_SHORT_LABEL[w.id] || w.name || w.id}<em>{w.id}</em></span>
                    <span class="wf-change-desc">{w.desc || ''}</span>
                  </span>
                </button>
              )}</For>
            </div>
            <Show when={wfTarget() && wfTarget() !== (task().workflow || 'standard')}>
              <div class="wf-change-warn"><Icon name="TriangleAlert" size={14} /><span>确认后会先 <b>cancel 当前运行中的任务</b>，归档现有 Agent Session，然后以新类型触发<strong>新的 Session 与新的 Run</strong>（旧运行记录与产物保留）。</span></div>
            </Show>
            <Show when={wfChangeError()}><div class="form-warn"><Icon name="AlertTriangle" size={13} />{wfChangeError()}</div></Show>
            <div class="modal-actions">
              <span class="modal-note">当前类型：{wfShort()}</span>
              <div class="modal-actions-right">
                <button type="button" class="btn btn-ghost" disabled={wfChanging()} onClick={() => setWfChangeOpen(false)}>取消</button>
                <button type="button" class="btn btn-primary" disabled={wfChanging() || !wfTarget() || wfTarget() === (task().workflow || 'standard')} onClick={confirmWorkflowChange}>
                  <Show when={wfChanging()} fallback={<Icon name="RotateCcw" size={14} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show>
                  {wfChanging() ? '正在取消并重新开始…' : '确认修改并重新开始'}
                </button>
              </div>
            </div>
          </Modal>
        </Show>

        <Show when={archiveOpen()}>
          <Modal title={`归档任务 · ${task().code}`} subtitle="归档意味着这件事已经跟进完成；只保留过程记录与交付物，不再继续执行。" onClose={() => { if (busy() !== 'archive') setArchiveOpen(false); }} width={540}>
            <div class="archive-confirm" data-testid="archive-confirm-modal">
              <div class="archive-confirm-hero">
                <span class="archive-confirm-ico"><Icon name="Archive" size={20} /></span>
                <div>
                  <b>归档后，任务将变为只读留档</b>
                  <p>不再出现在待办与项目进度的待跟进统计中，后续 main Agent 分析内容时也不会再考虑这个任务。</p>
                </div>
              </div>
              <ul class="archive-confirm-list">
                <li><Icon name="FileText" size={14} /><span><b>只保留过程记录与交付物</b>：运行记录、会话、日志与产物仍可查看、下载。</span></li>
                <li><Icon name="LockKeyhole" size={14} /><span><b>不可再继续执行</b>：不能签收、退回、重试、回复，也不能修改流程类型或所属项目。</span></li>
                <li><Icon name="Square" size={14} /><span><b>若当前仍在执行</b>：归档会立即停止正在进行的运行，并关闭尚未回答的确认 / 提问。</span></li>
                <li><Icon name="AlertTriangle" size={14} /><span><b>归档不可撤销</b>：之后无法恢复为进行中、待签收或已签收。</span></li>
              </ul>
              <Show when={isRunning()}>
                <div class="archive-confirm-warn"><Icon name="AlertTriangle" size={14} /><span>当前任务仍在执行（{statusLabel()}）：确认归档会立即停止它，未完成的阶段不会继续。</span></div>
              </Show>
              <div class="modal-actions">
                <span class="modal-note"><Icon name="Archive" size={13} /> 仅保留留档，不可撤销</span>
                <div class="modal-actions-right">
                  <button type="button" class="btn btn-ghost" data-testid="archive-cancel-btn" onClick={() => setArchiveOpen(false)} disabled={busy() === 'archive'}>取消</button>
                  <button type="button" class="btn btn-danger" data-testid="archive-confirm-btn" onClick={() => doAction('archive')} disabled={busy() === 'archive'}>
                    <Show when={busy() === 'archive'} fallback={<Icon name="Archive" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show>
                    {busy() === 'archive' ? '正在归档…' : '确认归档'}
                  </button>
                </div>
              </div>
            </div>
          </Modal>
        </Show>
      </div>
    </Show>
  );
}

// ---------------------------------------------------------------------------
// Overview tab
// ---------------------------------------------------------------------------
function StageRunsPanel(props) {
  const stages = () => props.data?.stageEngine?.stages || [];
  const decisions = () => (props.data?.stageEngine?.decisions || []).filter((d) => d.status === 'open');
  const delivs = () => props.data?.stageEngine?.deliverables || [];
  const delivLabel = (st) => ({ verified: '已验证', invalid: '校验未通过', missing: '未提交', pending: '待校验' }[st] || st);
  const [open, setOpen] = createSignal(null);
  const label = (st) => ({ pending: '待执行', running: '运行中', passed: '已通过', blocked: '待人工', failed: '失败', skipped: '未触发' }[st] || st);
  return (
    <Panel>
      <div class="card-head">
        <div>
          <h2>阶段执行</h2>
          <span class="sub">工作流画布编译出的可执行阶段 · 引擎自动推进 · 返工复用原阶段</span>
        </div>
        <span class="se-badge">Stage Engine v1</span>
      </div>
      <div class="se-stages">
        <For each={stages()}>
          {(st) => {
            const isOpen = () => open() === st.id;
            return (
              <div class={`se-stage is-${st.status}`}>
                <button type="button" class="se-stage-main" onClick={() => setOpen(isOpen() ? null : st.id)} aria-expanded={isOpen()}>
                  <span class="se-seq">{String(st.seq).padStart(2, '0')}</span>
                  <span class="se-dot" />
                  <span class="se-body">
                    <span class="se-title-line">
                      <b>{st.title}</b>
                      <span class="se-role">{st.role === 'human' ? '人工门' : (ROLE_META[st.role]?.label || st.role)}</span>
                      <span class={`se-status is-${st.status}`}>{label(st.status)}</span>
                      <Show when={(st.attempt_count || 0) > 0}>
                        <span class="se-attempt">第 {st.attempt_count} 次{st.max_attempts > 0 ? ` / 上限 ${st.max_attempts}` : ''}</span>
                      </Show>
                    </span>
                    <Show when={st.detail}><span class="se-detail">{st.detail}</span></Show>
                  </span>
                  <Show when={st.verdict}>
                    <span class={`se-verdict is-${String(st.verdict).toLowerCase()}`}>{st.verdict}</span>
                  </Show>
                  <Show when={(st.attempts || []).length > 0}>
                    <span class="se-caret">{isOpen() ? '收起' : '尝试记录'}</span>
                  </Show>
                </button>
                <Show when={isOpen()}>
                  <div class="se-attempts">
                    <Show when={(st.attempts || []).length > 0} fallback={<div class="muted-note">尚无运行记录。</div>}>
                      <For each={st.attempts}>
                        {(a) => (
                          <div class="se-attempt-row">
                            <div class="se-attempt-head">
                              <b>#{a.attempt_no} · {a.status}{a.verdict ? ` · ${a.verdict}` : ''}</b>
                              <span>{fmtDateTime(a.started_at)} → {a.ended_at ? fmtDateTime(a.ended_at) : '进行中'}</span>
                            </div>
                            <Show when={stripHarnessReminders(a.summary)}><div class="se-attempt-summary"><Markdown>{stripHarnessReminders(a.summary).slice(0, 700)}</Markdown></div></Show>
                          </div>
                        )}
                      </For>
                    </Show>
                  </div>
                </Show>
              </div>
            );
          }}
        </For>
      </div>
      <Show when={delivs().length > 0}>
        <div class="se-deliverables">
          <div class="se-deliv-head">
            <b><Icon name="PackageCheck" size={14} /> 交付要求</b>
            <span>{delivs().filter((d) => d.status === 'verified').length} / {delivs().length} 已验证 · 由引擎按类型真实核验</span>
          </div>
          <For each={delivs()}>
            {(d) => (
              <div class={`se-deliv is-${d.status}`}>
                <span class="se-deliv-mark">{d.status === 'verified' ? '✓' : '✗'}</span>
                <div class="se-deliv-main">
                  <div class="se-deliv-title">
                    <b>{deliverableTypeLabel(d)}</b>
                    <span class="se-deliv-type">{d.type}</span>
                    <span class={`se-deliv-status is-${d.status}`}>{delivLabel(d.status)}</span>
                    <Show when={d.attempt_no}><span class="se-deliv-type">第 {d.attempt_no} 次尝试</span></Show>
                  </div>
                  <Show when={d.title || d.detail}>
                    <div class="se-deliv-detail">{d.detail || d.title}</div>
                  </Show>
                  <Show when={d.url && /^https?:/.test(d.url)}>
                    <a class="se-deliv-link" href={d.url} target="_blank" rel="noreferrer">{d.url}</a>
                  </Show>
                </div>
              </div>
            )}
          </For>
        </div>
      </Show>
      <Show when={decisions().length > 0}>
        <div class="se-decisions">
          <For each={decisions()}>
            {(d) => (
              <div class="se-decision">
                <b><Icon name="ShieldCheck" size={14} /> 待你确认 · {d.kind === 'escalation' ? '升级' : d.kind === 'blocked' ? '环境阻塞' : d.kind === 'fix_decision' ? '是否跟进修复' : '问题'}</b>
                <span>{String(d.question || '').slice(0, 400)}</span>
              </div>
            )}
          </For>
        </div>
      </Show>
    </Panel>
  );
}

function OverviewTab(props) {
  const task = () => props.data?.task || {};
  const runs = () => props.data?.runs || [];
  const events = () => props.data?.events || [];
  const artifacts = () => props.data?.artifacts || [];
  const settings = () => props.data?.settings || {};
  const wfSpec = () => props.data?.workflowSpec || {};
  const wfGates = () => wfSpec().gates || {};
  const deliverables = () => artifacts().filter((a) => a.category === 'deliverable');
  const verifications = () => artifacts().filter((a) => a.category === 'verification');
  // 关键产出：已核验的 Git 分支（比纯文字摘要优先展示）
  const stageDeliverables = () => (props.data?.stageEngine?.deliverables || []).filter((d) => d.status === 'verified');
  const outcomeBranches = () => stageDeliverables().filter((d) => d.type === 'git_branch').flatMap((d) => {
    const ev = d.evidence || {};
    if (Array.isArray(ev.branches)) return ev.branches;
    if (ev.branch) return [ev];
    if (Array.isArray(d.value)) return d.value;
    return d.value && d.value.branch ? [d.value] : [];
  });
  const reviewRun = () => [...runs()].reverse().find((r) => r.role === 'reviewer');
  const testRun = () => [...runs()].reverse().find((r) => r.role === 'tester');
  const archived = () => task().status === 'archived';
  const showEmptyResult = () => !task().builder_summary && (archived() || !['done', 'awaiting_signoff'].includes(task().status));
  const reviewText = () => stripHarnessReminders(task().review_summary || '').replace(/\s*VERDICT\s*[:：]?\s*(PASS|FAIL)\s*/ig, '').slice(0, 520);
  const testText = () => stripHarnessReminders(task().test_summary || '').replace(/\s*VERDICT\s*[:：]?\s*(PASS|FAIL)\s*/ig, '').slice(0, 520);
  const execSummary = () => (task().roleConfigs || []).map((r) => `${(ROLE_META[r.role] || {}).label || r.role}: ${({'dsh-acp':'DSH ACP','opencode-acp':'opencode ACP','pi-rpc':'pi RPC','codex-cli':'Codex CLI'})[r.executor] || r.executor || 'DSH ACP'}${r.model ? `（${r.model}）` : ''}`).join(' · ') || '—';
  const workflowName = () => wfSpec().name || WF_SHORT_LABEL[task().workflow || 'standard'] || task().workflow || '标准交付';
  const reviewerEnabled = () => wfGates().reviewer !== undefined ? Boolean(wfGates().reviewer) : settings().reviewer !== false;
  const testerEnabled = () => {
    const on = wfGates().tester !== undefined ? Boolean(wfGates().tester) : settings().tester !== false;
    if (!on) return false;
    const testerStages = (props.data?.stageEngine?.stages || []).filter((x) => x.role === 'tester');
    // diagnose 的回归验收只在选择「跟进修复」后执行；未选修复（阶段 skipped）时不显示空的 Tester 门禁卡。
    return !(testerStages.length > 0 && testerStages.every((x) => x.status === 'skipped'));
  };
  const checkLabel = () => (props.checkLabel ? props.checkLabel() : [reviewerEnabled() ? 'Reviewer' : '', testerEnabled() ? 'Tester' : ''].filter(Boolean).join(' / '));
  return (
    <div class="overview-grid">
      <div class="overview-main">
        <Panel>
          <div class="card-head"><div><h2>用户委托</h2></div></div>
          <div class="prompt-read">{task().prompt}</div>
        </Panel>

        <Panel>
          <div class="card-head">
            <div><h2>交付结果</h2></div>
            <Show when={artifacts().length > 0}>
              <button type="button" class="text-link" onClick={() => props.onOpenTab('artifacts')}>全部产物 <Icon name="ChevronRight" size={14} /></button>
            </Show>
          </div>
          <Show when={outcomeBranches().length > 0}>
            <div class="outcome-list" aria-label="关键产出">
              <For each={outcomeBranches()}>
                {(b) => (
                  <div class="outcome-row">
                    <span class="outcome-kind">Git 分支</span>
                    <code class="outcome-branch">{b.repo ? `${b.repo} · ` : ''}{b.branch}</code>
                    <span class="outcome-meta">{b.base ? `${b.base} +${b.ahead || 0} commit` : ''}{b.additions != null ? ` · ${(b.files || []).length} 文件 +${b.additions}/-${b.deletions}` : ''}{b.head ? ` · head ${String(b.head).slice(0, 8)}` : ''}</span>
                  </div>
                )}
              </For>
            </div>
          </Show>
          <Show when={task().builder_summary} fallback={
            <Show when={archived()} fallback={
              <Show when={showEmptyResult()} fallback={<div class="muted-note">暂无总结。</div>}>
                <div class="result-waiting">
                  <Icon name="LoaderCircle" size={16} class={['building', 'reviewing', 'testing'].includes(task().status) ? 'spin' : ''} />
                  <div>
                    <b>{task().status === 'queued' ? '任务已排队，马上开始' : task().status === 'failed' ? '本轮没有产出总结' : '正在产出交付物'}</b>
                    <p>{task().status === 'failed' ? (task().error || '请查看运行记录，或重试任务。') : `Builder 正在工作区里写入文件${checkLabel() ? `，随后由 ${checkLabel()} 独立检查。` : '，完成后直接交付。'}`}</p>
                  </div>
                </div>
              </Show>
            }>
              <div class="result-waiting is-archived">
                <Icon name="Archive" size={16} />
                <div>
                  <b>已归档，没有产出总结</b>
                  <p>这个任务在归档前没有留下 Builder 总结；过程记录与运行历史仍可在「运行记录」「会话」等标签中查看。</p>
                </div>
              </div>
            </Show>
          }>
            <div class="result-summary"><Markdown>{stripHarnessReminders(task().builder_summary)}</Markdown></div>
          </Show>
          <Show when={deliverables().length > 0}>
            <div class="deliverable-strip">
              <div class="strip-label">交付文件 <span>{deliverables().length}</span></div>
              <div class="file-chips">
                <For each={deliverables()}>
                  {(a) => (
                    <button type="button" class="file-chip" onClick={() => props.onOpenArtifact(a.id)} title={`预览 ${a.path}`}>
                      {fileIcon(a.kind)}<span>{a.path}</span><em>{kindLabel(a.kind)} · {fmtSize(a.size)}</em>
                    </button>
                  )}
                </For>
              </div>
            </div>
          </Show>
          <Show when={archived() && deliverables().length === 0}>
            <div class="archive-empty-note"><Icon name="FileText" size={13} /><span>没有可展示的交付物（归档前未产出交付文件）。</span></div>
          </Show>
        </Panel>

        {/* Quality gates only exist for workflows that actually run Reviewer / Tester. */}
        <Show when={reviewerEnabled() || testerEnabled()}>
          <Panel>
            <div class="card-head"><div><h2>质量门禁</h2></div></div>
            <div class={`gate-grid ${reviewerEnabled() && testerEnabled() ? '' : 'is-single'}`}>
              <Show when={reviewerEnabled()}>
                <div class="gate-card">
                  <div class="gate-head"><span class="gate-title"><RoleBadge role="reviewer" small /></span><Show when={!archived() || task().review_summary}><TinyVerdict text={task().review_summary} /></Show></div>
                  <Show when={task().review_summary} fallback={<div class="muted-note">{archived() ? '归档前没有 Reviewer 审核记录。' : ['queued', 'building'].includes(task().status) ? '等 Builder 产出后开始审核。' : 'Reviewer 尚未运行。'}</div>}>
                    <div class="gate-meta">{reviewRun() ? `${fmtDuration((reviewRun().ended_at || 0) - (reviewRun().started_at || 0))} · 上下文 ${Math.round(reviewRun().context_pct || 0)}%` : ''}</div>
                    <div class="gate-text gate-md"><Markdown>{reviewText()}</Markdown></div>
                  </Show>
                </div>
              </Show>
              <Show when={testerEnabled()}>
                <div class="gate-card">
                  <div class="gate-head"><span class="gate-title"><RoleBadge role="tester" small /></span><Show when={!archived() || task().test_summary}><TinyVerdict text={task().test_summary} /></Show></div>
                  <Show when={task().test_summary} fallback={<div class="muted-note">{archived() ? '归档前没有 Tester 验收记录。' : ['queued', 'building', 'reviewing'].includes(task().status) ? '等审核通过后开始验收。' : 'Tester 尚未运行。'}</div>}>
                    <div class="gate-meta">{testRun() ? `${fmtDuration((testRun().ended_at || 0) - (testRun().started_at || 0))} · 上下文 ${Math.round(testRun().context_pct || 0)}%` : ''}</div>
                    <div class="gate-text gate-md"><Markdown>{testText()}</Markdown></div>
                  </Show>
                </div>
              </Show>
            </div>
            <Show when={verifications().length > 0}>
              <div class="verify-links">
                <For each={verifications()}>
                  {(v) => (
                    <button type="button" class="mini-file" onClick={() => props.onOpenArtifact(v.id)}>
                      {fileIcon(v.kind)} {v.path} <Icon name="ChevronRight" size={13} />
                    </button>
                  )}
                </For>
              </div>
            </Show>
          </Panel>
        </Show>
      </div>

    </div>
  );
}

// ---------------------------------------------------------------------------
// Session topology / sessions tab
// ---------------------------------------------------------------------------
function SessionTopology(props) {
  const d = () => props.data || {};
  const task = () => d().task || {};
  const sessions = () => d().sessions || [];
  const runs = () => d().runs || [];
  const handoffs = () => d().handoffs || [];
  const mainSession = () => d().mainSession || {};
  const settings = () => d().settings || {};
  // Only render roles this task actually has: workflow roles + compiled stage roles + any
  // existing historical sessions (so an executor switch still shows its archived session).
  const roleOrder = ['builder', 'reviewer', 'tester'];
  const roles = () => {
    const wfRoles = d().workflowSpec?.roles || [];
    const stageRoles = (d().stageEngine?.stages || []).map((s) => s.role).filter((r) => roleOrder.includes(r));
    const sessRoles = sessions().filter((s) => s.kind === 'agent').map((s) => s.role).filter((r) => roleOrder.includes(r));
    const set = new Set([...wfRoles, ...stageRoles, ...sessRoles].filter((r) => roleOrder.includes(r)));
    const out = roleOrder.filter((r) => set.has(r));
    return out.length ? out : ['builder'];
  };
  const taskSession = () => sessions().find((s) => s.kind === 'task');
  const byRole = (role) => sessions().filter((s) => s.kind === 'agent' && s.role === role);
  const sortedFor = (role) => {
    const list = byRole(role);
    const active = list.filter((s) => s.status === 'active').sort((a, b) => b.created_at - a.created_at);
    const archived = list.filter((s) => s.status !== 'active').sort((a, b) => b.created_at - a.created_at);
    return [...active, ...archived];
  };
  return (
    <div class="topology">
      <div class="topo-top">
        <div class="sess-card main-card">
          <div class="sess-top"><span class="sess-kicker"><span class="sess-num">01</span> 接入与路由</span><span class="sess-tag">Puck · 主会话</span></div>
          <div class="sess-name">主会话 · 每工作空间独立</div>
          <div class="sess-id mono">{mainSession()?.id || 'main-global-s1'}</div>
          <ContextBar pct={mainSession()?.context_pct || 0} soft={settings().softHandoffPct} hard={settings().hardHandoffPct} />
          <div class="sess-foot"><span>本工作空间唯一 · 统一接收用户消息</span><span>Task Index</span></div>
          <div class="sess-note"><Icon name="GitBranch" size={12} /><span>上下文达软阈值 {settings().softHandoffPct}% 自动 handoff 轮替；路由 / 引用映射保留在 DB，轮替对用户无感。</span></div>
          <div class="sess-signals"><span>路由信号</span><em>引用回复</em><em>任务编号</em><em>主 Agent 语义判定</em><em>本会话近期消息 + 任务索引</em><em>低置信度先问</em></div>
        </div>
        <div class="topo-arrow"><Icon name="ArrowUpRight" size={18} /><span>路由</span></div>
        <div class="sess-card task-card">
          <div class="sess-top"><span class="sess-kicker"><span class="sess-num">02</span> 任务主理</span><span class="sess-tag is-accent">Puck · 任务会话</span></div>
          <div class="sess-name">任务会话 · {task().code}</div>
          <div class="sess-id mono">{taskSession()?.id || `puck-task-${String(task().code || '').toLowerCase()}`}</div>
          <div class="sess-state-row"><StatusPill status={task().status} label={task().statusLabel} size="sm" /><span class="sess-dim">状态在 DB，可重建</span></div>
          <div class="sess-foot"><span>持有 Brief / 决策 / 调度 / 回执</span><span>Context Packet</span></div>
          <div class="sess-note"><Icon name="GitBranch" size={12} /><span>入站经本工作空间 Main Session；出站由任务会话直接以 Puck 身份发送（不经 Main）。回复为文本指令。</span></div>
          <div class="sess-signals"><span>推送上下文</span><em>Brief / 标准</em><em>冻结快照</em><em>上轮 findings</em><em>用户插话</em></div>
        </div>
      </div>

      <div class="topo-section-head"><span class="sess-kicker"><span class="sess-num">03</span> 角色执行</span><span class="sess-section-sub">各自独立会话 · 任务内复用 · 上下文过高自动 handoff</span></div>
      <div class={`agent-grid is-${Math.min(roles().length, 3)}`}>
        <For each={roles()}>
          {(role) => {
            const list = () => sortedFor(role);
            return (
              <div class={`agent-col agent-col-${ROLE_META[role].color}`}>
                <div class="agent-col-head">
                  <span class={`agent-logo agent-logo-${ROLE_META[role].color}`}>{ROLE_META[role].initial}</span>
                  <div><div class="agent-col-title">{ROLE_META[role].label} <em>{ROLE_META[role].desc}</em></div><div class="agent-col-sub">独立 Agent Session · 执行器按角色配置</div></div>
                  <span class={`agent-count ${list().length ? '' : 'is-empty'}`}>{list().length ? `${list().length} 个会话` : (task().status === 'archived' ? '无记录' : '待创建')}</span>
                </div>
                <Show when={list().length > 0} fallback={<div class="agent-placeholder">{task().status === 'archived' ? '归档前没有该角色的会话记录' : '尚未运行 · 任务推进到该阶段时创建独立会话'}</div>}>
                  <For each={list()}>
                    {(s) => {
                      const runsFor = () => runs().filter((r) => r.session_id === s.id);
                      const activeS = () => s.status === 'active';
                      return (
                        <div class={`agent-card ${activeS() ? '' : 'is-archived'}`}>
                          <div class="agent-card-top">
                            <span class="agent-state"><span class={`dot ${activeS() ? 'dot-live' : 'dot-old'}`} />{activeS() ? (runsFor().some((r) => r.status === 'running') ? '运行中' : '可复用') : '已归档（旧）'}</span>
                            <Show when={s.handoff_from}><span class="agent-handoff-flag"><Icon name="GitBranch" size={11} /> handoff 续接</span></Show>
                          </div>
                          <div class="agent-ext mono" title={s.external_session_id || ''}>{s.external_session_id ? String(s.external_session_id).slice(0, 20) : '（首次运行后写入执行器 session id）'}</div>
                          <ContextBar pct={s.context_pct || 0} soft={settings().softHandoffPct} hard={settings().hardHandoffPct} />
                          <div class="agent-meta-row"><span>{({'dsh-acp':'DSH ACP','opencode-acp':'opencode ACP','pi-rpc':'pi RPC','codex-cli':'Codex CLI'})[s.executor] || s.executor || 'DSH ACP'}{s.model ? ` · ${s.model}` : ''}</span><span>{runsFor().length} 次运行</span></div>
                          <div class="agent-foot">
                            {runsFor().length ? <span>{runsFor().map((r) => kindLabelOfInput(r.input_kind)).join(' → ')}</span> : <span>尚未运行</span>}
                            <Show when={s.context_used > 0}><span class="mono">{fmtTokens(s.context_used)} / {fmtTokens(s.context_window)}</span></Show>
                          </div>
                        </div>
                      );
                    }}
                  </For>
                </Show>
              </div>
            );
          }}
        </For>
      </div>

      <Show when={handoffs().length > 0}>
        <div class="handoff-block">
          <div class="card-head"><div><h2>自动 handoff · 交接血缘</h2><span class="sub">上下文达阈值 → 新会话继承交接摘要 → 旧会话归档</span></div><span class="chip-warn">{handoffs().length} 次</span></div>
          <div class="handoff-list">
            <For each={handoffs()}>
              {(h) => (
                <div class="handoff-card">
                  <div class="handoff-from"><span class="mono">{h.from_session_id}</span><em>已交接</em></div>
                  <Icon name="ArrowUpRight" size={15} class="handoff-arrow" />
                  <div class="handoff-to"><span class="mono">{h.to_session_id}</span><em>{h.reason}</em></div>
                  <div class="handoff-meta"><span class="chip-warn">触发 {Math.round(h.trigger_pct || 0)}%</span><span>{fmtTime(h.created_at, true)}</span></div>
                </div>
              )}
            </For>
          </div>
        </div>
      </Show>
    </div>
  );
}

function SessionsTab(props) {
  const d = () => props.data || {};
  const task = () => d().task || {};
  const archived = () => task().status === 'archived';
  const inputs = () => d().inputs || [];
  const routing = () => d().routing || [];
  const routeKind = (decision) => decision === 'new_task' ? '新建任务' : decision === 'route_existing' ? '路由到任务会话' : decision === 'control' ? '控制指令' : decision === 'clarify' ? '先澄清' : decision === 'pending' ? '主 Agent 判定中…' : '直接回答';
  const flowKind = (kind) => ({ signoff_fix: '退回修订', steer: '插话补充', answer: '回答追问', retry: '重试', new_task: '任务发起' }[kind] || kindLabelOfInput(kind) || '用户输入');
  const flowStatus = (status) => ({
    applied: '已纳入',
    pending: archived() ? '已关闭' : '待纳入',
    delivered: archived() ? '已关闭' : '本轮已送达',
    discarded: '已作废',
  }[status] || status || '');

  // One natural timeline: each user input sits directly above the Main Session routing decision
  // that handled it. Routing rows and task_inputs are joined by message_id; inputs created
  // without an inbound message (e.g. workbench retry) appear as manual, route-less steps.
  const flowItems = createMemo(() => {
    const ins = inputs();
    const rs = routing();
    const inputByMsg = new Map();
    for (const i of ins) if (i.message_id) inputByMsg.set(i.message_id, i);
    const used = new Set();
    const items = [];
    for (const r of rs) {
      let inp = r.message_id ? inputByMsg.get(r.message_id) : null;
      if (inp && used.has(inp.id)) inp = null;
      if (inp) used.add(inp.id);
      items.push({ key: `r:${r.id}`, created_at: r.created_at || 0, route: r, input: inp });
    }
    for (const i of ins) if (!used.has(i.id)) items.push({ key: `i:${i.id}`, created_at: i.created_at || 0, route: null, input: i });
    items.sort((a, b) => (b.created_at || 0) - (a.created_at || 0));
    return items;
  });
  return (
    <div class="sessions-tab">
      <SessionTopology data={d()} />
      <Panel class="sess-flow-panel">
        <div class="card-head">
          <div>
            <h2>输入与路由</h2>
            <span class="sub">用户每一次补充 / 退回 / 回答 → 主会话判断 → 送入任务会话；按时间倒序合并展示，可在列表内滚动查看</span>
          </div>
          <span class="count-chip">{inputs().length} 条输入 · {routing().length} 条路由</span>
        </div>
        <Show when={flowItems().length > 0} fallback={<div class="muted-note">还没有输入与路由记录。任务从工作台发起后，这里会出现完整过程。</div>}>
          <div class="flow-scroll" role="region" aria-label="输入与路由记录">
          <div class="flow-list">
            <For each={flowItems()}>
              {(it) => {
                const r = () => it.route;
                const i = () => it.input;
                const kind = () => i()?.kind || (r()?.decision === 'new_task' ? 'new_task' : r()?.input_kind || '');
                const isNew = () => r()?.decision === 'new_task';
                return (
                  <div class={`flow-item ${i() ? 'has-input' : 'is-route-only'}`}>
                    <div class="flow-rail"><span class={`flow-dot kind-${kind()}`} /><span class="flow-line" /></div>
                    <div class="flow-main">
                      <div class="flow-top">
                        <span class={`flow-kind kind-${kind()}`}>{flowKind(kind())}</span>
                        <Show when={i() && !isNew()}><span class={`flow-status is-${i().status}`}>{flowStatus(i().status)}</span></Show>
                        <span class="flow-time">{fmtTime(it.created_at, true)}</span>
                      </div>
                      <Show when={i()}><div class="flow-text">{i().text}</div></Show>
                      <Show when={isNew() && !i()}><div class="flow-text is-new">用户发起任务：{task().title}</div></Show>
                      <Show when={r()} fallback={
                        <div class="flow-route is-manual">
                          <span class="flow-route-head"><Icon name="MessageCircle" size={12} /><b>工作台</b><span class="flow-route-kind">直接加入任务输入</span></span>
                          <span class="flow-route-reason">工作台操作（重试 / 补充）直接送入任务会话，无需经过主会话路由。</span>
                        </div>
                      }>
                        <div class={`flow-route is-${r().decision}`}>
                          <span class="flow-route-head">
                            <Icon name="GitBranch" size={12} /><b>主会话</b>
                            <span class={`flow-route-kind kind-${r().decision}`}>{routeKind(r().decision)}{r().decision === 'route_existing' ? ` → ${task().code}` : ''}</span>
                            <Show when={r().decision === 'route_existing' && r().input_kind && r().input_kind !== i()?.kind}><span class="flow-route-sub">· {kindLabelOfInput(r().input_kind)}</span></Show>
                          </span>
                          <Show when={r().reason}><span class="flow-route-reason">依据：{r().reason}</span></Show>
                        </div>
                      </Show>
                    </div>
                  </div>
                );
              }}
            </For>
          </div>
          </div>
        </Show>
        <div class="sess-footline">入站统一经本工作空间主 Agent（引用映射 → 任务编号 → 显式新任务指令 → 主 Agent 语义判定；低置信度先问，不可用时回退规则）。命中后作为任务输入送入任务会话；运行中的补充会在本轮结束后作为 follow-up 立即送达，回执如实说明。</div>
      </Panel>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Artifacts tab
// ---------------------------------------------------------------------------
function ArtifactsTab(props) {
  const gid = () => props.group || (props.task || {}).group_id || '';
  const all = createMemo(() => [...(props.deliverables || []), ...(props.verifications || [])]);
  const [selectedId, setSelectedId] = createSignal(props.focusId || all()[0]?.id || null);
  const [art, setArt] = createSignal(null);
  const [loading, setLoading] = createSignal(false);
  const [err, setErr] = createSignal(null);
  let lastKey = null;

  // Polling refreshes the task/artifact arrays every tick. Keep the selected
  // artifact object stable while its identity and metadata are unchanged, so
  // the preview components are not torn down and re-rendered on every poll.
  const sameArtifact = (a, b) => a === b || Boolean(a && b && a.id === b.id && a.kind === b.kind && a.name === b.name && a.path === b.path && a.size === b.size);
  const selected = createMemo(() => all().find((a) => a.id === selectedId()) || null, null, { equals: sameArtifact });
  const ext = () => {
    const s = selected();
    return s ? String(s.name || s.path || '').toLowerCase().split('.').pop() : '';
  };
  const isImage = () => {
    const s = selected();
    return Boolean(s && (s.kind === 'image' || ['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'bmp', 'avif'].includes(ext())));
  };

  createEffect(() => {
    const s = selected();
    const t = props.task || {};
    if (!s) { lastKey = null; setArt(null); setErr(null); setLoading(false); return; }
    if (isImage()) { lastKey = null; setArt(null); setErr(null); setLoading(false); return; }
    const key = `${s.id}::${t.id || ''}::${t.updated_at || ''}::${gid()}`;
    // Polling re-renders this tab while the preview request is in flight (a new selection
    // object with the same key). Don't cancel that request on effect cleanup — compare the
    // key when it settles — otherwise a slow fetch sticks on "读取文件…" forever.
    if (lastKey === key) return;
    lastKey = key;
    setLoading(true); setErr(null);
    getJson(withGroup(`/api/tasks/${encodeURIComponent(t.id || t.code)}/artifacts/${encodeURIComponent(s.id)}`, gid()))
      .then((d) => { if (lastKey === key) { setArt(d); setLoading(false); } })
      .catch((e) => { if (lastKey === key) { setErr(e?.message || '读取失败'); setLoading(false); } });
  });

  const sel = () => selected() || all()[0] || null;
  const artifactsBase = () => {
    const t = props.task || {};
    return `/api/tasks/${encodeURIComponent(t.id || t.code)}/artifacts`;
  };
  return (
    <Show when={all().length > 0} fallback={
      <EmptyState icon={<Icon name="FileText" size={20} />} title="还没有产物">
        任务产出交付文件或验收记录后会出现在这里。
      </EmptyState>
    }>
      <div class="artifact-layout">
        <div class="artifact-side">
          <Show when={(props.deliverables || []).length > 0}>
            <div class="artifact-group">
              <div class="artifact-group-label">交付文件 <span>{(props.deliverables || []).length}</span></div>
              <For each={props.deliverables || []}>
                {(a) => (
                  <button type="button" class={`artifact-item ${selectedId() === a.id ? 'is-on' : ''}`} onClick={() => setSelectedId(a.id)}>
                    <span class="art-ico">{fileIcon(a.kind)}</span>
                    <span class="art-name">{a.path}<em>{kindLabel(a.kind)} · {fmtSize(a.size)}</em></span>
                    <Icon name="ChevronRight" size={14} />
                  </button>
                )}
              </For>
            </div>
          </Show>
          <Show when={(props.verifications || []).length > 0}>
            <div class="artifact-group">
              <div class="artifact-group-label">验收记录 <span>{(props.verifications || []).length}</span></div>
              <For each={props.verifications || []}>
                {(a) => (
                  <button type="button" class={`artifact-item ${selectedId() === a.id ? 'is-on' : ''}`} onClick={() => setSelectedId(a.id)}>
                    <span class="art-ico is-verify"><Icon name="ShieldCheck" size={16} /></span>
                    <span class="art-name">{a.path}<em>{a.role === 'tester' ? 'Tester 验收' : a.role === 'reviewer' ? 'Reviewer 审核' : '验收记录'}</em></span>
                    <Icon name="ChevronRight" size={14} />
                  </button>
                )}
              </For>
            </div>
          </Show>
        </div>
        <div class="artifact-preview">
          <Show when={sel()}>
            {(s) => (
              <>
                <div class="preview-head">
                  <div class="preview-title">{fileIcon(s().kind)} <b title={s().path}>{s().path}</b><span class="preview-kind">{kindLabel(s().kind)}</span></div>
                  <div class="preview-head-actions">
                    <a class="btn btn-ghost btn-sm" href={withGroup(`${artifactsBase()}/${encodeURIComponent(s().id)}?download=1`, gid())}><Icon name="Download" size={14} /> 下载</a>
                    <a class="btn btn-soft btn-sm preview-reader-link" href={previewHref((props.task || {}).code || '', s().id, gid())} title="在独立阅读页打开"><Icon name="Maximize2" size={14} /> 阅读页</a>
                  </div>
                </div>
                <Show when={loading()}>
                  <div class="preview-loading"><Spinner label="读取文件…" /></div>
                </Show>
                <Show when={err()}><div class="preview-loading"><ErrorBox message={err()} /></div></Show>
                <Show when={!loading() && !err() && s()}>
                  <Show when={isImage()} fallback={
                    <Show when={art()} fallback={<div class="preview-loading"><Spinner label="读取文件…" /></div>}>
                      <Show when={(art().content !== null && art().content !== undefined) || needsRawPreview(s())} fallback={
                        <div class="binary-preview">
                          <div class="binary-ico">{fileIcon(s().kind)}</div>
                          <b>{s().name}</b>
                          <p>{art().note || '此文件为二进制格式，无法在浏览器内直接预览。'} 大小 {fmtSize(art().size ?? s().size)}。</p>
                          <a class="btn btn-primary btn-sm" href={withGroup(`${artifactsBase()}/${encodeURIComponent(s().id)}?download=1`, gid())}><Icon name="Download" size={14} /> 下载查看</a>
                        </div>
                      }>
                        <div class="preview-scroll">
                          <ArtifactViewer artifact={s()} content={art().content} imageSrc={withGroup(`${artifactsBase()}/${encodeURIComponent(s().id)}`, gid())} rawSrc={withGroup(`${artifactsBase()}/${encodeURIComponent(s().id)}?raw=1`, gid())} />
                          <Show when={art().truncated}><div class="muted-note">内容过长，仅展示前 400k 字符，请下载查看完整文件。</div></Show>
                        </div>
                      </Show>
                    </Show>
                  }>
                    <div class="preview-scroll image-preview"><img src={withGroup(`${artifactsBase()}/${encodeURIComponent(s().id)}`, gid())} alt={s().name} /></div>
                  </Show>
                </Show>
              </>
            )}
          </Show>
        </div>
      </div>
    </Show>
  );
}
