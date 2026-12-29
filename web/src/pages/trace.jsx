// Run history + rich trace timeline for the task detail "运行记录" tab.
import { createEffect, createMemo, createSignal, For, Index, Match, onCleanup, onMount, Show, Switch } from 'solid-js';
import { Portal } from 'solid-js/web';
import { Icon } from '../components/icons.jsx';
import { EmptyState, Markdown, Panel, RoleBadge } from '../components/ui.jsx';
import {
  executorLabel, fmtCost, fmtDuration, fmtInt, fmtTime, fmtTokens, getJson, kindLabelOfInput, ROLE_META, runTokenUsage, stripHarnessReminders, summarizeRuns, textSelectionActive, withGroup,
} from '../lib/api.js';
import { summarizeCapabilities, traceEventCapabilities } from '../lib/trace-capabilities.js';

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

/** Lock page scroll without resizing the layout viewport: a stable scrollbar gutter keeps the fixed modal/drawer geometry unchanged. */
function lockBodyScroll() {
  const root = document.documentElement;
  const prev = { overflow: root.style.overflow, gutter: root.style.scrollbarGutter };
  root.style.scrollbarGutter = 'stable';
  root.style.overflow = 'hidden';
  return () => { root.style.overflow = prev.overflow; root.style.scrollbarGutter = prev.gutter; };
}
const STATUS_LABEL = { running: '运行中', succeeded: '完成', failed: '失败', cancelled: '已取消' };

function statusLabel(status) {
  return STATUS_LABEL[status] || status || '运行中';
}

function statusClass(status) {
  return ({ succeeded: 'run-succeeded', failed: 'run-failed', running: 'run-running', cancelled: 'run-cancelled' })[status] || 'run-cancelled';
}

function clockLabel(ts) {
  if (!ts) return '—';
  const d = new Date(Number(ts));
  return [d.getHours(), d.getMinutes(), d.getSeconds()].map((n) => String(n).padStart(2, '0')).join(':');
}

function RunStatusBadge(props) {
  const status = () => props.status || 'running';
  return (
    <span class={`run-status ${statusClass(status())}`}>
      <Show when={status() === 'running'} fallback={
        <Show when={status() === 'succeeded'} fallback={
          <Show when={status() === 'cancelled'} fallback={<Icon name="AlertTriangle" size={13} />}>
            <Icon name="Square" size={11} />
          </Show>
        }>
          <Icon name="CheckCircle2" size={13} />
        </Show>
      }>
        <Icon name="LoaderCircle" size={12} class="spin" />
      </Show>
      {statusLabel(status())}
    </span>
  );
}

function toolStatusLabel(status) {
  return ({ completed: '完成', in_progress: '执行中', running: '执行中', pending: '等待', failed: '失败' })[status] || status || '完成';
}

function toolStatusTone(status) {
  if (status === 'completed') return 'ok';
  if (status === 'failed') return 'fail';
  if (status === 'in_progress' || status === 'running') return 'running';
  return 'neutral';
}

function toolKind(title) {
  const t = String(title || '').toLowerCase();
  if (t === 'bash' || t === 'shell' || t === 'exec' || t === 'run_command') return { label: 'Shell', icon: 'Terminal' };
  // Some executors put the raw command in `title` instead of a tool name.
  if (/^(?:cd|ls|git|curl|grep|rg|find|cat|sed|awk|python3?|node|npm|pnpm|bash|sh|echo|mkdir|rm|cp|mv|head|tail|wc|jq|go|cargo|make|pytest|\.\/)\b/.test(t)) return { label: 'Shell', icon: 'Terminal' };
  if (t === 'write' || t === 'create' || t === 'write_file' || t === 'create_file') return { label: '写入文件', icon: 'Pencil' };
  if (t === 'edit' || t === 'replace' || t === 'str_replace' || t === 'edit_file') return { label: '编辑文件', icon: 'FileCode2' };
  if (t === 'read' || t === 'read_file' || t === 'view' || t === 'cat') return { label: '读取文件', icon: 'Eye' };
  if (['grep', 'glob', 'find', 'search', 'list', 'ls'].includes(t)) return { label: '搜索 / 列出', icon: 'Search' };
  if (t === 'skill') return { label: 'Skill', icon: 'BookOpen' };
  if (t.startsWith('mcp__')) return { label: 'MCP', icon: 'Plug' };
  if (t === 'todo' || t === 'todowrite' || t === 'plan') return { label: '计划', icon: 'ListTodo' };
  return { label: '工具', icon: 'Wrench' };
}

function parseToolInput(raw) {
  if (raw == null || raw === '') return {};
  if (typeof raw === 'object') return raw;
  try {
    const v = JSON.parse(String(raw));
    return v && typeof v === 'object' ? v : { value: v };
  } catch {
    return { _raw: String(raw) };
  }
}

function metaNames(meta, key) {
  const v = meta?.[key];
  return Array.isArray(v) ? v.filter((x) => typeof x === 'string' && x.trim()) : [];
}

/** DSH tool results are wrapped as <path>..</path><type>..</type><content>..</content>. */
function parseToolOutput(raw) {
  const s = raw == null ? '' : String(raw);
  const m = s.match(/^\s*<path>([\s\S]*?)<\/path>\s*<type>([\s\S]*?)<\/type>\s*<content>([\s\S]*?)<\/content>\s*$/);
  if (m) {
    return { wrapped: true, path: m[1].trim(), type: m[2].trim(), content: m[3].replace(/^\n+|\n+$/g, '') };
  }
  return { wrapped: false, path: '', type: '', content: s.replace(/\s+$/, '') };
}

function prettyJson(value) {
  try { return JSON.stringify(value, null, 2); } catch { return String(value); }
}

function countLines(s) {
  if (!s) return 0;
  return String(s).split('\n').length;
}

/** Millisecond-precise duration for individual trace steps (tools can finish in <1s). */
function fmtStepMs(ms) {
  if (ms == null || !Number.isFinite(Number(ms))) return '—';
  const v = Math.max(0, Number(ms));
  if (v < 1000) return `${Math.round(v)}ms`;
  if (v < 60000) return `${(v / 1000).toFixed(v < 10000 ? 1 : 0)}s`;
  const m = Math.floor(v / 60000);
  const s = Math.round((v % 60000) / 1000);
  return `${m}m ${String(s).padStart(2, '0')}s`;
}

