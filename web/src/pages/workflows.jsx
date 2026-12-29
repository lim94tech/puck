// 工作流：不同工作类型的阶段模板与门禁（独立页面 /workflows）。
import { createSignal, For, Show } from 'solid-js';
import { Icon } from '../components/icons.jsx';
import { ErrorBox, Modal, PageHead, Panel, SelectMenu, Spinner, Toggle } from '../components/ui.jsx';
import { postJson, putJson, useApi } from '../lib/api.js';
import { STAGE_REQUIREMENTS, StageDesigner, stagesFromWorkflow, stagesPayload } from './workflow-designer.jsx';

const ROLE_LABEL = { builder: 'Builder', reviewer: 'Reviewer', tester: 'Tester' };
const ROLE_COLOR = { builder: 'blue', reviewer: 'amber', tester: 'green' };
const AUTO_WF_IDS = ['standard', 'dev', 'review', 'doc', 'answer', 'diagnose'];
const AUTO_WF_NAME = { standard: '标准交付', dev: '开发（方案 → 审核 → 开发 → Code Review → 验收）', review: 'Code Review / 评审 / 巡检（仅 Reviewer）', doc: '文档 / 方案 / 操作（Builder → Reviewer）', answer: '快速问答 / 调研（仅 Builder）', diagnose: '问题定位 / 根因分析（定位 → 按需修复）' };
const AUTO_WF_SHORT = { standard: '标准交付', dev: '开发', review: '评审 / 巡检', doc: '文档 / 方案 / 操作', answer: '快速问答 / 调研', diagnose: '定位 / 排查' };

const autoKeywordsToText = (kws) => (Array.isArray(kws) ? kws.join(', ') : '');
const autoTextToKeywords = (text) => String(text || '').split(/[,，、\n]+/).map((s) => s.trim()).filter(Boolean);

