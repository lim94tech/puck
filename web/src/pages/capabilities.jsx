// 配置页：子 Agent（角色指令/执行器）、工具与技能（MCP + Skills）、代码库。
// 由同一组件按 section 渲染三个一级页面；旧 /capabilities?tab=… 链接仍会落到对应页面。
import { createEffect, createMemo, createSignal, For, Index, onMount, Show, Switch, Match, untrack } from 'solid-js';
import { Icon } from '../components/icons.jsx';
import { ConfirmModal, EmptyState, ErrorBox, Markdown, Modal, PageHead, SelectMenu, Spinner } from '../components/ui.jsx';
import {
  deleteJson, fmtInt, getJson, postJson, putJson, ROLE_META, useApi,
} from '../lib/api.js';

const CAP_TABS = [
  { key: 'roles', label: '子 Agent', icon: 'Bot' },
  { key: 'mcp', label: 'MCP 服务器', icon: 'Plug' },
  { key: 'skills', label: 'Skills', icon: 'BookOpen' },
  { key: 'repos', label: '代码库', icon: 'FolderGit2' },
];

// 一级页面 → 允许的 tab / 标题 / 描述 / 规范 URL
const SECTION_META = {
  agents: {
    title: '子 Agent',
    desc: '主 Agent 路由消息；Builder / Reviewer / Tester 负责产出、审核与验收。配置各角色的指令、执行器与模型。',
    base: '/agents', tabs: ['roles'],
  },
  tools: {
    title: '工具与技能',
    desc: 'MCP 服务器与可复用 Skills。',
    base: '/tools', tabs: ['mcp', 'skills'],
  },
  repos: {
    title: '代码库',
    desc: '任务可关联的 Git 仓库；Builder 运行前自动 clone 到任务工作区。',
    base: '/repos', tabs: ['repos'],
  },
};

// 卡片 / 列表 展现形式（与产物库一致），按列表分别记住偏好。
const CAP_VIEWS = [
  { id: 'card', label: '卡片', icon: 'LayoutGrid', hint: '卡片视图，展示说明与关键信息' },
  { id: 'list', label: '列表', icon: 'List', hint: '紧凑列表，一屏看更多' },
];
const CAP_VIEW_IDS = CAP_VIEWS.map((v) => v.id);
const CAP_VIEW_KEY = 'puck.caps.view.';
// 每页条数：有界渲染 + 真正的页码分页；当前 9 个 MCP / 3 个 Skill 都能一页显示完，代码库（35）按页翻。
const CAP_PAGE_SIZE = { mcp: 10, skills: 10, repos: 10 };

function readCapPref(key, fallback, allowed) {
  try {
    if (typeof window === 'undefined') return fallback;
    const v = window.localStorage.getItem(key);
    if (v && allowed.includes(v)) return v;
  } catch { /* localStorage unavailable */ }
  return fallback;
}
function saveCapPref(key, value) {
  try { window.localStorage.setItem(key, value); } catch { /* ignore */ }
}
function createCapListState(kind) {
  const [q, setQ] = createSignal('');
  const [filter, setFilter] = createSignal('all');
  const [view, setView] = createSignal(readCapPref(`${CAP_VIEW_KEY}${kind}`, 'card', CAP_VIEW_IDS));
  const [page, setPage] = createSignal(1);
  const changeView = (id) => {
    if (!CAP_VIEW_IDS.includes(id)) return;
    setView(id);
    saveCapPref(`${CAP_VIEW_KEY}${kind}`, id);
  };
  // 搜索 / 筛选 / 视图切换后回到第一页；翻页只改 page。
  createEffect(() => { q(); filter(); view(); setPage(1); });
  return { q, setQ, filter, setFilter, view, changeView, page, setPage };
}
// 能力清单分页：按页码切片；筛选/删除导致页数变少时自动收回当前页，计数始终用完整 filtered()。
function createCapPager(filtered, ui, size) {
  const pageCount = createMemo(() => Math.max(1, Math.ceil(filtered().length / size)));
  const page = createMemo(() => Math.min(Math.max(1, ui.page()), pageCount()));
  const visible = createMemo(() => {
    const p = page();
    return filtered().slice((p - 1) * size, p * size);
  });
  createEffect(() => {
    const max = pageCount();
    if (ui.page() > max) ui.setPage(max);
  });
  return {
    visible,
    page,
    pageCount,
    go: (n) => ui.setPage(Math.min(Math.max(1, Number(n) || 1), pageCount())),
  };
}
function capMatch(term, fields) {
  if (!term) return true;
  return fields.some((f) => String(f ?? '').toLowerCase().includes(term));
}
// 路径 / URL 只在分隔符（/ \ : @ . , ; & ? =）之后插入 <wbr> 换行机会；配合移动端
// `word-break: normal` 使用，避免把 "skills" 拆成 "skil/ls"、"observer-ticket" 拆成 "observer-ticke/t"。
function breakablePath(value) {
  const s = String(value ?? '');
  if (!s) return s;
  const nodes = [];
  let start = 0;
  for (let i = 0; i < s.length; i++) {
    if (i < s.length - 1 && '/\\:@.,;&?='.includes(s[i])) {
      nodes.push(s.slice(start, i + 1));
      nodes.push(<wbr />);
      start = i + 1;
    }
  }
  if (start < s.length) nodes.push(s.slice(start));
  return nodes;
}

// MCP args come back as an array; tolerate legacy rows that still carry a JSON string.
function mcpArgsOf(value) {
  if (Array.isArray(value)) return value.map((v) => String(v)).filter((v) => v.length > 0);
  if (typeof value === 'string') {
    const text = value.trim();
    if (!text) return [];
    try {
      const parsed = JSON.parse(text);
      if (Array.isArray(parsed)) return parsed.map((v) => String(v));
    } catch { /* not JSON: fall back to one-arg-per-line */ }
    return text.split('\n').map((s) => s.trim()).filter(Boolean);
  }
  return [];
}