// ---------------------------------------------------------------------------
// Trace events
// ---------------------------------------------------------------------------
function ThoughtEvent(props) {
  const text = () => String(props.ev().text || '');
  const dur = () => (props.durations ? props.durations()[props.index] : null);
  const preview = () => {
    const flat = text().replace(/\s+/g, ' ').trim();
    return flat.length > 78 ? `${flat.slice(0, 78)}…` : flat;
  };
  return (
    <div class="trace-event trace-event-thought">
      <div class="trace-rail">
        <span class="trace-node is-thought"><Icon name="Lightbulb" size={13} /></span>
        <span class="trace-line" />
      </div>
      <details class="trace-thought trace-event-details">
        <summary title="点击展开 / 收起思考过程">
          <span class="trace-thought-title"><Icon name="Lightbulb" size={12} /> 思考过程</span>
          <span class="thought-peek" title={text()}>{preview()}</span>
          <span class="thought-time" title="该步思考耗时（距上一步结束）"><Icon name="Clock3" size={10} /> {fmtStepMs(dur())}</span>
          <span class="thought-chars">{fmtInt(text().length)} 字</span>
          <Icon name="ChevronDown" size={14} class="thought-chev" />
        </summary>
        <div class="trace-thought-text" tabindex="0" role="region" aria-label="思考过程全文">{text()}</div>
      </details>
    </div>
  );
}

function FileLine(props) {
  return (
    <div class="trace-file">
      <Icon name={props.icon || 'FileText'} size={13} />
      <span class="trace-file-label">{props.label}</span>
      <span class="mono trace-file-path" title={props.path}>{props.path || '—'}</span>
    </div>
  );
}

function ToolInput(props) {
  const input = () => props.input();
  const title = () => String(props.title || '').toLowerCase();
  const raw = () => input()._raw;
  const command = () => input().command ?? input().cmd ?? '';
  const content = () => input().content ?? input().contents ?? null;
  const shell = () => ['bash', 'shell', 'exec', 'run_command'].includes(title()) || input().command != null || input().cmd != null;

  return (
    <Switch fallback={
      <Show when={input()._raw !== undefined} fallback={
        <Show when={Object.keys(input()).length > 0} fallback={<div class="trace-input-empty">（无输入参数）</div>}>
          <pre class="trace-input-json">{prettyJson(input())}</pre>
        </Show>
      }>
        <pre class="trace-input-json">{raw()}</pre>
      </Show>
    }>
      <Match when={shell()}>
        <div class="trace-cmd">
          <pre class="trace-cmd-code"><span class="trace-cmd-dollar">$ </span>{command() || raw() || '（无命令）'}</pre>
        </div>
      </Match>
      <Match when={title() === 'write' || title() === 'create' || title() === 'write_file' || title() === 'create_file'}>
        <FileLine icon="Pencil" label="写入文件" path={input().file_path || input().path || ''} />
        <Show when={content() != null}>
          <details class="trace-more" open={String(content()).length <= 700}>
            <summary>内容预览 <em>{fmtInt(String(content()).length)} 字符 · {countLines(String(content()))} 行</em></summary>
            <pre class="trace-content-pre">{String(content())}</pre>
          </details>
        </Show>
        <Show when={content() == null && input().patch != null}>
          <details class="trace-more"><summary>补丁内容 <em>{fmtInt(String(input().patch).length)} 字符</em></summary><pre class="trace-content-pre">{String(input().patch)}</pre></details>
        </Show>
      </Match>
      <Match when={title() === 'edit' || title() === 'replace' || title() === 'str_replace' || title() === 'edit_file'}>
        <FileLine icon="FileCode2" label="编辑文件" path={input().file_path || input().path || ''} />
        <Show when={input().old_string != null || input().oldText != null}>
          <details class="trace-more">
            <summary>修改前 <em>{fmtInt(String(input().old_string ?? input().oldText).length)} 字符</em></summary>
            <pre class="trace-content-pre is-del">{String(input().old_string ?? input().oldText)}</pre>
          </details>
        </Show>
        <Show when={input().new_string != null || input().newText != null}>
          <details class="trace-more" open>
            <summary>修改后 <em>{fmtInt(String(input().new_string ?? input().newText).length)} 字符</em></summary>
            <pre class="trace-content-pre is-add">{String(input().new_string ?? input().newText)}</pre>
          </details>
        </Show>
        <Show when={input().old_string == null && input().new_string == null && input().patch != null}>
          <details class="trace-more" open><summary>补丁内容 <em>{fmtInt(String(input().patch).length)} 字符</em></summary><pre class="trace-content-pre">{String(input().patch)}</pre></details>
        </Show>
      </Match>
      <Match when={title() === 'read' || title() === 'read_file' || title() === 'view' || title() === 'cat'}>
        <FileLine icon="Eye" label="读取文件" path={input().file_path || input().path || ''} />
        <Show when={input().offset != null || input().limit != null}>
          <div class="trace-tool-desc">读取范围 · 偏移 {input().offset ?? 0} · 行数 {input().limit ?? '不限'}</div>
        </Show>
      </Match>
    </Switch>
  );
}

