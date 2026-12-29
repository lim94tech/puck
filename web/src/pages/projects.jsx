// 项目管理：项目 = 一组相关代码库 + 统一工作流/E2E 配置。任务创建时自动识别项目并快照配置。
import { createMemo, createSignal, For, Show } from 'solid-js';
import { Icon } from '../components/icons.jsx';
import { ConfirmModal, EmptyState, ErrorBox, Modal, PageHead, SelectMenu, Spinner } from '../components/ui.jsx';
import { deleteJson, fmtDateTime, postJson, putJson, useApi } from '../lib/api.js';
import { TaskRow } from './tasks.jsx';

const E2E_MODES = [
  { id: 'local', label: '本地全栈联调', desc: 'Tester 在本地拉起真实前后端 + 项目指定的数据库，直接做浏览器/API E2E。' },
  { id: 'deploy', label: '测试环境部署后验收', desc: 'Tester 先做非 E2E 预验收 → 人工部署到专用测试环境并确认 → Tester 去真实环境做交互验收。' },
];
const EFFECTS = [
  { id: 'ui', label: 'UI 交互' },
  { id: 'api', label: 'API 接口' },
  { id: 'db', label: '数据库' },
  { id: 'cr', label: 'K8s / CR' },
];
const MODE_LABEL = { local: '本地全栈联调', deploy: '测试环境部署后验收' };

function splitList(text) {
  return String(text || '').split(/[\n,，;；]+/).map((x) => x.trim()).filter(Boolean);
}
function lines(text) { return String(text || '').split(/\r?\n/).map((x) => x.trim()).filter(Boolean); }
function pretty(v) { try { return JSON.stringify(v ?? {}, null, 2); } catch { return '{}'; } }
function safeError(e, fallback) { return e?.message || fallback || '操作失败'; }

function e2eFields(init) {
  const c = init?.e2eConfig || {};
  const local = c.local || {};
  const db = local.database || {};
  const redis = local.redis || {};
  const deploy = c.deploy || {};
  const probes = deploy.probes || {};
  const ddb = probes.db || {};
  const k8s = probes.k8s || {};
  const limits = deploy.limits || {};
  return {
    allowedHosts: (deploy.allowedHosts || []).join('\n'),
    requiredEffects: Array.isArray(deploy.requiredEffects) ? deploy.requiredEffects : ['ui', 'api', 'db', 'cr'],
    localEffects: Array.isArray(local.requiredEffects) ? local.requiredEffects : ['ui', 'api', 'db'],
    localDbMode: db.mode || 'container',
    localDbEngine: db.engine || 'mysql',
    localDbVersion: db.version || '8.0',
    localDbName: db.database || '',
    localDbInit: (db.initFiles || []).join(', '),
    localDbDsnRef: db.dsnRef || '',
    localDbPrefix: db.dataPrefix || '',
    localBackendEnv: pretty(local.backendEnv || {}),
    redisMode: redis.mode || 'container',
    redisVersion: redis.version || '7',
    redisDsnRef: redis.dsnRef || '',
    deployDbMode: ddb.mode === 'mcp' ? 'mcp' : 'direct',
    deployDbHost: ddb.host || '',
    deployDbPort: ddb.port != null ? String(ddb.port) : '3306',
    deployDbUser: ddb.user || '',
    deployDbPassword: ddb.password || '',
    deployDbName: ddb.database || (Array.isArray(ddb.allowedSchemas) && ddb.allowedSchemas[0]) || '',
    deployDbMcpServer: ddb.mcpServer || '',
    deployDbMcpHint: ddb.mcpHint || '',
    deployDbSchemas: (ddb.allowedSchemas || []).join('\n'),
    deployDbMaxRows: ddb.maxRows || 200,
    deployDbLegacyRef: ddb.dsnRef || '',
    deployKubeMode: k8s.mode === 'mcp' ? 'mcp' : 'direct',
    deployKubeConfig: k8s.kubeconfig || '',
    deployKubeMcpServer: k8s.mcpServer || '',
    deployKubeMcpHint: k8s.mcpHint || '',
    deployKubeContext: k8s.context || '',
    deployKubeNamespaces: (k8s.namespaces || []).join('\n'),
    deployKubeResources: (k8s.allowedResources || []).join('\n'),
    deployKubeLegacyRef: k8s.kubeconfigRef || '',
    allowedServices: (limits.allowedServices || []).join('\n'),
    allowedPages: (limits.allowedPages || []).join('\n'),
    allowedActions: (limits.allowedActions || []).join('\n'),
    limitsNotes: limits.notes || '',
    namedProbes: pretty(Array.isArray(probes.named) ? probes.named : (probes.named || [])),
  };
}