function mcpCommandLine(m) {
  const parts = [m?.command, ...mcpArgsOf(m?.args)].filter(Boolean).map(String);
  return parts.map((p, i) => (i > 0 && /[\s"']/.test(p) ? JSON.stringify(p) : p)).join(' ');
}

function mcpSourceLabel(source) {
  if (source === 'builtin') return '平台内置';
  if (source === 'runtime-import') return '运行时导入';
  return '平台创建';
}

const FALLBACK_EXECUTORS = [
  { id: 'dsh-acp', label: 'DSH ACP', hint: 'DeepSeek Harness（dsh --profile acp）· 平台 MCP + Skills 原生注入' },
  { id: 'opencode-acp', label: 'opencode ACP', hint: 'opencode acp（ACP）· 平台 MCP + Skills 索引注入 + 模型可选' },
  { id: 'pi-rpc', label: 'pi RPC', hint: 'pi --mode rpc · 内置 MCP + --skill 平台技能 + 模型可选' },
  { id: 'codex-cli', label: 'Codex CLI', hint: 'codex exec --json · 平台 MCP + Skills 原生发现 + 模型可选' },
];

function rowsFromObj(obj) {
  if (!obj || typeof obj !== 'object') return [];
  const entries = Object.entries(obj);
  return entries.length ? entries.map(([key, value]) => ({ key, value: value == null ? '' : String(value) })) : [];
}

function rowsToObj(rows) {
  const out = {};
  for (const r of rows || []) {
    const k = String(r.key || '').trim();
    if (!k) continue;
    out[k] = r.value == null ? '' : String(r.value);
  }
  return out;
}

function safeError(e, fallback) {
  return e?.message || fallback || '操作失败';
}

// ---------------------------------------------------------------------------
// Key/value editor rows (headers, env)
// ---------------------------------------------------------------------------
function KvRows(props) {
  const update = (idx, field, val) => props.setRows((prev) => prev.map((r, i) => (i === idx ? { ...r, [field]: val } : r)));
  const add = () => props.setRows((prev) => [...prev, { key: '', value: '' }]);
  const remove = (idx) => props.setRows((prev) => prev.filter((_, i) => i !== idx));
  return (
    <div class="kv-rows">
      <Index each={props.rows}>
        {(row, i) => (
          <div class="kv-row">
            <input class="kv-key" type="text" autocomplete="off" spellcheck={false}
              placeholder={props.keyPlaceholder || '名称'} value={row().key}
              onInput={(e) => update(i, 'key', e.currentTarget.value)} />
            <input class="kv-val" type="text" autocomplete="off" spellcheck={false}
              placeholder={props.valuePlaceholder || '值'} value={row().value}
              onInput={(e) => update(i, 'value', e.currentTarget.value)} />
            <button type="button" class="cap-icon-btn kv-remove" title="删除这一行" aria-label="删除这一行" onClick={() => remove(i)}>
              <Icon name="X" size={14} />
            </button>
          </div>
        )}
      </Index>
      <button type="button" class="kv-add" onClick={add}><Icon name="Plus" size={13} /> 添加一行</button>
    </div>
  );
}

// ---------------------------------------------------------------------------
// MCP modal
// ---------------------------------------------------------------------------
function McpModal(props) {
  const init = props.state?.server || null;
  const isEdit = Boolean(init);
  const [name, setName] = createSignal(init?.name || '');
  const [description, setDescription] = createSignal(init?.description || '');
  const [transport, setTransport] = createSignal(init?.transport === 'stdio' ? 'stdio' : 'http');
  const [url, setUrl] = createSignal(init?.url || '');
  const [command, setCommand] = createSignal(init?.command || '');
  const [argsText, setArgsText] = createSignal(mcpArgsOf(init?.args).join('\n'));
  const [headers, setHeaders] = createSignal(rowsFromObj(init?.headers));
  const [env, setEnv] = createSignal(rowsFromObj(init?.env));
  const [enabled, setEnabled] = createSignal(init ? Boolean(init.enabled) : true);
  const [busy, setBusy] = createSignal(false);
  const [err, setErr] = createSignal(null);
  const [testBusy, setTestBusy] = createSignal(false);
  const [testResult, setTestResult] = createSignal(null);
  const [testError, setTestError] = createSignal(null);

  const hasMasked = () => [...headers(), ...env()].some((r) => String(r.value || '').includes('••'));

  function validateForm() {
    const nm = name().trim();
    if (!nm) { setErr('请填写 MCP 名称'); return false; }
    if (transport() === 'http' && !/^https?:\/\//i.test(url().trim())) { setErr('HTTP MCP 需要合法的 http(s) URL'); return false; }
    if (transport() === 'stdio' && !command().trim()) { setErr('stdio MCP 需要 command'); return false; }
    return true;
  }

  function formPayload() {
    const payload = { name: name().trim(), description: description().trim(), transport: transport(), enabled: enabled() };
    if (transport() === 'http') {
      payload.url = url().trim();
      payload.headers = rowsToObj(headers());
      payload.args = [];
      payload.env = {};
    } else {
      payload.command = command().trim();
      payload.args = argsText().split('\n').map((s) => s.trim()).filter(Boolean);
      payload.env = rowsToObj(env());
      payload.headers = {};
    }
    return payload;
  }

  async function submit() {
    if (!validateForm()) return;
    setBusy(true); setErr(null);
    try {
      const payload = formPayload();
      const r = isEdit
        ? await putJson(`/api/mcp/${encodeURIComponent(init.id)}`, payload)
        : await postJson('/api/mcp', payload);
      props.onSaved(r.server || { name: nm }, !isEdit);
    } catch (e) {
      setErr(safeError(e, '保存失败'));
      setBusy(false);
    }
  }

  async function testConnection() {
    if (testBusy() || busy()) return;
    setTestError(null); setTestResult(null);
    if (!validateForm()) return;
    setErr(null); setTestBusy(true);
    try {
      const payload = formPayload();
      if (isEdit) payload.id = init.id;
      const r = await postJson('/api/mcp/test', payload);
      setTestResult(r.result || r);
    } catch (e) {
      setTestError(safeError(e, '测试失败'));
    } finally { setTestBusy(false); }
  }

  return (
    <Modal
      title={isEdit ? `编辑 MCP 服务器` : '新增 MCP 服务器'}
      subtitle="启用的 MCP 会挂载到本工作空间各执行器的 Agent 会话；保存后从下一次运行开始生效。"
      onClose={props.onClose}
      width={680}
    >
      <div class="field-row two">
        <div class="field">
          <label>名称 <span class="optional">工具命名前缀，建议英文 / 数字 / 下划线</span></label>
          <input type="text" autofocus placeholder="例如：docs" value={name()} onInput={(e) => setName(e.currentTarget.value)} />
        </div>
        <div class="field">
          <label>传输方式</label>
          <SelectMenu value={transport()} onChange={setTransport} options={[{ value: 'http', label: 'HTTP（Streamable HTTP）' }, { value: 'stdio', label: 'stdio（本地进程）' }]} ariaLabel="传输方式" />
        </div>
      </div>
      <div class="field">
        <label>描述 <span class="optional">可选，展示在能力清单中</span></label>
        <input type="text" placeholder="这个 MCP 提供什么能力？" value={description()} onInput={(e) => setDescription(e.currentTarget.value)} />
      </div>

      <Switch>
        <Match when={transport() === 'http'}>
          <div class="field">
            <label>URL</label>
            <input type="url" class="mono" placeholder="https://… 或 http://127.0.0.1:…" value={url()} onInput={(e) => setUrl(e.currentTarget.value)} />
          </div>
          <div class="field">
            <label>请求 Headers <span class="optional">可选；按名称 / 值逐行配置</span></label>
            <KvRows rows={headers()} setRows={setHeaders} keyPlaceholder="Header 名，如 Authorization" valuePlaceholder="值（保留 •••••• 不会清除密钥）" />
            <span class="field-hint">已保存的密钥会以 <span class="mono">••••••</span> 回显；保持原样保存不会覆盖或清除，修改值请直接输入新值。</span>
          </div>
        </Match>
        <Match when={transport() === 'stdio'}>
          <div class="field">
            <label>命令（command）</label>
            <input type="text" class="mono" placeholder="例如：npx / uvx / node" value={command()} onInput={(e) => setCommand(e.currentTarget.value)} />
          </div>
          <div class="field">
            <label>参数（args） <span class="optional">每行一个参数，避免空格拆分歧义</span></label>
            <textarea rows={3} class="mono" placeholder={'例如：\n-y\n@modelcontextprotocol/server-filesystem\n/tmp'} value={argsText()} onInput={(e) => setArgsText(e.currentTarget.value)} />
          </div>
          <div class="field">
            <label>环境变量（env） <span class="optional">可选；按名称 / 值逐行配置</span></label>
            <KvRows rows={env()} setRows={setEnv} keyPlaceholder="变量名，如 API_KEY" valuePlaceholder="值（保留 •••••• 不会清除密钥）" />
            <span class="field-hint">已保存的密钥会以 <span class="mono">••••••</span> 回显；保持原样保存不会覆盖或清除。</span>
          </div>
        </Match>
      </Switch>

      <label class="checkline">
        <input type="checkbox" checked={enabled()} onChange={(e) => setEnabled(e.currentTarget.checked)} />
        <span><b>启用此 MCP 服务器</b><em>关闭后保留配置，但不会挂载到新会话</em></span>
      </label>

      <Show when={err()}><div class="form-warn"><Icon name="AlertTriangle" size={14} /> {err()}</div></Show>
      <Show when={testBusy() || testResult() || testError()}>
        <div class="mcp-test-inline">
          <McpTestReport result={testResult()} loading={testBusy()} error={testError()} onRetry={testConnection} />
        </div>
      </Show>

      <div class="modal-actions">
        <span class="modal-note"><Icon name="Plug" size={13} /> {hasMasked() ? '含已保存密钥 · 保持 •••••• 不变即可保留' : '配置只对当前工作空间生效'}</span>
        <div class="modal-actions-right">
          <button class="btn btn-ghost" type="button" onClick={testConnection} disabled={testBusy() || busy()}>
            <Show when={testBusy()} fallback={<Icon name="Activity" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show>
            测试连接
          </button>
          <button class="btn btn-ghost" type="button" onClick={props.onClose} disabled={busy()}>取消</button>
          <button class="btn btn-primary" type="button" onClick={submit} disabled={busy()}>
            <Show when={busy()} fallback={<Icon name="Save" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show>
            {isEdit ? '保存修改' : '创建 MCP'}
          </button>
        </div>
      </div>
    </Modal>
  );
}

// ---------------------------------------------------------------------------
// MCP connectivity test (same handshake order as DSH ACP: discover → init → tools)
// ---------------------------------------------------------------------------
function mcpTestTone(result, error) {
  if (error) return 'fail';
  if (!result) return 'testing';
  if (result.verdict === 'pass') return 'ok';
  if (result.verdict === 'dsh_incompatible') return 'warn';
  if (result.ok && result.dshCompatible) return 'ok';
  return 'fail';
}

const MCP_TEST_TONE = {
  ok: { title: '测试通过', sub: 'DSH ACP 可以正常挂载', icon: 'CircleCheck' },
  warn: { title: 'DSH ACP 不兼容', sub: '标准 MCP 握手正常；但 DSH ACP 的 server/discover 探测失败 → session/new 会报 -32603', icon: 'TriangleAlert' },
  fail: { title: '连接失败', sub: '无法完成 MCP 握手', icon: 'TriangleAlert' },
  testing: { title: '正在测试…', sub: 'server/discover → initialize → tools/list', icon: 'LoaderCircle' },
};

function McpTestReport(props) {
  const r = () => props.result || null;
  const tone = () => mcpTestTone(r(), props.error);
  const meta = () => MCP_TEST_TONE[tone()] || MCP_TEST_TONE.testing;
  const checkIcon = (status) => (status === 'ok' ? 'Check' : status === 'skip' ? 'MinusCircle' : 'X');
  return (
    <div class={`mcp-test-report is-${tone()}`} role="status" aria-live="polite">
      <Show when={props.loading}>
        <div class="mcp-test-head">
          <Icon name="LoaderCircle" size={16} class="spin" />
          <b>正在测试 MCP 握手…</b>
          <span class="mcp-test-sub">server/discover → initialize → tools/list</span>
        </div>
        <p class="mcp-test-sub">只读探测；不发业务调用，也不修改配置。</p>
      </Show>
      <Show when={!props.loading}>
        <div class="mcp-test-head">
          <Icon name={props.error ? 'TriangleAlert' : meta().icon} size={16} />
          <b>{props.error ? '测试请求失败' : meta().title}</b>
          <span class="mcp-test-sub">{props.error ? '' : meta().sub}</span>
          <Show when={r()}>
            <span class="mcp-test-metrics mono">{r().latencyMs != null ? `${r().latencyMs} ms` : ''}{r().toolCount != null ? ` · ${r().toolCount} 个工具` : ''}</span>
          </Show>
        </div>
        <Show when={props.error}><p class="mcp-test-error"><Icon name="AlertTriangle" size={12} /> {props.error}</p></Show>
        <Show when={r()}>
          <Show when={r().error && tone() !== 'warn'}><p class="mcp-test-error"><Icon name="AlertTriangle" size={12} /> {r().error}</p></Show>
          <Show when={r().hint}><p class="mcp-test-hint"><Icon name="Info" size={12} /> {r().hint}</p></Show>
          <ul class="mcp-test-checks">
            <For each={r().checks || []}>
              {(c) => (
                <li class={`is-${c.status}`}>
                  <Icon name={checkIcon(c.status)} size={12} />
                  <span class="mcp-test-check-label">{c.label}</span>
                  <span class="mcp-test-check-detail">{c.detail}</span>
                </li>
              )}
            </For>
          </ul>
          <Show when={(r().toolNames || []).length > 0}>
            <div class="mcp-test-tools">
              <span class="mcp-test-tools-label">工具示例</span>
              <For each={r().toolNames}>{(n) => <code>{n}</code>}</For>
              <Show when={r().toolsTruncated}><span class="mcp-test-more">… 共 {r().toolCount} 个</span></Show>
            </div>
          </Show>
          <div class="mcp-test-foot">
            <span class="mono">协议 {r().protocolVersion || '—'}{r().serverInfo?.name ? ` · ${r().serverInfo.name}${r().serverInfo.version ? ' ' + r().serverInfo.version : ''}` : ''}</span>
            <button type="button" class="btn btn-ghost btn-sm" onClick={() => props.onRetry?.()} disabled={props.loading}>重新测试</button>
          </div>
        </Show>
        <Show when={props.error}>
          <div class="mcp-test-foot"><span /><button type="button" class="btn btn-ghost btn-sm" onClick={() => props.onRetry?.()}>重新测试</button></div>
        </Show>
      </Show>
    </div>
  );
}

function McpTestModal(props) {
  const [loading, setLoading] = createSignal(true);
  const [result, setResult] = createSignal(null);
  const [error, setError] = createSignal(null);
  const server = () => props.server || {};
  async function run() {
    setLoading(true); setError(null); setResult(null);
    try {
      const r = await postJson(`/api/mcp/${encodeURIComponent(server().id)}/test`);
      setResult(r.result || r);
    } catch (e) { setError(safeError(e, '测试失败')); }
    finally { setLoading(false); }
  }
  onMount(run);
  const endpoint = () => (server().transport === 'stdio'
    ? (mcpCommandLine(server()) || '—')
    : (server().url || '—'));
  return (
    <Modal
      title={`测试 MCP「${server().name || ''}」`}
      subtitle="按 DSH ACP 的实际握手顺序做只读探测：server/discover → initialize → tools/list；不发业务调用，不改配置。"
      onClose={props.onClose}
      width={700}
    >
      <div class="mcp-test-target">
        <span class="cap-badge is-transport">{server().transport === 'stdio' ? 'stdio' : 'HTTP'}</span>
        <span class="mono mcp-test-endpoint">{endpoint()}</span>
        <Show when={!server().enabled}><span class="cap-badge is-off">未启用（仍可测试）</span></Show>
      </div>
      <McpTestReport result={result()} loading={loading()} error={error()} onRetry={run} />
      <div class="modal-actions">
        <span class="modal-note"><Icon name="ShieldCheck" size={13} /> 测试只发出握手与 tools/list 请求</span>
        <div class="modal-actions-right">
          <button class="btn btn-primary" type="button" onClick={props.onClose}>关闭</button>
        </div>
      </div>
    </Modal>
  );
}

// ---------------------------------------------------------------------------
// Skill modal
// ---------------------------------------------------------------------------
function SkillModal(props) {
  const init = props.state?.skill || null;
  const isEdit = Boolean(init);
  const isRuntime = isEdit && init?.source === 'runtime';
  const initFiles = Array.isArray(init?.files) ? init.files.map((f) => ({ path: f.path || '', content: f.content || '' })) : [];
  const [name, setName] = createSignal(init?.name || '');
  const [description, setDescription] = createSignal(init?.description || '');
  const [content, setContent] = createSignal(init?.content || '');
  const [files, setFiles] = createSignal(initFiles);
  const [busy, setBusy] = createSignal(false);
  const [err, setErr] = createSignal(null);
  const addFile = () => setFiles([...files(), { path: '', content: '' }]);
  const removeFile = (i) => setFiles(files().filter((_, idx) => idx !== i));
  const setFile = (i, key, value) => setFiles(files().map((f, idx) => idx === i ? { ...f, [key]: value } : f));
  const totalChars = () => content().length + files().reduce((n, f) => n + String(f.content || '').length, 0);

  async function submit() {
    const nm = name().trim();
    if (!nm) { setErr('请填写 Skill 名称'); return; }
    if (!content().trim()) { setErr('请填写 SKILL.md 内容'); return; }
    const cleanFiles = files().map((f) => ({ path: String(f.path || '').trim(), content: String(f.content || '') }));
    const badPath = cleanFiles.findIndex((f) => !f.path);
    if (badPath >= 0) { setErr(`请为第 ${badPath + 1} 个附加文件填写路径，例如 scripts/check.sh 或 docs/guide.md`); return; }
    if (new Set(cleanFiles.map((f) => f.path.toLowerCase())).size !== cleanFiles.length) { setErr('附加文件路径不能重复'); return; }
    if (cleanFiles.some((f) => f.path.toLowerCase() === 'skill.md')) { setErr('SKILL.md 请写入上面的主内容区域，不要作为附加文件'); return; }
    setBusy(true); setErr(null);
    try {
      const payload = { name: nm, description: description().trim(), content: content(), files: cleanFiles };
      const r = isEdit
        ? await putJson(`/api/skills/${encodeURIComponent(init.id)}`, payload)
        : await postJson('/api/skills', payload);
      props.onSaved(r.skill || { name: nm }, !isEdit);
    } catch (e) {
      setErr(safeError(e, '保存失败'));
      setBusy(false);
    }
  }

  return (
    <Modal
      title={isEdit ? `编辑 Skill · ${init?.name || ''}` : '新建 Skill'}
      subtitle="一个 Skill 是一个目录：SKILL.md 是入口说明，旁边可以放脚本、文档、模板等任意附加文件。"
      onClose={props.onClose}
      width={840}
    >
      <div class="field-row two">
        <div class="field">
          <label>名称 <span class="optional">仅支持字母、数字、-、_；保存时自动转小写</span></label>
          <input type="text" autofocus class="mono" placeholder="例如：weekly-report" value={name()} onInput={(e) => setName(e.currentTarget.value)} />
        </div>
        <div class="field">
          <label>描述 <span class="optional">展示在能力清单与 skill 索引中</span></label>
          <input type="text" placeholder="一句话说明何时使用这个 Skill" value={description()} onInput={(e) => setDescription(e.currentTarget.value)} />
        </div>
      </div>
      <Show when={isRuntime}>
        <div class="form-note"><Icon name="Info" size={13} /> 该 Skill 来自运行时自动发现（{init?.runtime_path || '~/.agents/skills'}）。这里编辑的是它的 SKILL.md 正文；额外文件请在本机 Skill 目录维护，同步运行时 Skills 会用本机文件内容覆盖这里的修改。</div>
      </Show>

      <div class="skill-files-editor">
        <div class="skill-editor-head">
          <div><b>Skill 目录文件</b><em>子 Agent 会先读 SKILL.md，再按其中指引读取下方脚本 / 文档。路径相对 Skill 根目录。</em></div>
          <span class="skill-editor-meta">{files().length + 1} 个文件 · {fmtInt(totalChars())} 字符</span>
        </div>
        <div class="skill-file-block is-main">
          <div class="skill-file-head">
            <span class="skill-file-ico"><Icon name="FileText" size={14} /></span>
            <b class="skill-file-name mono">SKILL.md</b>
            <span class="skill-file-role">入口说明 · 必需</span>
          </div>
          <textarea rows={12} class="mono skill-content-input" spellcheck={false}
            placeholder={'# 使用说明\n\n当用户需要……时使用本 Skill。\n\n## 步骤\n1. ……\n2. ……\n\n## 附带脚本\n- scripts/check.sh — 校验脚本\n- docs/guide.md — 详细说明'}
            value={content()} onInput={(e) => setContent(e.currentTarget.value)} />
        </div>

        <Show when={!isRuntime}>
          <Index each={files()}>
            {(f, i) => (
              <div class="skill-file-block">
                <div class="skill-file-head">
                  <span class="skill-file-ico is-extra"><Icon name="FileCode2" size={14} /></span>
                  <input type="text" class="mono skill-file-path" aria-label="附加文件路径" placeholder="相对路径，例如 scripts/check.sh 或 docs/guide.md"
                    value={f().path} onInput={(e) => setFile(i, 'path', e.currentTarget.value)} />
                  <button type="button" class="cap-icon-btn is-danger skill-file-remove" title="移除这个附加文件" aria-label={`移除第 ${i + 1} 个附加文件`} onClick={() => removeFile(i)}><Icon name="X" size={14} /></button>
                </div>
                <textarea rows={5} class="mono skill-content-input" spellcheck={false} placeholder="文件内容…例如脚本代码、检查清单、模板…"
                  value={f().content} onInput={(e) => setFile(i, 'content', e.currentTarget.value)} />
              </div>
            )}
          </Index>
          <button type="button" class="btn btn-ghost btn-sm skill-add-file" onClick={addFile}><Icon name="Plus" size={14} /> 添加附加文件 <span>脚本 / 文档 / 模板</span></button>
        </Show>
        <span class="field-hint">写入 <span class="mono">.agents/skills/&lt;name&gt;/</span> 与 DSH agents-home；SKILL.md 里可以直接引用 <span class="mono">scripts/…</span>、<span class="mono">docs/…</span>。新内容从下一次运行开始生效；单个附加文件 ≤ 512KB、最多 60 个。</span>
      </div>
      <Show when={err()}><div class="form-warn"><Icon name="AlertTriangle" size={14} /> {err()}</div></Show>
      <div class="modal-actions">
        <span class="modal-note"><Icon name="BookOpen" size={13} /> {files().length + 1} 个文件 · 共 {fmtInt(totalChars())} 字符</span>
        <div class="modal-actions-right">
          <button class="btn btn-ghost" type="button" onClick={props.onClose} disabled={busy()}>取消</button>
          <button class="btn btn-primary" type="button" onClick={submit} disabled={busy()}>
            <Show when={busy()} fallback={<Icon name="Save" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show>
            {isEdit ? '保存 Skill' : '创建 Skill'}
          </button>
        </div>
      </div>
    </Modal>
  );
}

// ---------------------------------------------------------------------------
// Repository modal
// ---------------------------------------------------------------------------
function RepoModal(props) {
  const init = props.state?.repo || null;
  const isEdit = Boolean(init);
  const [name, setName] = createSignal(init?.name || '');
  const [url, setUrl] = createSignal(init?.url || '');
  const [localPath, setLocalPath] = createSignal(init?.local_path || '');
  const [defaultBranch, setDefaultBranch] = createSignal(init?.default_branch || '');
  const [description, setDescription] = createSignal(init?.description || '');
  const [isDefault, setIsDefault] = createSignal(Boolean(init?.is_default));
  const [busy, setBusy] = createSignal(false);
  const [err, setErr] = createSignal(null);

  async function submit() {
    const nm = name().trim();
    if (!nm) { setErr('请填写代码库名称'); return; }
    if (!url().trim() && !localPath().trim()) { setErr('请填写 Git 地址或本机路径（至少一项）'); return; }
    setBusy(true); setErr(null);
    try {
      const payload = {
        name: nm,
        url: url().trim(),
        localPath: localPath().trim(),
        defaultBranch: defaultBranch().trim(),
        description: description().trim(),
        isDefault: isDefault(),
      };
      const r = isEdit
        ? await putJson(`/api/repos/${encodeURIComponent(init.id)}`, payload)
        : await postJson('/api/repos', payload);
      props.onSaved(r.repo || { name: nm }, !isEdit);
    } catch (e) {
      setErr(safeError(e, '保存失败'));
      setBusy(false);
    }
  }

  return (
    <Modal
      title={isEdit ? '编辑代码库' : '新增代码库'}
      subtitle="代码库会在 Builder 运行前 clone 或复用为工作区的 repos/<name>。"
      onClose={props.onClose}
      width={640}
    >
      <div class="field-row two">
        <div class="field">
          <label>名称 <span class="optional">用于工作区目录名与提示词</span></label>
          <input type="text" autofocus placeholder="例如：puck-web" value={name()} onInput={(e) => setName(e.currentTarget.value)} />
        </div>
        <div class="field">
          <label>默认分支 <span class="optional">可选，例如 main / master</span></label>
          <input type="text" class="mono" placeholder="main" value={defaultBranch()} onInput={(e) => setDefaultBranch(e.currentTarget.value)} />
        </div>
      </div>
      <div class="field">
        <label>Git 地址 <span class="optional">可选；与「本机路径」至少填一项</span></label>
        <input type="text" class="mono" placeholder="git@git.example.com:team/repo.git 或 https://…" value={url()} onInput={(e) => setUrl(e.currentTarget.value)} />
      </div>
      <div class="field">
        <label>本机路径 <span class="optional">可选；必须真实存在，~ 会展开为家目录</span></label>
        <input type="text" class="mono" placeholder="/Users/you/code/repo 或 ~/code/repo" value={localPath()} onInput={(e) => setLocalPath(e.currentTarget.value)} />
        <span class="field-hint">本机路径直接复用；Git 地址会在任务工作区中 clone。</span>
      </div>
      <div class="field">
        <label>描述 <span class="optional">可选，会随代码库清单注入提示词</span></label>
        <textarea rows={2} placeholder="这个代码库是什么、任务在什么情况下需要它…" value={description()} onInput={(e) => setDescription(e.currentTarget.value)} />
      </div>
      <label class="checkline">
        <input type="checkbox" checked={isDefault()} onChange={(e) => setIsDefault(e.currentTarget.checked)} />
        <span><b>设为默认代码库</b><em>新建任务时会自动预选；不勾选时，仍可在新建任务弹窗中手动选择</em></span>
      </label>
      <Show when={err()}><div class="form-warn"><Icon name="AlertTriangle" size={14} /> {err()}</div></Show>
      <div class="modal-actions">
        <span class="modal-note"><Icon name="FolderGit2" size={13} /> clone 到任务工作区 repos/&lt;name&gt;</span>
        <div class="modal-actions-right">
          <button class="btn btn-ghost" type="button" onClick={props.onClose} disabled={busy()}>取消</button>
          <button class="btn btn-primary" type="button" onClick={submit} disabled={busy()}>
            <Show when={busy()} fallback={<Icon name="Save" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show>
            {isEdit ? '保存修改' : '添加代码库'}
          </button>
        </div>
      </div>
    </Modal>
  );
}

// 页码窗口：页数少时全列，多时保留首尾 + 当前页邻域，中间用省略号。
function capPageItems(current, total) {
  if (total <= 7) return Array.from({ length: total }, (_, i) => i + 1);
  const nums = [...new Set([1, total, current - 1, current, current + 1])]
    .filter((n) => n >= 1 && n <= total).sort((a, b) => a - b);
  const out = [];
  nums.forEach((n, i) => {
    if (i > 0 && n - nums[i - 1] > 1) out.push('gap');
    out.push(n);
  });
  return out;
}

// 能力清单（MCP / Skills / 代码库）共用的页码分页页脚；仅一页时不渲染，避免「9 个还折叠」。
// 计数用完整过滤结果；data-page / data-pages / data-total 供测试与无障碍播报。
function CapPager(props) {
  const jump = (n) => {
    props.onPage?.(n);
    if (typeof document !== 'undefined') {
      requestAnimationFrame(() => {
        const top = document.querySelector('.capabilities-view .cap-filter-bar') || document.querySelector('.capabilities-view');
        top?.scrollIntoView({ behavior: 'smooth', block: 'start' });
      });
    }
  };
  return (
    <Show when={props.pageCount > 1}>
      <nav class="artlib-pager cap-pager" data-testid="cap-pager" data-page={props.page} data-pages={props.pageCount} data-total={props.total} aria-label={`${props.unit}分页`}>
        <span class="artlib-pager-meta" role="status" aria-live="polite">
          共 <b>{props.total}</b> {props.unit} · 第 <b>{props.page}</b> / <b>{props.pageCount}</b> 页
        </span>
        <div class="cap-pager-nav">
          <button type="button" class="cap-page-btn is-nav" disabled={props.page <= 1} onClick={() => jump(props.page - 1)} aria-label="上一页">
            <Icon name="ChevronLeft" size={14} /><span>上一页</span>
          </button>
          <For each={capPageItems(props.page, props.pageCount)}>
            {(it) => it === 'gap'
              ? <span class="cap-page-gap" aria-hidden="true">…</span>
              : (
                <button type="button" class={`cap-page-btn is-num ${it === props.page ? 'is-active' : ''}`}
                  aria-current={it === props.page ? 'page' : undefined} aria-label={`第 ${it} 页`}
                  onClick={() => { if (it !== props.page) jump(it); }}>{it}</button>
              )}
          </For>
          <button type="button" class="cap-page-btn is-nav" disabled={props.page >= props.pageCount} onClick={() => jump(props.page + 1)} aria-label="下一页">
            <span>下一页</span><Icon name="ChevronRight" size={14} />
          </button>
        </div>
      </nav>
    </Show>
  );
}

// ---------------------------------------------------------------------------
// Capabilities view
// ---------------------------------------------------------------------------
export function CapabilitiesView(props) {
  const section = () => (SECTION_META[props.section] ? props.section : 'tools');
  const sec = () => SECTION_META[section()];
  const allowedTabs = () => CAP_TABS.filter((t) => sec().tabs.includes(t.key));
  const validTab = allowedTabs().some((t) => t.key === props.initialTab) ? props.initialTab : allowedTabs()[0].key;
  const [tab, setTab] = createSignal(validTab);
  // keep the active tab in the URL so refresh / sharing keeps context
  createEffect(() => {
    if (props.embedded) return; // 嵌入「智能体」页时由外层统一管理 URL（/agents?tab=…）
    const key = tab();
    if (typeof window === 'undefined') return;
    const base = sec().base;
    const hash = allowedTabs().length > 1 ? `#${base}?tab=${key}` : `#${base}`;
    if (window.location.hash !== hash) window.history.replaceState(null, '', hash);
  });
  // URL 里的 ?tab= 发生变化（如页内哈希跳转）时同步当前 tab；点击 tab 只 replaceState，不改变 props。
  createEffect(() => {
    const want = props.initialTab;
    if (!want || !allowedTabs().some((t) => t.key === want)) return;
    untrack(() => { if (want !== tab()) setTab(want); });
  });
  // 配置页包含可编辑表单：只在进入页面或切换工作空间时加载，不跟随全局 SSE tick 自动刷新，避免表单被反复重绘/覆盖。
  const api = useApi('/api/capabilities', () => props.groupEpoch ?? 0);
  const data = () => api.data();
  const d = () => data() || { mcp: [], skills: [], repos: [], roles: [], executors: [], runtime: {}, group: null };
  const [busy, setBusy] = createSignal(null);
  const [mcpModal, setMcpModal] = createSignal(null);
  const [mcpTestId, setMcpTestId] = createSignal(null);
  const [skillModal, setSkillModal] = createSignal(null);
  const [repoModal, setRepoModal] = createSignal(null);
  const [confirm, setConfirm] = createSignal(null);
  // 三个能力清单各自的搜索 / 筛选 / 展现形式（与产物库一致，切换 tab 后保留）
  const mcpUi = createCapListState('mcp');
  const skillsUi = createCapListState('skills');
  const reposUi = createCapListState('repos');

  // role editor local state (kept separate from polling so typing is never overwritten)
  const [roleForms, setRoleForms] = createSignal({});
  const [roleDirty, setRoleDirty] = createSignal({});
  const [roleBusy, setRoleBusy] = createSignal(null);
  const [roleMdPreview, setRoleMdPreview] = createSignal({});
  // 角色卡折叠（手风琴）：未显式点过时只展开主 Agent，其余角色收起成紧凑头；用户点过的选择记在 roleOpen。
  // 表单草稿（roleForms）与脏标记（roleDirty）都在这里之外，折叠/展开不会丢未保存修改。
  const [roleOpen, setRoleOpen] = createSignal({});
  const roleIsOpen = (role) => {
    const chosen = roleOpen();
    if (Object.prototype.hasOwnProperty.call(chosen, role)) return Boolean(chosen[role]);
    const list = d().roles || [];
    const main = list.find((r) => r.role === 'main');
    return main ? role === main.role : Boolean(list[0] && list[0].role === role);
  };
  const toggleRoleOpen = (role) => {
    const next = !roleIsOpen(role);
    setRoleOpen((p) => ({ ...p, [role]: next }));
  };
  const allRolesOpen = () => {
    const list = d().roles || [];
    return list.length > 0 && list.every((r) => roleIsOpen(r.role));
  };
  const toggleAllRoles = () => {
    const list = d().roles || [];
    const next = !allRolesOpen();
    setRoleOpen(Object.fromEntries(list.map((r) => [r.role, next])));
  };
  // Model catalogs per executor (fetched from the Runtime service via /api/models — real selectable options, not free text).
  const [modelLists, setModelLists] = createSignal({});
  const [modelLoading, setModelLoading] = createSignal({});
  async function loadModels(executor, force = false) {
    if (!executor) return;
    if (!force && (modelLists()[executor] || modelLoading()[executor])) return;
    setModelLoading((p) => ({ ...p, [executor]: true }));
    try {
      const r = await getJson(`/api/models?executor=${encodeURIComponent(executor)}`);
      setModelLists((p) => ({ ...p, [executor]: r }));
    } catch (e) {
      setModelLists((p) => ({ ...p, [executor]: { executor, models: [], error: safeError(e, '模型列表加载失败') } }));
    } finally {
      setModelLoading((p) => ({ ...p, [executor]: false }));
    }
  }
  createEffect(() => {
    for (const r of Object.values(roleForms())) { if (r?.executor) loadModels(r.executor); }
  });

  createEffect(() => {
    const roles = data()?.roles || [];
    if (!roles.length) return;
    const dirtyMap = roleDirty();
    setRoleForms((prev) => {
      const next = { ...prev };
      for (const r of roles) {
        const cur = prev[r.role];
        if (!cur || (!dirtyMap[r.role] && cur.baseUpdatedAt !== r.updated_at)) {
          next[r.role] = {
            instructions: r.instructions || '',
            executor: r.executor || 'dsh-acp',
            model: r.model || '',
            reasoning: r.reasoning || '',
            baseUpdatedAt: r.updated_at,
            defaultInstructions: r.defaultInstructions || '',
          };
        }
      }
      return next;
    });
  });

  const roleForm = (role) => roleForms()[role] || {
    instructions: '', executor: 'dsh-acp', model: '', reasoning: '', defaultInstructions: '', baseUpdatedAt: null,
  };

  const executors = () => (d().executors && d().executors.length ? d().executors : FALLBACK_EXECUTORS);

  // ---- list filtering (MCP / Skills / 代码库) --------------------------------
  const mcpAll = () => d().mcp || [];
  const mcpTestTarget = () => mcpAll().find((m) => m.id === mcpTestId()) || null;
  const mcpEnabledCount = () => mcpAll().filter((m) => m.enabled).length;
  const mcpFiltered = createMemo(() => {
    const term = mcpUi.q().trim().toLowerCase();
    const f = mcpUi.filter();
    return mcpAll().filter((m) => {
      if (f === 'on' && !m.enabled) return false;
      if (f === 'off' && m.enabled) return false;
      return capMatch(term, [
        m.name, m.description, m.url, m.command, ...mcpArgsOf(m.args),
        ...(m.headerNames || []), ...(m.envNames || []), m.transport, m.source, mcpSourceLabel(m.source),
      ]);
    });
  });

  const skillsAll = () => d().skills || [];
  const skillsEnabledCount = () => skillsAll().filter((s) => s.enabled).length;
  const skillsRuntimeCount = () => skillsAll().filter((s) => s.source === 'runtime').length;
  const skillsCustomCount = () => skillsAll().filter((s) => s.source !== 'runtime').length;
  const skillsFiltered = createMemo(() => {
    const term = skillsUi.q().trim().toLowerCase();
    const f = skillsUi.filter();
    return skillsAll().filter((s) => {
      if (f === 'on' && !s.enabled) return false;
      if (f === 'off' && s.enabled) return false;
      if (f === 'runtime' && s.source !== 'runtime') return false;
      if (f === 'custom' && s.source === 'runtime') return false;
      return capMatch(term, [
        s.name, s.description, s.runtime_path,
        s.source === 'runtime' ? '运行时自动发现' : '平台创建',
      ]);
    });
  });

  const reposAll = () => d().repos || [];
  const reposDefaultCount = () => reposAll().filter((r) => r.is_default).length;
  const reposFiltered = createMemo(() => {
    const term = reposUi.q().trim().toLowerCase();
    const f = reposUi.filter();
    return reposAll().filter((r) => {
      if (f === 'default' && !r.is_default) return false;
      if (f === 'ondemand' && r.is_default) return false;
      return capMatch(term, [r.name, r.description, r.url, r.local_path, r.default_branch]);
    });
  });

  // 三个能力清单的分页器：只切片渲染，不改 filtered / 统计 / 空态判断。
  const mcpPager = createCapPager(mcpFiltered, mcpUi, CAP_PAGE_SIZE.mcp);
  const skillsPager = createCapPager(skillsFiltered, skillsUi, CAP_PAGE_SIZE.skills);
  const reposPager = createCapPager(reposFiltered, reposUi, CAP_PAGE_SIZE.repos);

  const isFiltered = (ui) => ui.filter() !== 'all' || !!ui.q().trim();
  const clearList = (ui) => { ui.setQ(''); ui.setFilter('all'); };

  // ---- mutations -----------------------------------------------------------
  async function toggleMcp(m) {
    if (busy()) return;
    setBusy(`mcp:${m.id}`);
    try {
      await putJson(`/api/mcp/${encodeURIComponent(m.id)}`, { enabled: !m.enabled });
      props.toast(`${m.enabled ? '已停用' : '已启用'} MCP「${m.name}」`);
      api.refetch();
    } catch (e) { props.toast(safeError(e, '操作失败'), 'error'); }
    finally { setBusy(null); }
  }

  async function toggleSkill(s) {
    if (busy()) return;
    setBusy(`skill:${s.id}`);
    try {
      await putJson(`/api/skills/${encodeURIComponent(s.id)}`, { enabled: !s.enabled });
      props.toast(`${s.enabled ? '已停用' : '已启用'} Skill「${s.name}」`);
      api.refetch();
    } catch (e) { props.toast(safeError(e, '操作失败'), 'error'); }
    finally { setBusy(null); }
  }

  async function importRuntimeMcp() {
    if (busy()) return;
    setBusy('mcp:import');
    try {
      const r = await postJson('/api/mcp/import-runtime');
      const res = r.result || {};
      props.toast(`已从本机 MCP 配置导入：新增 ${res.imported ?? 0} 个，跳过 ${res.skipped ?? 0} 个已存在`);
      api.refetch();
    } catch (e) { props.toast(safeError(e, '导入失败'), 'error'); }
    finally { setBusy(null); }
  }

  async function syncRuntimeSkills() {
    if (busy()) return;
    setBusy('skills:sync');
    try {
      const r = await postJson('/api/skills/sync-runtime');
      const res = r.result || {};
      props.toast(`已同步运行时 Skills：新增 ${res.imported ?? 0} 个，更新 ${res.updated ?? 0} 个`);
      api.refetch();
    } catch (e) { props.toast(safeError(e, '同步失败'), 'error'); }
    finally { setBusy(null); }
  }

  async function editSkill(s) {
    if (busy()) return;
    setBusy(`skill:load:${s.id}`);
    try {
      const r = await getJson(`/api/skills/${encodeURIComponent(s.id)}`);
      setSkillModal({ mode: 'edit', skill: r.skill });
    } catch (e) { props.toast(safeError(e, '读取 Skill 失败'), 'error'); }
    finally { setBusy(null); }
  }

  async function confirmDelete() {
    const c = confirm();
    if (!c || busy()) return;
    setBusy('delete');
    try {
      const base = c.kind === 'skill' ? '/api/skills' : c.kind === 'repo' ? '/api/repos' : '/api/mcp';
      await deleteJson(`${base}/${encodeURIComponent(c.id)}`);
      props.toast(`已删除「${c.name}」`);
      setConfirm(null);
      api.refetch();
    } catch (e) { props.toast(safeError(e, '删除失败'), 'error'); }
    finally { setBusy(null); }
  }

  async function saveRole(role) {
    const f = roleForm(role);
    if (!f.instructions.trim()) { props.toast(role === 'main' ? '主 Agent 指令不能为空' : '角色指令不能为空', 'error'); return; }
    if (roleBusy()) return;
    setRoleBusy(role);
    try {
      const r = await putJson(`/api/roles/${encodeURIComponent(role)}`, {
        instructions: f.instructions, executor: f.executor, model: String(f.model || '').trim(), reasoning: String(f.reasoning || '').trim(),
      });
      const u = r.role || {};
      setRoleForms((prev) => ({
        ...prev,
        [role]: {
          ...prev[role],
          instructions: u.instructions ?? f.instructions,
          executor: u.executor ?? f.executor,
          model: u.model || '',
          reasoning: u.reasoning || '',
          baseUpdatedAt: u.updated_at ?? prev[role]?.baseUpdatedAt ?? Date.now(),
        },
      }));
      setRoleDirty((prev) => ({ ...prev, [role]: false }));
      props.toast(role === 'main' ? '主 Agent 配置已保存，下一条入站消息生效' : `${ROLE_META[role]?.label || role} 指令已保存，下次运行生效`);
      api.refetch();
    } catch (e) { props.toast(safeError(e, '保存失败'), 'error'); }
    finally { setRoleBusy(null); }
  }

  async function resetRole(role) {
    if (roleBusy()) return;
    setRoleBusy(role);
    try {
      const r = await postJson(`/api/roles/${encodeURIComponent(role)}/reset`);
      const u = r.role || {};
      setRoleForms((prev) => ({
        ...prev,
        [role]: {
          ...prev[role],
          instructions: u.instructions || '',
          executor: u.executor || 'dsh-acp',
          model: u.model || '',
          reasoning: u.reasoning || '',
          baseUpdatedAt: u.updated_at ?? Date.now(),
        },
      }));
      setRoleDirty((prev) => ({ ...prev, [role]: false }));
      props.toast(role === 'main' ? '主 Agent 配置已恢复默认' : `${ROLE_META[role]?.label || role} 指令已恢复默认`);
      api.refetch();
    } catch (e) { props.toast(safeError(e, '恢复默认失败'), 'error'); }
    finally { setRoleBusy(null); }
  }

  function updateRole(role, field, value) {
    setRoleForms((prev) => ({ ...prev, [role]: { ...(prev[role] || {}), [field]: value } }));
    setRoleDirty((prev) => ({ ...prev, [role]: true }));
  }

  // ---- Markdown support for sub-agent instructions -------------------------
  // Instructions are saved as ordinary text (injected into the System Prompt);
  // the editor adds Markdown preview plus .md import / export.
  const rolePreviewOn = (role) => Boolean(roleMdPreview()[role]);
  async function importRoleMd(role, ev) {
    const input = ev.currentTarget;
    const file = input.files && input.files[0];
    input.value = '';
    if (!file) return;
    if (!/\.(md|markdown)$/i.test(file.name || '')) { props.toast('请选择 .md / .markdown 文件', 'error'); return; }
    if (file.size > 512 * 1024) { props.toast('Markdown 指令文件过大（上限 512KB）', 'error'); return; }
    try {
      const text = await file.text();
      if (!text.trim()) { props.toast('文件内容为空，未导入', 'error'); return; }
      updateRole(role, 'instructions', text);
      setRoleMdPreview((prev) => ({ ...prev, [role]: false }));
      props.toast(`已导入 ${file.name}（${fmtInt(text.length)} 字符），点击保存后生效`);
    } catch (e) { props.toast('读取 Markdown 文件失败', 'error'); }
  }
  function exportRoleMd(role, text) {
    const label = ROLE_META[role]?.label || role;
    const blob = new Blob([text || ''], { type: 'text/markdown;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url; a.download = `${role}-instructions.md`;
    document.body.appendChild(a); a.click(); a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    props.toast(`已导出 ${label} 指令 Markdown（${role}-instructions.md）`);
  }

  // ---- section renderers ---------------------------------------------------
  const renderMcp = () => {
    const list = mcpAll();
    const enabled = mcpEnabledCount();
    const off = list.length - enabled;
    const hasFilter = () => isFiltered(mcpUi);
    const clear = () => clearList(mcpUi);
    const endpointOf = (m) => (m.transport === 'stdio' ? (mcpCommandLine(m) || '—') : (m.url || '—'));
    return (
      <div class="cap-section">
        <div class="cap-toolbar">
          <div class="cap-intro">
            <span class="cap-intro-ico is-mcp"><Icon name="Plug" size={17} /></span>
            <div class="cap-intro-body">
              <h2>MCP 服务器 <span class="cap-intro-count">已启用 {enabled} / {list.length}</span></h2>
              <p>启用的服务器会挂载到本工作空间 ACP 会话；Playwright 与 draw.io 为平台内置、开箱即用，可随时停用。点「测试」检查连通性。</p>
            </div>
          </div>
          <div class="cap-actions">
            <button class="btn btn-ghost btn-sm" type="button" onClick={importRuntimeMcp} disabled={busy() === 'mcp:import'}>
              <Show when={busy() === 'mcp:import'} fallback={<Icon name="RefreshCw" size={14} />}><Icon name="LoaderCircle" size={14} class="spin" /></Show>
              从本机 MCP 配置导入
            </button>
            <button class="btn btn-primary btn-sm" type="button" onClick={() => setMcpModal({ mode: 'create' })}>
              <Icon name="Plus" size={14} /> 新增 MCP
            </button>
          </div>
        </div>

        <Show when={list.length > 0} fallback={
          <EmptyState icon={<Icon name="Plug" size={20} />} title="还没有 MCP 服务器"
            action={<div class="empty-actions"><button class="btn btn-primary btn-sm" onClick={importRuntimeMcp}><Icon name="RefreshCw" size={14} /> 从本机 MCP 配置导入</button></div>}>
            导入本机 MCP 配置，或手动新增一个 MCP 服务器。
          </EmptyState>
        }>
          <section class="card artlib-bar cap-filter-bar" aria-label="MCP 筛选与展现方式">
            <div class="artlib-bar-row">
              <div class="artlib-search">
                <Icon name="Search" size={15} />
                <input type="search" placeholder="搜名称 / 描述 / URL / 命令…" aria-label="搜索 MCP"
                  value={mcpUi.q()} onInput={(e) => mcpUi.setQ(e.currentTarget.value)} />
                <Show when={mcpUi.q()}>
                  <button type="button" class="artlib-search-x" aria-label="清空搜索" onClick={() => mcpUi.setQ('')}><Icon name="X" size={13} /></button>
                </Show>
              </div>
              <div class="artlib-field">
                <span>状态</span>
                <SelectMenu value={mcpUi.filter()} onChange={mcpUi.setFilter} options={[{ value: 'all', label: `全部 · ${list.length}` }, { value: 'on', label: `已启用 · ${enabled}` }, { value: 'off', label: `未启用 · ${off}` }]} ariaLabel="按启用状态筛选 MCP" />
              </div>
              <div class="artlib-viewswitch" role="group" aria-label="展现形式">
                <For each={CAP_VIEWS}>
                  {(v) => (
                    <button type="button" class={mcpUi.view() === v.id ? 'is-on' : ''} aria-pressed={mcpUi.view() === v.id}
                      aria-label={v.label} title={v.hint} onClick={() => mcpUi.changeView(v.id)}>
                      <Icon name={v.icon} size={15} /><span>{v.label}</span>
                    </button>
                  )}
                </For>
              </div>
            </div>
            <div class="artlib-bar-meta">
              <span>
                <Show when={hasFilter()} fallback={<><b>{mcpFiltered().length}</b> 个 MCP 服务器</>}>
                  <b>{mcpFiltered().length}</b> / {list.length} 个 MCP 服务器（已筛选）
                </Show>
              </span>
              <Show when={hasFilter()}>
                <button type="button" class="artlib-clear" onClick={clear}><Icon name="X" size={12} /> 清空筛选</button>
              </Show>
            </div>
          </section>

          <Show when={mcpFiltered().length > 0} fallback={
            <div class="card cap-empty">
              <EmptyState icon={<Icon name="Search" size={20} />} title="没有匹配的 MCP 服务器"
                action={<button type="button" class="btn btn-ghost btn-sm" onClick={clear}>清空筛选</button>}>
                换个关键词或筛选条件，或清空筛选后再看。
              </EmptyState>
            </div>
          }>
            <Show when={mcpUi.view() === 'list'} fallback={
              <div class="cap-list">
                <For each={mcpPager.visible()}>
                  {(m) => (
                    <div class={`cap-card ${m.enabled ? '' : 'is-off'}`}>
                      <div class="cap-card-head">
                        <span class="cap-card-ico is-mcp"><Icon name="Plug" size={16} /></span>
                        <div class="cap-card-title">
                          <div class="cap-name-row">
                            <b class="cap-name">{m.name}</b>
                            <span class={`cap-badge is-${m.enabled ? 'on' : 'off'}`}><span class="cap-badge-dot" />{m.enabled ? '已启用' : '未启用'}</span>
                            <span class="cap-badge is-transport">{m.transport === 'stdio' ? 'stdio' : 'HTTP'}</span>
                            <Show when={m.source === 'builtin'}><span class="cap-badge is-builtin" title="平台内置能力，由平台统一维护"><Icon name="Sparkles" size={10} /> 平台内置</span></Show>
                            <Show when={m.source === 'runtime-import'}><span class="cap-badge is-source">运行时导入</span></Show>
                            <Show when={m.headerCount > 0}><span class="cap-badge is-soft"><Icon name="LockKeyhole" size={10} /> {m.headerCount} 个 Header</span></Show>
                            <Show when={m.envCount > 0}><span class="cap-badge is-soft"><Icon name="LockKeyhole" size={10} /> {m.envCount} 个 ENV</span></Show>
                          </div>
                          <Show when={m.description}><p class="cap-desc" title={m.description}>{m.description}</p></Show>
                        </div>
                        <div class="cap-card-controls">
                          <button type="button" role="switch" aria-checked={Boolean(m.enabled)} aria-label={`${m.enabled ? '停用' : '启用'} ${m.name}`}
                            class={`switch ${m.enabled ? 'is-on' : ''}`} title={m.enabled ? '点击停用' : '点击启用'}
                            disabled={busy() === `mcp:${m.id}`} onClick={() => toggleMcp(m)}><span /></button>
                          <button type="button" class="cap-icon-btn" title="测试 MCP 握手" aria-label={`测试 ${m.name}`} onClick={() => setMcpTestId(m.id)}>
                            <Icon name="Activity" size={14} />
                          </button>
                          <Show when={m.source !== 'builtin'}>
                            <button type="button" class="cap-icon-btn" title="编辑 MCP" aria-label={`编辑 ${m.name}`} onClick={() => setMcpModal({ mode: 'edit', server: m })}>
                              <Icon name="Pencil" size={14} />
                            </button>
                            <button type="button" class="cap-icon-btn is-danger" title="删除 MCP" aria-label={`删除 ${m.name}`} onClick={() => setConfirm({ kind: 'mcp', id: m.id, name: m.name })}>
                              <Icon name="Trash2" size={14} />
                            </button>
                          </Show>
                        </div>
                      </div>
                      <div class="cap-facts">
                        <span class="cap-fact">
                          <span class="cap-fact-label">{m.transport === 'stdio' ? '命令' : 'Endpoint'}</span>
                          <span class="mono cap-fact-val">{breakablePath(endpointOf(m))}</span>
                        </span>
                        <Show when={m.transport === 'http' && (m.headerNames || []).length > 0}>
                          <span class="cap-fact"><span class="cap-fact-label">Headers</span><span class="cap-fact-val">{m.headerNames.join(' · ')}（值已脱敏）</span></span>
                        </Show>
                        <Show when={m.transport === 'stdio' && (m.envNames || []).length > 0}>
                          <span class="cap-fact"><span class="cap-fact-label">ENV</span><span class="cap-fact-val">{m.envNames.join(' · ')}（值已脱敏）</span></span>
                        </Show>
                      </div>
                    </div>
                  )}
                </For>
              </div>
            }>
              <div class="card cap-rows is-mcp" role="list" aria-label="MCP 列表">
                <For each={mcpPager.visible()}>
                  {(m) => (
                    <div class={`cap-row ${m.enabled ? '' : 'is-off'}`} role="listitem">
                      <span class="cap-row-ico is-mcp"><Icon name="Plug" size={15} /></span>
                      <div class="cap-row-main">
                        <b class="cap-name">{m.name}</b>
                        <span class="cap-row-tags">
                          <span class={`cap-badge is-${m.enabled ? 'on' : 'off'}`}><span class="cap-badge-dot" />{m.enabled ? '已启用' : '未启用'}</span>
                          <span class="cap-badge is-transport">{m.transport === 'stdio' ? 'stdio' : 'HTTP'}</span>
                          <Show when={m.source === 'builtin'}><span class="cap-badge is-builtin" title="平台内置能力，由平台统一维护"><Icon name="Sparkles" size={10} /> 平台内置</span></Show>
                          <Show when={m.source === 'runtime-import'}><span class="cap-badge is-source">运行时导入</span></Show>
                          <Show when={m.headerCount > 0}><span class="cap-badge is-soft"><Icon name="LockKeyhole" size={10} /> {m.headerCount} 个 Header</span></Show>
                          <Show when={m.envCount > 0}><span class="cap-badge is-soft"><Icon name="LockKeyhole" size={10} /> {m.envCount} 个 ENV</span></Show>
                        </span>
                      </div>
                      <span class="cap-row-meta mono" title={[m.description, endpointOf(m)].filter(Boolean).join(' · ')}>
                        <Show when={m.transport === 'stdio'} fallback={endpointOf(m)}>
                          <For each={[m.command, ...mcpArgsOf(m.args)].filter(Boolean)}>
                            {(part, i) => <>{i() > 0 ? ' ' : ''}<span class="cap-meta-part">{part}</span></>}
                          </For>
                        </Show>
                      </span>
                      <div class="cap-row-controls">
                        <button type="button" role="switch" aria-checked={Boolean(m.enabled)} aria-label={`${m.enabled ? '停用' : '启用'} ${m.name}`}
                          class={`switch ${m.enabled ? 'is-on' : ''}`} title={m.enabled ? '点击停用' : '点击启用'}
                          disabled={busy() === `mcp:${m.id}`} onClick={() => toggleMcp(m)}><span /></button>
                        <button type="button" class="cap-icon-btn" title="测试 MCP 握手" aria-label={`测试 ${m.name}`} onClick={() => setMcpTestId(m.id)}>
                          <Icon name="Activity" size={14} />
                        </button>
                        <Show when={m.source !== 'builtin'}>
                          <button type="button" class="cap-icon-btn" title="编辑 MCP" aria-label={`编辑 ${m.name}`} onClick={() => setMcpModal({ mode: 'edit', server: m })}>
                            <Icon name="Pencil" size={14} />
                          </button>
                          <button type="button" class="cap-icon-btn is-danger" title="删除 MCP" aria-label={`删除 ${m.name}`} onClick={() => setConfirm({ kind: 'mcp', id: m.id, name: m.name })}>
                            <Icon name="Trash2" size={14} />
                          </button>
                        </Show>
                      </div>
                    </div>
                  )}
                </For>
              </div>
            </Show>
            <CapPager total={mcpFiltered().length} page={mcpPager.page()} pageCount={mcpPager.pageCount()} unit="个 MCP 服务器" onPage={mcpPager.go} />
          </Show>
        </Show>
      </div>
    );
  };

  const renderSkills = () => {
    const list = skillsAll();
    const enabled = skillsEnabledCount();
    const runtime = skillsRuntimeCount();
    const custom = skillsCustomCount();
    const off = list.length - enabled;
    const hasFilter = () => isFiltered(skillsUi);
    const clear = () => clearList(skillsUi);
    const metaOf = (s) => s.description || s.runtime_path || '—';
    return (
      <div class="cap-section">
        <div class="cap-toolbar">
          <div class="cap-intro">
            <span class="cap-intro-ico is-skill"><Icon name="BookOpen" size={17} /></span>
            <div class="cap-intro-body">
              <h2>Skills <span class="cap-intro-count">已启用 {enabled} / {list.length}</span> <span class="cap-intro-count">运行时 {runtime} · 平台创建 {custom}</span></h2>
              <p>启用的 Skill 会写入任务工作区，由子 Agent 按需加载。</p>
            </div>
          </div>
          <div class="cap-actions">
            <button class="btn btn-ghost btn-sm" type="button" onClick={syncRuntimeSkills} disabled={busy() === 'skills:sync'}>
              <Show when={busy() === 'skills:sync'} fallback={<Icon name="RefreshCw" size={14} />}><Icon name="LoaderCircle" size={14} class="spin" /></Show>
              同步运行时 Skills
            </button>
            <button class="btn btn-primary btn-sm" type="button" onClick={() => setSkillModal({ mode: 'create' })}>
              <Icon name="Plus" size={14} /> 新建 Skill
            </button>
          </div>
        </div>

        <Show when={list.length > 0} fallback={
          <EmptyState icon={<Icon name="BookOpen" size={20} />} title="还没有 Skill"
            action={<div class="empty-actions"><button class="btn btn-primary btn-sm" onClick={syncRuntimeSkills}><Icon name="RefreshCw" size={14} /> 同步运行时 Skills</button></div>}>
            从本机同步已有 Skill，或新建一个平台 Skill。
          </EmptyState>
        }>
          <section class="card artlib-bar cap-filter-bar" aria-label="Skills 筛选与展现方式">
            <div class="artlib-bar-row">
              <div class="artlib-search">
                <Icon name="Search" size={15} />
                <input type="search" placeholder="搜名称 / 描述 / 路径…" aria-label="搜索 Skills"
                  value={skillsUi.q()} onInput={(e) => skillsUi.setQ(e.currentTarget.value)} />
                <Show when={skillsUi.q()}>
                  <button type="button" class="artlib-search-x" aria-label="清空搜索" onClick={() => skillsUi.setQ('')}><Icon name="X" size={13} /></button>
                </Show>
              </div>
              <div class="artlib-field">
                <span>状态</span>
                <SelectMenu value={skillsUi.filter()} onChange={skillsUi.setFilter} options={[{ value: 'all', label: `全部 · ${list.length}` }, { value: 'on', label: `已启用 · ${enabled}` }, { value: 'off', label: `未启用 · ${off}` }, { value: 'runtime', label: `运行时 · ${runtime}` }, { value: 'custom', label: `平台创建 · ${custom}` }]} ariaLabel="筛选 Skills" />
              </div>
              <div class="artlib-viewswitch" role="group" aria-label="展现形式">
                <For each={CAP_VIEWS}>
                  {(v) => (
                    <button type="button" class={skillsUi.view() === v.id ? 'is-on' : ''} aria-pressed={skillsUi.view() === v.id}
                      aria-label={v.label} title={v.hint} onClick={() => skillsUi.changeView(v.id)}>
                      <Icon name={v.icon} size={15} /><span>{v.label}</span>
                    </button>
                  )}
                </For>
              </div>
            </div>
            <div class="artlib-bar-meta">
              <span>
                <Show when={hasFilter()} fallback={<><b>{skillsFiltered().length}</b> 个 Skill</>}>
                  <b>{skillsFiltered().length}</b> / {list.length} 个 Skill（已筛选）
                </Show>
              </span>
              <Show when={hasFilter()}>
                <button type="button" class="artlib-clear" onClick={clear}><Icon name="X" size={12} /> 清空筛选</button>
              </Show>
            </div>
          </section>

          <Show when={skillsFiltered().length > 0} fallback={
            <div class="card cap-empty">
              <EmptyState icon={<Icon name="Search" size={20} />} title="没有匹配的 Skill"
                action={<button type="button" class="btn btn-ghost btn-sm" onClick={clear}>清空筛选</button>}>
                换个关键词或筛选条件，或清空筛选后再看。
              </EmptyState>
            </div>
          }>
            <Show when={skillsUi.view() === 'list'} fallback={
              <div class="cap-list">
                <For each={skillsPager.visible()}>
                  {(s) => (
                    <div class={`cap-card is-skill ${s.enabled ? '' : 'is-off'}`}>
                      <div class="cap-card-head">
                        <span class="cap-card-ico is-skill"><Icon name="BookOpen" size={16} /></span>
                        <div class="cap-card-title">
                          <div class="cap-name-row">
                            <b class="cap-name mono">{s.name}</b>
                            <span class={`cap-badge ${s.source === 'runtime' ? 'is-runtime' : 'is-custom'}`}>
                              <Icon name={s.source === 'runtime' ? 'RefreshCw' : 'Sparkles'} size={10} />
                              {s.source === 'runtime' ? '运行时自动发现' : '平台创建'}
                            </span>
                            <span class={`cap-badge is-${s.enabled ? 'on' : 'off'}`}><span class="cap-badge-dot" />{s.enabled ? '已启用' : '未启用'}</span>
                            <span class="cap-badge is-soft">SKILL.md · {fmtInt(s.contentLength || 0)} 字符</span>
                            <Show when={(s.fileCount || 0) > 0}><span class="cap-badge is-soft"><Icon name="FolderGit2" size={10} /> {s.fileCount} 个附加文件</span></Show>
                          </div>
                          <p class="cap-desc is-clamp" title={s.description || '（暂无描述）'}>{s.description || '（暂无描述）'}</p>
                          <Show when={s.source === 'runtime' && s.runtime_path}>
                            <div class="cap-subpath mono" title={s.runtime_path}><Icon name="FolderOpen" size={11} /> {breakablePath(s.runtime_path)}</div>
                          </Show>
                        </div>
                        <div class="cap-card-controls">
                          <button type="button" role="switch" aria-checked={Boolean(s.enabled)} aria-label={`${s.enabled ? '停用' : '启用'} ${s.name}`}
                            class={`switch ${s.enabled ? 'is-on' : ''}`} title={s.enabled ? '点击停用' : '点击启用'}
                            disabled={busy() === `skill:${s.id}`} onClick={() => toggleSkill(s)}><span /></button>
                          <button type="button" class="cap-icon-btn" title="编辑内容" aria-label={`编辑 ${s.name}`} disabled={busy() === `skill:load:${s.id}`} onClick={() => editSkill(s)}>
                            <Show when={busy() === `skill:load:${s.id}`} fallback={<Icon name="Pencil" size={14} />}><Icon name="LoaderCircle" size={14} class="spin" /></Show>
                          </button>
                          <button type="button" class="cap-icon-btn is-danger" title="删除 Skill" aria-label={`删除 ${s.name}`} onClick={() => setConfirm({ kind: 'skill', id: s.id, name: s.name })}>
                            <Icon name="Trash2" size={14} />
                          </button>
                        </div>
                      </div>
                    </div>
                  )}
                </For>
              </div>
            }>
              <div class="card cap-rows is-skill" role="list" aria-label="Skills 列表">
                <For each={skillsPager.visible()}>
                  {(s) => (
                    <div class={`cap-row ${s.enabled ? '' : 'is-off'}`} role="listitem">
                      <span class="cap-row-ico is-skill"><Icon name="BookOpen" size={15} /></span>
                      <div class="cap-row-main">
                        <b class="cap-name mono">{s.name}</b>
                        <span class="cap-row-tags">
                          <span class={`cap-badge ${s.source === 'runtime' ? 'is-runtime' : 'is-custom'}`}>
                            <Icon name={s.source === 'runtime' ? 'RefreshCw' : 'Sparkles'} size={10} />
                            {s.source === 'runtime' ? '运行时自动发现' : '平台创建'}
                          </span>
                          <span class={`cap-badge is-${s.enabled ? 'on' : 'off'}`}><span class="cap-badge-dot" />{s.enabled ? '已启用' : '未启用'}</span>
                          <span class="cap-badge is-soft">SKILL.md · {fmtInt(s.contentLength || 0)} 字符</span>
                          <Show when={(s.fileCount || 0) > 0}><span class="cap-badge is-soft"><Icon name="FolderGit2" size={10} /> {s.fileCount} 个附加文件</span></Show>
                        </span>
                      </div>
                      <span class="cap-row-meta" title={[s.description, s.runtime_path].filter(Boolean).join(' · ') || s.name}>{metaOf(s)}</span>
                      <div class="cap-row-controls">
                        <button type="button" role="switch" aria-checked={Boolean(s.enabled)} aria-label={`${s.enabled ? '停用' : '启用'} ${s.name}`}
                          class={`switch ${s.enabled ? 'is-on' : ''}`} title={s.enabled ? '点击停用' : '点击启用'}
                          disabled={busy() === `skill:${s.id}`} onClick={() => toggleSkill(s)}><span /></button>
                        <button type="button" class="cap-icon-btn" title="编辑内容" aria-label={`编辑 ${s.name}`} disabled={busy() === `skill:load:${s.id}`} onClick={() => editSkill(s)}>
                          <Show when={busy() === `skill:load:${s.id}`} fallback={<Icon name="Pencil" size={14} />}><Icon name="LoaderCircle" size={14} class="spin" /></Show>
                        </button>
                        <button type="button" class="cap-icon-btn is-danger" title="删除 Skill" aria-label={`删除 ${s.name}`} onClick={() => setConfirm({ kind: 'skill', id: s.id, name: s.name })}>
                          <Icon name="Trash2" size={14} />
                        </button>
                      </div>
                    </div>
                  )}
                </For>
              </div>
            </Show>
            <CapPager total={skillsFiltered().length} page={skillsPager.page()} pageCount={skillsPager.pageCount()} unit="个 Skill" onPage={skillsPager.go} />
          </Show>
        </Show>
      </div>
    );
  };

  const renderRepos = () => {
    const list = reposAll();
    const defaultCount = reposDefaultCount();
    const onDemand = list.length - defaultCount;
    const hasFilter = () => isFiltered(reposUi);
    const clear = () => clearList(reposUi);
    const endpointOf = (r) => r.url || r.local_path || '—';
    return (
      <div class="cap-section">
        <div class="cap-toolbar">
          <div class="cap-intro">
            <span class="cap-intro-ico is-repo"><Icon name="FolderGit2" size={17} /></span>
            <div class="cap-intro-body">
              <h2>仓库列表 <span class="cap-intro-count">{list.length} 个 · 默认 {defaultCount} 个</span></h2>
              <p>默认代码库自动预选，其余在新建任务时按需选择。</p>
            </div>
          </div>
          <div class="cap-actions">
            <button class="btn btn-primary btn-sm" type="button" onClick={() => setRepoModal({ mode: 'create' })}>
              <Icon name="Plus" size={14} /> 新增代码库
            </button>
          </div>
        </div>

        <Show when={list.length > 0} fallback={
          <EmptyState icon={<Icon name="FolderGit2" size={20} />} title="还没有配置代码库"
            action={<div class="empty-actions"><button class="btn btn-primary btn-sm" onClick={() => setRepoModal({ mode: 'create' })}><Icon name="Plus" size={14} /> 新增代码库</button></div>}>
            添加 Git 地址或本机路径后，新建任务时即可选择关联代码库。
          </EmptyState>
        }>
          <section class="card artlib-bar cap-filter-bar" aria-label="代码库筛选与展现方式">
            <div class="artlib-bar-row">
              <div class="artlib-search">
                <Icon name="Search" size={15} />
                <input type="search" placeholder="搜名称 / 描述 / Git 地址 / 路径…" aria-label="搜索代码库"
                  value={reposUi.q()} onInput={(e) => reposUi.setQ(e.currentTarget.value)} />
                <Show when={reposUi.q()}>
                  <button type="button" class="artlib-search-x" aria-label="清空搜索" onClick={() => reposUi.setQ('')}><Icon name="X" size={13} /></button>
                </Show>
              </div>
              <div class="artlib-field">
                <span>类型</span>
                <SelectMenu value={reposUi.filter()} onChange={reposUi.setFilter} options={[{ value: 'all', label: `全部 · ${list.length}` }, { value: 'default', label: `默认 · ${defaultCount}` }, { value: 'ondemand', label: `按需 · ${onDemand}` }]} ariaLabel="筛选代码库" />
              </div>
              <div class="artlib-viewswitch" role="group" aria-label="展现形式">
                <For each={CAP_VIEWS}>
                  {(v) => (
                    <button type="button" class={reposUi.view() === v.id ? 'is-on' : ''} aria-pressed={reposUi.view() === v.id}
                      aria-label={v.label} title={v.hint} onClick={() => reposUi.changeView(v.id)}>
                      <Icon name={v.icon} size={15} /><span>{v.label}</span>
                    </button>
                  )}
                </For>
              </div>
            </div>
            <div class="artlib-bar-meta">
              <span>
                <Show when={hasFilter()} fallback={<><b>{reposFiltered().length}</b> 个代码库</>}>
                  <b>{reposFiltered().length}</b> / {list.length} 个代码库（已筛选）
                </Show>
              </span>
              <Show when={hasFilter()}>
                <button type="button" class="artlib-clear" onClick={clear}><Icon name="X" size={12} /> 清空筛选</button>
              </Show>
            </div>
          </section>

          <Show when={reposFiltered().length > 0} fallback={
            <div class="card cap-empty">
              <EmptyState icon={<Icon name="Search" size={20} />} title="没有匹配的代码库"
                action={<button type="button" class="btn btn-ghost btn-sm" onClick={clear}>清空筛选</button>}>
                换个关键词或筛选条件，或清空筛选后再看。
              </EmptyState>
            </div>
          }>
            <Show when={reposUi.view() === 'list'} fallback={
              <div class="cap-list">
                <For each={reposPager.visible()}>
                  {(r) => (
                    <div class="cap-card">
                      <div class="cap-card-head">
                        <span class="cap-card-ico is-repo"><Icon name="FolderGit2" size={16} /></span>
                        <div class="cap-card-title">
                          <div class="cap-name-row">
                            <b class="cap-name">{r.name}</b>
                            <Show when={r.is_default}><span class="cap-badge is-default"><Icon name="Check" size={10} strokeWidth={3} /> 默认</span></Show>
                            <Show when={r.default_branch}><span class="cap-badge is-branch"><Icon name="GitBranch" size={10} /> {r.default_branch}</span></Show>
                            <Show when={!r.is_default}><span class="cap-badge is-soft">按需选择</span></Show>
                          </div>
                          <Show when={r.description}><p class="cap-desc" title={r.description}>{r.description}</p></Show>
                        </div>
                        <div class="cap-card-controls">
                          <button type="button" class="cap-icon-btn" title="编辑代码库" aria-label={`编辑 ${r.name}`} onClick={() => setRepoModal({ mode: 'edit', repo: r })}>
                            <Icon name="Pencil" size={14} />
                          </button>
                          <button type="button" class="cap-icon-btn is-danger" title="删除代码库" aria-label={`删除 ${r.name}`} onClick={() => setConfirm({ kind: 'repo', id: r.id, name: r.name })}>
                            <Icon name="Trash2" size={14} />
                          </button>
                        </div>
                      </div>
                      <div class="cap-facts">
                        <Show when={r.url}><span class="cap-fact"><span class="cap-fact-label">Git</span><span class="mono cap-fact-val" title={r.url}>{breakablePath(r.url)}</span></span></Show>
                        <Show when={r.local_path}><span class="cap-fact"><span class="cap-fact-label">本机路径</span><span class="mono cap-fact-val" title={r.local_path}>{breakablePath(r.local_path)}</span></span></Show>
                      </div>
                    </div>
                  )}
                </For>
              </div>
            }>
              <div class="card cap-rows is-repo" role="list" aria-label="代码库列表">
                <For each={reposPager.visible()}>
                  {(r) => (
                    <div class="cap-row" role="listitem">
                      <span class="cap-row-ico is-repo"><Icon name="FolderGit2" size={15} /></span>
                      <div class="cap-row-main">
                        <b class="cap-name">{r.name}</b>
                        <span class="cap-row-tags">
                          <Show when={r.is_default}><span class="cap-badge is-default"><Icon name="Check" size={10} strokeWidth={3} /> 默认</span></Show>
                          <Show when={r.default_branch}><span class="cap-badge is-branch"><Icon name="GitBranch" size={10} /> {r.default_branch}</span></Show>
                          <Show when={!r.is_default}><span class="cap-badge is-soft">按需选择</span></Show>
                        </span>
                      </div>
                      <span class="cap-row-meta mono" title={[r.description, r.url, r.local_path].filter(Boolean).join(' · ') || r.name}>{endpointOf(r)}</span>
                      <div class="cap-row-controls">
                        <button type="button" class="cap-icon-btn" title="编辑代码库" aria-label={`编辑 ${r.name}`} onClick={() => setRepoModal({ mode: 'edit', repo: r })}>
                          <Icon name="Pencil" size={14} />
                        </button>
                        <button type="button" class="cap-icon-btn is-danger" title="删除代码库" aria-label={`删除 ${r.name}`} onClick={() => setConfirm({ kind: 'repo', id: r.id, name: r.name })}>
                          <Icon name="Trash2" size={14} />
                        </button>
                      </div>
                    </div>
                  )}
                </For>
              </div>
            </Show>
            <CapPager total={reposFiltered().length} page={reposPager.page()} pageCount={reposPager.pageCount()} unit="个代码库" onPage={reposPager.go} />
          </Show>
        </Show>
      </div>
    );
  };

  const renderRoles = () => {
    // 主 Agent 固定排第一位（即使后端返回顺序变化），其余角色保持既有顺序。
    const roles = () => {
      const list = d().roles || [];
      return [...list].sort((a, b) => (a.role === 'main' ? 0 : 1) - (b.role === 'main' ? 0 : 1));
    };
    const roleCountLabel = () => {
      const total = roles().length;
      const mains = roles().filter((r) => r.role === 'main').length;
      return mains ? `${total} 个角色 · ${mains} 主 Agent + ${total - mains} 子 Agent` : `${total} 个角色`;
    };
    return (
      <div class="cap-section">
        <div class="cap-toolbar">
          <div class="cap-intro">
            <span class="cap-intro-ico is-role"><Icon name="Bot" size={17} /></span>
            <div class="cap-intro-body">
              <h2>角色配置 <span class="cap-intro-count">{roleCountLabel()}</span></h2>
              <p>主 Agent 理解自然语言消息，判断补充现有任务还是新建任务；Builder / Reviewer / Tester 各自独立完成产出、审核与验收。每个角色独立选择执行器与模型，指令与配置按当前工作空间保存。</p>
            </div>
          </div>
          <div class="cap-actions role-actions">
            <button type="button" class="btn btn-ghost btn-sm role-toggle-all" aria-expanded={allRolesOpen()} onClick={toggleAllRoles}>
              <Icon name={allRolesOpen() ? 'ChevronUp' : 'ChevronDown'} size={14} />
              {allRolesOpen() ? '收起全部' : '展开全部'}
            </button>
          </div>
        </div>

        <div class="role-list">
          <Index each={roles()}>
            {(r) => {
              const role = () => r().role;
              const isMain = () => role() === 'main';
              const subIndex = () => roles().filter((x) => x.role !== 'main').findIndex((x) => x.role === role()) + 1;
              const meta = () => ROLE_META[role()] || { label: role(), desc: '', color: 'blue', initial: 'A' };
              const form = () => roleForm(role());
              const dirty = () => Boolean(roleDirty()[role()]);
              const open = () => roleIsOpen(role());
              const ex = () => executors().find((e) => e.id === form().executor) || FALLBACK_EXECUTORS[0];
              const ml = () => modelLists()[form().executor] || null;
              const mLoading = () => Boolean(modelLoading()[form().executor]);
              const modelChoices = () => ml()?.models || [];
              const modelKnown = () => !form().model || modelChoices().some((m) => m.value === form().model);
              const custom = () => form().instructions.trim() !== String(form().defaultInstructions || '').trim();
              return (
                <div class={`role-card role-card-${meta().color} ${isMain() ? 'is-main' : ''} ${open() ? '' : 'is-collapsed'}`}>
                  <div class="role-card-head">
                    <span class={`agent-logo agent-logo-${meta().color}`}>{meta().initial}</span>
                    <div class="role-card-title">
                      <div class="role-card-name"><b>{meta().label}</b><em>{meta().desc}</em><span class="role-role-idx">{isMain() ? '入站入口' : `角色 0${subIndex()}`}</span></div>
                      <div class="role-card-sub">{isMain() ? '理解自然语言消息，判断补充现有任务还是新建任务 · 每次入站消息调用' : '独立 Agent Session'}</div>
                    </div>
                    <div class="role-card-tags">
                      <Show when={isMain()}><span class="cap-badge is-main"><Icon name="GitBranch" size={10} /> 入站路由</span></Show>
                      <Show when={custom()} fallback={<span class="cap-badge is-soft">默认指令</span>}>
                        <span class="cap-badge is-custom"><Icon name="Pencil" size={10} /> 已自定义</span>
                      </Show>
                      <Show when={dirty()}><span class="cap-badge is-warn-dot"><span class="cap-badge-dot" /> 有未保存修改</span></Show>
                      <button type="button" class="role-collapse-btn" aria-expanded={open()} aria-controls={`role-body-${role()}`}
                        aria-label={`${open() ? '收起' : '展开'} ${meta().label} 角色配置`} title={open() ? '收起该角色配置' : '展开该角色配置'}
                        onClick={() => toggleRoleOpen(role())}>
                        <span>{open() ? '收起' : '展开'}</span>
                        <Icon name={open() ? 'ChevronUp' : 'ChevronDown'} size={13} />
                      </button>
                    </div>
                  </div>
                  <div class="role-card-body" id={`role-body-${role()}`} hidden={!open()}>
                  <div class="field-row three role-config-row">
                    <div class="field">
                      <label>执行器</label>
                      <SelectMenu value={form().executor} onChange={(v) => { updateRole(role(), 'executor', v); updateRole(role(), 'model', ''); updateRole(role(), 'reasoning', ''); loadModels(v, true); }} options={executors().map((e) => ({ value: e.id, label: e.label }))} ariaLabel="执行器" />
                      <span class="field-hint">{ex().hint}</span>
                    </div>
                    <div class="field">
                      <label>模型 <span class="optional">留空 = 执行器默认</span></label>
                      <div class="model-select-row">
                        <SelectMenu class="model-select" value={form().model || ''} onChange={(v) => { updateRole(role(), 'model', v); updateRole(role(), 'reasoning', ''); }} disabled={mLoading() && modelChoices().length === 0}
                          options={[{ value: '', label: `默认（${ml()?.defaultLabel || '执行器默认模型'}）` }, ...modelChoices().map((m) => ({ value: m.value, label: `${m.label}${m.isDefault ? ' · 当前默认' : ''}` })), ...(!modelKnown() ? [{ value: form().model, label: `当前已保存（不在列表）：${form().model}` }] : [])]} ariaLabel="模型" />
                        <button type="button" class="btn btn-ghost btn-sm model-refresh" title="重新向执行器查询可选模型" disabled={mLoading()} onClick={() => loadModels(form().executor, true)}>
                          <Show when={mLoading()} fallback={<Icon name="RefreshCw" size={13} />}><Icon name="LoaderCircle" size={13} class="spin" /></Show>
                        </button>
                      </div>
                      <Show when={ml()?.error} fallback={
                        <span class="field-hint model-hint">
                          {mLoading() && modelChoices().length === 0 ? '正在向执行器查询可用模型…' : `${ex().label} 可选 ${modelChoices().length} 个模型`}
                          {ml()?.source ? <em> · 来源 {ml().source}</em> : null}
                        </span>
                      }>
                        <span class="field-hint model-hint is-error"><Icon name="AlertTriangle" size={11} /> {ml().error}；可点击刷新按钮重试</span>
                      </Show>
                    </div>
                    <div class="field">
                      <label>思考强度 <span class="optional">留空 = 执行器默认</span></label>
                      <SelectMenu class="model-select reasoning-select" value={form().reasoning || ''} onChange={(v) => updateRole(role(), 'reasoning', v)} disabled={mLoading() && (ml()?.reasoning?.options || []).length === 0}
                        options={[{ value: '', label: `默认（${ml()?.reasoning?.defaultLabel || '执行器默认'}）` }, ...(ml()?.reasoning?.options || []).map((o) => ({ value: o.value, label: `${o.label}${o.isDefault ? ' · 当前默认' : ''}` })), ...(form().reasoning && !(ml()?.reasoning?.options || []).some((o) => o.value === form().reasoning) ? [{ value: form().reasoning, label: `当前已保存：${form().reasoning}` }] : [])]} ariaLabel="思考强度" />
                      <Show when={(ml()?.reasoning?.options || []).length === 0} fallback={
                        <span class="field-hint model-hint">{(ml()?.reasoning?.options || []).length} 档可选 · 来源 {ml()?.reasoning?.source || 'executor'}</span>
                      }>
                        <span class="field-hint model-hint">{mLoading() ? '正在查询…' : `该执行器未提供思考强度档位（${ex().label}）；保持默认`}</span>
                      </Show>
                    </div>
                  </div>
                  <div class="field">
                    <div class="role-md-header">
                      <label>{isMain() ? '主 Agent 指令' : '角色指令'} <span class="optional">System Prompt · Markdown · {fmtInt(form().instructions.length)} 字符</span></label>
                      <div class="role-md-tools">
                        <div class="role-md-switch" role="tablist" aria-label="角色指令编辑或预览">
                          <button type="button" role="tab" aria-selected={!rolePreviewOn(role())} class={`role-md-tab ${!rolePreviewOn(role()) ? 'is-on' : ''}`} onClick={() => setRoleMdPreview((p) => ({ ...p, [role()]: false }))}>编辑</button>
                          <button type="button" role="tab" aria-selected={rolePreviewOn(role())} class={`role-md-tab ${rolePreviewOn(role()) ? 'is-on' : ''}`} onClick={() => setRoleMdPreview((p) => ({ ...p, [role()]: true }))}><Icon name="Eye" size={12} /> 预览 MD</button>
                        </div>
                        <label class="btn btn-ghost btn-sm role-md-import" title="导入 .md / .markdown 文件为角色指令（导入后需点击保存）">
                          <Icon name="FileText" size={13} /> 导入 .md
                          <input type="file" accept=".md,.markdown,text/markdown,text/plain" aria-label={`导入 ${meta().label} 指令 Markdown`} onChange={(e) => importRoleMd(role(), e)} />
                        </label>
                        <button type="button" class="btn btn-ghost btn-sm" title="把当前编辑中的指令导出为 .md" onClick={() => exportRoleMd(role(), form().instructions)}><Icon name="Download" size={13} /> 导出 .md</button>
                      </div>
                    </div>
                    <Show when={rolePreviewOn(role())} fallback={
                      <textarea rows={10} class="role-textarea" spellcheck={false} value={form().instructions}
                        aria-label={`${meta().label} ${isMain() ? '指令' : '角色指令'} Markdown`}
                        onInput={(e) => updateRole(role(), 'instructions', e.currentTarget.value)} />
                    }>
                      <div class="role-md-preview" data-role-md-preview={role()} aria-label={`${meta().label} ${isMain() ? '指令' : '角色指令'} Markdown 预览`}>
                        <Show when={form().instructions.trim()} fallback={<span class="muted-note">（暂无指令内容）</span>}>
                          <Markdown>{form().instructions}</Markdown>
                        </Show>
                      </div>
                    </Show>
                    <span class="field-hint">{isMain() ? '支持 Markdown，可直接导入 .md、预览渲染或导出；保存后注入主 Agent 每次处理入站消息的 System Prompt。' : '支持 Markdown，可直接导入 .md、预览渲染或导出；保存后注入该角色后续运行的 System Prompt。'}</span>
                  </div>
                  <details class="role-default">
                    <summary>查看默认指令 <em>{fmtInt((form().defaultInstructions || '').length)} 字符 · 恢复默认回到此版本</em><Icon name="ChevronDown" size={13} /></summary>
                    <pre>{form().defaultInstructions || '（暂无默认指令）'}</pre>
                  </details>
                  <div class="role-card-foot">
                    <span class="role-warn"><Icon name="AlertTriangle" size={13} /> {isMain() ? '保存后对下一条入站消息生效；切换执行器后按新 CLI 调用主 Agent' : '下次运行生效；切换执行器会归档旧会话并新建'}</span>
                    <div class="role-card-actions">
                      <button type="button" class="btn btn-ghost btn-sm" onClick={() => resetRole(role())} disabled={Boolean(roleBusy())}>
                        <Show when={roleBusy() === role()} fallback={<Icon name="RotateCcw" size={13} />}><Icon name="LoaderCircle" size={13} class="spin" /></Show>
                        恢复默认
                      </button>
                      <button type="button" class="btn btn-primary btn-sm" onClick={() => saveRole(role())} disabled={Boolean(roleBusy()) || !form().instructions.trim()}>
                        <Show when={roleBusy() === role()} fallback={<Icon name="Save" size={13} />}><Icon name="LoaderCircle" size={13} class="spin" /></Show>
                        保存
                      </button>
                    </div>
                  </div>
                  </div>
                </div>
              );
            }}
          </Index>
        </div>

        <div class="cap-footnote">
          <Icon name="Info" size={13} />
          <span>恢复默认会重置执行器、模型与内置 System Prompt；修改只影响后续新启动的运行，主 Agent 对后续入站消息生效。</span>
        </div>
      </div>
    );
  };

  return (
    <div class={props.embedded ? 'capabilities-view' : 'view capabilities-view'}>
      <Show when={data()} fallback={api.loading() ? <Spinner /> : <ErrorBox message={api.error()} onRetry={api.refetch} />}>
        <Show when={!props.embedded}><PageHead title={sec().title} desc={sec().desc} /></Show>

        <Show when={allowedTabs().length > 1}>
          <div class="tabs cap-tabs" role="tablist" aria-label="工具与技能分类">
            <For each={allowedTabs()}>
              {(t) => {
                const count = () => {
                  if (t.key === 'mcp') return (d().mcp || []).length;
                  if (t.key === 'skills') return (d().skills || []).length;
                  if (t.key === 'repos') return (d().repos || []).length;
                  return (d().roles || []).length;
                };
                return (
                  <button type="button" role="tab" aria-selected={tab() === t.key} data-cap-tab={t.key}
                    class={`tab cap-tab ${tab() === t.key ? 'is-on' : ''}`} onClick={() => setTab(t.key)}>
                    <Icon name={t.icon} size={15} /> {t.label} <span class="tab-count">{count()}</span>
                  </button>
                );
              }}
            </For>
          </div>
        </Show>

        <Switch>
          <Match when={tab() === 'mcp'}>{renderMcp()}</Match>
          <Match when={tab() === 'skills'}>{renderSkills()}</Match>
          <Match when={tab() === 'repos'}>{renderRepos()}</Match>
          <Match when={tab() === 'roles'}>{renderRoles()}</Match>
        </Switch>

        <Show when={mcpModal()}>
          <McpModal
            state={mcpModal()}
            onClose={() => setMcpModal(null)}
            onSaved={(server, isNew) => {
              setMcpModal(null);
              props.toast(isNew ? `已新增 MCP「${server.name}」` : `已保存 MCP「${server.name}」`);
              api.refetch();
            }}
          />
        </Show>
        <Show when={mcpTestTarget()}>
          {(m) => <McpTestModal server={m()} onClose={() => setMcpTestId(null)} />}
        </Show>
        <Show when={skillModal()}>
          <SkillModal
            state={skillModal()}
            onClose={() => setSkillModal(null)}
            onSaved={(skill, isNew) => {
              setSkillModal(null);
              props.toast(isNew ? `已创建 Skill「${skill.name}」` : `已保存 Skill「${skill.name}」`);
              api.refetch();
            }}
          />
        </Show>
        <Show when={repoModal()}>
          <RepoModal
            state={repoModal()}
            onClose={() => setRepoModal(null)}
            onSaved={(repo, isNew) => {
              setRepoModal(null);
              props.toast(isNew ? `已添加代码库「${repo.name}」` : `已保存代码库「${repo.name}」`);
              api.refetch();
            }}
          />
        </Show>
        <Show when={confirm()}>
          <ConfirmModal
            title={`删除${confirm().kind === 'mcp' ? ' MCP 服务器' : confirm().kind === 'skill' ? ' Skill' : '代码库'}「${confirm().name}」？`}
            subtitle={confirm().kind === 'mcp'
              ? '删除后该 MCP 不再挂载到新会话；已启用它的任务下一次运行将看不到对应工具。'
              : confirm().kind === 'skill'
                ? '删除后该 Skill 不再写入任务工作区；运行时来源的 Skill 可再次通过「同步运行时 Skills」找回。'
                : '删除后不影响已创建的任务；新建任务时不再能选择该代码库。'}
            confirmLabel="确认删除" danger busy={busy() === 'delete'}
            onClose={() => { if (busy() !== 'delete') setConfirm(null); }} onConfirm={confirmDelete}
          >
            此操作不可撤销。该配置只属于当前工作空间「{d().group?.name || '当前工作空间'}」。
          </ConfirmModal>
        </Show>
      </Show>
    </div>
  );
}


// ---------------------------------------------------------------------------
// 一级页面包装（App 路由使用）— 同一实现按 section 只渲染对应内容
// ---------------------------------------------------------------------------
export function SubAgentsView(props) { return <CapabilitiesView {...props} section="agents" />; }
export function ToolsView(props) { return <CapabilitiesView {...props} section="tools" />; }
export function ReposView(props) { return <CapabilitiesView {...props} section="repos" />; }