function ToolEvent(props) {
  const ev = () => props.ev();
  const title = () => ev().title || 'tool';
  const tk = createMemo(() => toolKind(title()));
  const cap = createMemo(() => traceEventCapabilities(ev(), props.available || {}));
  const skillsUsed = () => cap().skills || [];
  const mcpUsed = () => cap().mcp || [];
  const hasSkill = () => skillsUsed().length > 0;
  const hasMcp = () => mcpUsed().length > 0;
  const directCapability = () => hasSkill() || /^mcp__/i.test(title());
  const toolIcon = () => (hasSkill() ? 'BookOpen' : hasMcp() ? 'Plug' : tk().icon);
  const mcpVia = (m) => (m.via === 'mcporter' ? 'mcporter' : m.via === 'bridge' ? 'execute' : '');
  const mcpTitle = (m) => `MCP · ${m.server}${m.tool ? ` / ${m.tool}` : ''}${m.via === 'mcporter' ? '（经 mcporter 调用）' : m.via === 'bridge' ? '（经 execute 代码桥接）' : ''}`;
  const input = createMemo(() => parseToolInput(ev().input));
  const out = createMemo(() => parseToolOutput(ev().output));
  const desc = () => (input().description != null ? String(input().description) : '');
  const status = () => ev().status || 'completed';
  const dur = () => (props.durations ? (props.durations()[props.index] ?? 0) : 0);
  const outMeta = () => `${countLines(out().content)} 行 · ${fmtInt(String(out().content || '').length)} 字符`;
  /** One-line gist shown while the call is collapsed: description, command, file path, or args. */
  const peek = () => {
    const x = input();
    const squash = (s) => String(s || '').replace(/\s+/g, ' ').trim();
    const titleText = squash(title());
    if (desc()) return desc();
    const cmd = squash(x.command ?? x.cmd ?? '');
    if (cmd && !titleText.includes(cmd.slice(0, 40))) return `$ ${cmd}`;
    const path = x.file_path || x.path;
    if (path && !titleText.includes(String(path).slice(0, 40))) return String(path);
    if (x._raw !== undefined) {
      const rawText = squash(x._raw);
      if (!titleText.includes(rawText.slice(0, 40))) return rawText;
    }
    const represented = new Set(['description', 'command', 'cmd', 'file_path', 'path', '_raw']);
    const pairs = Object.entries(x)
      .filter(([k]) => !represented.has(k))
      .slice(0, 3)
      .map(([k, v]) => `${k}=${typeof v === 'string' ? v : JSON.stringify(v)}`);
    if (pairs.length) return pairs.join(' · ');
    const firstOut = squash(String(out().content || '').split('\n').find((l) => l.trim()) || '').slice(0, 120);
    return firstOut ? `输出 · ${firstOut}` : '';
  };
  return (
    <div class={`trace-event trace-event-tool ${status() === 'failed' ? 'is-fail' : ''} ${hasSkill() ? 'is-cap-skill' : ''} ${hasMcp() ? 'is-cap-mcp' : ''}`}>
      <div class="trace-rail">
        <span class={`trace-node is-tool ${status() === 'failed' ? 'is-fail' : ''} ${hasSkill() ? 'is-cap-skill' : ''} ${hasMcp() ? 'is-cap-mcp' : ''}`}><Icon name={toolIcon()} size={13} /></span>
        <span class="trace-line" />
      </div>
      <details class={`trace-tool trace-event-details ${status() === 'failed' ? 'is-fail' : ''} ${hasSkill() ? 'is-cap-skill' : ''} ${hasMcp() ? 'is-cap-mcp' : ''}`}>
        <summary class="trace-tool-head" title="点击展开 / 收起调用详情">
          <span class="trace-tool-head-main">
            <span class="trace-tool-title" title={title()}>
              <Icon name={toolIcon()} size={14} />
              <span class="mono">{title()}</span>
            </span>
            <For each={skillsUsed()}>
              {(s) => (
                <span class="trace-cap-badge is-skill" title={`Skill「${s.name}」由 skill 工具加载`}>
                  <Icon name="BookOpen" size={11} /> Skill <b>{s.name}</b>
                </span>
              )}
            </For>
            <For each={mcpUsed()}>
              {(m) => (
                <span class={`trace-cap-badge is-mcp ${mcpVia(m) ? 'is-via-cli' : ''}`} title={mcpTitle(m)}>
                  <Icon name="Plug" size={11} /> MCP <b>{m.server}</b>
                  <Show when={m.tool}><span class="trace-cap-badge-tool mono">{m.tool}</span></Show>
                  <Show when={m.count > 1}><em class="trace-cap-badge-count">×{m.count}</em></Show>
                  <Show when={mcpVia(m)}><span class="trace-cap-badge-via">{mcpVia(m)}</span></Show>
                </span>
              )}
            </For>
            <Show when={!directCapability()}><span class="tool-kind-badge">{tk().label}</span></Show>
            <span class={`pill pill-sm pill-${toolStatusTone(status())}`}><span class="pill-dot" />{toolStatusLabel(status())}</span>
            <span class="trace-tool-dur" title="该步耗时"><Icon name="Clock3" size={10} /> {fmtStepMs(dur())}</span>
            <span class="trace-tool-seq">#{props.index + 1}</span>
            <Icon name="ChevronDown" size={14} class="trace-tool-chev" />
          </span>
          <span class="trace-tool-peek">
            <Show when={peek()}><span class="trace-tool-peek-text" title={peek()}>{peek()}</span></Show>
            <Show when={!peek()}><span class="trace-tool-peek-text" /></Show>
            <span class="trace-tool-peek-meta"><Icon name="Terminal" size={10} /> 输出 {outMeta()}</span>
          </span>
        </summary>
        <div class="trace-tool-body">
          <Show when={desc()}><div class="trace-tool-desc">{desc()}</div></Show>
          <div class="trace-tool-input"><ToolInput input={input} title={title()} /></div>
          <div class="trace-output">
            <div class="trace-output-head">
              <span><Icon name="Terminal" size={11} /> 输出</span>
              <span class="trace-output-meta">{outMeta()}</span>
            </div>
            <Show when={out().wrapped && out().path}>
              <div class="trace-out-path"><Icon name="FileText" size={11} /><span class="mono">{out().path}</span><em>{out().type}</em></div>
            </Show>
            <pre class="trace-output-pre" title={out().wrapped ? '已整理 DSH 工具结果外壳，仅展示内容' : '原始输出'}>{out().content || '（无输出）'}</pre>
          </div>
        </div>
      </details>
    </div>
  );
}

function GenericEvent(props) {
  const ev = () => props.ev();
  const dur = () => (props.durations ? (props.durations()[props.index] ?? 0) : 0);
  return (
    <div class="trace-event trace-event-generic">
      <div class="trace-rail">
        <span class="trace-node is-generic"><Icon name="CircleDot" size={12} /></span>
        <span class="trace-line" />
      </div>
      <div class="trace-tool">
        <div class="trace-tool-head">
          <span class="trace-tool-title"><Icon name="Info" size={13} /><span class="mono">{ev().kind || 'event'}</span></span>
          <Show when={ev().title}><span class="tool-kind-badge">{ev().title}</span></Show>
          <span class="trace-tool-dur" title="该步耗时"><Icon name="Clock3" size={10} /> {fmtStepMs(dur())}</span>
          <span class="trace-tool-seq">#{props.index + 1}</span>
        </div>
        <Show when={ev().text}><pre class="trace-thought-text">{ev().text}</pre></Show>
        <Show when={ev().input}><pre class="trace-input-json">{String(ev().input)}</pre></Show>
        <Show when={ev().output}><pre class="trace-output-pre">{String(ev().output)}</pre></Show>
      </div>
    </div>
  );
}

function TraceEvent(props) {
  const kind = () => props.ev().kind;
  return (
    <Switch fallback={<GenericEvent ev={props.ev} index={props.index} durations={props.durations} />}>
      <Match when={kind() === 'thought'}><ThoughtEvent ev={props.ev} index={props.index} durations={props.durations} /></Match>
      <Match when={kind() === 'tool'}><ToolEvent ev={props.ev} index={props.index} durations={props.durations} available={props.available} /></Match>
    </Switch>
  );
}

// ---------------------------------------------------------------------------
// Run body: trace fetch + 1.2s polling while running
// ---------------------------------------------------------------------------
function LegacyTools(props) {
  const tools = () => props.run().meta?.tools || [];
  return (
    <Show when={tools().length > 0} fallback={
      <div class="trace-empty"><Icon name="Info" size={14} /> 本次运行没有逐条过程事件（旧版运行记录或执行器未上报过程）——关闭本面板后仍可在运行详情里查看输入与输出。</div>
    }>
      <div class="trace-legacy">
        <div class="trace-head">
          <span class="trace-title"><Icon name="Wrench" size={13} /> 工具调用</span>
          <span class="trace-count">{tools().length} 次</span>
        </div>
        <div class="tool-list">
          <For each={tools()}>
            {(t, i) => (
              <span class={`tool-pill ${t.status === 'completed' ? 'is-done' : ''}`}>
                <Icon name="Zap" size={11} /> {t.title || 'tool'} <em>{t.status || ''} · #{i() + 1}</em>
              </span>
            )}
          </For>
        </div>
      </div>
    </Show>
  );
}

