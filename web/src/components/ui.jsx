// Shared UI primitives for the SolidJS Puck workbench.
import { createMemo, createSignal, createUniqueId, For, Match, onCleanup, onMount, Show, splitProps, Switch } from 'solid-js';
import { Portal } from 'solid-js/web';
import { marked } from 'marked';
import { Icon } from './icons.jsx';
import { STATUS_META, ROLE_META, archivedFromOf, verdictOf } from '../lib/api.js';

// ---------------------------------------------------------------------------
// Safe Markdown rendering
// ---------------------------------------------------------------------------
// marked passes raw HTML through by default. Artifacts and agent output are
// untrusted-ish, so every rendered HTML string goes through a strict DOM
// allowlist sanitizer before it reaches innerHTML.
const ALLOWED_TAGS = new Set([
  'H1', 'H2', 'H3', 'H4', 'H5', 'H6', 'P', 'UL', 'OL', 'LI', 'BLOCKQUOTE', 'PRE', 'CODE',
  'EM', 'STRONG', 'DEL', 'S', 'A', 'IMG', 'BR', 'HR', 'TABLE', 'THEAD', 'TBODY', 'TR', 'TH', 'TD',
  'INPUT', 'SPAN', 'DIV', 'SUP', 'SUB', 'KBD', 'DL', 'DT', 'DD',
]);
const DROP_TAGS = new Set([
  'SCRIPT', 'STYLE', 'IFRAME', 'FRAME', 'FRAMESET', 'OBJECT', 'EMBED', 'FORM', 'TEXTAREA', 'SELECT', 'BUTTON',
  'LINK', 'META', 'BASE', 'SVG', 'MATH', 'TEMPLATE', 'NOSCRIPT', 'AUDIO', 'VIDEO', 'SOURCE', 'TRACK', 'CANVAS', 'APPLET',
]);
const ALLOWED_ATTRS = new Set([
  'href', 'src', 'alt', 'title', 'class', 'colspan', 'rowspan', 'align', 'start', 'type', 'checked', 'disabled', 'target', 'rel', 'loading',
]);

export function escapeHtml(s) {
  return String(s == null ? '' : s)
    .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;').replace(/'/g, '&#39;');
}

