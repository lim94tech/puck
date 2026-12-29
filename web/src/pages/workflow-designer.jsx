// Visual workflow stage designer (工作流 → 编辑).
// LoopForge-style node canvas: ordered stage nodes, connectors, node type + role
// inspector, add palette and FAIL → rework loop hints. Replaces the old
// newline-separated textarea for 阶段步骤.
import { createSignal, For, Show } from 'solid-js';
import { Icon } from '../components/icons.jsx';

export const STAGE_KINDS = {
  agent: { label: 'Agent 阶段', short: 'Agent', icon: 'Bot', hint: '由 Builder / Reviewer / Tester 角色执行' },
  rework: { label: '返工分支', short: '返工', icon: 'RotateCcw', hint: '审核或验收 FAIL 后的返工步骤' },
  gate: { label: '人工门', short: '人工门', icon: 'ShieldCheck', hint: '需要人工确认 / 审批的门禁' },
  deliver: { label: '交付签收', short: '交付', icon: 'BadgeCheck', hint: '交付物待用户签收' },
  artifact: { label: '产物输出', short: '产物', icon: 'FileText', hint: '说明性产物 / 输出节点' },
};

export const STAGE_ROLES = [
  { id: 'builder', label: 'Builder', color: 'blue' },
  { id: 'reviewer', label: 'Reviewer', color: 'amber' },
  { id: 'tester', label: 'Tester', color: 'green' },
];

export const STAGE_REQUIREMENTS = [
  { id: 'git_branch', label: 'Git 分支', short: 'Git 分支', icon: 'GitBranch', hint: '在任务仓库新建非默认分支并提交改动（引擎校验 git 状态）' },
];
const REQ_META = Object.fromEntries(STAGE_REQUIREMENTS.map((r) => [r.id, r]));
const cleanRequires = (arr) => (Array.isArray(arr) ? arr.filter((x) => REQ_META[x]) : []);

const ROLE_COLOR = Object.fromEntries(STAGE_ROLES.map((r) => [r.id, r.color]));

// Human-gate trigger conditions understood by the stage engine. `plan_pending`
// is optional on any gate; `fix_decision` is the fixed branch gate of the
// `diagnose` workflow — it must survive a designer round-trip unchanged.
// (`branch: fix` is NOT a saved stage field: the engine derives it at compile
// time for agent stages positioned after a `when=fix_decision` gate.)
const GATE_WHENS = ['plan_pending', 'fix_decision', 'requirement_confirm'];
const cleanWhen = (kind, when) => (kind === 'gate' && GATE_WHENS.includes(when) ? when : '');

function inferLegacyStage(title, i) {
  const t = String(title || '');
  const lower = t.toLowerCase();
  if (t.includes('返工')) return { title: t, kind: 'rework', role: null, detail: '' };
  if (t.includes('交付签收') || t.includes('签收')) return { title: t, kind: 'deliver', role: null, detail: '' };
  if (t.includes('review-report') || t.includes('输出') || t.includes('产物')) return { title: t, kind: 'artifact', role: null, detail: '' };
  if (t.includes('人工') || t.includes('审批') || t.includes('确认')) return { title: t, kind: 'gate', role: null, detail: '' };
  if (lower.includes('builder') || t.includes('产出') || t.includes('开发实现') || t.includes('方案（')) return { title: t, kind: 'agent', role: 'builder', detail: '' };
  if (lower.includes('reviewer') || t.includes('审核') || t.includes('评审') || lower.includes('code review')) return { title: t, kind: 'agent', role: 'reviewer', detail: '' };
  if (lower.includes('tester') || t.includes('验收')) return { title: t, kind: 'agent', role: 'tester', detail: '' };
  return { title: t, kind: i === 0 ? 'agent' : 'artifact', role: i === 0 ? 'builder' : null, detail: '' };
}

/** Normalize the API representation into editable stage objects. */
export function stagesFromWorkflow(wf) {
  const arr = Array.isArray(wf?.stages) ? wf.stages : null;
  if (arr && arr.length) {
    return arr.map((s, i) => {
      const kind = STAGE_KINDS[s.kind] ? s.kind : 'artifact';
      return {
        title: String(s.title || ''),
        kind,
        role: kind === 'agent' ? (ROLE_COLOR[s.role] ? s.role : 'builder') : null,
        detail: String(s.detail || ''),
        requires: kind === 'agent' && s.role === 'builder' ? cleanRequires(s.requires) : [],
        when: cleanWhen(kind, s.when),
      };
    });
  }
  return (wf?.steps || []).map((t, i) => ({ ...inferLegacyStage(t, i), requires: [], when: '' }));
}