function FinalOutput(props) {
  const out = () => stripHarnessReminders(props.run().output).trim();
  return (
    <details class="run-final" open>
      <summary>
        <span class="run-final-title"><Icon name="Sparkles" size={13} /> 最终输出</span>
        <span class="run-final-hint">{out() ? `${fmtInt(out().length)} 字符` : '无文本输出'}</span>
        <Icon name="ChevronDown" size={14} class="run-final-chev" />
      </summary>
      <div class="run-final-body">
        <Show when={out()} fallback={<div class="muted-note">（这轮没有文本输出）</div>}>
          <Markdown>{out()}</Markdown>
        </Show>
      </div>
    </details>
  );
}

function PromptDetails(props) {
  return (
    <details class="run-prompt">
      <summary>查看发送给 {ROLE_META[props.run().role]?.label || props.run().role} 的上下文</summary>
      <pre>{props.run().prompt || ''}</pre>
    </details>
  );
}

function RunBody(props) {
  // Opening a run only shows input + output. The thought/tool timeline is fetched on demand
  // and rendered in a scrollable slide-over drawer, so it never pushes the runs list apart.
  const run = () => props.run();
  const live = () => (run().status || 'running') === 'running';
  // DCP context reminders are model instructions, not part of the agent's answer.
  const outText = () => stripHarnessReminders(run().output);
  const [zoom, setZoom] = createSignal(null);

  return (
    <div class="run-body">
      <div class="run-submeta">
        <span><Icon name="Clock3" size={11} /> 开始 {fmtTime(run().started_at, true)}</span>
        <Show when={run().ended_at}><span>结束 {fmtTime(run().ended_at)}</span></Show>
        <Show when={run().meta?.model || run().model}><span>模型 <span class="mono">{run().meta?.model || run().model}</span></span></Show>
        <Show when={run().meta?.reasoning}><span>思考强度 <span class="mono">{run().meta.reasoning}</span></span></Show>
        <Show when={metaNames(run().meta, 'mcpServers').length}><span title="本次会话已挂载的 MCP；实际调用见执行过程高亮">已挂载 MCP {metaNames(run().meta, 'mcpServers').join('、')}</span></Show>
        <Show when={metaNames(run().meta, 'skills').length}><span title="本次会话已挂载的 Skills；实际调用见执行过程高亮">已挂载 Skills {metaNames(run().meta, 'skills').join('、')}</span></Show>
        <Show when={run().requester_name}><span>发起人 {run().requester_name}</span></Show>
        <Show when={run().external_session_id}><span class="mono">外部 session {String(run().external_session_id).slice(0, 18)}…</span></Show>
        <Show when={run().context_used}><span>上下文 {fmtTokens(run().context_used)} / {fmtTokens(run().context_window)}</span></Show>
        <Show when={run().stop_reason}><span>stopReason · {run().stop_reason}</span></Show>
        <Show when={run().meta?.handoffPrefix}><span class="chip-warn">含 handoff 交接待续</span></Show>
      </div>

      <Show when={run().error}><div class="run-error"><Icon name="AlertTriangle" size={14} /><span>{run().error}</span></div></Show>

      <Show when={live()}>
        <div class="trace-live">
          <span class="live-dot"><span /></span>
          <b>运行中 · 实时更新</b>
          <em>状态与输入输出自动刷新；思考过程可在滑出面板里实时查看</em>
        </div>
      </Show>

      {/* Default when a run is expanded: INPUT + OUTPUT only. */}
      <div class="run-io-grid">
        <div class="run-io-card">
          <div class="run-io-head"><span><Icon name="ArrowDownToLine" size={12} /> 输入</span><span class="run-io-head-right"><em>Prompt / 上下文</em><button type="button" class="run-io-zoom-btn" onClick={() => setZoom('input')} title="放大查看输入" aria-label="放大查看输入"><Icon name="Maximize2" size={12} /> 放大</button></span></div>
          <pre class="run-io-pre">{run().prompt || '（无输入）'}</pre>
        </div>
        <div class="run-io-card">
          <div class="run-io-head"><span><Icon name="ArrowUpFromLine" size={12} /> 输出</span><span class="run-io-head-right"><em>最终回复</em><button type="button" class="run-io-zoom-btn" onClick={() => setZoom('output')} title="放大查看输出" aria-label="放大查看输出"><Icon name="Maximize2" size={12} /> 放大</button></span></div>
          <div class="run-io-out">
            <Show when={outText()} fallback={<div class="muted-note">（这轮没有文本输出）</div>}>
              <Markdown>{outText()}</Markdown>
            </Show>
          </div>
        </div>
      </div>

      <div class="trace-open-row">
        <button type="button" class="btn btn-soft btn-sm trace-open-btn" onClick={() => props.onOpenProcess?.()} aria-haspopup="dialog" title="在滑出面板中查看，不铺开当前列表">
          <Icon name="Lightbulb" size={13} /> 查看思考过程与工具调用
          <span class="trace-open-meta">{fmtInt(run().meta?.toolCalls ?? 0)} 次工具 · {fmtInt(run().meta?.thoughtChars ?? 0)} 字思考</span>
        </button>
        <span class="trace-open-hint">思考过程在滑出面板里查看、面板内滚动，不铺开列表；运行中自动刷新并跟随最新进展。</span>
      </div>
      <Show when={zoom()}><RunIoZoom run={run()} kind={zoom()} onClose={() => setZoom(null)} /></Show>
    </div>
  );
}