export function sanitizeHtml(html) {
  const raw = String(html == null ? '' : html);
  if (typeof DOMParser === 'undefined') return escapeHtml(raw);
  let doc;
  try {
    doc = new DOMParser().parseFromString(`<!doctype html><html><body><div id="__md_root">${raw}</div></body></html>`, 'text/html');
  } catch { return escapeHtml(raw); }
  const root = doc.getElementById('__md_root');
  if (!root) return '';
  const clean = (node) => {
    for (const child of Array.from(node.childNodes)) {
      if (child.nodeType !== 1) continue;
      const tag = child.tagName;
      if (DROP_TAGS.has(tag)) { child.remove(); continue; }
      if (!ALLOWED_TAGS.has(tag)) {
        clean(child);
        const frag = doc.createDocumentFragment();
        while (child.firstChild) frag.appendChild(child.firstChild);
        child.replaceWith(frag);
        continue;
      }
      for (const attr of Array.from(child.attributes)) {
        const n = attr.name.toLowerCase();
        if (!ALLOWED_ATTRS.has(n) || n.startsWith('on')) child.removeAttribute(attr.name);
      }
      if (tag === 'A') {
        const href = (child.getAttribute('href') || '').trim();
        if (!/^(https?:\/\/|mailto:|tel:|#|\/(?!\/))/i.test(href)) child.removeAttribute('href');
        else if (/^https?:\/\//i.test(href)) { child.setAttribute('target', '_blank'); child.setAttribute('rel', 'noopener noreferrer'); }
      }
      if (tag === 'IMG') {
        const src = (child.getAttribute('src') || '').trim();
        if (!/^(https?:\/\/|data:image\/(png|jpe?g|gif|webp|avif);)/i.test(src)) { child.remove(); continue; }
        child.setAttribute('loading', 'lazy');
        child.setAttribute('rel', 'noopener noreferrer');
      }
      if (tag === 'INPUT') {
        if ((child.getAttribute('type') || '').toLowerCase() !== 'checkbox') { child.remove(); continue; }
        const wasChecked = child.hasAttribute('checked');
        child.setAttribute('disabled', '');
        if (wasChecked) child.setAttribute('checked', ''); else child.removeAttribute('checked');
        child.setAttribute('type', 'checkbox');
      }
      clean(child);
    }
  };
  clean(root);
  return root.innerHTML;
}

export function renderMarkdown(src, breaks = false) {
  const text = src == null ? '' : String(src);
  try {
    const html = marked.parse(text, { gfm: true, breaks, async: false });
    return sanitizeHtml(html);
  } catch {
    return `<pre>${escapeHtml(text)}</pre>`;
  }
}

export function Markdown(props) {
  const html = createMemo(() => renderMarkdown(props.children, props.breaks === true));
  return <div class={`md ${props.class || ''}`} innerHTML={html()} />;
}

// ---------------------------------------------------------------------------
// Pills / badges
// ---------------------------------------------------------------------------
export function StatusPill(props) {
  const meta = createMemo(() => STATUS_META[props.status] || { label: props.label || props.status, tone: 'neutral' });
  return (
    <span class={`pill pill-${meta().tone} ${props.status ? `pill-status-${props.status}` : ''} ${props.size === 'sm' ? 'pill-sm' : ''}`}>
      <span class="pill-dot" />
      {props.label || meta().label}
    </span>
  );
}

export function RoleBadge(props) {
  const meta = () => ROLE_META[props.role];
  return (
    <Show when={meta()} fallback={<span class="role-badge role-other">{props.role || 'Puck'}</span>}>
      <span class={`role-badge role-${meta().color} ${props.small ? 'role-sm' : ''}`}>
        <span class="role-letter">{meta().initial}</span>
        {meta().label}
        <span class="role-desc">{meta().desc}</span>
      </span>
    </Show>
  );
}

export function ContextBar(props) {
  const pct = () => Math.max(0, Math.min(100, Number(props.pct) || 0));
  const tone = () => (pct() >= (props.hard ?? 85) ? 'is-hard' : pct() >= (props.soft ?? 70) ? 'is-soft' : '');
  const shown = () => {
    const n = Number(props.pct || 0);
    return n % 1 === 0 ? n.toFixed(0) : n.toFixed(1);
  };
  return (
    <div class={`ctx-bar-wrap ${props.compact ? 'is-compact' : ''}`}>
      <div class={`ctx-bar ${tone()}`} role="img" aria-label={`上下文占用 ${pct().toFixed(1)}%`}>
        <span style={{ width: `${pct()}%` }} />
        <i class="ctx-mark" style={{ left: `${props.soft ?? 70}%` }} />
      </div>
      <Show when={!props.compact}>
        <div class="ctx-legend"><span>上下文占用</span><b>{shown()}%</b></div>
      </Show>
    </div>
  );
}

/**
 * Stage rail shown in the task header.
 *
 * When the Stage Engine has compiled executable stages, mirror those exact
 * stages (titles, order and statuses) so the header rail always agrees with
 * the 阶段执行 panel below. Legacy tasks without compiled stages keep the
 * role-based fallback.
 */
// Engine stage labels can carry a parenthetical suffix (e.g. 问题定位（只查不改）).
// Split it so the suffix renders in a nowrap span: narrow equal-width stage
// columns then wrap as 「问题定位」 / 「（只查不改）」 instead of breaking mid-bracket.
function stageLabelParts(label) {
  const raw = String(label || '');
  const m = raw.match(/^([^（(]+)([（(].*)$/);
  return m ? [m[1], m[2]] : [raw, ''];
}

export function StageRail(props) {
  const engineStages = () => (Array.isArray(props.stages) ? props.stages : []);
  const engineMode = () => engineStages().length > 0;
  const stages = createMemo(() => {
    if (engineMode()) {
      return engineStages().map((st, i) => ({
        key: st.id || `stage-${st.seq || i + 1}`,
        label: st.title || `阶段 ${st.seq || i + 1}`,
        sub: '',
        rawStatus: st.status || 'pending',
      }));
    }
    // Prefer the task's pinned workflow roles (snapshot) so the rail never shows
    // stages the workflow will not run after its gates were edited.
    if (Array.isArray(props.roles)) {
      return [
        ...(props.roles.includes('builder') ? [{ key: 'builder', label: 'Builder', sub: '产出' }] : []),
        ...(props.roles.includes('reviewer') ? [{ key: 'reviewer', label: 'Reviewer', sub: '审核' }] : []),
        ...(props.roles.includes('tester') ? [{ key: 'tester', label: 'Tester', sub: '验收' }] : []),
        { key: 'deliver', label: '交付', sub: '签收' },
      ];
    }
    const settings = props.settings || {};
    return [
      { key: 'builder', label: 'Builder', sub: '产出' },
      ...(settings.reviewer === false ? [] : [{ key: 'reviewer', label: 'Reviewer', sub: '审核' }]),
      ...(settings.tester === false ? [] : [{ key: 'tester', label: 'Tester', sub: '验收' }]),
      { key: 'deliver', label: '交付', sub: '签收' },
    ];
  });
  const activeIndex = createMemo(() => {
    const list = stages();
    if (engineMode()) {
      const inProgress = list.findIndex((s) => ['running', 'blocked', 'failed'].includes(s.rawStatus));
      if (inProgress >= 0) return inProgress;
      // `skipped` stages never ran (diagnose no-fix branch), so they are not "the active stage".
      const firstOpen = list.findIndex((s) => !['passed', 'skipped'].includes(s.rawStatus));
      return firstOpen >= 0 ? firstOpen : list.length - 1;
    }
    const status = props.task?.status;
    let idx = 0;
    if (status === 'queued') idx = 0;
    else if (status === 'building') idx = list.findIndex((s) => s.key === 'builder');
    else if (status === 'reviewing') idx = list.findIndex((s) => s.key === 'reviewer');
    else if (status === 'testing') idx = list.findIndex((s) => s.key === 'tester');
    else idx = list.length - 1;
    return idx < 0 ? 0 : idx;
  });
  const stateOf = (i) => {
    const taskStatus = props.task?.status;
    if (engineMode()) {
      const raw = stages()[i]?.rawStatus || 'pending';
      // A skipped branch stage is "未触发": never todo / failed / cancelled, even after archiving.
      if (raw === 'skipped') return 'skipped';
      // Archived tasks are read-only: never show a spinner for a stale running stage.
      if (taskStatus === 'archived') return raw === 'passed' ? 'done' : 'cancelled';
      if (raw === 'passed') return 'done';
      if (raw === 'running') return 'active';
      if (raw === 'blocked') return 'blocked';
      if (raw === 'failed') return 'failed';
      return taskStatus === 'cancelled' ? 'cancelled' : 'todo';
    }
    const status = props.task?.status;
    const list = stages();
    const idx = activeIndex();
    const delivered = ['awaiting_signoff', 'done'].includes(status);
    let state = 'todo';
    if (status === 'cancelled') state = 'cancelled';
    else if (status === 'archived') state = archivedFromOf(props.task) === 'done' ? 'done' : 'cancelled';
    else if (status === 'failed') state = i <= idx ? (i === idx ? 'failed' : 'done') : 'todo';
    else if (i < idx) state = 'done';
    else if (i === idx) state = delivered ? 'done' : 'active';
    else state = 'todo';
    if (status === 'done') state = 'done';
    return state;
  };
  const lineOn = (i) => {
    if (props.task?.status === 'archived') {
      if (engineMode()) return stages()[i]?.rawStatus === 'passed' && stages()[i - 1]?.rawStatus === 'passed';
      return archivedFromOf(props.task) === 'done' && i <= activeIndex();
    }
    if (engineMode()) {
      if (props.task?.status === 'cancelled') return false;
      // Never light the connector into / out of a skipped (未触发) branch stage.
      const prev = stages()[i - 1]?.rawStatus;
      const cur = stages()[i]?.rawStatus;
      if (prev === 'skipped' || cur === 'skipped') return false;
      return i <= activeIndex();
    }
    return i <= activeIndex() && !['cancelled', 'failed'].includes(props.task?.status);
  };
  const stageCount = () => stages().length;
  return (
    <div class={`stage-rail ${engineMode() ? 'is-engine' : ''} ${engineMode() && stageCount() >= 5 ? 'is-long' : ''} ${stageCount() >= 6 ? 'is-dense' : ''} ${stageCount() >= 7 ? 'is-stacked' : ''}`}>
      <For each={stages()}>
        {(s, i) => {
          const st = createMemo(() => stateOf(i()));
          return (
            <>
              <Show when={i() > 0}>
                <span class={`stage-line ${lineOn(i()) ? 'is-on' : ''}`} />
              </Show>
              <div class={`stage ${st()} ${props.onSelect ? 'is-clickable' : ''} ${props.selectedKey && props.selectedKey === s.key ? 'is-selected' : ''}`}
                role={props.onSelect ? 'button' : undefined}
                tabindex={props.onSelect ? 0 : undefined}
                aria-pressed={props.onSelect ? Boolean(props.selectedKey === s.key) : undefined}
                title={props.onSelect ? (st() === 'skipped' ? '该阶段未触发（未选择此分支）· 点击查看' : '点击查看该阶段的执行记录') : (st() === 'skipped' ? '未触发（未选择此分支）' : undefined)}
                onClick={props.onSelect ? () => props.onSelect(s.key) : undefined}
                onKeyDown={props.onSelect ? (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); props.onSelect(s.key); } } : undefined}>
                <span class="stage-dot">
                  <Show when={st() === 'done'} fallback={
                    <Show when={st() === 'skipped'} fallback={
                      <Show when={st() === 'failed' || st() === 'blocked'} fallback={
                        <Show when={st() === 'active'} fallback={<span class="stage-num">{i() + 1}</span>}>
                          <Icon name="LoaderCircle" size={12} class="spin" />
                        </Show>
                      }>
                        <Icon name={st() === 'blocked' ? 'AlertTriangle' : 'X'} size={11} strokeWidth={2.5} />
                      </Show>
                    }>
                      <Icon name="CircleMinus" size={11} />
                    </Show>
                  }>
                    <Icon name="Check" size={11} strokeWidth={3} />
                  </Show>
                </span>
                <span class="stage-label">{stageLabelParts(s.label)[0]}<Show when={stageLabelParts(s.label)[1]}><span class="stage-label-paren">{stageLabelParts(s.label)[1]}</span></Show><Show when={s.sub}><em>{s.sub}</em></Show><Show when={st() === 'skipped'}><em class="stage-skip-tag">未触发</em></Show></span>
              </div>
            </>
          );
        }}
      </For>
    </div>
  );
}

export function fileIcon(kind) {
  switch (kind) {
    case 'markdown': case 'text': case 'document': return <Icon name="FileText" size={16} />;
    case 'slides': return <Icon name="Presentation" size={16} />;
    case 'sheet': return <Icon name="Table2" size={16} />;
    case 'image': return <Icon name="Image" size={16} />;
    case 'code': return <Icon name="CodeXml" size={16} />;
    case 'json': case 'yaml': case 'toml': return <Icon name="FileCode2" size={16} />;
    case 'drawio': return <Icon name="Workflow" size={16} />;
    case 'pdf': case 'docx': return <Icon name="FileText" size={16} />;
    case 'xlsx': case 'csv': case 'tsv': return <Icon name="Table2" size={16} />;
    case 'pptx': return <Icon name="Presentation" size={16} />;
    case 'html': return <Icon name="Globe" size={16} />;
    default: return <Icon name="File" size={16} />;
  }
}

export function kindLabel(kind) {
  return ({ markdown: 'Markdown', text: '文本', slides: '演示文稿', sheet: '表格', document: '文档', image: '图片', code: '代码', json: 'JSON', yaml: 'YAML', toml: 'TOML', drawio: 'draw.io 图表', pdf: 'PDF', docx: 'Word 文档', xlsx: 'Excel 表格', csv: 'CSV 表格', tsv: 'TSV 表格', pptx: 'PPT 演示文稿', html: '网页', file: '文件' })[kind] || '文件';
}

// ---------------------------------------------------------------------------
// Layout helpers
// ---------------------------------------------------------------------------
export function Panel(props) {
  const [local, rest] = splitProps(props, ['class', 'children']);
  return <section class={`card ${local.class || ''}`} {...rest}>{local.children}</section>;
}

export function PageHead(props) {
  return (
    <div class="page-head">
      <div>
        <Show when={props.eyebrow}><div class="eyebrow">{props.eyebrow}</div></Show>
        <h1>{props.title}</h1>
        <Show when={props.desc}><p class="page-desc">{props.desc}</p></Show>
      </div>
      <Show when={props.children}><div class="page-head-actions">{props.children}</div></Show>
    </div>
  );
}

export function ErrorBox(props) {
  return (
    <div class="error-box">
      <Icon name="AlertTriangle" size={18} />
      <div><b>加载失败</b><p>{props.message || '请求失败'}</p></div>
      <Show when={props.onRetry}><button class="btn btn-ghost btn-sm" onClick={() => props.onRetry?.()}>重试</button></Show>
    </div>
  );
}

export function EmptyState(props) {
  return (
    <div class="empty">
      <Show when={props.icon}><div class="empty-icon">{props.icon}</div></Show>
      <div class="empty-title">{props.title}</div>
      <Show when={props.children}><div class="empty-text">{props.children}</div></Show>
      <Show when={props.action}>{props.action}</Show>
    </div>
  );
}

export function Spinner(props) {
  return <div class="loading-row"><Icon name="LoaderCircle" size={16} class="spin" /><span>{props.label || '加载中…'}</span></div>;
}

// Puck brand mark — "A3-a diagonal relay / 三点系统" (2026-12-23 final).
// Three overlapping pucks on a diagonal: blue (#3E5BFF) -> coral (#FF5A36)
// -> amber (#FFB42E). Overlap colours are explicit flat values computed from
// sRGB multiply, so the mark looks identical on every surface, with or without
// CSS blend-mode support. Clip ids are unique per instance because the mark
// appears in the sidebar and the reader header.
export function BrandMark(props) {
  const uid = createUniqueId();
  const size = () => props.size || 28;
  const clipBlue = `puck-a3a-blue-${uid}`, clipCoral = `puck-a3a-coral-${uid}`;
  return (
    <svg class={props.class || ''} width={size()} height={size()} viewBox="0 0 128 128" role="img" aria-label={props.label || 'Puck'}>
      <defs>
        <clipPath id={clipBlue}><circle cx="40" cy="47" r="22" /></clipPath>
        <clipPath id={clipCoral}><circle cx="64" cy="64" r="22" /></clipPath>
      </defs>
      <circle cx="40" cy="47" r="22" fill="#3E5BFF" />
      <circle cx="64" cy="64" r="22" fill="#FF5A36" />
      <g clip-path={`url(#${clipBlue})`}><circle cx="64" cy="64" r="22" fill="#3E2036" /></g>
      <circle cx="88" cy="81" r="22" fill="#FFB42E" />
      <g clip-path={`url(#${clipCoral})`}><circle cx="88" cy="81" r="22" fill="#FF400A" /></g>
    </svg>
  );
}

// C2 wordmark — Bricolage Grotesque 800 lowercase "puck" + three relay dots.
// The WOFF2 is subset to p,u,c,k so the whole face is ~1 KB. Dots are real
// elements (not a text ellipsis): coral -> amber -> blue, decreasing in size.
export function BrandWordmark(props) {
  return (
    <span class={`brand-wordmark ${props.class || ''}`} role="img" aria-label="Puck">
      <span class="brand-wordmark-text">puck</span>
      <span class="brand-wordmark-dots" aria-hidden="true"><i /><i /><i /></span>
    </span>
  );
}

// Backwards-compatible alias for older call sites.
export function PuckAvatar(props) {
  return <BrandMark size={props.size || 26} />;
}

// Group identity: uploaded logo when present, otherwise a compact initial chip in the group colour.
export function GroupLogo(props) {
  const size = () => props.size || 20;
  const initial = () => (props.group?.name || '?').trim().slice(0, 1) || '?';
  return (
    <span class={`group-logo ${props.class || ''}`} style={{ width: `${size()}px`, height: `${size()}px`, 'font-size': `${Math.max(9, size() * 0.46)}px` }}>
      <Show when={props.group?.logoUrl} fallback={
        <span class="group-logo-fallback" style={{ background: props.group?.color || 'var(--accent)' }}>{initial()}</span>
      }>
        <img src={props.group.logoUrl} alt="" width={size()} height={size()} loading="lazy" />
      </Show>
    </span>
  );
}

export function ToastStack(props) {
  return (
    <div class="toast-stack" aria-live="polite">
      <For each={props.toasts}>
        {(t) => (
          <div class={`toast toast-${t.kind || 'ok'}`}>
            <Icon name={t.kind === 'error' ? 'AlertTriangle' : 'CheckCircle2'} size={15} />
            <span>{t.text}</span>
            <button class="toast-x" onClick={() => props.dismiss?.(t.id)} aria-label="关闭提示"><Icon name="X" size={13} /></button>
          </div>
        )}
      </For>
    </div>
  );
}

/**
 * Global custom tooltip for every native `title` attribute.
 *
 * Native browser tooltips look like OS chrome (square, monospace-ish, no branding) and are
 * inconsistent across platforms. On first hover/focus we move the text from `title` to
 * `data-tip` (suppressing the native bubble) and render one shared styled tooltip instead.
 * This upgrades every existing `title=` across the whole product without touching 200+
 * call sites. Keyboard focus shows it only for :focus-visible; scroll/click/resize hide it.
 */
export function GlobalTooltip() {
  const [tip, setTip] = createSignal(null);
  let tipEl;
  let active = null;
  let showTimer = 0;

  const clearTimer = () => { if (showTimer) { clearTimeout(showTimer); showTimer = 0; } };
  const hide = () => { clearTimer(); active = null; setTip(null); };

  const place = (text, el) => {
    if (!el.isConnected) return;
    const r = el.getBoundingClientRect();
    setTip({ text, top: -9999, left: -9999, placement: 'top', ready: false });
    requestAnimationFrame(() => {
      if (!tipEl) return;
      const tw = tipEl.offsetWidth, th = tipEl.offsetHeight;
      const vw = window.innerWidth, vh = window.innerHeight;
      let left = r.left + r.width / 2 - tw / 2;
      left = Math.max(8, Math.min(left, vw - tw - 8));
      let top = r.top - th - 8;
      let placement = 'top';
      if (top < 8) { top = r.bottom + 8; placement = 'bottom'; }
      if (top + th > vh - 8) top = Math.max(8, vh - th - 8);
      setTip((cur) => (cur && cur.text === text ? { ...cur, top, left, placement, ready: true } : cur));
    });
  };

  const tipElementFor = (target) => {
    if (!(target instanceof Element)) return null;
    const el = target.closest('[title], [data-tip]');
    if (!el || el.closest('.app-tooltip')) return null;
    return el;
  };

  // Move native title → data-tip once (also catches title attrs re-added by a re-render).
  const acquire = (el) => {
    const native = el.getAttribute('title');
    if (native && native.trim()) {
      if (!el.getAttribute('data-tip')) el.setAttribute('data-tip', native.trim());
      el.removeAttribute('title');
    }
    return (el.getAttribute('data-tip') || '').trim();
  };

  const schedule = (el) => {
    const text = acquire(el);
    if (!text) { hide(); return; }
    if (active && active !== el) { clearTimer(); active = null; setTip(null); }
    if (active === el) return;
    active = el;
    clearTimer();
    showTimer = setTimeout(() => { showTimer = 0; if (active === el) place(text, el); }, 320);
  };

  onMount(() => {
    const onOver = (e) => {
      const el = tipElementFor(e.target);
      if (!el) { if (active) hide(); return; }
      if (el === active) return;
      schedule(el);
    };
    const onOut = (e) => {
      if (!active) return;
      const to = e.relatedTarget;
      if (to instanceof Node && active.contains(to)) return;
      if (to instanceof Element && to.closest('[title], [data-tip]')) return;
      hide();
    };
    const onFocus = (e) => {
      const el = tipElementFor(e.target);
      if (!el) return;
      if (e.target instanceof Element && !e.target.matches(':focus-visible')) return;
      schedule(el);
    };
    const onBlur = (e) => { if (active && e.target === active) hide(); };
    const onAway = () => { if (active) hide(); };
    const onKey = (e) => { if (e.key === 'Escape' && active) hide(); };
    document.addEventListener('mouseover', onOver, true);
    document.addEventListener('mouseout', onOut, true);
    document.addEventListener('focusin', onFocus, true);
    document.addEventListener('focusout', onBlur, true);
    document.addEventListener('mousedown', onAway, true);
    document.addEventListener('keydown', onKey, true);
    window.addEventListener('scroll', onAway, true);
    window.addEventListener('resize', onAway);
    onCleanup(() => {
      clearTimer();
      document.removeEventListener('mouseover', onOver, true);
      document.removeEventListener('mouseout', onOut, true);
      document.removeEventListener('focusin', onFocus, true);
      document.removeEventListener('focusout', onBlur, true);
      document.removeEventListener('mousedown', onAway, true);
      document.removeEventListener('keydown', onKey, true);
      window.removeEventListener('scroll', onAway, true);
      window.removeEventListener('resize', onAway);
    });
  });

  return (
    <Portal>
      <Show when={tip()}>
        {(t) => (
          <div ref={(el) => { tipEl = el; }} class={`app-tooltip is-${t().placement} ${t().ready ? 'is-on' : ''}`}
            role="tooltip" style={{ left: `${t().left}px`, top: `${t().top}px` }}>{t().text}</div>
        )}
      </Show>
    </Portal>
  );
}

export function Modal(props) {
  onMount(() => {
    const onKey = (e) => { if (e.key === 'Escape' && !document.querySelector('.trace-drawer-root, .io-zoom-root')) props.onClose?.(); };
    window.addEventListener('keydown', onKey);
    onCleanup(() => window.removeEventListener('keydown', onKey));
  });
  // Render modals into <body> via Portal: `.view` uses a transform animation (fadeUp),
  // which would otherwise become the containing block for position:fixed backdrops and
  // clip the modal to the view area (repo/MCP/skill dialogs became cut off / unscrollable).
  return (
    <Portal>
      <div class="modal-backdrop" onMouseDown={(e) => { if (e.target === e.currentTarget) props.onClose?.(); }}>
        <div class={`modal ${props.className || ''}`} style={{ 'max-width': `${props.width || 560}px` }} role="dialog" aria-modal="true" aria-label={props.title}>
          <div class="modal-head">
            <div>
              <h2>{props.title}</h2>
              <Show when={props.subtitle}><p>{props.subtitle}</p></Show>
            </div>
            <button class="icon-btn" onClick={() => props.onClose?.()} aria-label="关闭"><Icon name="X" size={17} /></button>
          </div>
          <div class="modal-body">{props.children}</div>
        </div>
      </div>
    </Portal>
  );
}

/**
 * Shared custom select: same look and keyboard behaviour as the task project picker.
 * options: [{ value, label, disabled? }] (or a function returning them).
 * The menu is portalled so it is never clipped by a scroll container / modal.
 */
export function SelectMenu(props) {
  const [open, setOpen] = createSignal(false);
  const [pos, setPos] = createSignal(null);
  let triggerEl;
  let menuEl;
  const norm = createMemo(() => {
    const raw = typeof props.options === 'function' ? props.options() : props.options;
    return (raw || []).map((o) => (o && typeof o === 'object' && 'value' in o)
      ? { value: o.value, label: o.label ?? String(o.value), disabled: !!o.disabled }
      : { value: o, label: String(o) });
  });
  const selected = () => norm().find((o) => String(o.value) === String(props.value ?? ''));
  // Restore focus to the trigger once the menu has closed. When the owning row
  // is re-rendered reactively (e.g. the auto-rule list keyed by object
  // identity), the original trigger node is replaced; fall back to the trigger
  // that took its place (same aria-label) after the DOM update has flushed.
  const refocusTrigger = () => {
    if (triggerEl?.isConnected) { triggerEl.focus({ preventScroll: true }); return; }
    const label = triggerEl?.getAttribute('aria-label');
    if (!label) return;
    const matches = [...document.querySelectorAll('.sm-trigger')].filter((el) => el.getAttribute('aria-label') === label);
    if (matches.length === 1) matches[0].focus({ preventScroll: true });
  };
  const close = (refocus = false) => { setOpen(false); if (refocus) setTimeout(refocusTrigger, 0); };
  const place = () => {
    const r = triggerEl.getBoundingClientRect();
    const opts = norm();
    const want = Math.max(Math.round(r.width), props.menuMinWidth || 150);
    const width = Math.min(want, Math.max(180, window.innerWidth - 16));
    const maxH = Math.min(320, Math.max(64, opts.length * 32 + 8));
    let left = Math.max(8, Math.min(r.left, window.innerWidth - width - 8));
    let top = r.bottom + 5;
    if (top + maxH > window.innerHeight - 8 && r.top - maxH - 5 > 8) top = r.top - maxH - 5;
    setPos({ left, top, width, maxHeight: maxH });
  };
  // Only scroll the menu itself. Native scrollIntoView() also scrolls ancestor
  // scroll containers (e.g. the modal body / rules list), which fires the
  // document scroll handler below and immediately closes the menu on mobile.
  const scrollOptionIntoView = (el) => {
    if (!el || !menuEl) return;
    const mr = menuEl.getBoundingClientRect();
    const er = el.getBoundingClientRect();
    if (er.top < mr.top) menuEl.scrollTop -= (mr.top - er.top) + 4;
    else if (er.bottom > mr.bottom) menuEl.scrollTop += (er.bottom - mr.bottom) + 4;
  };
  const focusCurrent = () => queueMicrotask(() => {
    const first = menuEl?.querySelector('.sm-option.is-on') || menuEl?.querySelector('.sm-option:not(:disabled)');
    first?.focus?.({ preventScroll: true });
    scrollOptionIntoView(first);
  });
  const openMenu = () => { if (props.disabled) return; place(); setOpen(true); focusCurrent(); };
  const toggle = () => { if (open()) close(); else openMenu(); };
  const choose = (o) => { if (o.disabled) return; props.onChange?.(o.value); close(true); };
  const move = (dir) => {
    const items = [...(menuEl?.querySelectorAll('.sm-option:not(:disabled)') || [])];
    if (!items.length) return;
    const i = items.indexOf(document.activeElement);
    const n = (i + dir + items.length) % items.length;
    items[n].focus({ preventScroll: true });
    scrollOptionIntoView(items[n]);
  };
  const onTriggerKey = (e) => {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); if (!open()) openMenu(); else move(e.key === 'ArrowDown' ? 1 : -1); }
    else if (e.key === 'Escape' && open()) { e.preventDefault(); e.stopPropagation(); close(true); }
  };
  const onMenuKey = (e) => {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); e.stopPropagation(); move(e.key === 'ArrowDown' ? 1 : -1); }
    else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close(true); }
  };
  onMount(() => {
    const onDocDown = (e) => { if (!open()) return; if (triggerEl?.contains(e.target) || menuEl?.contains(e.target)) return; setOpen(false); };
    const onScroll = (e) => { if (open() && !menuEl?.contains(e.target)) setOpen(false); };
    const onResize = () => { if (open()) setOpen(false); };
    document.addEventListener('mousedown', onDocDown, true);
    document.addEventListener('scroll', onScroll, true);
    window.addEventListener('resize', onResize);
    onCleanup(() => { document.removeEventListener('mousedown', onDocDown, true); document.removeEventListener('scroll', onScroll, true); window.removeEventListener('resize', onResize); });
  });
  return (
    <div class={`sm-select ${props.class || ''} ${open() ? 'is-open' : ''}`}>
      <button ref={(el) => { triggerEl = el; }} type="button" class="sm-trigger" disabled={props.disabled} aria-haspopup="listbox" aria-expanded={open()} aria-label={props.ariaLabel || props.label || props.title || '选择'} title={props.title}
        onClick={toggle} onKeyDown={onTriggerKey}>
        <span class="sm-value">{selected()?.label ?? props.placeholder ?? '请选择'}</span>
        <Icon name="ChevronDown" size={props.iconSize || 14} class="sm-chev" />
      </button>
      <Show when={open()}>
        <Portal>
          <div ref={(el) => { menuEl = el; }} class="sm-menu" role="listbox" aria-label={props.ariaLabel || props.label || '选项'} style={{ left: `${pos()?.left || 0}px`, top: `${pos()?.top || 0}px`, width: `${pos()?.width || 150}px`, 'max-height': `${pos()?.maxHeight || 280}px` }} onKeyDown={onMenuKey}>
            <For each={norm()}>{(o) => {
              const on = () => String(o.value) === String(props.value ?? '');
              return (
                <button type="button" role="option" class={`sm-option ${on() ? 'is-on' : ''}`} aria-selected={on()} disabled={o.disabled} onClick={() => choose(o)}>
                  <span>{o.label}</span>
                  <Show when={on()}><Icon name="Check" size={13} /></Show>
                </button>
              );
            }}</For>
          </div>
        </Portal>
      </Show>
    </div>
  );
}