function ProjectEditor(props) {
  const init = props.state?.project || null;
  const isEdit = Boolean(init);
  const [tab, setTab] = createSignal('basic');
  const [name, setName] = createSignal(init?.name || '');
  const [slug, setSlug] = createSignal(init?.slug || '');
  const [description, setDescription] = createSignal(init?.description || '');
  const [aliases, setAliases] = createSignal((init?.aliases || []).join(', '));
  const [defaultWorkflow, setDefaultWorkflow] = createSignal(init?.defaultWorkflow || '');
  const [e2eMode, setE2eMode] = createSignal(init?.e2eMode || 'local');
  const [repoIds, setRepoIds] = createSignal(init?.repoIds || []);
  const [defaultIds, setDefaultIds] = createSignal(init?.defaultRepoIds || []);
  const [e2eGuide, setE2eGuide] = createSignal(init?.e2eGuide || '');
  const f0 = e2eFields(init);
  const [allowedHosts, setAllowedHosts] = createSignal(f0.allowedHosts);
  const [requiredEffects, setRequiredEffects] = createSignal(f0.requiredEffects);
  const [localEffects, setLocalEffects] = createSignal(f0.localEffects);
  const [localDbMode, setLocalDbMode] = createSignal(f0.localDbMode);
  const [localDbEngine, setLocalDbEngine] = createSignal(f0.localDbEngine);
  const [localDbVersion, setLocalDbVersion] = createSignal(f0.localDbVersion);
  const [localDbName, setLocalDbName] = createSignal(f0.localDbName);
  const [localDbInit, setLocalDbInit] = createSignal(f0.localDbInit);
  const [localDbDsnRef, setLocalDbDsnRef] = createSignal(f0.localDbDsnRef);
  const [localDbPrefix, setLocalDbPrefix] = createSignal(f0.localDbPrefix);
  const [localBackendEnv, setLocalBackendEnv] = createSignal(f0.localBackendEnv);
  const [redisMode, setRedisMode] = createSignal(f0.redisMode);
  const [redisVersion, setRedisVersion] = createSignal(f0.redisVersion);
  const [redisDsnRef, setRedisDsnRef] = createSignal(f0.redisDsnRef);
  const [deployDbMode, setDeployDbMode] = createSignal(f0.deployDbMode);
  const [deployDbHost, setDeployDbHost] = createSignal(f0.deployDbHost);
  const [deployDbPort, setDeployDbPort] = createSignal(f0.deployDbPort);
  const [deployDbUser, setDeployDbUser] = createSignal(f0.deployDbUser);
  const [deployDbPassword, setDeployDbPassword] = createSignal(f0.deployDbPassword);
  const [deployDbName, setDeployDbName] = createSignal(f0.deployDbName);
  const [deployDbMcpServer, setDeployDbMcpServer] = createSignal(f0.deployDbMcpServer);
  const [deployDbMcpHint, setDeployDbMcpHint] = createSignal(f0.deployDbMcpHint);
  const [deployDbSchemas, setDeployDbSchemas] = createSignal(f0.deployDbSchemas);
  const [deployDbMaxRows, setDeployDbMaxRows] = createSignal(f0.deployDbMaxRows);
  const [deployDbLegacyRef] = createSignal(f0.deployDbLegacyRef);
  const [deployKubeMode, setDeployKubeMode] = createSignal(f0.deployKubeMode);
  const [deployKubeConfig, setDeployKubeConfig] = createSignal(f0.deployKubeConfig);
  const [deployKubeMcpServer, setDeployKubeMcpServer] = createSignal(f0.deployKubeMcpServer);
  const [deployKubeMcpHint, setDeployKubeMcpHint] = createSignal(f0.deployKubeMcpHint);
  const [deployKubeContext, setDeployKubeContext] = createSignal(f0.deployKubeContext);
  const [deployKubeNamespaces, setDeployKubeNamespaces] = createSignal(f0.deployKubeNamespaces);
  const [deployKubeResources, setDeployKubeResources] = createSignal(f0.deployKubeResources);
  const [deployKubeLegacyRef] = createSignal(f0.deployKubeLegacyRef);
  const [allowedServices, setAllowedServices] = createSignal(f0.allowedServices);
  const [allowedPages, setAllowedPages] = createSignal(f0.allowedPages);
  const [allowedActions, setAllowedActions] = createSignal(f0.allowedActions);
  const [limitsNotes, setLimitsNotes] = createSignal(f0.limitsNotes);
  const [namedProbes, setNamedProbes] = createSignal(f0.namedProbes);
  const [busy, setBusy] = createSignal(false);
  const [err, setErr] = createSignal(null);

  const [repoQuery, setRepoQuery] = createSignal('');
  const repos = () => {
    const list = props.repos || [];
    // Selected project repos first (keep their relative order), then the rest.
    const sel = list.filter((r) => repoIds().includes(r.id));
    return [...sel, ...list.filter((r) => !repoIds().includes(r.id))];
  };
  const workflows = () => props.workflows || [];
  const mcpOptions = (current) => {
    const opts = (props.mcps || []).filter((m) => m && m.name).map((m) => ({ value: m.name, label: `${m.name}${m.enabled ? '' : '（未启用）'}`, disabled: !m.enabled }));
    if (current && !opts.some((o) => o.value === current)) opts.unshift({ value: current, label: `${current}（当前配置）` });
    return opts;
  };
  // /api/workflows 里的 auto 是「自动识别」伪工作流，只供新建任务的工作流选择使用；
  // 项目默认工作流必须是具体工作流（空字符串才表示不指定）。
  const defaultWorkflowOptions = () => [
    { value: '', label: '自动识别（不指定）' },
    ...workflows().filter((w) => w.editable !== false).map((w) => ({ value: w.id, label: w.name })),
  ];
  const toggleIn = (arr, setArr, id, on) => setArr(on ? (arr.includes(id) ? arr : [...arr, id]) : arr.filter((x) => x !== id));
  const toggleRepo = (id, on) => {
    toggleIn(repoIds(), setRepoIds, id, on);
    if (!on) toggleIn(defaultIds(), setDefaultIds, id, false);
    else if (!defaultIds().includes(id)) setDefaultIds([...defaultIds(), id]);
  };
  const toggleDefault = (id, on) => toggleIn(defaultIds(), setDefaultIds, id, on);
  const toggleEffect = (arr, setArr, id, on) => toggleIn(arr, setArr, id, on);

  async function submit() {
    const nm = name().trim();
    if (!nm) { setErr('请填写项目名称'); setTab('basic'); return; }
    if (!repoIds().length) { setErr('请至少关联一个代码库'); setTab('basic'); return; }
    let backendEnv = {};
    try { const v = JSON.parse(localBackendEnv() || '{}'); if (v && typeof v === 'object' && !Array.isArray(v)) backendEnv = v; else throw new Error('必须是 JSON 对象'); }
    catch (e) { setErr('本地后端环境变量不是合法 JSON 对象：' + safeError(e)); setTab('e2e'); return; }
    let probes = [];
    try { const v = JSON.parse(namedProbes() || '[]'); if (!Array.isArray(v)) throw new Error('必须是 JSON 数组'); probes = v; }
    catch (e) { setErr('命名探针不是合法 JSON 数组：' + safeError(e)); setTab('e2e'); return; }
    setBusy(true); setErr(null);
    try {
      const old = init?.e2eConfig || {};
      const local = {
        ...(old.local || {}),
        database: localDbMode() === 'existing'
          ? { mode: 'existing', engine: localDbEngine(), version: localDbVersion(), database: localDbName(), dsnRef: localDbDsnRef().trim(), dataPrefix: localDbPrefix().trim() }
          : { mode: 'container', engine: localDbEngine(), version: localDbVersion(), database: localDbName(), initFiles: splitList(localDbInit()), ...(localDbPrefix().trim() ? { dataPrefix: localDbPrefix().trim() } : {}) },
        redis: redisMode() === 'existing' ? { mode: 'existing', dsnRef: redisDsnRef().trim() } : { mode: 'container', version: redisVersion() },
        backendEnv,
        requiredEffects: localEffects(),
      };
      const dbRows = Math.max(1, Number(deployDbMaxRows()) || 200);
      const dbPort = Math.max(1, Number(deployDbPort()) || 3306);
      let dbProbe;
      if (deployDbMode() === 'mcp') {
        if (deployDbMcpServer().trim()) dbProbe = {
          mode: 'mcp', mcpServer: deployDbMcpServer().trim(), mcpHint: deployDbMcpHint().trim(),
          allowedSchemas: splitList(deployDbSchemas()), maxRows: dbRows, readOnly: true,
        };
      } else if (deployDbHost().trim() || deployDbName().trim() || deployDbUser().trim() || deployDbPassword().trim()) {
        dbProbe = {
          mode: 'direct', host: deployDbHost().trim(), port: dbPort, user: deployDbUser().trim(), password: deployDbPassword(), database: deployDbName().trim(),
          allowedSchemas: deployDbName().trim() ? [deployDbName().trim()] : splitList(deployDbSchemas()), maxRows: dbRows, readOnly: true,
          ...(deployDbLegacyRef().trim() ? { dsnRef: deployDbLegacyRef().trim() } : {}),
        };
      } else if (deployDbLegacyRef().trim()) {
        dbProbe = { mode: 'direct', dsnRef: deployDbLegacyRef().trim(), allowedSchemas: splitList(deployDbSchemas()), maxRows: dbRows, readOnly: true };
      }
      let kubeProbe;
      const kubeCommon = { context: deployKubeContext().trim(), namespaces: splitList(deployKubeNamespaces()), allowedResources: splitList(deployKubeResources()), readOnly: true };
      if (deployKubeMode() === 'mcp') {
        if (deployKubeMcpServer().trim()) kubeProbe = { mode: 'mcp', mcpServer: deployKubeMcpServer().trim(), mcpHint: deployKubeMcpHint().trim(), ...kubeCommon };
      } else if (deployKubeConfig().trim()) {
        kubeProbe = { mode: 'direct', kubeconfig: deployKubeConfig(), ...kubeCommon, ...(deployKubeLegacyRef().trim() ? { kubeconfigRef: deployKubeLegacyRef().trim() } : {}) };
      } else if (deployKubeLegacyRef().trim()) {
        kubeProbe = { mode: 'direct', kubeconfigRef: deployKubeLegacyRef().trim(), ...kubeCommon };
      }
      const deploy = {
        ...(old.deploy || {}),
        allowedHosts: splitList(allowedHosts()),
        requiredEffects: requiredEffects(),
        limits: {
          allowedServices: splitList(allowedServices()),
          allowedPages: splitList(allowedPages()),
          allowedActions: splitList(allowedActions()),
          notes: limitsNotes().trim(),
        },
        probes: { ...(old.deploy?.probes || {}), db: dbProbe, k8s: kubeProbe, named: probes },
      };
      if (!deploy.probes.db) delete deploy.probes.db;
      if (!deploy.probes.k8s) delete deploy.probes.k8s;
      const payload = {
        name: nm, slug: slug().trim(), description: description().trim(), aliases: splitList(aliases()),
        defaultWorkflow: defaultWorkflow(), e2eMode: e2eMode(),
        e2eGuide: e2eGuide(), e2eConfig: { local, deploy },
        repoIds: repoIds(), defaultRepoIds: defaultIds().filter((id) => repoIds().includes(id)),
      };
      const r = isEdit ? await putJson(`/api/projects/${encodeURIComponent(init.id)}`, payload) : await postJson('/api/projects', payload);
      props.onSaved(r.project || { name: nm }, !isEdit);
    } catch (e) { setErr(safeError(e, '保存失败')); }
    finally { setBusy(false); }
  }

  return (
    <div class="project-editor">
      <div class="project-form-tabs" role="tablist">
        <button type="button" class={`project-form-tab ${tab() === 'basic' ? 'is-on' : ''}`} onClick={() => setTab('basic')}><Icon name="FolderGit2" size={14} /> 基本信息与仓库</button>
        <button type="button" class={`project-form-tab ${tab() === 'e2e' ? 'is-on' : ''}`} onClick={() => setTab('e2e')}><Icon name="ShieldCheck" size={14} /> E2E 与验收配置</button>
      </div>
      <Show when={tab() === 'basic'}>
        <div class="project-firstrun-note"><Icon name="Info" size={14} /><span>先填 <b>项目名称</b>、关联 <b>代码库</b>、确认 <b>E2E 方式</b> 即可保存；别名、工作流、E2E 详细配置都可以稍后再补。</span></div>
        <div class="field-row two">
          <div class="field"><label>项目名称</label><input type="text" autofocus placeholder="例如：订单系统" value={name()} onInput={(e) => setName(e.currentTarget.value)} /></div>
          <div class="field"><label>短标识 <span class="optional">可选，用于 URL / 识别</span></label><input type="text" class="mono" placeholder="order" value={slug()} onInput={(e) => setSlug(e.currentTarget.value)} /></div>
        </div>
        <div class="field"><label>描述 <span class="optional">会注入 Builder/Tester 的项目上下文</span></label><textarea rows={2} placeholder="这个项目是什么、包含哪些系统、任务范围…" value={description()} onInput={(e) => setDescription(e.currentTarget.value)} /></div>
        <div class="field-row two">
          <div class="field"><label>别名 / 关键词 <span class="optional">逗号分隔，用于自动识别</span></label><input type="text" placeholder="订单系统, order, 大小写保持" value={aliases()} onInput={(e) => setAliases(e.currentTarget.value)} /></div>
          <div class="field"><label>默认工作流 <span class="optional">自动识别为通用交付或不可用时使用</span></label>
            <SelectMenu value={defaultWorkflow()} onChange={setDefaultWorkflow} options={defaultWorkflowOptions()} ariaLabel="默认工作流" />
          </div>
        </div>
        <div class="field">
          <label>E2E 方式</label>
          <div class="project-mode-cards">
            <For each={E2E_MODES}>{(m) => (
              <button type="button" class={`project-mode-card ${e2eMode() === m.id ? 'is-on' : ''}`} onClick={() => setE2eMode(m.id)} aria-pressed={e2eMode() === m.id}>
                <span class="project-mode-radio">{e2eMode() === m.id && <Icon name="Check" size={12} strokeWidth={3} />}</span>
                <span class="project-mode-body"><b>{m.label}</b><em>{m.desc}</em></span>
              </button>
            )}</For>
          </div>
        </div>
        <div class="field">
          <label>关联代码库 <span class="optional">已选 {repoIds().length} 个 · 默认任务仓库 {defaultIds().filter((id) => repoIds().includes(id)).length} 个</span></label>
          <Show when={repos().length > 0} fallback={<div class="repo-empty"><Icon name="FolderGit2" size={14} /> 当前工作空间还没有代码库，请先到「代码库」添加。</div>}>
            <div class="project-repo-search"><Icon name="Search" size={14} /><input type="search" placeholder="搜索代码库名称 / 描述…" value={repoQuery()} onInput={(e) => setRepoQuery(e.currentTarget.value)} aria-label="搜索代码库" /></div>
            <div class="project-repo-picker">
              <For each={repos().filter((r) => { const q = repoQuery().trim().toLowerCase(); return !q || `${r.name} ${r.description || ''} ${r.url || ''}`.toLowerCase().includes(q); })}>{(r) => {
                const included = () => repoIds().includes(r.id);
                const isDef = () => defaultIds().includes(r.id);
                return (
                  <div class={`project-repo-row ${included() ? 'is-on' : ''}`}>
                    <label class="project-repo-main">
                      <input type="checkbox" checked={included()} onChange={(e) => toggleRepo(r.id, e.currentTarget.checked)} />
                      <span class="project-repo-text"><b>{r.name}</b><em>{r.description || r.url || r.local_path || '—'}</em></span>
                    </label>
                    <Show when={included()}>
                      <label class="project-repo-default" title="新建任务自动预选该仓库">
                        <input type="checkbox" checked={isDef()} onChange={(e) => toggleDefault(r.id, e.currentTarget.checked)} /> 默认任务仓库
                      </label>
                    </Show>
                  </div>
                );
              }}</For>
            </div>
          </Show>
          <span class="field-hint">未识别项目时自动绑定的仓库 = 项目里勾选了「默认任务仓库」的仓库；任务里明确提到仓库名也会加入。</span>
        </div>
      </Show>
      <Show when={tab() === 'e2e'}>
        <div class="project-config-intro">
          <Icon name="Info" size={15} />
          <div>
            <b>这些配置是干嘛的？</b>
            <p>它们告诉 Tester「怎么验收这个项目」。<b>都可以先留空</b>：先选好 E2E 方式、写好验收手册，其余等需要时再补。部署后验收的只读数据源支持两种方式：<b>直接配置</b>（数据库 IP/端口/账号/密码/库名；K8s 直接粘贴 Kubeconfig）或<b>指定 MCP 服务器</b>。直接配置的凭据只会注入 Tester 的本次 E2E 上下文；请只填测试环境凭据，不要使用生产凭据。</p>
          </div>
        </div>
        <div class="project-e2e-block">
          <h3><Icon name="BookOpen" size={15} /> E2E 验收手册 <span class="optional">推荐先写这一段，会注入 Builder / Tester 的上下文</span></h3>
          <div class="project-e2e-hint">用大白话写清验收要点：测试环境注意点、测试数据前缀、要检查的页面 / 接口 / 库表 / CR。例如「订单系统需部署到专用测试环境；数据用 puck-&lt;taskCode&gt;- 前缀；要查服务配置是否落库与页面展示是否生效」。</div>
          <textarea rows={4} class="project-guide" placeholder="例如：订单系统需部署到专用测试环境；测试数据用 puck-<taskCode>- 前缀；验收要查服务配置是否落库、页面展示是否正确…" value={e2eGuide()} onInput={(e) => setE2eGuide(e.currentTarget.value)} />
        </div>
        <div class="project-e2e-block">
          <h3><Icon name="ShieldCheck" size={15} /> 当前 E2E 方式</h3>
          <div class="project-mode-cards compact">
            <For each={E2E_MODES}>{(m) => (
              <button type="button" class={`project-mode-card ${e2eMode() === m.id ? 'is-on' : ''}`} onClick={() => setE2eMode(m.id)} aria-pressed={e2eMode() === m.id}>
                <span class="project-mode-radio">{e2eMode() === m.id && <Icon name="Check" size={12} strokeWidth={3} />}</span>
                <span class="project-mode-body"><b>{m.label}</b><em>{m.desc}</em></span>
              </button>
            )}</For>
          </div>
          <div class="project-e2e-hint project-current-hint">下面只显示当前选中的「{MODE_LABEL[e2eMode()]}」的配置；另一种方式的配置会保留，切换后可见。</div>
        </div>

        <Show when={e2eMode() === 'deploy'}>
          <div class="project-e2e-block is-deploy">
            <h3><Icon name="Server" size={15} /> 测试环境部署后验收 · 配置</h3>
            <div class="project-flow-mini"><span>1 预验收：Tester 跑本地单测/静态检查</span><i>→</i><span>2 你部署到测试环境并确认</span><i>→</i><span>3 Tester 打开真实页面点击 + 查效果</span></div>

            <div class="project-step-label"><b>① 允许哪些测试环境地址？</b><span>部署门只接受这些域名下的 URL；多个用逗号或换行分隔，支持 <code>*.test.example.com</code> 这样的通配。</span></div>
            <textarea rows={2} class="mono project-multivalue project-hosts" title="多个用逗号或换行分隔" placeholder="例如：base-test.example.com, *.test.example.com" value={allowedHosts()} onInput={(e) => setAllowedHosts(e.currentTarget.value)} />

            <div class="project-step-label"><b>② 部署后要验收哪些效果？</b><span>勾选后 Tester 的 E2E 报告必须逐项覆盖（UI 页面交互、API 接口、数据库落库、K8s/CR）。</span></div>
            <div class="project-effect-row is-big">
              <For each={EFFECTS}>{(ef) => (
                <label class="project-effect-chip"><input type="checkbox" checked={requiredEffects().includes(ef.id)} onChange={(e) => toggleEffect(requiredEffects(), setRequiredEffects, ef.id, e.currentTarget.checked)} />
                  <span><b>{ef.label}</b><em>{ef.id === 'ui' ? '页面打开、点击、开关、提交' : ef.id === 'api' ? '真实接口请求与响应' : ef.id === 'db' ? '查测试库确认数据落库' : '查测试集群的 K8s 资源 / CR'}</em></span>
                </label>
              )}</For>
            </div>

            <div class="project-step-label"><b>③ E2E 操作范围与限制 <span class="optional">建议填写</span></b><span>说明 Tester 在测试环境里只能操作哪些服务 / 功能页面 / 动作。这些限制会注入项目上下文并要求 Tester 遵守；越界时须停下并在报告里标 blocked。</span></div>
            <div class="project-limits">
              <div class="field-row two">
                <div class="field"><label>允许操作的服务 <span class="optional">多个用逗号或换行分隔</span></label><textarea rows={2} class="project-multivalue" title="多个用逗号或换行分隔" placeholder="例如：order-service, user-service" value={allowedServices()} onInput={(e) => setAllowedServices(e.currentTarget.value)} /></div>
                <div class="field"><label>允许操作的功能页面 / 路由 <span class="optional">多个用逗号或换行分隔</span></label><textarea rows={2} class="project-multivalue" title="多个用逗号或换行分隔" placeholder="例如：/service/list, /service/detail, 服务配置页" value={allowedPages()} onInput={(e) => setAllowedPages(e.currentTarget.value)} /></div>
              </div>
              <div class="field"><label>允许 / 禁止的操作 <span class="optional">多个用逗号或换行分隔</span></label><textarea rows={2} class="project-multivalue" title="多个用逗号或换行分隔" placeholder="例如：只读查询；可新增测试数据，禁止删除或修改已有配置" value={allowedActions()} onInput={(e) => setAllowedActions(e.currentTarget.value)} /></div>
              <div class="field"><label>其他限制说明 <span class="optional">可选</span></label><textarea rows={2} placeholder="例如：仅使用测试账号；只操作指定测试服务；不能改全局配置" value={limitsNotes()} onInput={(e) => setLimitsNotes(e.currentTarget.value)} /></div>
            </div>

            <div class="project-step-label"><b>④ 只读数据源 <span class="optional">可选 · 可以留空，之后补</span></b><span>两种方式任选：直接填写测试库 / Kubeconfig，或指定已启用的 MCP 服务器。只查测试环境、只读；直接配置的凭据只会注入 Tester 的本次 E2E 上下文，不要写入报告或截图。</span></div>
            <div class="project-datasource-grid">
              <div class="project-datasource-card">
                <h4><Icon name="Database" size={14} /> 数据库查询 <span class="optional">可选</span></h4>
                <p>用于核对测试数据是否真的写入测试库；只读。</p>
                <div class="project-source-mode" role="group" aria-label="数据库查询方式">
                  <button type="button" class={deployDbMode() === 'direct' ? 'is-on' : ''} aria-pressed={deployDbMode() === 'direct'} onClick={() => setDeployDbMode('direct')}>直接配置</button>
                  <button type="button" class={deployDbMode() === 'mcp' ? 'is-on' : ''} aria-pressed={deployDbMode() === 'mcp'} onClick={() => setDeployDbMode('mcp')}>指定 MCP</button>
                </div>
                <Show when={deployDbMode() === 'direct'} fallback={
                  <>
                    <div class="field"><label>MCP 服务器</label><SelectMenu value={deployDbMcpServer()} onChange={setDeployDbMcpServer} options={mcpOptions(deployDbMcpServer())} placeholder="选择已启用的 MCP 服务器" ariaLabel="数据库查询 MCP 服务器" /></div>
                    <div class="field"><label>查询提示 <span class="optional">可选</span></label><input type="text" placeholder="例如：用 query_database 工具，只查 demo_test" value={deployDbMcpHint()} onInput={(e) => setDeployDbMcpHint(e.currentTarget.value)} /></div>
                    <div class="field-row two">
                      <div class="field"><label>允许查询的库名 <span class="optional">可选</span></label><textarea rows={2} class="mono project-multivalue" title="多个用逗号或换行分隔" placeholder="demo_test, demo_admin_test" value={deployDbSchemas()} onInput={(e) => setDeployDbSchemas(e.currentTarget.value)} /></div>
                      <div class="field"><label>最多返回行数</label><input type="number" min="1" value={deployDbMaxRows()} onInput={(e) => setDeployDbMaxRows(e.currentTarget.value)} /></div>
                    </div>
                    <div class="project-source-hint">允许查询的库名可填多个，用逗号或换行分隔。没有合适的 MCP？先在「工具与技能 → MCP 服务器」添加并启用能查询数据库的服务器。</div>
                  </>
                }>
                  <Show when={deployDbLegacyRef()}><div class="project-legacy-note"><Icon name="Info" size={12} /><span>旧版环境变量引用：<code>{deployDbLegacyRef()}</code>。填好下面直接配置后优先使用。</span></div></Show>
                  <div class="field-row two project-db-address">
                    <div class="field"><label>IP / Host</label><input type="text" class="mono" placeholder="db.example.com" value={deployDbHost()} onInput={(e) => setDeployDbHost(e.currentTarget.value)} /></div>
                    <div class="field"><label>Port</label><input type="number" min="1" max="65535" placeholder="3306" value={deployDbPort()} onInput={(e) => setDeployDbPort(e.currentTarget.value)} /></div>
                  </div>
                  <div class="field-row two">
                    <div class="field"><label>账号</label><input type="text" autocomplete="off" value={deployDbUser()} onInput={(e) => setDeployDbUser(e.currentTarget.value)} /></div>
                    <div class="field"><label>密码</label><input type="password" autocomplete="new-password" value={deployDbPassword()} onInput={(e) => setDeployDbPassword(e.currentTarget.value)} /></div>
                  </div>
                  <div class="field"><label>库名</label><input type="text" class="mono" placeholder="demo_test" value={deployDbName()} onInput={(e) => setDeployDbName(e.currentTarget.value)} /></div>
                  <div class="field"><label>最多返回行数</label><input type="number" min="1" value={deployDbMaxRows()} onInput={(e) => setDeployDbMaxRows(e.currentTarget.value)} /></div>
                </Show>
              </div>
              <div class="project-datasource-card">
                <h4><Icon name="Blocks" size={14} /> K8s / CR 查询 <span class="optional">可选</span></h4>
                <p>用于核对 K8s / CR 等资源是否按预期生成；只读。</p>
                <div class="project-source-mode" role="group" aria-label="K8s 查询方式">
                  <button type="button" class={deployKubeMode() === 'direct' ? 'is-on' : ''} aria-pressed={deployKubeMode() === 'direct'} onClick={() => setDeployKubeMode('direct')}>直接配置</button>
                  <button type="button" class={deployKubeMode() === 'mcp' ? 'is-on' : ''} aria-pressed={deployKubeMode() === 'mcp'} onClick={() => setDeployKubeMode('mcp')}>指定 MCP</button>
                </div>
                <Show when={deployKubeMode() === 'direct'} fallback={
                  <>
                    <div class="field"><label>MCP 服务器</label><SelectMenu value={deployKubeMcpServer()} onChange={setDeployKubeMcpServer} options={mcpOptions(deployKubeMcpServer())} placeholder="选择已启用的 MCP 服务器" ariaLabel="K8s 查询 MCP 服务器" /></div>
                    <div class="field"><label>查询提示 <span class="optional">可选</span></label><input type="text" placeholder="例如：用 k8s 查询工具，只看 demo-test namespace" value={deployKubeMcpHint()} onInput={(e) => setDeployKubeMcpHint(e.currentTarget.value)} /></div>
                    <div class="project-source-hint">没有合适的 MCP？先在「工具与技能 → MCP 服务器」添加并启用能查询 K8s 的服务器。</div>
                  </>
                }>
                  <Show when={deployKubeLegacyRef()}><div class="project-legacy-note"><Icon name="Info" size={12} /><span>旧版环境变量引用：<code>{deployKubeLegacyRef()}</code>。填好下面直接配置后优先使用。</span></div></Show>
                  <div class="field"><label>Kubeconfig <span class="optional">直接粘贴 YAML</span></label><textarea rows={4} class="mono project-kubeconfig" placeholder={'apiVersion: v1\nkind: Config\nclusters: ...'} value={deployKubeConfig()} onInput={(e) => setDeployKubeConfig(e.currentTarget.value)} /></div>
                  <div class="field"><label>Context <span class="optional">可选</span></label><input type="text" class="mono" placeholder="demo-test" value={deployKubeContext()} onInput={(e) => setDeployKubeContext(e.currentTarget.value)} /></div>
                </Show>
                <div class="field-row two project-multivalue-row">
                  <div class="field"><label>允许的 namespace <span class="optional">可选</span></label><textarea rows={2} class="mono project-multivalue" title="多个用逗号或换行分隔" placeholder="demo-test, demo-prod" value={deployKubeNamespaces()} onInput={(e) => setDeployKubeNamespaces(e.currentTarget.value)} /></div>
                  <div class="field"><label>允许只读查询的资源 <span class="optional">可选</span></label><textarea rows={2} class="mono project-multivalue" title="多个用逗号或换行分隔" placeholder="configmaps, pods, deployments" value={deployKubeResources()} onInput={(e) => setDeployKubeResources(e.currentTarget.value)} /></div>
                </div>
                <div class="project-source-hint">允许的 namespace 与资源可填多个值，用逗号或换行分隔。</div>
              </div>
            </div>
            <details class="project-advanced">
              <summary>高级：命名验收探针（JSON，可选，一般不用填）</summary>
              <div class="project-e2e-hint">给 Tester 预置固定的只读查询模板，例如「查某个服务对应的 K8s 资源」。留空即可，Tester 会按验收手册与数据源自行查询。</div>
              <textarea rows={3} class="mono project-json" placeholder='[{"id":"k8s_resource","kind":"k8s","label":"K8s 资源已生成"}]' value={namedProbes()} onInput={(e) => setNamedProbes(e.currentTarget.value)} />
            </details>
          </div>
        </Show>

        <Show when={e2eMode() === 'local'}>
          <div class="project-e2e-block is-local">
            <h3><Icon name="HardDrive" size={15} /> 本地全栈联调 · 配置</h3>
            <div class="project-flow-mini"><span>Tester 在本地拉起真实前端 + 后端 + 数据库</span><i>→</i><span>浏览器真实点击 / 接口请求</span></div>

            <div class="project-step-label"><b>① 本地数据库从哪来？</b><span>local 模式下后端要连一个测试数据库；推荐让 Tester 临时起一个隔离容器，不污染已有数据。</span></div>
            <div class="project-mode-cards compact">
              <button type="button" class={`project-mode-card ${localDbMode() === 'container' ? 'is-on' : ''}`} onClick={() => setLocalDbMode('container')} aria-pressed={localDbMode() === 'container'}>
                <span class="project-mode-radio">{localDbMode() === 'container' && <Icon name="Check" size={12} strokeWidth={3} />}</span>
                <span class="project-mode-body"><b>临时启动隔离数据库（推荐）</b><em>使用容器起一个新的 MySQL，测试完自动清理。</em></span>
              </button>
              <button type="button" class={`project-mode-card ${localDbMode() === 'existing' ? 'is-on' : ''}`} onClick={() => setLocalDbMode('existing')} aria-pressed={localDbMode() === 'existing'}>
                <span class="project-mode-radio">{localDbMode() === 'existing' && <Icon name="Check" size={12} strokeWidth={3} />}</span>
                <span class="project-mode-body"><b>连接已有的本地测试库</b><em>已有专用测试库时选这个；只允许写测试数据。</em></span>
              </button>
            </div>
            <div class="field-row three project-db-row">
              <div class="field"><label>数据库类型</label>
                <div class="project-inline"><input type="text" placeholder="mysql" value={localDbEngine()} onInput={(e) => setLocalDbEngine(e.currentTarget.value)} /><input type="text" placeholder="8.0" value={localDbVersion()} onInput={(e) => setLocalDbVersion(e.currentTarget.value)} /></div>
              </div>
              <div class="field"><label>数据库名</label><input type="text" placeholder="demo_admin_test" value={localDbName()} onInput={(e) => setLocalDbName(e.currentTarget.value)} /></div>
              <Show when={localDbMode() === 'container'}>
                <div class="field"><label>创建表 / 灌数据的脚本 <span class="optional">可选，逗号分隔</span></label><input type="text" class="mono" placeholder="sql/schema.sql, sql/seed.sql" value={localDbInit()} onInput={(e) => setLocalDbInit(e.currentTarget.value)} /></div>
              </Show>
              <Show when={localDbMode() === 'existing'}>
                <div class="field"><label>测试库连接串的环境变量名</label><input type="text" class="mono" placeholder="env:PUCK_PROJECT_X_LOCAL_DSN" value={localDbDsnRef()} onInput={(e) => setLocalDbDsnRef(e.currentTarget.value)} /></div>
              </Show>
            </div>
            <div class="field-row two">
              <div class="field"><label>测试数据前缀 <span class="optional">可选；避免和已有测试数据冲突</span></label><input type="text" class="mono" placeholder="puck_" value={localDbPrefix()} onInput={(e) => setLocalDbPrefix(e.currentTarget.value)} /></div>
              <div class="field"><label>Redis <span class="optional">可选；后端不需要就留「不启动」</span></label>
                <div class="project-inline">
                  <SelectMenu value={redisMode()} onChange={setRedisMode} options={[{ value: 'container', label: '临时启动隔离 Redis' }, { value: 'existing', label: '连接已有 Redis（引用）' }, { value: 'none', label: '不需要 Redis' }]} ariaLabel="Redis" />
                  <Show when={redisMode() === 'container'}><input type="text" placeholder="版本如 7" value={redisVersion()} onInput={(e) => setRedisVersion(e.currentTarget.value)} /></Show>
                  <Show when={redisMode() === 'existing'}><input type="text" class="mono" placeholder="env:PUCK_PROJECT_X_LOCAL_REDIS_DSN" value={redisDsnRef()} onInput={(e) => setRedisDsnRef(e.currentTarget.value)} /></Show>
                </div>
              </div>
            </div>
            <div class="project-step-label"><b>② 本地验收要检查哪些效果？</b><span>Tester 的 E2E 报告必须覆盖勾选的效果。</span></div>
            <div class="project-effect-row is-big">
              <For each={EFFECTS}>{(ef) => (
                <label class="project-effect-chip"><input type="checkbox" checked={localEffects().includes(ef.id)} onChange={(e) => toggleEffect(localEffects(), setLocalEffects, ef.id, e.currentTarget.checked)} />
                  <span><b>{ef.label}</b><em>{ef.id === 'ui' ? '真实页面交互' : ef.id === 'api' ? '真实接口请求' : ef.id === 'db' ? '查本地测试库' : '本地一般用不到'}</em></span>
                </label>
              )}</For>
            </div>
            <details class="project-advanced">
              <summary>高级：后端连接数据库的环境变量（JSON，可选）</summary>
              <div class="project-e2e-hint">如果后端通过环境变量读取数据库/Redis 地址，可在这里告诉 Tester 怎么把后端接进本地测试库。支持 <code>{"{{port:db}}"}</code> 这类占位符；留空则 Tester 按仓库配置自行处理。</div>
              <textarea rows={2} class="mono project-json" placeholder='{"DB_HOST":"127.0.0.1","DB_PORT":"{{port:db}}","DB_NAME":"demo_admin_test"}' value={localBackendEnv()} onInput={(e) => setLocalBackendEnv(e.currentTarget.value)} />
            </details>
          </div>
        </Show>
      </Show>
      <Show when={err()}><div class="form-warn"><Icon name="AlertTriangle" size={14} /> {err()}</div></Show>
      <div class="modal-actions">
        <span class="modal-note"><Icon name="Blocks" size={13} /> 项目配置会快照到新任务</span>
        <div class="modal-actions-right">
          <Show when={props.onClose}><button class="btn btn-ghost" type="button" onClick={props.onClose} disabled={busy()}>取消</button></Show>
          <button class="btn btn-primary" type="button" onClick={submit} disabled={busy()}>
            <Show when={busy()} fallback={<Icon name="Save" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show>
            {isEdit ? '保存项目' : '创建项目'}
          </button>
        </div>
      </div>
    </div>
  );
}

function ProjectModal(props) {
  const init = props.state?.project || null;
  return (
    <Modal title={init ? `编辑项目 · ${init.name}` : '新建项目'} subtitle="项目决定任务的默认工作流、E2E 模式与验收配置；修改项目不会影响已在途任务的快照。" onClose={props.onClose} width={860}>
      <ProjectEditor state={props.state} repos={props.repos} workflows={props.workflows} mcps={props.mcps} onClose={props.onClose} onSaved={props.onSaved} />
    </Modal>
  );
}

const PROJECT_VIEWS = [
  { id: 'card', label: '卡片', icon: 'LayoutGrid' },
  { id: 'list', label: '列表', icon: 'List' },
  { id: 'board', label: '看板', icon: 'Columns3' },
];
const VIEW_KEY = 'puck.projects.view';
const E2E_FILTERS = [
  { id: 'all', label: '全部' },
  { id: 'deploy', label: '测试环境部署后验收' },
  { id: 'local', label: '本地全栈联调' },
];
function readPref(key, fallback, allowed) {
  try { const v = window.localStorage.getItem(key); if (v && allowed.includes(v)) return v; } catch { /* ignore */ }
  return fallback;
}
function savePref(key, value) { try { window.localStorage.setItem(key, value); } catch { /* ignore */ } }

function ProjectCardView(props) {
  const p = () => props.project;
  return (
    <a class={`project-card project-card-link is-${p().e2eMode}`} href={`#/projects/${encodeURIComponent(p().id)}`}
      onClick={(e) => { if (e.metaKey || e.ctrlKey || e.shiftKey) return; e.preventDefault(); props.onOpen(p()); }}>
      <div class="project-card-head">
        <div class="project-card-title">
          <span class={`project-icon is-${p().e2eMode}`}><Icon name={p().e2eMode === 'deploy' ? 'Server' : 'HardDrive'} size={18} /></span>
          <div><h2>{p().name}</h2><span class="project-slug mono">{p().slug || p().id}</span></div>
        </div>
        <span class={`project-mode-badge is-${p().e2eMode}`}><span class="project-mode-dot" />{MODE_LABEL[p().e2eMode] || p().e2eMode}</span>
      </div>
      <p class="project-desc">{p().description || '暂无描述'}</p>
      <div class="project-meta-row">
        <span><Icon name="Workflow" size={13} /> {props.wfName(p().defaultWorkflow)}</span>
        <span><Icon name="FolderGit2" size={13} /> {p().repoIds?.length || 0} 个代码库</span>
        <Show when={(p().aliases || []).length > 0}><span class="project-alias"><Icon name="Sparkles" size={13} /> {(p().aliases || []).slice(0, 3).join(' / ')}</span></Show>
      </div>
      <div class="project-repos">
        <For each={(p().repos || []).slice(0, 6)}>{(r) => (
          <span class={`project-repo-chip ${p().defaultRepoIds?.includes(r.id) ? 'is-default' : ''}`} title={p().defaultRepoIds?.includes(r.id) ? '默认任务仓库' : '项目成员仓库'}>
            <Icon name="GitBranch" size={11} /> {r.name}{p().defaultRepoIds?.includes(r.id) && <span class="project-chip-star">默认</span>}
          </span>
        )}</For>
        <Show when={(p().repos || []).length > 6}><span class="project-repo-more">+{(p().repos || []).length - 6}</span></Show>
      </div>
      <div class="project-card-foot">
        <span class="project-updated">更新 {p().updatedAt ? fmtDateTime(p().updatedAt) : '—'}</span>
        <span class="project-open-hint">任务与设置 <Icon name="ArrowRight" size={13} /></span>
      </div>
    </a>
  );
}

export function ProjectsView(props) {
  const api = useApi('/api/projects', () => props.groupEpoch ?? 0);
  const caps = useApi('/api/capabilities', () => props.groupEpoch ?? 0);
  const wfs = useApi('/api/workflows', () => props.groupEpoch ?? 0);
  const [modal, setModal] = createSignal(null);
  const [query, setQuery] = createSignal('');
  const [modeFilter, setModeFilter] = createSignal('all');
  const [view, setView] = createSignal(readPref(VIEW_KEY, 'card', PROJECT_VIEWS.map((v) => v.id)));
  const projects = () => api.data()?.projects || [];
  const repos = () => caps.data()?.repos || [];
  const workflows = () => wfs.data()?.workflows || [];
  const wfName = (id) => workflows().find((w) => w.id === id)?.name || (id === 'dev' ? '开发（方案 → 审核 → 开发 → Code Review → 验收）' : id === 'standard' ? '标准交付' : id === 'diagnose' ? '问题定位 / 根因分析（定位 → 按需修复）' : id || '自动识别');
  const stats = createMemo(() => ({
    total: projects().length,
    deploy: projects().filter((p) => p.e2eMode === 'deploy').length,
    local: projects().filter((p) => p.e2eMode === 'local').length,
    repos: projects().reduce((n, p) => n + (p.repoIds?.length || 0), 0),
  }));
  const modeFilters = createMemo(() => E2E_FILTERS.map((f) => ({ ...f, count: f.id === 'all' ? stats().total : stats()[f.id] })));
  const filtered = createMemo(() => {
    const q = query().trim().toLowerCase();
    return projects().filter((p) => {
      if (modeFilter() !== 'all' && p.e2eMode !== modeFilter()) return false;
      if (!q) return true;
      return `${p.name || ''} ${p.slug || ''} ${p.description || ''} ${(p.aliases || []).join(' ')} ${(p.repos || []).map((r) => r.name).join(' ')}`.toLowerCase().includes(q);
    });
  });
  const hasFilter = () => modeFilter() !== 'all' || !!query().trim();
  const clearFilters = () => { setModeFilter('all'); setQuery(''); };
  const changeView = (id) => { setView(id); savePref(VIEW_KEY, id); };
  const boardCols = createMemo(() => [
    { id: 'deploy', label: '测试环境部署后验收', icon: 'Server', items: filtered().filter((p) => p.e2eMode === 'deploy') },
    { id: 'local', label: '本地全栈联调', icon: 'HardDrive', items: filtered().filter((p) => p.e2eMode === 'local') },
  ]);

  return (
    <div class="view projects-view">
      <PageHead title="项目" desc="一组相关代码库 + 交付 / E2E 配置；修改只影响之后的新任务。">
        <button type="button" class="btn btn-primary" onClick={() => setModal({ project: null })}><Icon name="Plus" size={15} /> 新建项目</button>
      </PageHead>

      <div class="project-stats">
        <div class="project-stat"><span class="project-stat-icon is-accent"><Icon name="Blocks" size={18} /></span><div><b>{stats().total}</b><span>个项目</span></div></div>
        <div class="project-stat"><span class="project-stat-icon is-blue"><Icon name="Server" size={18} /></span><div><b>{stats().deploy}</b><span>测试环境部署后验收</span></div></div>
        <div class="project-stat"><span class="project-stat-icon is-green"><Icon name="HardDrive" size={18} /></span><div><b>{stats().local}</b><span>本地全栈联调</span></div></div>
        <div class="project-stat"><span class="project-stat-icon is-amber"><Icon name="FolderGit2" size={18} /></span><div><b>{stats().repos}</b><span>个仓库归属</span></div></div>
      </div>

      <section class="projects-toolbar card" aria-label="项目筛选与展现方式">
        <div class="artlib-bar-row">
          <div class="artlib-search">
            <Icon name="Search" size={15} />
            <input type="search" placeholder="搜索项目名称 / 别名 / 描述 / 代码库…" value={query()} onInput={(e) => setQuery(e.currentTarget.value)} aria-label="搜索项目" />
            <Show when={query()}><button type="button" class="artlib-search-x" aria-label="清空搜索" onClick={() => setQuery('')}><Icon name="X" size={13} /></button></Show>
          </div>
          <div class="artlib-viewswitch" role="group" aria-label="项目展现形式">
            <For each={PROJECT_VIEWS}>{(v) => (
              <button type="button" class={view() === v.id ? 'is-on' : ''} aria-pressed={view() === v.id} aria-label={v.label} onClick={() => changeView(v.id)}>
                <Icon name={v.icon} size={15} /><span>{v.label}</span>
              </button>
            )}</For>
          </div>
        </div>
        <div class="projects-filter-pills" role="group" aria-label="按 E2E 方式筛选">
          <For each={modeFilters()}>{(f) => (
            <button type="button" class={`filter-pill ${modeFilter() === f.id ? 'is-on' : ''}`} aria-pressed={modeFilter() === f.id} onClick={() => setModeFilter(f.id)}>
              {f.label}<span>{f.count}</span>
            </button>
          )}</For>
          <span class="projects-count"><Show when={hasFilter()} fallback={<><b>{filtered().length}</b> 个项目</>}><b>{filtered().length}</b> / {projects().length} 个项目（已筛选）</Show></span>
          <Show when={hasFilter()}><button type="button" class="artlib-clear" onClick={clearFilters}><Icon name="X" size={12} /> 清空筛选</button></Show>
        </div>
      </section>

      <Show when={api.loading() && !api.data()}><Spinner label="读取项目…" /></Show>
      <Show when={api.error()}><ErrorBox message={api.error()} onRetry={api.refetch} /></Show>
      <Show when={api.data()}>
        <Show when={projects().length > 0} fallback={
          <EmptyState icon={<Icon name="Blocks" size={30} />} title="还没有项目" action={<button type="button" class="btn btn-primary" onClick={() => setModal({ project: null })}><Icon name="Plus" size={15} /> 新建第一个项目</button>}>
            把相关代码库归到一个项目里，配置默认工作流和 E2E 方式。任务创建后会自动识别项目（也可在任务详情手工指定）。
          </EmptyState>
        }>
          <Show when={filtered().length > 0} fallback={<div class="projects-empty-filter"><Icon name="Search" size={16} /> 没有匹配的项目，试试换个关键词或 <button type="button" class="text-link" onClick={clearFilters}>清空筛选</button></div>}>
            <Show when={view() === 'card'}>
              <div class="projects-grid"><For each={filtered()}>{(p) => <ProjectCardView project={p} wfName={wfName} onOpen={(x) => props.navigate(`/projects/${encodeURIComponent(x.id)}`)} />}</For></div>
            </Show>
            <Show when={view() === 'list'}>
              <div class="projects-list">
                <For each={filtered()}>{(p) => (
                  <a class="project-list-row project-list-link" href={`#/projects/${encodeURIComponent(p.id)}`} onClick={(e) => { if (e.metaKey || e.ctrlKey || e.shiftKey) return; e.preventDefault(); props.navigate(`/projects/${encodeURIComponent(p.id)}`); }}>
                    <span class={`project-icon is-${p.e2eMode}`}><Icon name={p.e2eMode === 'deploy' ? 'Server' : 'HardDrive'} size={17} /></span>
                    <div class="project-list-main">
                      <div class="project-list-title"><b>{p.name}</b><span class="mono">{p.slug || p.id}</span><span class={`project-mode-badge is-${p.e2eMode}`}><span class="project-mode-dot" />{MODE_LABEL[p.e2eMode] || p.e2eMode}</span></div>
                      <div class="project-list-desc">{p.description || '暂无描述'}</div>
                      <div class="project-list-meta">
                        <span><Icon name="Workflow" size={12} /> {wfName(p.defaultWorkflow)}</span>
                        <div class="project-list-repos"><For each={(p.repos || []).slice(0, 4)}>{(r) => <span class={`project-repo-chip ${p.defaultRepoIds?.includes(r.id) ? 'is-default' : ''}`}><Icon name="GitBranch" size={10} />{r.name}</span>}</For><Show when={(p.repos || []).length > 4}><span class="project-repo-more">+{(p.repos || []).length - 4}</span></Show></div>
                      </div>
                    </div>
                    <span class="project-list-open">打开 <Icon name="ArrowRight" size={14} /></span>
                  </a>
                )}</For>
              </div>
            </Show>
            <Show when={view() === 'board'}>
              <div class="projects-board">
                <For each={boardCols()}>{(col) => (
                  <div class="project-board-col">
                    <div class="project-board-head"><Icon name={col.icon} size={15} /> {col.label}<span class={`project-mode-badge is-${col.id}`}><span class="project-mode-dot" />{col.items.length} 个</span></div>
                    <Show when={col.items.length > 0} fallback={<div class="project-board-empty">这个方式下还没有项目</div>}>
                      <For each={col.items}>{(p) => <ProjectCardView project={p} wfName={wfName} onOpen={(x) => props.navigate(`/projects/${encodeURIComponent(x.id)}`)} />}</For>
                    </Show>
                  </div>
                )}</For>
              </div>
            </Show>
          </Show>
        </Show>
      </Show>

      <Show when={modal()}>
        <ProjectModal state={modal()} repos={repos()} workflows={workflows()} mcps={caps.data()?.mcp || []} onClose={() => setModal(null)} onSaved={(p, created) => { setModal(null); props.toast(created ? `已创建项目「${p.name}」` : `已保存项目「${p.name}」`); api.refetch(); if (created && p.id) props.navigate(`/projects/${encodeURIComponent(p.id)}`); }} />
      </Show>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Project detail: inline editor + filterable project task list
// ---------------------------------------------------------------------------
const TASK_FILTERS = [
  { id: 'all', label: '全部' },
  { id: 'active', label: '进行中' },
  { id: 'awaiting_signoff', label: '待签收' },
  { id: 'attention', label: '需处理' },
  { id: 'done', label: '已签收' },
  { id: 'cancelled', label: '已停止' },
];
const taskInStatus = (t, f) => {
  if (f === 'all') return true;
  if (f === 'active') return ['queued', 'building', 'reviewing', 'testing'].includes(t.status);
  if (f === 'attention') return ['failed', 'needs_input'].includes(t.status);
  return t.status === f;
};

export function ProjectDetailView(props) {
  const api = useApi('/api/projects', () => (props.groupEpoch ?? 0) + (props.tick ?? 0));
  const tasksApi = useApi('/api/tasks', () => (props.groupEpoch ?? 0) + (props.tick ?? 0));
  const caps = useApi('/api/capabilities', () => props.groupEpoch ?? 0);
  const wfs = useApi('/api/workflows', () => props.groupEpoch ?? 0);
  const [confirm, setConfirm] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [query, setQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal('all');
  const project = () => (api.data()?.projects || []).find((p) => p.id === props.id) || null;
  const repos = () => caps.data()?.repos || [];
  const workflows = () => wfs.data()?.workflows || [];
  const wfName = (id) => workflows().find((w) => w.id === id)?.name || (id === 'dev' ? '开发（方案 → 审核 → 开发 → Code Review → 验收）' : id === 'standard' ? '标准交付' : id === 'diagnose' ? '问题定位 / 根因分析（定位 → 按需修复）' : id || '自动识别');
  // Archived tasks have their own page and are excluded from the project task panel.
  const allTasks = () => (tasksApi.data()?.tasks || []).filter((t) => t.projectId === props.id && t.status !== 'archived');
  const filtered = createMemo(() => {
    const q = query().trim().toLowerCase();
    return allTasks()
      .filter((t) => taskInStatus(t, statusFilter()))
      .filter((t) => !q || `${t.code || ''} ${t.title || ''} ${t.requester_name || ''} ${t.workflowLabel || ''}`.toLowerCase().includes(q))
      .sort((a, b) => (b.updated_at || 0) - (a.updated_at || 0));
  });
  const counts = (id) => allTasks().filter((t) => taskInStatus(t, id)).length;
  const hasFilter = () => statusFilter() !== 'all' || !!query().trim();
  const clearFilters = () => { setStatusFilter('all'); setQuery(''); };

  async function removeProject() {
    const p = project(); if (!p) return;
    setBusy(true);
    try {
      await deleteJson(`/api/projects/${encodeURIComponent(p.id)}`);
      props.toast(`已删除项目「${p.name}」`);
      setConfirm(false);
      props.navigate('/projects');
    } catch (e) { props.toast(safeError(e, '删除失败'), 'error'); setBusy(false); }
  }

  return (
    <Show when={api.data()} fallback={api.loading() ? <div class="view"><Spinner label="读取项目…" /></div> : <div class="view"><ErrorBox message={api.error()} onRetry={api.refetch} /></div>}>
      <Show when={project()} fallback={<div class="view"><EmptyState icon={<Icon name="Blocks" size={30} />} title="项目不存在" action={<button type="button" class="btn btn-ghost" onClick={() => props.navigate('/projects')}><Icon name="ArrowLeft" size={14} /> 全部项目</button>}>这个项目可能已被删除，或不属于当前工作空间。</EmptyState></div>}>
        {(p) => (
          <div class="view project-detail-view">
            <button type="button" class="task-back-link project-back-mobile" onClick={() => props.navigate('/projects')}>
              <Icon name="ArrowLeft" size={14} /> 全部项目
            </button>
            <div class="project-detail-head">
              <div class="project-detail-head-main">
                <span class={`project-icon is-${p().e2eMode}`}><Icon name={p().e2eMode === 'deploy' ? 'Server' : 'HardDrive'} size={22} /></span>
                <div>
                  <div class="project-detail-title-row">
                    <h1>{p().name}</h1>
                    <span class={`project-mode-badge is-${p().e2eMode}`}><span class="project-mode-dot" />{MODE_LABEL[p().e2eMode] || p().e2eMode}</span>
                    <span class="project-slug mono">{p().slug || p().id}</span>
                  </div>
                  <p class="project-detail-desc">{p().description || '暂无描述'}</p>
                  <div class="project-detail-meta">
                    <span><Icon name="Workflow" size={13} /> {wfName(p().defaultWorkflow)}</span>
                    <span><Icon name="FolderGit2" size={13} /> {p().repoIds?.length || 0} 个代码库</span>
                    <span><Icon name="ListTodo" size={13} /> {allTasks().length} 个任务</span>
                    <span><Icon name="Clock3" size={13} /> 更新 {p().updatedAt ? fmtDateTime(p().updatedAt) : '—'}</span>
                  </div>
                </div>
              </div>
              <div class="project-detail-head-actions">
                <button type="button" class="btn btn-ghost btn-sm project-del" onClick={() => setConfirm(true)}><Icon name="Trash2" size={13} /> 删除项目</button>
              </div>
            </div>

            <div class="project-detail-grid">
              <section class="project-detail-editor" aria-label="项目设置">
                <div class="project-section-head">
                  <h2><Icon name="Pencil" size={15} /> 项目设置</h2>
                  <p>直接修改后点底部「保存项目」即可；修改只影响之后创建的任务，不会改动在途任务的项目快照。</p>
                </div>
                <Show when={wfs.data() && caps.data()} fallback={<div class="project-editor-loading"><Spinner label="读取代码库与工作流…" /></div>}>
                  <ProjectEditor state={{ project: p() }} repos={repos()} workflows={workflows()} mcps={caps.data()?.mcp || []} onSaved={(saved) => { props.toast(`已保存项目「${saved.name}」`); api.refetch(); }} />
                </Show>
              </section>

              <aside class="project-detail-tasks" aria-label="项目任务">
                <div class="project-section-head">
                  <h2><Icon name="ListTodo" size={15} /> 项目任务 <span class="project-task-count">{hasFilter() ? `${filtered().length} / ${allTasks().length}` : allTasks().length}</span></h2>
                  <p>归属这个项目的任务（创建时自动识别，或任务详情手动指定）。可按状态、关键词筛选。</p>
                </div>
                <div class="project-task-tools">
                  <div class="artlib-search">
                    <Icon name="Search" size={14} />
                    <input type="search" placeholder="搜索任务编号 / 标题 / 发起人…" value={query()} onInput={(e) => setQuery(e.currentTarget.value)} aria-label="搜索项目任务" />
                    <Show when={query()}><button type="button" class="artlib-search-x" aria-label="清空搜索" onClick={() => setQuery('')}><Icon name="X" size={12} /></button></Show>
                  </div>
                  <div class="project-task-filters" role="group" aria-label="按状态筛选">
                    <For each={TASK_FILTERS}>{(f) => (
                      <button type="button" class={`filter-pill ${statusFilter() === f.id ? 'is-on' : ''}`} aria-pressed={statusFilter() === f.id} onClick={() => setStatusFilter(f.id)}>
                        {f.label}<span>{counts(f.id)}</span>
                      </button>
                    )}</For>
                  </div>
                  <Show when={hasFilter()}><button type="button" class="artlib-clear project-task-clear" onClick={clearFilters}><Icon name="X" size={12} /> 清空筛选</button></Show>
                </div>
                <Show when={tasksApi.loading() && !tasksApi.data()}><Spinner label="读取任务…" /></Show>
                <Show when={tasksApi.error()}><ErrorBox message={tasksApi.error()} onRetry={tasksApi.refetch} /></Show>
                <Show when={filtered().length > 0} fallback={<div class="project-task-empty"><Icon name="ListTodo" size={22} /><p>{allTasks().length === 0 ? '这个项目还没有任务' : '没有符合筛选条件的任务'}</p><span>{allTasks().length === 0 ? '新建任务时会自动识别所属项目；也可以在任务详情手工指定。' : '换个状态或关键词试试。'}</span></div>}>
                  <div class="project-task-list">
                    <For each={filtered()}>{(t) => <TaskRow task={t} navigate={props.navigate} fromProject={props.id} />}</For>
                  </div>
                </Show>
              </aside>
            </div>

            <Show when={confirm()}>
              <ConfirmModal title={`删除项目「${p().name}」`} subtitle="删除后新任务不再自动归属该项目；已有任务仍保留创建时的项目快照。" danger busy={busy()} confirmLabel="删除项目" onClose={() => setConfirm(false)} onConfirm={removeProject}>
                确定删除这个项目吗？项目里的代码库和已有任务都不会被删除。
              </ConfirmModal>
            </Show>
          </div>
        )}
      </Show>
    </Show>
  );
}