/** Full-reading overlay for one run's input or output; z-index sits above modals and the trace drawer. */
function RunIoZoom(props) {
  const isInput = () => props.kind === 'input';
  const [copied, setCopied] = createSignal(false);
  let closeEl;
  let copyTimer;
  onMount(() => {
    const trigger = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const unlockBody = lockBodyScroll();
    queueMicrotask(() => closeEl?.focus?.());
    const onKey = (e) => {
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); e.stopImmediatePropagation(); props.onClose?.(); }
    };
    window.addEventListener('keydown', onKey, true);
    onCleanup(() => {
      window.removeEventListener('keydown', onKey, true);
      if (copyTimer) window.clearTimeout(copyTimer);
      unlockBody();
      trigger?.focus?.({ preventScroll: true });
    });
  });
  const copyText = async () => {
    const text = isInput() ? (props.run.prompt || '') : stripHarnessReminders(props.run.output);
    try { await navigator.clipboard.writeText(text); setCopied(true); if (copyTimer) window.clearTimeout(copyTimer); copyTimer = window.setTimeout(() => setCopied(false), 1600); } catch {}
  };
  const roleLabel = () => ROLE_META[props.run.role]?.label || props.run.role || 'Agent';
  const bodyLen = () => (isInput() ? props.run.prompt : stripHarnessReminders(props.run.output))?.length || 0;
  return (
    <Portal>
      <div class="io-zoom-root" onMouseDown={(e) => { if (e.target === e.currentTarget) props.onClose?.(); }}>
        <section class="io-zoom-panel" role="dialog" aria-modal="true" aria-label={isInput() ? '放大查看输入' : '放大查看输出'}>
          <header class="io-zoom-head">
            <div class="io-zoom-title">
              <span class={`io-zoom-ico is-${isInput() ? 'input' : 'output'}`}><Icon name={isInput() ? 'ArrowDownToLine' : 'ArrowUpFromLine'} size={17} /></span>
              <div>
                <div class="io-zoom-kicker">{roleLabel()} · {isInput() ? '输入' : '输出'}</div>
                <h2>{isInput() ? 'Prompt / 上下文' : '最终回复'}</h2>
                <p class="io-zoom-meta">{fmtInt(bodyLen())} 字符 · 开始 {fmtTime(props.run.started_at, true)}{props.run.meta?.model ? ` · 模型 ${props.run.meta.model}` : ''}</p>
              </div>
            </div>
            <div class="io-zoom-actions">
              <button type="button" class="btn btn-ghost btn-sm" onClick={copyText} title="复制全文"><Icon name={copied() ? 'Check' : 'Copy'} size={13} /> {copied() ? '已复制' : '复制全文'}</button>
              <button type="button" class="icon-btn io-zoom-close" ref={(el) => { closeEl = el; }} onClick={() => props.onClose?.()} aria-label="关闭放大查看"><Icon name="X" size={18} /></button>
            </div>
          </header>
          <div class="io-zoom-body">
            <Show when={isInput()} fallback={<div class="io-zoom-md"><Markdown>{stripHarnessReminders(props.run.output) || '（这轮没有文本输出）'}</Markdown></div>}>
              <pre class="io-zoom-pre">{props.run.prompt || '（无输入）'}</pre>
            </Show>
          </div>
        </section>
      </div>
    </Portal>
  );
}

// ---------------------------------------------------------------------------
// Slide-over process drawer: scrollable timeline + live polling while open
// ---------------------------------------------------------------------------
const TRACE_POLL_MS = 1200;
const FOLLOW_THRESHOLD_PX = 72;