export function ConfirmModal(props) {
  return (
    <Modal title={props.title} subtitle={props.subtitle} onClose={props.onClose} width={props.width || 470}>
      <Show when={props.children}><div class="confirm-text">{props.children}</div></Show>
      <div class="modal-actions">
        <span class="modal-note" />
        <div class="modal-actions-right">
          <button class="btn btn-ghost" onClick={() => props.onClose?.()} disabled={props.busy}>取消</button>
          <button class={`btn ${props.danger ? 'btn-danger' : 'btn-primary'}`} onClick={() => props.onConfirm?.()} disabled={props.busy}>
            <Show when={props.busy}><Icon name="LoaderCircle" size={15} class="spin" /></Show>
            {props.confirmLabel || '确认'}
          </button>
        </div>
      </div>
    </Modal>
  );
}

export function Toggle(props) {
  return (
    <div class={`toggle-row ${props.disabled ? 'is-disabled' : ''}`}>
      <span class="toggle-text"><b>{props.label}</b><Show when={props.hint}><em>{props.hint}</em></Show></span>
      <button type="button" role="switch" aria-checked={Boolean(props.checked)} aria-label={props.label} class={`switch ${props.checked ? 'is-on' : ''}`}
        onClick={() => !props.disabled && props.onChange?.(!props.checked)} disabled={props.disabled}>
        <span />
      </button>
    </div>
  );
}

export function TinyVerdict(props) {
  const v = () => verdictOf(props.text);
  return (
    <Switch fallback={<span class="verdict verdict-pending"><Icon name="Circle" size={11} /> 待运行</span>}>
      <Match when={v() === 'pass'}><span class="verdict verdict-pass"><Icon name="CheckCircle2" size={12} /> PASS</span></Match>
      <Match when={v() === 'fail'}><span class="verdict verdict-fail"><Icon name="AlertTriangle" size={12} /> FAIL</span></Match>
      <Match when={props.text}><span class="verdict verdict-pending"><Icon name="MinusCircle" size={12} /> 已记录</span></Match>
    </Switch>
  );
}

export function KindBadge(props) {
  return <span class={`cap-badge ${props.class || ''}`}>{props.children}</span>;
}