// 自动识别：主 Agent 语义判定优先；以下有序关键词规则 + 回退工作流仅在语义分类不可用时兜底。
function AutoWorkflowModal(props) {
  const wf = props.workflow || {};
  const defaults = wf.defaults || { rules: [], fallback: 'standard' };
  const [rules, setRules] = createSignal((wf.rules || defaults.rules || []).map((r) => ({ workflow: r.workflow, keywordsText: autoKeywordsToText(r.keywords) })));
  const [fallback, setFallback] = createSignal(wf.fallback || 'standard');
  const [busy, setBusy] = createSignal(false);
  const [err, setErr] = createSignal(null);
  const [notice, setNotice] = createSignal(null);
  const [sample, setSample] = createSignal('');
  const [tryBusy, setTryBusy] = createSignal(false);
  const [tryResult, setTryResult] = createSignal(null);
  const [tryErr, setTryErr] = createSignal(null);
  const wfName = (id) => AUTO_WF_NAME[id] || id;
  const clearTry = () => { setTryResult(null); setTryErr(null); };
  const updateRule = (idx, field, val) => { clearTry(); setRules((prev) => prev.map((r, i) => (i === idx ? { ...r, [field]: val } : r))); };
  const addRule = () => { setNotice(null); clearTry(); setRules((prev) => [...prev, { workflow: 'review', keywordsText: '' }]); };
  const removeRule = (idx) => { clearTry(); setRules((prev) => prev.filter((_, i) => i !== idx)); };
  const moveRule = (idx, dir) => setRules((prev) => {
    clearTry();
    const j = idx + dir;
    if (j < 0 || j >= prev.length) return prev;
    const copy = [...prev];
    [copy[idx], copy[j]] = [copy[j], copy[idx]];
    return copy;
  });
  const loadDefaults = () => {
    setRules((defaults.rules || []).map((r) => ({ workflow: r.workflow, keywordsText: autoKeywordsToText(r.keywords) })));
    setFallback(defaults.fallback || 'standard');
    setErr(null);
    clearTry();
    setNotice('已载入内置默认规则，点击「保存修改」后生效。');
  };
  const buildRulesPayload = () => rules().map((r) => ({ workflow: r.workflow, keywords: autoTextToKeywords(r.keywordsText) }));
  async function tryMatch() {
    if (tryBusy() || !sample().trim()) return;
    setTryBusy(true); setTryErr(null); setTryResult(null);
    try {
      const r = await postJson('/api/workflows/auto/preview', { prompt: sample().trim(), rules: buildRulesPayload(), fallback: fallback(), semantic: true });
      setTryResult(r.result || r);
    } catch (e) { setTryErr(e?.message || '试匹配失败'); }
    finally { setTryBusy(false); }
  }
  async function save() {
    if (busy()) return;
    const out = [];
    for (let i = 0; i < rules().length; i++) {
      const r = rules()[i];
      const kws = autoTextToKeywords(r.keywordsText);
      if (!kws.length) { setErr(`第 ${i + 1} 条规则至少填写一个关键词`); return; }
      if (!AUTO_WF_IDS.includes(r.workflow)) { setErr(`第 ${i + 1} 条规则的交付流程无效`); return; }
      out.push({ workflow: r.workflow, keywords: kws });
    }
    setBusy(true); setErr(null); setNotice(null);
    try {
      const r = await putJson('/api/workflows/auto', { rules: out, fallback: fallback() });
      props.onSaved(r.workflow || wf, 'saved');
    } catch (e) {
      setErr(e?.message || '保存失败');
      setBusy(false);
    }
  }
  async function resetToDefaults() {
    if (busy()) return;
    setBusy(true); setErr(null);
    try {
      const r = await postJson('/api/workflows/auto/reset');
      props.onSaved(r.workflow || wf, 'reset');
    } catch (e) {
      setErr(e?.message || '恢复默认失败');
      setBusy(false);
    }
  }
  return (
    <Modal
      title="自动识别与兜底规则"
      subtitle="默认由主 Agent 按任务语义判断工作流；主 Agent 不可用时才按下方的有序关键词规则兜底。显式选择的工作流始终优先。"
      onClose={props.onClose}
      width={880}
      className="wf-auto-modal"
    >
      <div class="wf-auto-intro">
        <span class="cap-badge is-soft">仅作用于本工作空间</span>
        <span>英文关键词按独立单词 / 短语匹配（<code>cr</code> 不会命中 <code>create</code>，<code>review</code> 不会命中 <code>preview</code>）；中文按包含匹配；不区分大小写。</span>
      </div>
      <div class="field-row two wf-auto-top">
        <div class="field">
          <label>匹配不到时回退到</label>
          <SelectMenu ariaLabel="回退工作流" value={fallback()} onChange={(v) => { setFallback(v); setNotice(null); clearTry(); }} options={AUTO_WF_IDS.map((id) => ({ value: id, label: autoNameOr(id) }))} />
          <span class="field-hint">没有规则时会直接用这个回退工作流；新建任务默认选「自动识别」。</span>
        </div>
        <div class="wf-auto-summary">
          <div><b>{rules().length}</b> 条规则 · 回退「{AUTO_WF_SHORT[fallback()] || fallback()}」</div>
          <span>{wf.customized ? '当前有自定义规则' : '当前使用内置默认规则'}</span>
        </div>
      </div>
      <div class="wf-auto-rules-head"><h3>关键词规则</h3><span>从上到下匹配，越靠前优先级越高</span></div>
      <div class="wf-auto-rules">
        <Show when={rules().length > 0} fallback={<div class="wf-auto-empty">还没有规则 — 所有「自动识别」任务都会使用回退工作流「{AUTO_WF_SHORT[fallback()] || fallback()}」。</div>}>
          <For each={rules()}>
            {(r, i) => (
              <div class="wf-auto-rule">
                <span class="wf-auto-idx">{i() + 1}</span>
                <SelectMenu class="wf-auto-wf" ariaLabel={`规则 ${i() + 1} 交付流程`} value={r.workflow} onChange={(v) => updateRule(i(), 'workflow', v)} options={AUTO_WF_IDS.map((id) => ({ value: id, label: autoNameOr(id) }))} />
                <input class="wf-auto-kw" type="text" aria-label={`规则 ${i() + 1} 关键词`} placeholder="关键词用逗号分隔，如：code review, 评审, review, cr" value={r.keywordsText} onInput={(e) => updateRule(i(), 'keywordsText', e.currentTarget.value)} />
                <div class="wf-auto-rule-actions">
                  <button type="button" class="cap-icon-btn" title="上移" aria-label={`上移规则 ${i() + 1}`} disabled={i() === 0} onClick={() => moveRule(i(), -1)}><Icon name="ChevronUp" size={14} /></button>
                  <button type="button" class="cap-icon-btn" title="下移" aria-label={`下移规则 ${i() + 1}`} disabled={i() === rules().length - 1} onClick={() => moveRule(i(), 1)}><Icon name="ChevronDown" size={14} /></button>
                  <button type="button" class="cap-icon-btn is-danger" title="删除规则" aria-label={`删除规则 ${i() + 1}`} onClick={() => removeRule(i())}><Icon name="Trash2" size={14} /></button>
                </div>
              </div>
            )}
          </For>
        </Show>
      </div>
      <button type="button" class="btn btn-ghost btn-sm wf-auto-add" onClick={addRule}><Icon name="Plus" size={13} /> 添加规则</button>
      <div class="wf-auto-try">
        <div class="wf-auto-try-head"><h3>试匹配</h3><span>输入一句任务描述，看主 Agent 会语义判定为哪个工作流（不会创建任务；不可用时显示兜底规则命中）</span></div>
        <div class="wf-auto-try-row">
          <input class="wf-auto-kw" type="text" aria-label="试匹配任务描述" placeholder="例如：帮我 CR 一下 demo-app 的 fix/login-timeout 这个分支"
            value={sample()} onInput={(e) => { setSample(e.currentTarget.value); clearTry(); }} />
          <button type="button" class="btn btn-ghost btn-sm" onClick={tryMatch} disabled={tryBusy() || !sample().trim()}>
            <Show when={tryBusy()} fallback={<Icon name="Zap" size={13} />}><Icon name="LoaderCircle" size={13} class="spin" /></Show>
            试匹配
          </button>
        </div>
        <Show when={tryErr()}><div class="form-warn"><Icon name="AlertTriangle" size={13} /> {tryErr()}</div></Show>
        <Show when={tryResult()}>
          <Show when={tryResult().via === 'semantic'} fallback={
            <div class={`wf-auto-try-result ${tryResult().fallbackUsed ? 'is-fallback' : 'is-hit'}`} role="status" aria-live="polite">
              <Icon name={tryResult().fallbackUsed ? 'RotateCcw' : 'CircleCheck'} size={13} />
              <Show when={!tryResult().fallbackUsed} fallback={<span>语义分类不可用，未命中兜底规则 → 回退 <b>{AUTO_WF_NAME[tryResult().workflow] || tryResult().workflow}</b>{tryResult().semanticError ? `（${tryResult().semanticError}）` : ''}</span>}>
                <span>语义分类不可用；兜底规则命中第 {tryResult().matchedRule + 1} 条 · 关键词「<b>{tryResult().matchedKeyword}</b>」→ <b>{AUTO_WF_NAME[tryResult().workflow] || tryResult().workflow}</b></span>
              </Show>
            </div>
          }>
            <div class="wf-auto-try-result is-hit" role="status" aria-live="polite">
              <Icon name="CircleCheck" size={13} />
              <span>主 Agent 语义判定 → <b>{AUTO_WF_NAME[tryResult().workflow] || tryResult().workflow}</b> · 置信度 {Math.round((tryResult().confidence || 0) * 100)}%{tryResult().reason ? ` · ${tryResult().reason}` : ''}</span>
            </div>
          </Show>
        </Show>
      </div>
      <Show when={notice()}><div class="field-hint wf-auto-notice">{notice()}</div></Show>
      <Show when={err()}><div class="form-warn"><Icon name="AlertTriangle" size={14} /> {err()}</div></Show>
      <div class="modal-actions">
        <span class="modal-note">
          <Show when={wf.customized} fallback={<span>当前为内置默认规则</span>}>
            <button type="button" class="wf-reset-link" onClick={resetToDefaults} disabled={busy()}><Icon name="RotateCcw" size={13} /> 恢复内置默认规则</button>
          </Show>
          <button type="button" class="btn btn-ghost btn-sm" onClick={loadDefaults} disabled={busy()}>载入默认值</button>
        </span>
        <div class="modal-actions-right">
          <button class="btn btn-ghost" type="button" onClick={props.onClose} disabled={busy()}>取消</button>
          <button class="btn btn-primary" type="button" id="wf-auto-save" onClick={save} disabled={busy()}>
            <Show when={busy()} fallback={<Icon name="Save" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show>
            保存修改
          </button>
        </div>
      </div>
    </Modal>
  );
}

function autoNameOr(id) {
  return AUTO_WF_SHORT[id] || id;
}

// 编辑工作流模板：名称 / 说明 / 阶段步骤 / 门禁说明 + 该工作流的 Reviewer / Tester 门禁。
// 未改动的字段继续跟随内置默认或「设置 → 运行策略」全局值；只有差异项会保存为本工作空间覆盖。
function WorkflowEditModal(props) {
  const wf = props.workflow;
  const g = wf.gates || {};
  const isReview = wf.id === 'review';
  const [name, setName] = createSignal(wf.name || '');
  const [desc, setDesc] = createSignal(wf.desc || '');
  const [stages, setStages] = createSignal(stagesFromWorkflow(wf));
  const [note, setNote] = createSignal(wf.note || '');
  const [reviewer, setReviewer] = createSignal(g.reviewer !== false);
  const [tester, setTester] = createSignal(Boolean(g.tester));
  const [maxReviewRounds, setMaxReviewRounds] = createSignal(String(g.maxReviewRounds ?? 2));
  const [maxTestRounds, setMaxTestRounds] = createSignal(String(g.maxTestRounds ?? 1));
  const [busy, setBusy] = createSignal(false);
  const [err, setErr] = createSignal(null);
  const [confirmReset, setConfirmReset] = createSignal(false);

  async function save() {
    if (busy()) return;
    const nm = name().trim();
    if (!nm) { setErr('请填写工作流名称'); return; }
    const stageList = stages();
    if (!stageList.length) { setErr('至少保留一个阶段步骤'); return; }
    if (stageList.length > 12) { setErr('阶段步骤最多 12 步'); return; }
    const badIndex = stageList.findIndex((s) => !String(s.title || '').trim());
    if (badIndex >= 0) { setErr(`第 ${badIndex + 1} 个阶段缺少名称`); return; }
    const badRole = stageList.findIndex((s) => s.kind === 'agent' && !['builder', 'reviewer', 'tester'].includes(s.role));
    if (badRole >= 0) { setErr(`第 ${badRole + 1} 个阶段是 Agent 阶段，请选择负责角色`); return; }
    const mrRaw = String(maxReviewRounds()).trim();
    const mtRaw = String(maxTestRounds()).trim();
    const mr = Number(mrRaw);
    const mt = Number(mtRaw);
    if (!isReview && (!/^\d+$/.test(mrRaw) || !/^\d+$/.test(mtRaw) || mr < 0 || mr > 5 || mt < 0 || mt > 5)) {
      setErr('返工轮次需为 0–5 的整数');
      return;
    }
    setBusy(true); setErr(null);
    try {
      const payload = { name: nm, desc: desc().trim(), stages: stagesPayload(stageList), note: note().trim() };
      if (!isReview) payload.gates = { reviewer: reviewer(), tester: tester(), maxReviewRounds: mr, maxTestRounds: mt };
      const r = await putJson(`/api/workflows/${encodeURIComponent(wf.id)}`, payload);
      props.onSaved(r.workflow || wf, 'saved');
    } catch (e) {
      setErr(e?.message || '保存失败');
      setBusy(false);
    }
  }

  async function reset() {
    if (busy()) return;
    setBusy(true); setErr(null);
    try {
      const r = await postJson(`/api/workflows/${encodeURIComponent(wf.id)}/reset`);
      props.onSaved(r.workflow || wf, 'reset');
    } catch (e) {
      setErr(e?.message || '恢复默认失败');
      setBusy(false);
    }
  }

  return (
    <Modal
      title={`编辑工作流 · ${wf.name}`}
      subtitle="保存只影响本工作空间之后新建的任务；已在途的任务保持创建时的配置。"
      onClose={props.onClose}
      width={1180}
      className="wf-edit-modal"
    >
      <div class="wf-edit-top">
        <div class="field">
          <label>工作流名称 <span class="optional">显示在新建任务与任务详情</span></label>
          <input type="text" autofocus maxlength={60} aria-label="工作流名称" placeholder="工作流名称"
            value={name()} onInput={(e) => setName(e.currentTarget.value)} />
        </div>
        <div class="field">
          <label>说明 <span class="optional">这个工作流适合什么工作、怎么流转</span></label>
          <textarea rows={2} maxlength={300} aria-label="工作流说明" placeholder="工作流说明"
            value={desc()} onInput={(e) => setDesc(e.currentTarget.value)} />
        </div>
      </div>
      <StageDesigner
        stages={stages}
        setStages={setStages}
        isReview={isReview}
        reviewerOn={reviewer}
        testerOn={tester}
        maxReviewRounds={maxReviewRounds}
        maxTestRounds={maxTestRounds}
        onChange={() => setErr(null)}
      />
      <div class="field">
        <label>门禁说明 <span class="optional">卡片底部的补充说明</span></label>
        <input type="text" maxlength={300} aria-label="门禁说明" placeholder="门禁说明"
          value={note()} onInput={(e) => setNote(e.currentTarget.value)} />
      </div>

      <Show when={!isReview} fallback={
        <div class="settings-note wf-review-fixed"><Icon name="LockKeyhole" size={13} /> 「Code Review / 评审 / 巡检」固定为仅 Reviewer 参与一次，无返工循环。</div>
      }>
        <div class="wf-edit-gates">
          <div class="wf-edit-gates-head">
            <h3>工作流门禁</h3>
            <span>未改动的项跟随全局默认；改动仅覆盖本工作流。</span>
          </div>
          <Toggle checked={reviewer()} onChange={setReviewer} label="Reviewer 独立审核"
            hint="关闭后跳过 Reviewer 阶段；开发工作流同时跳过方案审核与 Code Review" />
          <Toggle checked={tester()} onChange={setTester} label="Tester 独立验收"
            hint="关闭后跳过 Tester 阶段" />
          <div class="field-row two">
            <div class="field">
              <label>Reviewer 最大返工轮次</label>
              <input type="number" min="0" max="5" step="1" aria-label="Reviewer 最大返工轮次"
                value={maxReviewRounds()} onInput={(e) => setMaxReviewRounds(e.currentTarget.value)} />
            </div>
            <div class="field">
              <label>Tester 最大返工轮次</label>
              <input type="number" min="0" max="5" step="1" aria-label="Tester 最大返工轮次"
                value={maxTestRounds()} onInput={(e) => setMaxTestRounds(e.currentTarget.value)} />
            </div>
          </div>
          <span class="field-hint">审核 / 验收 FAIL 后最多返工的次数；0 表示首次未通过即失败。</span>
        </div>
      </Show>

      <Show when={err()}><div class="form-warn"><Icon name="AlertTriangle" size={14} /> {err()}</div></Show>

      <div class="modal-actions">
        <span class="modal-note">
          <Show when={confirmReset()} fallback={
            <Show when={wf.customized}>
              <button type="button" class="wf-reset-link" onClick={() => setConfirmReset(true)} disabled={busy()}>
                <Icon name="RotateCcw" size={13} /> 恢复内置默认
              </button>
            </Show>
          }>
            <span class="wf-reset-confirm">将清除本工作流的全部自定义，确认？
              <button type="button" class="btn btn-danger btn-sm" onClick={reset} disabled={busy()}>确认恢复</button>
              <button type="button" class="btn btn-ghost btn-sm" onClick={() => setConfirmReset(false)} disabled={busy()}>取消</button>
            </span>
          </Show>
        </span>
        <div class="modal-actions-right">
          <button class="btn btn-ghost" type="button" onClick={props.onClose} disabled={busy()}>取消</button>
          <button class="btn btn-primary" type="button" id="wf-edit-save" onClick={save} disabled={busy()}>
            <Show when={busy()} fallback={<Icon name="Save" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show>
            保存修改
          </button>
        </div>
      </div>
    </Modal>
  );
}

export function WorkflowsView(props) {
  const api = useApi('/api/workflows', () => props.groupEpoch ?? 0);
  const settingsApi = useApi('/api/settings', 0);
  const wfs = () => (api.data()?.workflows || []).filter((w) => w.id !== 'auto');
  const autoWf = () => (api.data()?.workflows || []).find((w) => w.id === 'auto');
  const st = () => settingsApi.data()?.settings || {};
  const [editing, setEditing] = createSignal(null);
  const [editingAuto, setEditingAuto] = createSignal(false);

  const cardStages = (wf) => (Array.isArray(wf.stages) && wf.stages.length ? wf.stages : (wf.steps || []).map((t) => ({ title: t, kind: 'artifact' })));
  const stageSkipped = (wf, s) => s.kind === 'agent' && (
    (s.role === 'reviewer' && wf.gates?.reviewer === false) ||
    (s.role === 'tester' && wf.gates?.tester === false)
  );
  // `/api/workflows` stages don't carry the compile-derived `branch`; a stage is on the
  // fix branch when it sits after a `when === 'fix_decision'` human gate.
  const stageFixBranch = (list, i) => list.slice(0, i).some((x) => x.kind === 'gate' && x.when === 'fix_decision');

  const reqChips = (wf) => {
    const seen = new Set();
    for (const s of wf.stages || []) for (const r of s.requires || []) seen.add(r);
    return [...seen].map((id) => STAGE_REQUIREMENTS.find((r) => r.id === id)).filter(Boolean);
  };
  const gateChips = (wf) => {
    if (wf.id === 'review') return ['Reviewer 单次评审 / 巡检 · 无返工循环'];
    const g = wf.gates || {};
    const out = [];
    out.push(g.reviewer === false ? 'Reviewer 不参与' : `Reviewer 返工 ≤ ${g.maxReviewRounds ?? '—'}`);
    out.push(g.tester === false ? 'Tester 不参与' : `Tester 返工 ≤ ${g.maxTestRounds ?? '—'}`);
    for (const s of wf.stages || []) {
      if (s.kind !== 'gate') continue;
      out.push(s.when === 'plan_pending' ? 'Agent 审核 PASS 后 · 有待确认项 → 人工确认' : s.when === 'requirement_confirm' ? '需求对齐单必须确认 → 人工确认' : s.when === 'fix_decision' ? '诊断结论复核后 · 是否跟进修复 → 人工决定' : `人工门：${s.title}`);
    }
    return out;
  };

  return (
    <div class={props.embedded ? 'workflows-view' : 'view workflows-view'}>
      <Show when={!props.embedded}><PageHead title="工作流" desc="按工作类型编排阶段与门禁；改动只影响之后新建的任务。" /></Show>

      <Show when={autoWf()}>
        <div class="card wf-auto-card wf-auto-strip">
          <span class="wf-auto-ico"><Icon name="Sparkles" size={15} /></span>
          <div class="wf-auto-copy">
            <b>{autoWf().name}</b>
            <Show when={autoWf().customized}><span class="wf-custom-badge" title="本工作空间有自定义的自动识别规则">已自定义</span></Show>
            <span>默认由主 Agent 按语义判断工作流；不可用时按 {autoWf().rules?.length || 0} 条规则兜底（匹配不到回退「{AUTO_WF_SHORT[autoWf().fallback] || autoWf().fallback || '标准交付'}」）。新建任务默认选中。</span>
          </div>
          <button type="button" class="btn btn-ghost btn-sm wf-auto-edit" onClick={() => setEditingAuto(true)}>
            <Icon name="Pencil" size={13} /> 识别规则
          </button>
        </div>
      </Show>

      <Show when={api.loading() && !api.data()} fallback={
        <Show when={api.error()} fallback={
          <div class="wf-layout">
            <div class="wf-list">
              <For each={wfs()}>
                {(wf) => (
                  <Panel class={`wf-card wf-${wf.id}`}>
                    <div class="wf-card-head">
                      <div>
                        <h2 class="wf-name">
                          {wf.name}
                          <Show when={wf.customized}><span class="wf-custom-badge" title="本工作流有自定义设置">已自定义</span></Show>
                        </h2>
                        <p class="wf-desc">{wf.desc}</p>
                      </div>
                      <div class="wf-roles">
                        <For each={wf.roles || []}>{(r) => <span class={`wf-role is-${ROLE_COLOR[r] || 'blue'}`}>{ROLE_LABEL[r] || r}</span>}</For>
                        <Show when={wf.roles?.length === 1}><span class="wf-solo">仅此角色参与</span></Show>
                      </div>
                    </div>
                    <div class="wf-steps">
                      <For each={cardStages(wf)}>{(s, i) => {
                        const fixBranch = () => s.kind === 'agent' && stageFixBranch(cardStages(wf), i());
                        return (
                          <span class="wf-step-wrap"><Show when={i() > 0}><Icon name="ChevronRight" size={13} /></Show><span class={`wf-step wf-step-${s.kind} ${stageSkipped(wf, s) ? 'is-off' : ''} ${fixBranch() ? 'is-conditional' : ''}`} title={s.detail || (fixBranch() ? '仅确认修复后执行' : '')}>
                            <em>{String(i() + 1).padStart(2, '0')}</em>
                            <Show when={s.kind === 'agent'}><span class={`wf-step-dot is-${ROLE_COLOR[s.role] || 'blue'}`} /></Show>
                            {s.title}
                            <Show when={fixBranch()}><span class="wf-step-branch">仅修复后</span></Show>
                          </span></span>
                        );
                      }}</For>
                    </div>
                    <div class="wf-gate-meta">
                      <For each={gateChips(wf)}>{(c) => <span class={`wf-gate-chip ${c.includes('不参与') ? 'is-off' : ''}`}>{c}</span>}</For>
                    </div>
                    <Show when={reqChips(wf).length > 0}>
                      <div class="wf-gate-meta wf-deliv-meta">
                        <span class="wf-deliv-label"><Icon name="PackageCheck" size={12} /> 交付要求</span>
                        <For each={reqChips(wf)}>{(r) => <span class="wf-deliv-chip" title={r.hint}><Icon name={r.icon} size={11} /> {r.label}</span>}</For>
                      </div>
                    </Show>
                    <div class="wf-card-foot">
                      <span class="wf-note">{wf.note}</span>
                      <div class="wf-card-actions">
                        <button type="button" class="btn btn-ghost btn-sm wf-edit-btn" onClick={() => setEditing(wf)}>
                          <Icon name="Pencil" size={13} /> 编辑
                        </button>
                      </div>
                    </div>
                  </Panel>
                )}
              </For>
            </div>
          </div>
        }>
          <ErrorBox message={api.error()} onRetry={api.refetch} />
        </Show>
      }>
        <Spinner />
      </Show>

      <Show when={editing()}>
        <WorkflowEditModal
          workflow={editing()}
          onClose={() => setEditing(null)}
          onSaved={(wf, kind) => {
            setEditing(null);
            if (kind === 'reset') props.toast?.(`「${wf.name}」已恢复默认`);
            else props.toast?.(`工作流「${wf.name}」已保存`);
            api.refetch();
          }}
        />
      </Show>
      <Show when={editingAuto()}>
        <AutoWorkflowModal
          workflow={autoWf() || {}}
          onClose={() => setEditingAuto(false)}
          onSaved={(wf, kind) => {
            setEditingAuto(false);
            if (kind === 'reset') props.toast?.('自动识别规则已恢复内置默认');
            else props.toast?.(`自动识别规则已保存：${(wf.rules || []).length} 条规则 · 回退「${AUTO_WF_SHORT[wf.fallback] || wf.fallback}」`);
            api.refetch();
          }}
        />
      </Show>
    </div>
  );
}