export function TraceDrawer(props) {
  const [trace, setTrace] = createSignal(null);
  const [traceErr, setTraceErr] = createSignal(null);
  const [loading, setLoading] = createSignal(true);
  const [updatedAt, setUpdatedAt] = createSignal(null);
  const [revision, setRevision] = createSignal(0);
  const [follow, setFollow] = createSignal(true);
  const [unseen, setUnseen] = createSignal(0);
  const [capFilter, setCapFilter] = createSignal('all');
  const startStatus = props.run()?.status || 'running';
  let scrollEl;
  let timelineEl;
  let closeBtn;
  let alive = true;
  let inFlight = false;
  let reqSeq = 0;
  let baseline = null;
  let prevLen = 0;
  let lastSig = '';
  let raf = 0;

  const currentRun = () => trace()?.run || props.run() || {};
  const events = () => trace()?.events || [];
  const live = () => (currentRun().status || startStatus) === 'running';
  const thoughtCount = () => events().filter((e) => e.kind === 'thought').length;
  const toolCount = () => events().filter((e) => e.kind === 'tool').length;
  const mcpNames = () => metaNames(currentRun().meta, 'mcpServers');
  const skillNames = () => metaNames(currentRun().meta, 'skills');
  const available = createMemo(() => ({ mcpServers: mcpNames(), skills: skillNames() }));
  const usage = createMemo(() => summarizeCapabilities(events(), available()));
  const capabilityStepCounts = createMemo(() => {
    let skill = 0;
    let mcp = 0;
    for (const cap of usage().perEvent.values()) {
      if (cap.skills?.length) skill += 1;
      if (cap.mcp?.length) mcp += 1;
    }
    return { skill, mcp };
  });
  const visibleEvents = createMemo(() => {
    const filter = capFilter();
    const rows = events().map((ev, index) => ({ ev, index }));
    if (filter === 'all') return rows;
    return rows.filter(({ index }) => {
      const cap = usage().perEvent.get(index);
      return filter === 'skill' ? Boolean(cap?.skills?.length) : Boolean(cap?.mcp?.length);
    });
  });
  const tok = () => runTokenUsage(currentRun());
  const durationMs = () => Math.max(0, (currentRun().ended_at || Date.now()) - (currentRun().started_at || 0));
  const runId = () => props.run()?.id || currentRun().id || '';
  let lastFilterRunId = '';
  createEffect(() => {
    const id = runId();
    if (id && id !== lastFilterRunId) {
      lastFilterRunId = id;
      setCapFilter('all');
    }
  });
  // Per-step timing: tool steps use created_at→updated_at; thought events carry one
  // timestamp, so their thinking time is the gap from the previous step's end.
  const stepDurations = createMemo(() => {
    const evs = events();
    let prevEnd = Number(currentRun().started_at) || Number(evs[0]?.created_at) || 0;
    const out = [];
    for (const e of evs) {
      const c = Number(e.created_at) || prevEnd;
      const u = Number(e.updated_at) || c;
      let ms = 0;
      if (e.kind === 'thought') {
        ms = Math.max(0, c - prevEnd);
      } else if (e.kind === 'tool') {
        const running = ['running', 'in_progress'].includes(e.status);
        ms = running && u <= c ? Math.max(0, Date.now() - c) : Math.max(0, u - c);
      } else {
        ms = Math.max(0, u - c);
      }
      out.push(ms);
      prevEnd = Math.max(prevEnd, u, c);
    }
    return out;
  });
  const timingSummary = createMemo(() => {
    const evs = events();
    const ds = stepDurations();
    let thought = 0;
    let tools = 0;
    evs.forEach((e, i) => {
      if (e.kind === 'thought') thought += ds[i] || 0;
      else if (e.kind === 'tool') tools += ds[i] || 0;
    });
    return { thought, tools };
  });

  async function load() {
    if (inFlight) return;
    inFlight = true;
    const seq = ++reqSeq;
    try {
      const d = await getJson(withGroup(`/api/runs/${encodeURIComponent(runId())}/trace`, props.group));
      if (!alive || seq !== reqSeq) return;
      // Don't rebuild the live timeline under a user who is selecting/copying text.
      if (trace() != null && textSelectionActive()) return;
      setTrace(() => d);
      setTraceErr(null);
      setUpdatedAt(Date.now());
      setRevision((n) => n + 1);
      setLoading(false);
    } catch (e) {
      if (!alive || seq !== reqSeq) return;
      setTraceErr(e?.message || '读取运行过程失败');
      setLoading(false);
    } finally {
      if (seq === reqSeq) inFlight = false;
    }
  }

  function pinToBottom() {
    if (scrollEl) scrollEl.scrollTop = scrollEl.scrollHeight;
  }
  function schedulePin() {
    if (raf) cancelAnimationFrame(raf);
    raf = requestAnimationFrame(() => { raf = 0; pinToBottom(); });
  }
  function nearBottom() {
    if (!scrollEl) return true;
    return scrollEl.scrollHeight - scrollEl.scrollTop - scrollEl.clientHeight <= FOLLOW_THRESHOLD_PX;
  }
  function onScroll() {
    if (!scrollEl) return;
    if (nearBottom()) {
      if (!follow()) setFollow(true);
      if (unseen() > 0) setUnseen(0);
    } else if (follow()) {
      // The reader scrolled up to inspect earlier steps: pause following until they return.
      setFollow(false);
    }
  }
  function jumpToLatest() {
    pinToBottom();
    setFollow(true);
    setUnseen(0);
  }
  function setAllOpen(open) {
    timelineEl?.querySelectorAll('details.trace-event-details').forEach((d) => { d.open = open; });
  }

  // Follow newly appended events while the reader stays at the bottom. Once they scroll up,
  // stop moving the view and count new progress instead; the footer offers a way back.
  createEffect(() => {
    const tr = trace();
    revision();
    if (!tr) return;
    const evs = tr.events || [];
    const len = evs.length;
    const tail = evs[len - 1];
    const sig = `${len}:${tail?.id || ''}:${tail?.updated_at || ''}:${String(tail?.text || '').length}:${String(tail?.output || '').length}:${String(tail?.input || '').length}`;
    const changed = sig !== lastSig;
    const isLive = (tr.run?.status || startStatus) === 'running';
    if (baseline === null) {
      baseline = len;
      prevLen = len;
      lastSig = sig;
      if (isLive) {
        setFollow(true);
        schedulePin();
      } else {
        setFollow(false);
      }
      return;
    }
    const added = Math.max(0, len - prevLen);
    if (added > 0) {
      if (follow()) schedulePin();
      else setUnseen((n) => n + added);
    }
    prevLen = len;
    lastSig = sig;
    // Only re-pin when the timeline actually grew or the newest event changed; expanding an
    // older thought while a run is live should not make the next poll yank the viewport.
    if (isLive && follow() && (added > 0 || changed)) schedulePin();
  });

  onMount(() => {
    const trigger = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const unlockBody = lockBodyScroll();
    queueMicrotask(() => closeBtn?.focus?.());
    const onKey = (e) => {
      if (e.key === 'Escape') { e.preventDefault(); props.onClose?.(); }
    };
    window.addEventListener('keydown', onKey);
    load();
    const timer = window.setInterval(() => {
      if (!alive) return;
      const cur = trace()?.run?.status || props.run()?.status || startStatus;
      if (cur === 'running') load();
    }, TRACE_POLL_MS);
    onCleanup(() => {
      alive = false;
      if (raf) cancelAnimationFrame(raf);
      window.clearInterval(timer);
      window.removeEventListener('keydown', onKey);
      unlockBody();
      trigger?.focus?.({ preventScroll: true });
    });
  });

  return (
    <Portal>
      <div class="trace-drawer-root">
        <div class="trace-drawer-backdrop" onClick={() => props.onClose?.()} aria-hidden="true" />
        <aside class="trace-drawer" role="dialog" aria-modal="true" aria-labelledby="trace-drawer-title">
          <header class="trace-drawer-head">
            <div class="trace-drawer-head-top">
              <div class="trace-drawer-title">
                <span class="trace-drawer-title-ico"><Icon name="Activity" size={16} /></span>
                <div>
                  <h2 id="trace-drawer-title">思考过程与工具调用</h2>
                  <div class="trace-drawer-runline">
                    <RoleBadge role={currentRun().role} />
                    <RunStatusBadge status={currentRun().status || startStatus} />
                    <span class="run-kind">{kindLabelOfInput(currentRun().input_kind)}</span>
                    <span class="trace-drawer-runid mono" title={currentRun().id}>{currentRun().id}</span>
                  </div>
                </div>
              </div>
              <button type="button" class="icon-btn trace-drawer-close" aria-label="关闭思考过程" title="关闭（Esc）" ref={(el) => { closeBtn = el; }} onClick={() => props.onClose?.()}>
                <Icon name="X" size={18} />
              </button>
            </div>
            <div class="trace-drawer-meta">
              <span><Icon name="Clock3" size={11} /> 开始 {fmtTime(currentRun().started_at, true)}</span>
              <Show when={currentRun().ended_at}><span>结束 {fmtTime(currentRun().ended_at, true)}</span></Show>
              <span><Icon name="Clock3" size={11} /> 耗时 {fmtDuration(durationMs())}</span>
              <Show when={currentRun().meta?.model || currentRun().model}><span><Icon name="Cpu" size={11} /> <span class="mono">{currentRun().meta?.model || currentRun().model}</span></span></Show>
              <Show when={currentRun().meta?.executor || currentRun().executor}><span>{executorLabel(currentRun().meta?.executor || currentRun().executor)}</span></Show>
              <Show when={currentRun().meta?.reasoning}><span title="思考强度"><Icon name="Gauge" size={11} /> 思考强度 <b>{currentRun().meta.reasoning}</b></span></Show>
              <Show when={currentRun().requester_name}><span><Icon name="User" size={11} /> 发起人 {currentRun().requester_name}</span></Show>
              <Show when={mcpNames().length}><span title={`已挂载 MCP：${mcpNames().join('、')}；实际调用见下方高亮`}><Icon name="Plug" size={11} /> 已挂载 MCP <b>{mcpNames().length}</b></span></Show>
              <Show when={skillNames().length}><span title={`已挂载 Skills：${skillNames().join('、')}；实际调用见下方高亮`}><Icon name="BookOpen" size={11} /> 已挂载 Skills <b>{skillNames().length}</b></span></Show>
              <Show when={currentRun().context_used}><span>上下文 {fmtTokens(currentRun().context_used)} / {fmtTokens(currentRun().context_window)}</span></Show>
            </div>
          </header>

          <div class="trace-drawer-body" ref={(el) => { scrollEl = el; }} onScroll={onScroll}>
            <div class="trace-drawer-inner">
              <Show when={currentRun().error}><div class="run-error"><Icon name="AlertTriangle" size={14} /><span>{currentRun().error}</span></div></Show>

              <Show when={traceErr()}>
                <div class="trace-error trace-drawer-error">
                  <Icon name="AlertTriangle" size={13} />
                  <span>{trace() ? '过程刷新失败：' : '运行过程加载失败：'}{traceErr()}</span>
                  <button type="button" class="link-btn" onClick={load}>立即重试</button>
                </div>
              </Show>

              <Show when={trace()} fallback={
                <Show when={loading() && !traceErr()}>
                  <div class="trace-loading"><Icon name="LoaderCircle" size={14} class="spin" /> 正在读取运行过程…</div>
                </Show>
              }>
                {(tr) => (
                  <>
                    <div class="trace-drawer-summary">
                      <span class="trace-head-right">
                        <span class="trace-count">{tr().events?.length || 0} 条事件 · {thoughtCount()} 段思考 · {toolCount()} 次工具调用</span>
                        <Show when={tr().events?.length > 0}>
                          <span class="trace-timing-inline" title="各步骤耗时合计：思考=距上一步结束到思考记录；工具=调用开始到结束">
                            <Icon name="Clock3" size={11} /> 思考耗时 {fmtStepMs(timingSummary().thought)} · 工具耗时 {fmtStepMs(timingSummary().tools)}
                          </span>
                        </Show>
                        <Show when={tok().total > 0 || tok().costUsd > 0 || tok().costCny > 0}>
                          <span class="trace-token-inline" title={`本次运行 token 消耗 · 成本（${tok().costCurrency}）`}>
                            <Icon name="Zap" size={11} /> 输入 {fmtTokens(tok().input)} · 输出 {fmtTokens(tok().output)} · 缓存 {fmtTokens(tok().cached)} · 总计 {fmtTokens(tok().total)} · {fmtCost(tok().costUsd, tok().costCny)}
                          </span>
                        </Show>
                      </span>
                      <div class="trace-kind-filter" role="group" aria-label="按步骤类型筛选">
                        <span class="trace-kind-filter-label"><Icon name="Layers" size={11} /> 步骤类型</span>
                        <button type="button" class={`trace-kind-chip ${capFilter() === 'all' ? 'is-active' : ''}`} aria-pressed={capFilter() === 'all'} onClick={() => setCapFilter('all')}>
                          全部 <b>{events().length}</b> 条
                        </button>
                        <button type="button" class={`trace-kind-chip is-skill ${capFilter() === 'skill' ? 'is-active' : ''}`} aria-pressed={capFilter() === 'skill'} onClick={() => setCapFilter('skill')}>
                          <Icon name="BookOpen" size={11} /> Skill <b>{capabilityStepCounts().skill}</b> 步
                        </button>
                        <button type="button" class={`trace-kind-chip is-mcp ${capFilter() === 'mcp' ? 'is-active' : ''}`} aria-pressed={capFilter() === 'mcp'} onClick={() => setCapFilter('mcp')}>
                          <Icon name="Plug" size={11} /> MCP <b>{capabilityStepCounts().mcp}</b> 步
                        </button>
                        <Show when={capFilter() !== 'all'}>
                          <span class="trace-kind-filter-shown">仅显示 {visibleEvents().length} 条</span>
                        </Show>
                      </div>
                      <div class="trace-summary-foot">
                        <span class="trace-drawer-tip"><Icon name="Lightbulb" size={11} /> 默认仅显示步骤摘要，点击展开输入/输出；Skill 步骤为紫色、MCP 步骤为绿色，可按类型筛选查看。</span>
                        <Show when={tr().events?.length > 0}>
                          <span class="trace-summary-actions">
                            <button type="button" class="trace-bulk-btn" onClick={() => setAllOpen(true)}>全部展开</button>
                            <button type="button" class="trace-bulk-btn" onClick={() => setAllOpen(false)}>全部收起</button>
                          </span>
                        </Show>
                      </div>
                    </div>
                    <Show when={tr().events?.length > 0} fallback={
                      <Show when={live()} fallback={<LegacyTools run={currentRun} />}>
                        <div class="trace-loading trace-waiting"><Icon name="LoaderCircle" size={14} class="spin" /> 运行刚刚开始，等待第一段思考或工具调用…</div>
                      </Show>
                    }>
                      <Show when={visibleEvents().length > 0} fallback={
                        <div class="trace-filter-empty"><Icon name="Info" size={14} /> {capFilter() === 'skill' ? '本次运行没有 Skill 调用步骤' : '本次运行没有 MCP 调用步骤'}</div>
                      }>
                        <div class="trace-timeline" ref={(el) => { timelineEl = el; }}>
                          <Index each={visibleEvents()}>{(row) => <TraceEvent ev={() => row().ev} index={row().index} durations={stepDurations} available={available()} />}</Index>
                        </div>
                      </Show>
                    </Show>
                  </>
                )}
              </Show>
            </div>
          </div>

          <footer class="trace-drawer-foot">
            <span class={`trace-drawer-live ${live() && !traceErr() ? 'is-live' : ''}`}>
              <Show when={live() && !traceErr()} fallback={
                <Show when={live()} fallback={<><Icon name="CheckCircle2" size={12} /> 运行已结束 · 自动刷新已停止</>}>
                  <><Icon name="AlertTriangle" size={12} /> 实时刷新暂时失败 · 将自动重试</>
                </Show>
              }>
                <span class="live-dot"><span /></span> 实时刷新中 · 每 1.2s 自动更新
              </Show>
            </span>
            <span class="trace-drawer-updated">{updatedAt() ? `最近更新 ${clockLabel(updatedAt())}` : ''}</span>
            <span class="trace-drawer-foot-spacer" />
            <Show when={live() && !follow()}>
              <button type="button" class="btn btn-soft btn-sm trace-latest-btn" onClick={jumpToLatest}>
                <Icon name="ArrowDownToLine" size={13} /> 回到最新{unseen() > 0 ? ` · ${unseen()} 条新进展` : ''}
              </button>
            </Show>
            <Show when={live() && follow()}>
              <span class="trace-follow-note"><Icon name="Check" size={12} /> 已跟随最新</span>
            </Show>
          </footer>
        </aside>
      </div>
    </Portal>
  );
}

