// 任务详情 → 验证：端到端验证环境、E2E 测试运行、结构化验收报告与证据门禁。
import { createEffect, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import { Portal } from 'solid-js/web';
import { Icon } from '../components/icons.jsx';
import { Markdown, Modal, Panel } from '../components/ui.jsx';
import { fmtDateTime, fmtDuration, fmtSize, getJson, postJson, withGroup } from '../lib/api.js';

const ENV_STATUS = {
  starting: '启动中', ready: '就绪', degraded: '降级', failed: '启动失败', stopped: '已停止',
  interrupted: '已中断', pending: '等待',
};
const RUN_STATUS = { running: '运行中', passed: '通过', failed: '失败', timeout: '超时' };
const CHECK_STATUS = { passed: '通过', failed: '未通过', blocked: '阻塞', skipped: '跳过' };

export function VerifyTab(props) {
  const task = () => props.data?.task || {};
  const readOnly = () => Boolean(props.readOnly);
  const v = () => props.data?.verify || {};
  const e2e = () => v().e2e || {};
  const profile = () => v().profile || {};
  const envs = () => v().envs || [];
  const runs = () => v().runs || [];
  const active = () => v().activeEnv || null;
  const gate = () => v().report?.gate || null;
  const report = () => gate()?.report || null;
  const artifacts = () => props.data?.artifacts || [];
  const runningRun = () => readOnly() ? null : (runs().find((r) => r.status === 'running') || null);
  const latestRun = () => runs()[0] || null;
  // Archived tasks are read-only: never present a still-flagged run/env as in progress.
  const runStatusLabel = (st) => readOnly() && st === 'running' ? '已停止' : (RUN_STATUS[st] || st);
  const runTone = (st) => st === 'passed' ? 'passed' : st === 'running' ? (readOnly() ? 'blocked' : 'running') : st === 'timeout' ? 'blocked' : 'failed';
  const envStatusLabel = (st) => readOnly() && st === 'starting' ? '已停止' : (ENV_STATUS[st] || st);
  const envTone = (st) => readOnly() && st === 'starting' ? 'blocked' : (st === 'ready' ? 'passed' : st === 'starting' ? 'running' : 'blocked');
  const [busy, setBusy] = createSignal('');
  const [log, setLog] = createSignal(null);
  const [docDrawer, setDocDrawer] = createSignal(null);
  const [docTab, setDocTab] = createSignal('pretty');
  const base = () => `/api/tasks/${encodeURIComponent(task().code || task().id || '')}/verify`;

  onMount(() => {
    const onKey = (e) => { if (e.key === 'Escape') setDocDrawer(null); };
    window.addEventListener('keydown', onKey);
    onCleanup(() => window.removeEventListener('keydown', onKey));
  });
  createEffect(() => {
    if (!docDrawer()) return;
    const prev = document.body.style.overflow;
    document.body.style.overflow = 'hidden';
    onCleanup(() => { document.body.style.overflow = prev; });
  });

  const toast = (msg, kind) => props.toast?.(msg, kind);
  const errText = (e) => e?.message || String(e);

  async function startEnv() {
    if (readOnly()) return;
    setBusy('up');
    try {
      await postJson(withGroup(`${base()}/env`, task().group_id), {});
      toast('验证环境启动中，稍候自动刷新');
      props.refresh?.();
      window.setTimeout(() => props.refresh?.(), 1200);
      window.setTimeout(() => props.refresh?.(), 3000);
    } catch (e) { toast(errText(e), 'error'); }
    finally { setBusy(''); }
  }
  async function stopEnv(env) {
    if (readOnly()) return;
    setBusy('stop');
    try { await postJson(withGroup(`${base()}/env/${encodeURIComponent(env.id)}/stop`, task().group_id), {}); toast('验证环境已停止'); props.refresh?.(); }
    catch (e) { toast(errText(e), 'error'); }
    finally { setBusy(''); }
  }
  async function runTest() {
    if (readOnly()) return;
    const env = active();
    if (!env || env.status !== 'ready') { toast('请先启动验证环境', 'error'); return; }
    setBusy('run');
    try {
      await postJson(withGroup(`${base()}/run`, task().group_id), { envId: env.id });
      toast('E2E 测试已开始');
      props.refresh?.();
      window.setTimeout(() => props.refresh?.(), 1200);
    } catch (e) { toast(errText(e), 'error'); }
    finally { setBusy(''); }
  }
  function openReportDrawer() {
    const r = report();
    if (!r) { toast('尚未提交 verification/report.json', 'error'); return; }
    setDocTab('pretty');
    setDocDrawer({ kind: 'report', title: '验收报告 · report.json', report: r, raw: JSON.stringify(r, null, 2) });
  }
  async function openAcceptanceDrawer() {
    const a = artifacts().find((x) => x.path === 'verification/acceptance.md');
    if (!a) return;
    try {
      const r = await getJson(withGroup(`${base().replace(/\/verify$/, '')}/artifacts/${encodeURIComponent(a.id)}`, task().group_id));
      setDocTab('pretty');
      setDocDrawer({ kind: 'markdown', title: '验收记录 · acceptance.md', content: r.content || '' });
    } catch (e) { toast(errText(e), 'error'); }
  }
  function closeDocDrawer() { setDocDrawer(null); }

  async function showEnvLogs(env, service) {
    try {
      const q = `?tail=200${service ? `&service=${encodeURIComponent(service)}` : ''}`;
      const r = await getJson(withGroup(`${base()}/env/${encodeURIComponent(env.id)}/logs${q}`, task().group_id));
      const body = (r.logs || []).map((x) => `===== ${x.service}  (${x.path}) =====\n${x.content || ''}`).join('\n\n');
      setLog({ title: `服务日志 · ${env.id}`, body: body || '(空)' });
    } catch (e) { toast(errText(e), 'error'); }
  }
  async function showRunLog(run) {
    try {
      const r = await getJson(withGroup(`${base()}/run/${encodeURIComponent(run.id)}`, task().group_id));
      const text = r.run?.logTail || '(空)';
      setLog({ title: `E2E 运行日志 · ${run.id}`, body: text });
    } catch (e) { toast(errText(e), 'error'); }
  }
  function evidenceHref(path) {
    const a = artifacts().find((x) => x.path === path);
    if (!a) return null;
    return withGroup(`${base().replace(/\/verify$/, '')}/artifacts/${encodeURIComponent(a.id)}`, task().group_id);
  }
  function fmtRunDuration(r) {
    if (!r.startedAt) return '—';
    return fmtDuration(Math.max(0, (r.endedAt || Date.now()) - r.startedAt));
  }
  function gateClass() {
    const g = gate();
    if (!g) return 'verify-verdict is-missing';
    if (g.pass) return 'verify-verdict is-pass';
    if (g.verdict === 'BLOCKED') return 'verify-verdict is-blocked';
    return 'verify-verdict is-fail';
  }
  function gateLabel() {
    const g = gate();
    if (!g) return '未提交';
    if (g.pass) return 'PASS';
    return g.verdict === 'INVALID' ? '报告无效' : g.verdict === 'MISSING' ? '缺失' : g.verdict;
  }
  const requirementText = (rid) => (report()?.requirements || []).find((x) => x.id === rid)?.text || '';
  const profileOk = () => profile().found && !profile().error;
  const deployInfo = () => task().e2eDeploy || null;
  const isRemote = () => task().e2eMode === 'deploy' || profile().remote || report()?.environment?.mode === 'remote';

  return (
    <div class="verify-tab">
      <Show when={readOnly()}>
        <div class="verify-archive-note" data-testid="verify-readonly-notice" role="note">
          <span class="verify-archive-ico"><Icon name="LockKeyhole" size={16} /></span>
          <div>
            <b>任务已归档 · 验证记录只读</b>
            <p>仅可查看验证环境、E2E 运行记录、日志与验收报告；不可再启动 / 停止环境或触发新的 E2E 测试。</p>
          </div>
        </div>
      </Show>
      <Show when={isRemote()}>
        <div class="verify-remote-banner">
          <span class="verify-remote-icon"><Icon name="Server" size={17} /></span>
          <div>
            <b>测试环境部署后验收（remote 模式）</b>
            <p>Tester 先做非 E2E 预验收 → 人工部署到测试环境并确认 → 在指定测试环境完成真实浏览器/API 验收；不启动本地服务。</p>
            <Show when={deployInfo()}>
              <div class="verify-remote-meta">
                <span><em>环境</em> <a class="mono" href={deployInfo().url} target="_blank" rel="noreferrer">{deployInfo().url}</a></span>
                <For each={deployInfo().commits || []}>{(c) => <span class="verify-remote-commit"><em>{c.repo || '(workspace)'}</em> <span class="mono">{String(c.commit || '').slice(0, 12)}</span></span>}</For>
              </div>
            </Show>
          </div>
        </div>
      </Show>
      <Panel>
        <div class="card-head verify-head">
          <div>
            <h2><Icon name="ShieldCheck" size={16} /> 端到端验证</h2>
            <span class="sub">真实服务进程 + 浏览器操作 + 结构化报告门禁 · 由 Tester 执行、平台校验</span>
          </div>
          <div class="verify-actions">
            <button type="button" class="btn btn-ghost btn-sm" onClick={() => props.refresh?.()}><Icon name="RefreshCw" size={14} /> 刷新</button>
            <Show when={!readOnly()}>
              <button type="button" class="btn btn-ghost btn-sm" disabled={Boolean(busy()) || envs().some((e) => e.status === 'starting')} onClick={startEnv}>
                <Show when={busy() === 'up'} fallback={<Icon name="Server" size={14} />}><Icon name="LoaderCircle" size={14} class="spin" /></Show> 启动验证环境
              </button>
              <button type="button" class="btn btn-primary btn-sm" disabled={Boolean(busy()) || Boolean(runningRun()) || active()?.status !== 'ready'} onClick={runTest} title={runningRun() ? 'E2E 测试运行中' : active()?.status !== 'ready' ? '先启动验证环境' : '运行 puck.verify.json 的 seed + test'}>
                <Show when={busy() === 'run' || Boolean(runningRun())} fallback={<><Icon name="Activity" size={14} /> 运行 E2E 测试</>}>
                  <Icon name="LoaderCircle" size={14} class="spin" /> {runningRun() ? 'E2E 测试运行中…' : '正在启动…'}
                </Show>
              </button>
            </Show>
          </div>
        </div>

        <Show when={runningRun()}>
          <div class="verify-progress-banner is-running">
            <Icon name="LoaderCircle" size={14} class="spin" />
            <b>E2E 测试运行中</b>
            <span class="mono">{runningRun().id}</span>
            <span>已运行 {fmtRunDuration(runningRun())}</span>
            <span class="verify-dim mono">{runningRun().command}</span>
          </div>
        </Show>
        <Show when={!runningRun() && latestRun()}>
          <div class={`verify-progress-banner is-${readOnly() && latestRun().status === 'running' ? 'blocked' : latestRun().status}`}>
            <Icon name={latestRun().status === 'passed' ? 'CircleCheck' : (latestRun().status === 'failed' || latestRun().status === 'timeout' || (readOnly() && latestRun().status === 'running')) ? 'AlertTriangle' : 'Activity'} size={14} />
            <b>最近一次 E2E 测试：{runStatusLabel(latestRun().status)}</b>
            <span>exit {latestRun().exitCode == null ? '—' : latestRun().exitCode} · {fmtRunDuration(latestRun())}</span>
            <span class="mono">{latestRun().id}</span>
            <span class="verify-dim">{fmtDateTime(latestRun().startedAt)}</span>
            <span class="verify-dim">重跑 test 不会改写 report.json；门禁会核对报告是否引用本轮 passed run 的日志</span>
          </div>
        </Show>

        <div class="verify-grid">
          <div class="verify-profile">
            <Show when={e2e().waived}>
              <div class="verify-note is-amber">
                <b>E2E 已由用户豁免</b>
                <p>用户已明确本任务不需要 E2E 验证{String(e2e().waiverReason || '').trim() ? `：「${String(e2e().waiverReason).slice(0, 160)}」` : ''}；平台按交付物本身的验收结论处理，不再要求 puck.verify.json / verification/report.json。</p>
              </div>
            </Show>
            <Show when={!profile().found && !e2e().waived}>
              <div class="verify-note is-amber">
                <b>{readOnly() ? '归档前未找到 puck.verify.json' : '未找到 puck.verify.json'}</b>
                <p>{readOnly() ? '任务归档前没有留下 E2E 验证配置，因此没有可用的 E2E 门禁。' : 'dev / standard / diagnose 工作流 Tester 必须做真实 E2E：请在工作区根目录提供 puck.verify.json（真实 services 或 Docker Compose 闭环）+ seed + test，并写 verification/e2e/ENVIRONMENT.md；否则门禁 e2e-missing FAIL。'}</p>
              </div>
            </Show>
            <Show when={profile().found && profile().error}>
              <div class="verify-note is-red"><b>puck.verify.json 无效</b><p>{profile().error}</p></div>
            </Show>
            <Show when={profileOk()}>
              <div class="verify-profile-title">
                <span class="mono"><Icon name="FileCode2" size={13} /> {profile().path}</span>
                <span class="verify-chip is-on">E2E 门禁已启用</span>
              </div>
              <div class="verify-kv">
                <span>test</span><code>{profile().test || '（未配置 test 命令）'}</code>
                <Show when={profile().seed}><span>seed</span><code>{profile().seed}</code></Show>
                <span>baseService</span><em>{profile().baseService || '（第一个服务）'}</em>
              </div>
              <div class="verify-services-line">
                <For each={profile().services || []}>{(s) => <span class="verify-chip"><b>{s.name}</b> · {s.ready || 'tcp'} · {s.port ? `:${s.port}` : 'auto port'}</span>}</For>
              </div>
            </Show>
          </div>

          <div class="verify-gate-summary">
            <div class={gateClass()}><Show when={gate()?.pass} fallback={<Icon name="AlertTriangle" size={16} />}><Icon name="CircleCheck" size={16} /></Show> {gateLabel()}</div>
            <Show when={gate()}>
              <div class="verify-gate-meta">
                <Show when={gate()?.counts}>
                  <span>{gate().counts.passed || 0}/{gate().counts.checks || 0} 检查通过</span>
                  <span>{gate().counts.requirements || 0} 条验收项</span>
                  <span>{gate().counts.evidence || 0} 份证据</span>
                </Show>
                <Show when={gate()?.mtime}><span>报告 {fmtDateTime(gate().mtime)}</span></Show>
              </div>
              <Show when={report()?.summary}><div class="verify-gate-text">{report().summary}</div></Show>
            </Show>
            <Show when={!gate()}><div class="muted-note">尚未提交 verification/report.json。</div></Show>
            <Show when={gate() && !gate().exists}><div class="muted-note">Tester 还没有写 verification/report.json。</div></Show>
            <div class="verify-report-links">
              <Show when={report()}>
                <button type="button" class="text-link verify-drawer-trigger" onClick={openReportDrawer}><Icon name="FileText" size={13} /> 查看 report.json</button>
              </Show>
              <Show when={artifacts().find((a) => a.path === 'verification/acceptance.md')}>
                <button type="button" class="text-link verify-drawer-trigger" onClick={openAcceptanceDrawer}><Icon name="BadgeCheck" size={13} /> 查看 acceptance.md</button>
              </Show>
            </div>
          </div>
        </div>

        <Show when={gate()?.errors?.length}>
          <div class="verify-errors">
            <b>报告 / 门禁问题</b>
            <For each={gate().errors || []}>{(e) => <div>· {e}</div>}</For>
          </div>
        </Show>
      </Panel>

      <Show when={gate()?.failures?.length}>
        <Panel>
          <div class="card-head"><div><h2>未通过项</h2><span class="sub">这是交给 Builder 修复的清单（来自 report.json checks）</span></div></div>
          <div class="verify-failures">
            <For each={gate().failures || []}>
              {(f) => (
                <div class="verify-failure">
                  <div class="verify-failure-head"><b>{f.id}</b><span class="verify-check-status is-{f.result}">{CHECK_STATUS[f.result] || f.result}</span><span>{f.title || ''}</span></div>
                  <Show when={f.detail}><p>{f.detail}</p></Show>
                  <For each={f.requirements || []}>{(r) => <div class="verify-reqline"><em>{r.id}</em> {r.text}</div>}</For>
                  <For each={f.evidence || []}>{(ev) => <Show when={evidenceHref(ev)} fallback={<div class="verify-evidence mono">{ev}</div>}><a class="verify-evidence mono" href={evidenceHref(ev)} target="_blank" rel="noreferrer">{ev}</a></Show>}</For>
                </div>
              )}
            </For>
          </div>
        </Panel>
      </Show>

      <Show when={report() && report().checks?.length}>
        <Panel>
          <div class="card-head"><div><h2>检查点与证据</h2><span class="sub">每个检查点对应验收项；passed 必须有真实证据文件</span></div></div>
          <div class="verify-reqs">
            <For each={report().requirements || []}>
              {(r) => <span class="verify-chip"><b>{r.id}</b> {r.text}</span>}
            </For>
          </div>
          <div class="verify-checks">
            <For each={report().checks || []}>
              {(c) => (
                <div class="verify-check">
                  <div class="verify-check-head">
                    <span class={`verify-check-status is-${c.result}`}>{CHECK_STATUS[c.result] || c.result}</span>
                    <b>{c.id}</b><span>{c.title || ''}</span>
                    <span class="verify-check-reqs">{(c.requirementIds || []).join(' · ')}</span>
                  </div>
                  <Show when={c.detail}><div class="verify-check-detail">{c.detail}</div></Show>
                  <div class="verify-check-evidence">
                    <For each={c.evidence || []}>
                      {(ev) => <Show when={evidenceHref(ev)} fallback={<span class="verify-evidence mono">{ev}</span>}><a class="verify-evidence mono" href={evidenceHref(ev)} target="_blank" rel="noreferrer">{ev}</a></Show>}
                    </For>
                  </div>
                </div>
              )}
            </For>
          </div>
        </Panel>
      </Show>

      <Panel>
        <div class="card-head"><div><h2>验证环境</h2><span class="sub">每次 up 创建隔离环境：随机端口 · 独立数据库/seed · 日志独立 · 可一键停止</span></div></div>
        <Show when={!readOnly() && !active() && envs().some((e) => e.status === 'interrupted')}>
          <div class="verify-note is-amber"><b>上一次验证环境因平台重启被中断</b><p>环境进程已自动清理；重新点击「启动验证环境」即可继续。</p></div>
        </Show>
        <Show when={active()} fallback={<div class="muted-note">当前没有就绪/启动中的验证环境。</div>}>
          <div class="verify-active-env">
            <div>
              <span class="mono">{active().id}</span>
              <span class={`verify-check-status is-${envTone(active().status)}`}>{envStatusLabel(active().status)}</span>
              <Show when={active().baseUrl}><a class="verify-baseurl mono" href={active().baseUrl} target="_blank" rel="noreferrer" title="在浏览器打开当前验证环境">{active().baseUrl} ↗</a></Show>
            </div>
            <div class="verify-actions">
              <button type="button" class="btn btn-ghost btn-sm" onClick={() => showEnvLogs(active())}><Icon name="Terminal" size={14} /> 服务日志</button>
              <Show when={!readOnly()}>
                <button type="button" class="btn btn-ghost btn-sm" disabled={Boolean(busy())} onClick={() => stopEnv(active())}><Icon name="Square" size={13} /> 停止环境</button>
              </Show>
            </div>
          </div>
          <div class="verify-env-services">
            <For each={active().services || []}>
              {(s) => (
                <div class="verify-svc">
                  <span class={`verify-dot is-${s.status === 'ready' ? 'ok' : (s.status === 'starting' && !readOnly()) ? 'wait' : 'bad'}`} />
                  <b>{s.name}</b>
                  <span class="mono">:{s.port}{s.pid ? ` · pid ${s.pid}` : ''}</span>
                  <span class="verify-svc-status">{envStatusLabel(s.status)}{s.exitCode !== null && s.exitCode !== undefined ? ` · exit ${s.exitCode}` : ''}</span>
                  <button type="button" class="text-link" onClick={() => showEnvLogs(active(), s.name)}>日志</button>
                </div>
              )}
            </For>
          </div>
          <Show when={active().error}><div class="verify-errors"><b>{active().error}</b></div></Show>
        </Show>
        <Show when={envs().length > 0}>
          <details class="verify-history">
            <summary>历史环境（{envs().length}）</summary>
            <For each={envs().filter((e) => e.id !== active()?.id).slice(0, 6)}>
              {(e) => (
                <div class="verify-history-row">
                  <span class="mono">{e.id}</span>
                  <span class={`verify-check-status is-${e.status === 'failed' ? 'failed' : envTone(e.status)}`}>{envStatusLabel(e.status)}</span>
                  <span class="verify-dim">{fmtDateTime(e.createdAt)}</span>
                  <Show when={e.status === 'degraded'}><span class="verify-dim">{e.error}</span></Show>
                </div>
              )}
            </For>
          </details>
        </Show>
      </Panel>

      <Panel>
        <div class="card-head"><div><h2>E2E 测试运行</h2><span class="sub">seed → test；退出码 0 = 脚本通过。Tester 必须实跑并由报告引用本轮 run 日志，门禁同时校验 report.json checks 与平台 run 记录</span></div></div>
        <Show when={runs().length > 0} fallback={<div class="muted-note">{readOnly() ? '归档前没有 E2E 测试运行记录。' : '还没有 E2E 测试运行。启动环境后点击「运行 E2E 测试」，或让 Tester 调用 ./puck-verify test。'}</div>}>
          <div class="verify-runs">
            <For each={runs().slice(0, 12)}>
              {(r) => (
                <div class="verify-run">
                  <div class="verify-run-main">
                    <span class={`verify-check-status is-${runTone(r.status)}`}>{runStatusLabel(r.status)}</span>
                    <span class="mono">{r.id}</span>
                    <span class="verify-dim">exit {r.exitCode === null || r.exitCode === undefined ? '—' : r.exitCode}</span>
                    <span class="verify-dim">{fmtRunDuration(r)}</span>
                    <span class="verify-dim">{fmtDateTime(r.startedAt)}</span>
                  </div>
                  <div class="verify-run-cmd mono">{r.command}</div>
                  <Show when={r.error}><div class="verify-run-error">{r.error}</div></Show>
                  <div class="verify-run-links">
                    <Show when={r.logPath}><span class="verify-dim mono">{r.logPath}</span></Show>
                    <button type="button" class="text-link" onClick={() => showRunLog(r)}>查看日志</button>
                  </div>
                </div>
              )}
            </For>
          </div>
        </Show>
      </Panel>

      <Show when={log()}>
        <Modal title={log().title} subtitle="最近 200 行" width={900} className="verify-log-modal" onClose={() => setLog(null)}>
          <pre class="verify-log-body">{log().body}</pre>
        </Modal>
      </Show>

      <Show when={docDrawer()}>
        <Portal>
          <div class="trace-drawer-root verify-doc-root">
            <div class="trace-drawer-backdrop" onClick={closeDocDrawer} aria-hidden="true" />
            <aside class="trace-drawer verify-doc-drawer" role="dialog" aria-modal="true" aria-label="验收报告">
              <header class="trace-drawer-head">
                <div class="trace-drawer-head-top">
                  <div class="trace-drawer-title">
                    <span class="trace-drawer-title-ico"><Icon name={docDrawer().kind === 'report' ? 'FileText' : 'BadgeCheck'} size={16} /></span>
                    <div>
                      <h2>{docDrawer().title}</h2>
                      <Show when={docDrawer().kind === 'report'}>
                        <div class="trace-drawer-runline">
                          <span class={gateClass()}>{gateLabel()}</span>
                          <span>{report()?.requirements?.length || 0} 条验收项</span>
                          <span>{report()?.checks?.length || 0} 个检查点</span>
                          <Show when={gate()?.mtime}><span>提交于 {fmtDateTime(gate().mtime)}</span></Show>
                        </div>
                      </Show>
                    </div>
                  </div>
                  <button type="button" class="icon-btn trace-drawer-close" aria-label="关闭验收报告" title="关闭 (Esc)" onClick={closeDocDrawer}><Icon name="X" size={18} /></button>
                </div>
                <Show when={docDrawer().kind === 'report'}>
                  <div class="verify-drawer-tabs" role="tablist">
                    <button type="button" class={docTab() === 'pretty' ? 'verify-drawer-tab is-on' : 'verify-drawer-tab'} onClick={() => setDocTab('pretty')}>结构化视图</button>
                    <button type="button" class={docTab() === 'json' ? 'verify-drawer-tab is-on' : 'verify-drawer-tab'} onClick={() => setDocTab('json')}>原始 JSON</button>
                  </div>
                </Show>
              </header>
              <div class="trace-drawer-body">
                <div class="trace-drawer-inner">
                  <Show when={docDrawer().kind === 'markdown'}>
                    <Markdown class="reader-md verify-drawer-md">{docDrawer().content}</Markdown>
                  </Show>
                  <Show when={docDrawer().kind === 'report'}>
                    <Show when={docTab() === 'json'} fallback={
                      <div class="verify-doc-structured">
                        <Show when={report()?.summary}><div class="verify-drawer-summary">{report().summary}</div></Show>
                        <div class="verify-drawer-meta">
                          <Show when={report()?.environment?.envId}><span><em>envId</em> <span class="mono">{report().environment.envId}</span></span></Show>
                          <Show when={report()?.environment?.runId}><span><em>runId</em> <span class="mono">{report().environment.runId}</span><Show when={latestRun() && latestRun().id !== report().environment.runId}><em>（不是最近一次测试 run；门禁按最近一次 passed run 核对，请更新 report.environment.runId）</em></Show></span></Show>
                          <Show when={report()?.environment?.baseUrl}><span><em>baseUrl</em> <span class="mono">{report().environment.baseUrl}</span><Show when={active()?.baseUrl && active().baseUrl !== report().environment.baseUrl}><em>（历史环境，当前可用：<a href={active().baseUrl} target="_blank" rel="noreferrer">{active().baseUrl}</a>）</em></Show></span></Show>
                        </div>
                        <h3 class="verify-drawer-h">验收项 · {report()?.requirements?.length || 0}</h3>
                        <div class="verify-reqs">
                          <For each={report()?.requirements || []}>
                            {(r) => <span class="verify-chip"><b>{r.id}</b> {r.text}</span>}
                          </For>
                        </div>
                        <h3 class="verify-drawer-h">检查点 · {report()?.checks?.length || 0}</h3>
                        <div class="verify-checks">
                          <For each={report()?.checks || []}>
                            {(c) => (
                              <div class="verify-check">
                                <div class="verify-check-head">
                                  <span class={`verify-check-status is-${c.result}`}>{CHECK_STATUS[c.result] || c.result}</span>
                                  <b>{c.id}</b><span>{c.title || ''}</span>
                                  <span class="verify-check-reqs">{(c.requirementIds || []).join(' · ')}</span>
                                </div>
                                <Show when={c.detail}><div class="verify-check-detail">{c.detail}</div></Show>
                                <div class="verify-check-evidence">
                                  <For each={c.evidence || []}>
                                    {(ev) => <Show when={evidenceHref(ev)} fallback={<span class="verify-evidence mono">{ev}</span>}><a class="verify-evidence mono" href={evidenceHref(ev)} target="_blank" rel="noreferrer">{ev}</a></Show>}
                                  </For>
                                </div>
                              </div>
                            )}
                          </For>
                        </div>
                      </div>
                    }>
                      <pre class="verify-json">{docDrawer().raw}</pre>
                    </Show>
                  </Show>
                </div>
              </div>
              <footer class="trace-drawer-foot">
                <span class="trace-drawer-live">来自 verification/report.json · 平台重算门禁</span>
                <span class="trace-drawer-foot-spacer" />
                <Show when={artifacts().find((a) => a.path === 'verification/report.json')}>
                  {(a) => <a class="btn btn-ghost btn-sm" href={withGroup(`${base().replace(/\/verify$/, '')}/artifacts/${encodeURIComponent(a().id)}?download=1`, task().group_id)} download><Icon name="Download" size={14} /> 下载 JSON</a>}
                </Show>
              </footer>
            </aside>
          </div>
        </Portal>
      </Show>
    </div>
  );
}