/** Payload shape sent to PUT /api/workflows/{id}. */
export function stagesPayload(stages) {
  return (stages || []).map((s) => {
    const out = {
      title: String(s.title || '').trim(),
      kind: s.kind,
      role: s.kind === 'agent' ? s.role : null,
      detail: String(s.detail || '').trim(),
    };
    const req = s.kind === 'agent' && s.role === 'builder' ? cleanRequires(s.requires) : [];
    if (req.length) out.requires = req;
    const when = cleanWhen(s.kind, s.when);
    if (when) out.when = when;
    return out;
  });
}

function newStage(kind) {
  if (kind === 'agent') return { title: '新 Agent 阶段', kind: 'agent', role: 'builder', detail: '', requires: [], when: '' };
  if (kind === 'rework') return { title: '返工（如需）', kind: 'rework', role: null, detail: '', requires: [], when: '' };
  if (kind === 'gate') return { title: '人工确认', kind: 'gate', role: null, detail: '', requires: [], when: '' };
  if (kind === 'deliver') return { title: '交付签收', kind: 'deliver', role: null, detail: '', requires: [], when: '' };
  return { title: '产物输出', kind: 'artifact', role: null, detail: '', requires: [], when: '' };
}

export function StageDesigner(props) {
  const stages = () => props.stages() || [];
  const [sel, setSel] = createSignal(0);
  const selIndex = () => Math.min(Math.max(sel(), 0), Math.max(0, stages().length - 1));
  const selStage = () => stages()[selIndex()];

  const edit = (fn) => { props.onChange?.(); props.setStages((prev) => fn(prev)); };
  const update = (idx, patch) => edit((prev) => prev.map((s, i) => (i === idx ? { ...s, ...patch } : s)));
  const move = (idx, delta) => {
    const target = idx + delta;
    if (target < 0 || target >= stages().length) return;
    edit((prev) => {
      const next = prev.slice();
      [next[idx], next[target]] = [next[target], next[idx]];
      return next;
    });
    setSel(target);
  };
  const remove = (idx) => {
    if (stages().length <= 1) return;
    edit((prev) => prev.filter((_, i) => i !== idx));
    setSel(Math.min(idx, stages().length - 2));
  };
  const add = (kind) => {
    if (stages().length >= 12) return;
    edit((prev) => [...prev, newStage(kind)]);
    setSel(stages().length - 1);
  };
  const changeKind = (idx, kind) => {
    const cur = stages()[idx] || {};
    update(idx, {
      kind,
      role: kind === 'agent' ? (ROLE_COLOR[cur.role] ? cur.role : 'builder') : null,
      requires: kind === 'agent' && (cur.role === 'builder' || !cur.role) ? cleanRequires(cur.requires) : [],
      // Keep a hidden `when` while the node is temporarily another kind, so switching a
      // fix_decision gate away and back to 人工门 cannot silently lose the branch semantics.
      when: GATE_WHENS.includes(cur.when) ? cur.when : '',
    });
  };
  // `/api/workflows` stages carry no `branch`; the engine derives it at compile time for
  // every agent stage placed after a `when === 'fix_decision'` gate. Mirror that here so
  // the canvas can mark those stages as 「仅确认修复后」.
  const fixBranchAt = (idx) => stages().slice(0, idx).some((s) => s.kind === 'gate' && s.when === 'fix_decision');
  const stageOff = (s) => s.kind === 'agent' && (
    (s.role === 'reviewer' && props.reviewerOn?.() === false) ||
    (s.role === 'tester' && props.testerOn?.() === false)
  );
  const stageOffText = (s) => {
    if (s.kind !== 'agent') return '';
    if (s.role === 'reviewer' && props.reviewerOn?.() === false) return 'Reviewer 门禁已关闭，运行时将跳过此阶段';
    if (s.role === 'tester' && props.testerOn?.() === false) return 'Tester 门禁已关闭，运行时将跳过此阶段';
    return '';
  };

  return (
    <div class="wf-designer" data-workflow-designer>
      <div class="wf-designer-head">
        <div class="wf-designer-title">
          <span class="wf-designer-kicker"><Icon name="GitBranch" size={13} /> 阶段流程</span>
          <span class="wf-designer-meta">{stages().length} 个节点 · 按执行顺序排列</span>
        </div>
        <div class="wf-palette" role="group" aria-label="添加阶段节点">
          <span class="wf-palette-label">添加节点</span>
          <button type="button" class="wf-palette-btn is-agent" disabled={stages().length >= 12} onClick={() => add('agent')} title="添加 Agent 阶段"><Icon name="Bot" size={12} /> Agent</button>
          <button type="button" class="wf-palette-btn is-rework" disabled={stages().length >= 12} onClick={() => add('rework')} title="添加返工分支"><Icon name="RotateCcw" size={12} /> 返工</button>
          <button type="button" class="wf-palette-btn is-gate" disabled={stages().length >= 12} onClick={() => add('gate')} title="添加人工门"><Icon name="ShieldCheck" size={12} /> 人工门</button>
          <button type="button" class="wf-palette-btn is-deliver" disabled={stages().length >= 12} onClick={() => add('deliver')} title="添加交付签收"><Icon name="BadgeCheck" size={12} /> 交付</button>
        </div>
      </div>

      <div class="wf-designer-body">
        <div class="wf-canvas" aria-label="阶段流程画布">
          <For each={stages()}>
            {(s, i) => (
              <div class="wf-node-wrap">
                <div
                  class={`wf-node kind-${s.kind} ${selIndex() === i() ? 'is-selected' : ''} ${stageOff(s) ? 'is-gated-off' : ''}`}
                  role="button" tabindex="0"
                  data-stage-index={i()} data-stage-kind={s.kind}
                  aria-label={`阶段 ${i() + 1}：${s.title || '未命名阶段'}`}
                  aria-pressed={selIndex() === i()}
                  onClick={() => setSel(i())}
                  onKeyDown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); setSel(i()); } }}
                >
                  <div class="wf-node-top">
                    <span class="wf-node-num">{String(i() + 1).padStart(2, '0')}</span>
                    <span class="wf-node-kind"><Icon name={STAGE_KINDS[s.kind]?.icon || 'FileText'} size={11} /> {STAGE_KINDS[s.kind]?.short || s.kind}</span>
                  </div>
                  <div class="wf-node-title">{s.title || '未命名阶段'}</div>
                  <div class="wf-node-sub">
                    <Show when={s.kind === 'agent'}>
                      <span class={`wf-node-role is-${ROLE_COLOR[s.role] || 'blue'}`}>{STAGE_ROLES.find((r) => r.id === s.role)?.label || '未选角色'}</span>
                    </Show>
                    <Show when={s.kind === 'gate' && s.when === 'plan_pending'}><span class="wf-node-role is-amber">待确认项触发</span></Show>
                    <Show when={s.kind === 'gate' && s.when === 'requirement_confirm'}><span class="wf-node-role is-amber">需求确认（必须）</span></Show>
                    <Show when={s.kind === 'gate' && s.when === 'fix_decision'}><span class="wf-node-role is-teal">按诊断结论分支</span></Show>
                    <Show when={s.kind === 'agent' && fixBranchAt(i())}><span class="wf-node-role is-fix">仅确认修复后</span></Show>
                    <Show when={stageOff(s)}><span class="wf-node-off">门禁关闭</span></Show>
                  </div>
                  <Show when={s.kind === 'agent' && s.role === 'builder' && (s.requires || []).length > 0}>
                    <div class="wf-node-reqs"><For each={s.requires}>{(rid) => <span class="wf-node-req" title={`交付要求：${REQ_META[rid]?.label || rid}`}><Icon name={REQ_META[rid]?.icon || 'Check'} size={9} /> {REQ_META[rid]?.short || rid}</span>}</For></div>
                  </Show>
                  <Show when={s.detail}><div class="wf-node-detail" title={s.detail}>{s.detail}</div></Show>
                </div>
                <Show when={i() < stages().length - 1}>
                  <span class="wf-edge" aria-hidden="true"><Icon name="ChevronRight" size={14} /></span>
                </Show>
              </div>
            )}
          </For>
          <Show when={stages().length === 0}><span class="muted-note">还没有阶段节点，请从上方「添加节点」开始。</span></Show>
        </div>

        <aside class="wf-inspector" aria-label="节点属性">
          <Show when={selStage()} fallback={<span class="muted-note">点击画布中的阶段节点查看属性。</span>}>
            <div class="wf-inspector-head">
              <div>
                <span class="wf-inspector-kicker">节点属性</span>
                <b class="wf-inspector-no">阶段 {String(selIndex() + 1).padStart(2, '0')}</b>
              </div>
              <div class="wf-inspector-ops">
                <button type="button" class="wf-icon-btn" aria-label="上移阶段" title="上移阶段" disabled={selIndex() === 0} onClick={() => move(selIndex(), -1)}>↑</button>
                <button type="button" class="wf-icon-btn" aria-label="下移阶段" title="下移阶段" disabled={selIndex() === stages().length - 1} onClick={() => move(selIndex(), 1)}>↓</button>
                <button type="button" class="wf-icon-btn is-danger" aria-label="删除阶段" title="删除阶段" disabled={stages().length <= 1} onClick={() => remove(selIndex())}><Icon name="Trash2" size={13} /></button>
              </div>
            </div>

            <div class="field">
              <label>阶段名称</label>
              <input type="text" maxlength={100} aria-label="阶段名称" placeholder="例如：Reviewer 审核"
                value={selStage().title} onInput={(e) => update(selIndex(), { title: e.currentTarget.value })} />
            </div>

            <div class="field">
              <label>节点类型</label>
              <div class="wf-kind-grid" role="group" aria-label="节点类型">
                <For each={Object.entries(STAGE_KINDS)}>
                  {([key, meta]) => (
                    <button type="button" class={`wf-kind-btn is-${key} ${selStage().kind === key ? 'is-on' : ''}`}
                      aria-pressed={selStage().kind === key} onClick={() => changeKind(selIndex(), key)}>
                      <Icon name={meta.icon} size={12} /> {meta.label}
                    </button>
                  )}
                </For>
              </div>
            </div>

            <Show when={selStage().kind === 'agent'}>
              <div class="field">
                <label>负责角色 <span class="optional">Agent 阶段必选</span></label>
                <div class="wf-role-picker" role="group" aria-label="负责角色">
                  <For each={STAGE_ROLES}>
                    {(r) => (
                      <button type="button" class={`wf-role-pill is-${r.color} ${selStage().role === r.id ? 'is-on' : ''}`}
                        aria-pressed={selStage().role === r.id} onClick={() => update(selIndex(), { role: r.id, requires: r.id === 'builder' ? (selStage().requires || []) : [] })}>
                        {r.label}
                      </button>
                    )}
                  </For>
                </div>
              </div>
            </Show>

            <Show when={selStage().kind === 'agent' && fixBranchAt(selIndex())}>
              <div class="wf-inspector-fix"><Icon name="GitBranch" size={12} /> 位于「是否跟进修复」人工门之后：仅当用户选择需要跟进修复时才执行；无需跟进时引擎会跳过（skipped）。</div>
            </Show>

            <Show when={selStage().kind === 'agent' && selStage().role === 'builder'}>
              <div class="field wf-req-field">
                <label>交付要求 <span class="optional">可选 · 引擎会真实核验，缺一项即不通过</span></label>
                <div class="wf-req-grid" role="group" aria-label="交付要求">
                  <For each={STAGE_REQUIREMENTS}>
                    {(r) => {
                      const on = () => (selStage().requires || []).includes(r.id);
                      const toggle = () => {
                        const cur = selStage().requires || [];
                        update(selIndex(), { requires: on() ? cur.filter((x) => x !== r.id) : [...cur, r.id] });
                      };
                      return (
                        <button type="button" class={`wf-req-btn ${on() ? 'is-on' : ''}`} aria-pressed={on()} title={r.hint} onClick={toggle}>
                          <Icon name={r.icon} size={12} /> {r.label}
                        </button>
                      );
                    }}
                  </For>
                </div>
                <span class="wf-req-hint">给这个 Builder 阶段加交付要求：Git 分支。完成后引擎会真实核验（git 状态），并要求 Builder 在回复里回填证据。</span>
              </div>
            </Show>

            <Show when={selStage().kind === 'gate'}>
              <Show when={selStage().when === 'fix_decision'} fallback={
                <div class="field wf-when-field">
                  <label>触发条件 <span class="optional">可选 · 决定这个人工门什么时候停下来问你</span></label>
                  <label class="wf-when-check">
                    <input type="checkbox" aria-label="仅当方案有待确认项时触发"
                      checked={selStage().when === 'plan_pending'}
                      onChange={(e) => update(selIndex(), { when: e.currentTarget.checked ? 'plan_pending' : '' })} />
                    <span>仅在方案存在待确认项时触发（无待确认项自动通过）</span>
                  </label>
                  <label class="wf-when-check">
                    <input type="checkbox" aria-label="需求确认（必须）"
                      checked={selStage().when === 'requirement_confirm'}
                      onChange={(e) => update(selIndex(), { when: e.currentTarget.checked ? 'requirement_confirm' : '' })} />
                    <span>需求确认（必须）：停在需求对齐单确认门，用户确认前不进入方案 / 实现</span>
                  </label>
                  <span class="wf-req-hint">「待确认项触发」：方案审核通过时读取工作区 PLAN.md 的「待确认项」小节——有内容就交给你确认；写「无」则自动通过。「需求确认（必须）」：读取工作区 REQUIREMENTS.md 的需求对齐单并每次停下来等你确认；回复「确认」才放行，其他回复会先退回需求对齐 Builder 修订。两者都不勾选时，本人工门每次都会停下来等你确认。</span>
                </div>
              }>
                <div class="field wf-when-field wf-when-fixed">
                  <label>触发条件 <span class="optional">固定语义 · 由诊断结论决定走哪条分支</span></label>
                  <div class="wf-when-fixed-note" role="note">
                    <Icon name="GitBranch" size={12} />
                    <span>按诊断结论分支：需要修复 → 修复段（修复实现 → Code Review → 回归验收）；无需跟进 → 直接结案；补充信息，继续定位 → 重开问题定位。</span>
                  </div>
                  <span class="wf-req-hint">这是 diagnose 工作流的固定人工门（<code>when: fix_decision</code>），不是「待确认项触发」。保存时会原样保留，不会丢；如需移除整条分支语义，请恢复内置默认。</span>
                </div>
              </Show>
            </Show>

            <div class="field">
              <label>阶段说明 <span class="optional">可选 · 仅用于流程展示</span></label>
              <textarea rows={3} maxlength={200} aria-label="阶段说明" placeholder="这个阶段做什么、输入输出是什么…"
                value={selStage().detail} onInput={(e) => update(selIndex(), { detail: e.currentTarget.value })} />
            </div>

            <Show when={stageOffText(selStage())}>
              <div class="wf-inspector-off"><Icon name="TriangleAlert" size={12} /> {stageOffText(selStage())}</div>
            </Show>
            <div class="wf-inspector-note"><Icon name="Info" size={12} /> 在画布上点击节点即可切换；用上方 ↑ ↓ 调整执行顺序。Agent / 人工门节点由 Stage 引擎按顺序真实执行；Builder 阶段可加「交付要求」，引擎会校验 Git 分支。</div>
          </Show>
        </aside>
      </div>

      <div class="wf-designer-foot">
        <Show when={!props.isReview} fallback={<span class="wf-loop-chip"><Icon name="ShieldCheck" size={12} /> Code Review / 评审 / 巡检：Reviewer 单次评审或巡检，无返工循环</span>}>
          <Show when={props.reviewerOn?.() !== false} fallback={<span class="wf-loop-chip is-off"><Icon name="CircleMinus" size={12} /> Reviewer 门禁关闭，Reviewer 阶段跳过</span>}>
            <span class="wf-loop-chip"><Icon name="RotateCcw" size={12} /> Reviewer FAIL → 返回 Builder · 最多 {props.maxReviewRounds?.() ?? '—'} 轮</span>
          </Show>
          <Show when={props.testerOn?.() !== false} fallback={<span class="wf-loop-chip is-off"><Icon name="CircleMinus" size={12} /> Tester 门禁关闭，Tester 阶段跳过</span>}>
            <span class="wf-loop-chip"><Icon name="RotateCcw" size={12} /> Tester FAIL → 返回 Builder · 最多 {props.maxTestRounds?.() ?? '—'} 轮</span>
          </Show>
        </Show>
      </div>
    </div>
  );
}