// ---------------------------------------------------------------------------
// Run card (header + expandable body)
// ---------------------------------------------------------------------------
function RunCard(props) {
  const run = () => props.run();
  const meta = () => run().meta || {};
  const tools = () => meta().tools || [];
  const toolCount = () => (meta().toolCalls != null ? meta().toolCalls : tools().length);
  const thoughtChars = () => meta().thoughtChars || 0;
  const dur = () => Math.max(0, (run().ended_at || Date.now()) - (run().started_at || 0));
  const tok = () => runTokenUsage(run());
  const modelName = () => meta().model || run().model || '';
  const status = () => run().status || 'running';
  return (
    <Panel class={`run-card ${props.isOpen() ? 'is-open' : ''}`}>
      <button type="button" class="run-head" onClick={() => props.onToggle()} aria-expanded={props.isOpen()}>
        <div class="run-head-left">
          <RoleBadge role={run().role} />
          <RunStatusBadge status={status()} />
          <span class="run-kind">{kindLabelOfInput(run().input_kind)}</span>
          <Show when={run().error}><span class="run-err-flag"><Icon name="AlertTriangle" size={11} /> 有错误</span></Show>
        </div>
        <div class="run-head-right">
          <Show when={modelName()}>
            <span class="run-meta run-model" title={`模型 · ${modelName()}`}><Icon name="Sparkles" size={12} /><span class="run-model-name mono">{modelName()}</span></span>
          </Show>
          <Show when={meta().reasoning}>
            <span class="run-meta" title={`思考强度 · ${meta().reasoning}`}><Icon name="Gauge" size={11} /> 思考 <b>{meta().reasoning}</b></span>
          </Show>
          <Show when={metaNames(meta(), 'mcpServers').length}>
            <span class="run-meta" title={`已挂载 MCP：${metaNames(meta(), 'mcpServers').join('、')}；实际调用见执行过程高亮`}><Icon name="Plug" size={11} /> MCP <b>{metaNames(meta(), 'mcpServers').length}</b></span>
          </Show>
          <Show when={metaNames(meta(), 'skills').length}>
            <span class="run-meta" title={`已挂载 Skills：${metaNames(meta(), 'skills').join('、')}；实际调用见执行过程高亮`}><Icon name="BookOpen" size={11} /> Skills <b>{metaNames(meta(), 'skills').length}</b></span>
          </Show>
          <span class="run-meta run-exec" title={`执行器 · ${executorLabel(meta().executor)}`}><Icon name="Cpu" size={12} /> {executorLabel(meta().executor)}</span>
          <span class="run-meta" title="运行时长"><Icon name="Clock3" size={12} /> {fmtDuration(dur())}</span>
          <span class="run-meta" title="上下文占用">上下文 <b>{Number(run().context_pct || 0).toFixed(1)}%</b></span>
          <span class="run-meta" title="工具调用次数"><Icon name="Wrench" size={11} /> <b>{toolCount()}</b> 次工具</span>
          <span class="run-meta" title="思考过程字数"><Icon name="Lightbulb" size={11} /> <b>{fmtInt(thoughtChars())}</b> 字思考</span>
          <span class="run-expand">
            {props.isOpen() ? '收起输入输出' : '查看输入输出'}
            <Icon name="ChevronRight" size={15} class={`run-chev ${props.isOpen() ? 'is-open' : ''}`} />
          </span>
        </div>
        <span class={`run-tokens ${tok().total === 0 ? 'is-empty' : ''}`}>
          <span class="run-tokens-label"><Icon name="Zap" size={11} /> Token</span>
          <Show when={tok().total > 0} fallback={<span class="run-token-none">暂无 token 数据</span>}>
            <span class="run-token-chip"><em>输入</em><b>{fmtTokens(tok().input)}</b></span>
            <span class="run-token-chip"><em>输出</em><b>{fmtTokens(tok().output)}</b></span>
            <span class="run-token-chip"><em>缓存</em><b>{fmtTokens(tok().cached)}</b></span>
            <Show when={tok().thought > 0}><span class="run-token-chip"><em>思考</em><b>{fmtTokens(tok().thought)}</b></span></Show>
            <span class="run-token-chip is-total"><em>总计</em><b>{fmtTokens(tok().total)}</b></span>
            <span class="run-token-chip is-cost" title={`成本 · ${tok().costCurrency}`}><em>成本</em><b>{fmtCost(tok().costUsd, tok().costCny)}</b></span>
          </Show>
        </span>
      </button>
      <Show when={props.isOpen()}>
        <RunBody run={props.run} onOpenProcess={props.onOpenProcess} />
      </Show>
    </Panel>
  );
}

/**
 * Runs tab. `props.runs` is reactive; auto-expands the running run (preferred)
 * or the latest run. Rows are keyed by index so polling doesn't remount them.
 */
export function RunsTab(props) {
  const [openIds, setOpenIds] = createSignal(new Set());
  const [processId, setProcessId] = createSignal(null);
  const [processFallback, setProcessFallback] = createSignal(null);
  const usage = () => props.usage || summarizeRuns(props.runs || []);
  let autoDone = false;
  let lastRunningId = null;

  // Resolve the open process by id so the drawer always renders the freshest run row from
  // polling; the snapshot is only a fallback if the row temporarily disappears.
  const processRun = () => {
    const id = processId();
    if (!id) return null;
    return (props.runs || []).find((r) => r.id === id) || processFallback();
  };
  const openProcess = (run) => {
    setProcessId(run.id);
    setProcessFallback(run);
  };
  const closeProcess = () => {
    setProcessId(null);
    setProcessFallback(null);
  };

  createEffect(() => {
    const runs = props.runs || [];
    if (!runs.length) return;
    const running = [...runs].reverse().find((r) => r.status === 'running');
    if (!autoDone) {
      autoDone = true;
      const preferred = running || runs[runs.length - 1];
      lastRunningId = running?.id || null;
      if (preferred) setOpenIds(new Set([preferred.id]));
      return;
    }
    if (running && running.id !== lastRunningId) {
      lastRunningId = running.id;
      setOpenIds((prev) => { const n = new Set(prev); n.add(running.id); return n; });
    }
  });

  const toggle = (id) => {
    setOpenIds((prev) => {
      const n = new Set(prev);
      if (n.has(id)) n.delete(id); else n.add(id);
      return n;
    });
  };

  return (
    <Show when={props.runs?.length} fallback={
      <EmptyState icon={<Icon name="Activity" size={20} />} title="还没有运行">
        任务开始执行后，每次 Builder / Reviewer / Tester 运行都会记录在这里，并附上逐条思考与工具调用过程。
      </EmptyState>
    }>
      <div class={`runs-usage ${usage().totalTokens === 0 ? 'is-empty' : ''}`}>
        <span class="runs-usage-title"><Icon name="Zap" size={13} /> Token 消耗</span>
        <span class="runs-usage-total" title={`${fmtInt(usage().totalTokens)} tokens`}>总计 <b>{fmtTokens(usage().totalTokens)}</b></span>
        <span class="runs-usage-item">输入 <b title={fmtInt(usage().inputTokens)}>{fmtTokens(usage().inputTokens)}</b></span>
        <span class="runs-usage-item">输出 <b title={fmtInt(usage().outputTokens)}>{fmtTokens(usage().outputTokens)}</b></span>
        <span class="runs-usage-item">缓存 <b title={fmtInt(usage().cachedTokens)}>{fmtTokens(usage().cachedTokens)}</b></span>
        <span class="runs-usage-item">思考 <b title={fmtInt(usage().thoughtTokens)}>{fmtTokens(usage().thoughtTokens)}</b></span>
        <span class="runs-usage-item">成本 <b>{fmtCost(usage().costUsd, usage().costCny)}</b></span>
        <span class="runs-usage-item">运行 <b>{usage().runs ?? (props.runs || []).length}</b></span>
        <Show when={usage().totalTokens === 0}><span class="runs-usage-none">暂无 token 数据 · 执行器未上报</span></Show>
      </div>
      <div class="runs-intro">
        <span class="runs-intro-title"><Icon name="Activity" size={14} /> 共 <b>{props.runs.length}</b> 次运行</span>
        <span class="runs-intro-hint">点开一条运行先看「输入 / 输出」；需要排查过程时再点「查看思考过程与工具调用」——在滑出面板里滚动查看。</span>
      </div>
      <div class="runs-list">
        <Index each={props.runs}>
          {(run) => (
            <RunCard
              run={run}
              isOpen={() => openIds().has(run().id)}
              onToggle={() => toggle(run().id)}
              onOpenProcess={() => openProcess(run())}
            />
          )}
        </Index>
      </div>
      <Show when={processRun()}>
        {(activeRun) => <TraceDrawer run={activeRun} group={props.group} onClose={closeProcess} />}
      </Show>
    </Show>
  );
}
