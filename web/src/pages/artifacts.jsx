// 产物库：当前工作空间所有任务的交付文件与验收留档。
// 支持 卡片 / 列表 / 按任务 三种展现形式；点击任意产物在右侧面板内预览（不跳页）。
import { createEffect, createMemo, createSignal, For, Match, onCleanup, onMount, Show, Switch } from 'solid-js';
import { Portal } from 'solid-js/web';
import { Icon } from '../components/icons.jsx';
import { EmptyState, ErrorBox, Markdown, PageHead, SelectMenu, StatusPill, fileIcon, kindLabel } from '../components/ui.jsx';
import { fmtDateTime, fmtRelative, fmtSize, getJson, previewHref as artifactPreviewHref, taskHref as artifactTaskHref, useApi, withGroup } from '../lib/api.js';
import { isImageArtifact, isMarkdownArtifact } from './preview.jsx';

const CAT_LABEL = { deliverable: '交付物', verification: '验收记录' };
const ROLE_LABEL = { reviewer: 'Reviewer 审核', tester: 'Tester 验收' };
const VIEW_KEY = 'puck.artifacts.view';
const SORT_KEY = 'puck.artifacts.sort';

const VIEWS = [
  { id: 'grid', label: '卡片', icon: 'LayoutGrid', hint: '卡片画廊，突出文件类型与来源' },
  { id: 'list', label: '列表', icon: 'List', hint: '紧凑列表，一屏看更多' },
  { id: 'group', label: '按任务', icon: 'ListTree', hint: '按所属任务分组浏览' },
];
const SORTS = [
  { id: 'new', label: '最新优先' },
  { id: 'old', label: '最早优先' },
  { id: 'name', label: '文件名 A→Z' },
  { id: 'size', label: '体积从大到小' },
];
const VIEW_IDS = VIEWS.map((v) => v.id);
const SORT_IDS = SORTS.map((s) => s.id);
// 首屏有界渲染：不同视图的每页条数。group 视图按“任务块”分页（见 groupPages）。
const PAGE_SIZE = { grid: 24, list: 36 };
const GROUP_PAGE_ITEMS = 36;

function readPref(key, fallback, allowed) {
  try {
    if (typeof window === 'undefined') return fallback;
    const v = window.localStorage.getItem(key);
    if (v && allowed.includes(v)) return v;
  } catch { /* localStorage unavailable */ }
  return fallback;
}
function savePref(key, value) {
  try { window.localStorage.setItem(key, value); } catch { /* ignore */ }
}
// 手机（≤640）且用户从未显式选过视图时，默认用更紧凑的列表；显式保存过偏好（哪怕是 grid）则一律尊重。
function defaultViewForViewport() {
  try {
    if (typeof window !== 'undefined' && window.matchMedia?.('(max-width: 640px)').matches) return 'list';
  } catch { /* matchMedia unavailable */ }
  return 'grid';
}

const KNOWN_KINDS = ['markdown', 'text', 'code', 'image', 'slides', 'sheet', 'document', 'file'];
const toneClass = (a) => `artlib-k-${KNOWN_KINDS.includes(a.kind) ? a.kind : 'file'}`;
const roleLabel = (a) => ROLE_LABEL[a.role] || '验收记录';
const initialOf = (name) => (String(name || '').trim().slice(0, 1) || '—').toUpperCase();
const extOf = (a) => {
  const m = /\.([A-Za-z0-9]+)$/.exec(a.name || a.path || '');
  return m ? m[1].toLowerCase() : (KNOWN_KINDS.includes(a.kind) ? a.kind : 'file');
};
const catLabel = (c) => CAT_LABEL[c] || c || '产物';


// ---------------------------------------------------------------------------
// 右侧预览面板：点击产物后原地展开，不跳页；Esc / 遮罩 / 关闭按钮收起。
// ---------------------------------------------------------------------------
function ArtifactPreviewPanel(props) {
  const a = () => props.artifact;
  let closeBtn;
  let scrollEl;
  let triggerEl = null;
  const [detail, setDetail] = createSignal(null);
  const [error, setError] = createSignal(null);
  const [loading, setLoading] = createSignal(false);
  const [nonce, setNonce] = createSignal(0);
  const [shareOpen, setShareOpen] = createSignal(false);
  let shareBtn = null;

  const isImage = () => isImageArtifact(a());
  const isMarkdown = () => isMarkdownArtifact(a());
  const previewHref = () => artifactPreviewHref(a().task_code, a().id, a().task_group_id);
  const shareUrl = () => {
    const u = a().preview_url;
    if (u && /^https?:\/\//.test(u)) return u;
    try { return new URL(previewHref(), window.location.href).href; } catch { return previewHref(); }
  };
  const taskHref = () => artifactTaskHref(a().task_code, a().task_group_id);

  createEffect(() => {
    const art = a();
    nonce();
    if (isImageArtifact(art)) { setDetail(null); setError(null); setLoading(false); return; }
    let alive = true;
    setDetail(null); setError(null); setLoading(true);
    getJson(withGroup(`/api/tasks/${encodeURIComponent(art.task_code)}/artifacts/${encodeURIComponent(art.id)}`, art.task_group_id))
      .then((d) => { if (alive) { setDetail(d); setLoading(false); } })
      .catch((e) => { if (alive) { setError(e?.message || '读取文件失败'); setLoading(false); } });
    onCleanup(() => { alive = false; });
  });

  createEffect(() => {
    a().id;
    if (scrollEl) scrollEl.scrollTop = 0;
  });

  onMount(() => {
    triggerEl = props.trigger || (document.activeElement instanceof HTMLElement ? document.activeElement : null);
    const prevOverflow = document.body.style.overflow;
    document.body.style.overflow = 'hidden';
    queueMicrotask(() => closeBtn?.focus?.());
    const onKey = (e) => {
      if (e.key === 'Escape') {
        if (shareOpen()) return; // 分享弹窗自己的 Esc 处理只关闭弹窗
        e.preventDefault(); props.onClose?.();
      }
    };
    window.addEventListener('keydown', onKey);
    onCleanup(() => {
      window.removeEventListener('keydown', onKey);
      document.body.style.overflow = prevOverflow;
      if (triggerEl && triggerEl.isConnected) triggerEl.focus?.({ preventScroll: true });
    });
  });

  const trapFocus = (e) => {
    if (e.key !== 'Tab') return;
    const nodes = Array.from(e.currentTarget.querySelectorAll('button:not([disabled]), a[href], [tabindex]:not([tabindex="-1"])'))
      .filter((el) => el.offsetWidth > 0 || el.offsetHeight > 0);
    if (!nodes.length) return;
    const first = nodes[0];
    const last = nodes[nodes.length - 1];
    if (e.shiftKey && document.activeElement === first) { e.preventDefault(); last.focus(); }
    else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first.focus(); }
  };

  const pos = () => (props.index >= 0 ? `${props.index + 1} / ${props.total}` : `— / ${props.total}`);
  const hasPrev = () => props.index > 0;
  const hasNext = () => props.index >= 0 && props.index < props.total - 1;

  return (
    <Portal>
      <div class="artlib-pv-root">
        <div class="artlib-pv-backdrop" aria-hidden="true" onClick={() => props.onClose?.()} />
        <aside class="artlib-pv" role="dialog" aria-modal="true" aria-labelledby="artlib-pv-title" aria-describedby="artlib-pv-desc" onKeyDown={trapFocus}>
          <header class="artlib-pv-head">
            <div class="artlib-pv-titlerow">
              <span class={`artlib-pv-ico ${toneClass(a())}`}>{fileIcon(a().kind || 'file')}</span>
              <div class="artlib-pv-headtext">
                <div class="artlib-pv-kicker">
                  <span class="artlib-pv-code">{a().task_code}</span>
                  <span class={`artlib-pv-tag ${a().category === 'verification' ? 'is-ver' : ''}`}>{catLabel(a().category)}</span>
                  <span>{a().category === 'verification' ? roleLabel(a()) : kindLabel(a().kind || 'file')}</span>
                  <span>{fmtSize(a().size)}</span>
                  <span>{fmtDateTime(a().created_at)}</span>
                </div>
                <h2 class="artlib-pv-title" id="artlib-pv-title">{a().name}</h2>
                <div class="artlib-pv-desc" id="artlib-pv-desc">
                  <a class="artlib-pv-tasklink" href={taskHref()} title="打开任务">{a().task_title} <Icon name="ChevronRight" size={12} /></a>
                  <span class="artlib-pv-pathtext">{a().requester_name || '—'} · {a().path}</span>
                </div>
              </div>
              <button type="button" class="artlib-pv-close" aria-label="关闭预览" title="关闭（Esc）"
                ref={(el) => { closeBtn = el; }} onClick={() => props.onClose?.()}><Icon name="X" size={18} /></button>
            </div>
          </header>

          <div class="artlib-pv-body" ref={(el) => { scrollEl = el; }}>
            <Show when={isImage()} fallback={
              <div class="artlib-pv-content">
                <Show when={error()}>
                  <div class="artlib-pv-error" role="alert">
                    <Icon name="TriangleAlert" size={18} />
                    <div><b>读取文件失败</b><p>{error()}</p></div>
                    <button type="button" class="btn btn-ghost btn-sm" onClick={() => setNonce((n) => n + 1)}>重试</button>
                  </div>
                </Show>
                <Show when={!error() && loading() && !detail()}>
                  <div class="artlib-pv-loading"><Icon name="LoaderCircle" size={16} class="spin" /> 读取产物内容…</div>
                </Show>
                <Show when={detail()}>
                  {(d) => (
                    <>
                      <Show when={d().content !== null && d().content !== undefined} fallback={
                        <div class="artlib-pv-binary">
                          <div class="artlib-pv-binary-ico">{fileIcon(a().kind || 'file')}</div>
                          <h3>此文件为二进制格式，无法在浏览器内直接预览</h3>
                          <p>{d().note || '请在本地下载后查看。'} 文件大小 {fmtSize(d().size ?? a().size)}。</p>
                          <a class="btn btn-primary btn-sm" href={a().download_url} download><Icon name="Download" size={14} /> 下载原件</a>
                        </div>
                      }>
                        <Show when={isMarkdown()} fallback={<pre class="artlib-pv-pre">{d().content}</pre>}>
                          <Markdown class="artlib-pv-md reader-md">{d().content}</Markdown>
                        </Show>
                      </Show>
                      <Show when={d().truncated}>
                        <div class="artlib-pv-truncated"><Icon name="TriangleAlert" size={13} /> 内容过长，仅展示前 400,000 字符；完整内容请下载原件。</div>
                      </Show>
                    </>
                  )}
                </Show>
              </div>
            }>
              <div class="artlib-pv-image"><img src={a().content_url} alt={a().name} /></div>
            </Show>
          </div>

          <footer class="artlib-pv-foot">
            <div class="artlib-pv-nav">
              <button type="button" class="artlib-pv-navbtn" disabled={!hasPrev()} aria-label="上一份产物" onClick={() => props.onStep?.(-1)}>
                <Icon name="ChevronLeft" size={15} /><span>上一份</span>
              </button>
              <span class="artlib-pv-pos">{pos()}</span>
              <button type="button" class="artlib-pv-navbtn" disabled={!hasNext()} aria-label="下一份产物" onClick={() => props.onStep?.(1)}>
                <span>下一份</span><Icon name="ChevronRight" size={15} />
              </button>
            </div>
            <div class="artlib-pv-actions">
              <button type="button" class="btn btn-ghost btn-sm artlib-share-open-btn" aria-haspopup="dialog" title="复制只读阅读页链接"
                ref={(el) => { shareBtn = el; }} onClick={() => setShareOpen(true)}><Icon name="Copy" size={14} /> 分享链接</button>
              <a class="btn btn-primary btn-sm" href={a().download_url} download><Icon name="Download" size={14} /> 下载原件</a>
            </div>
          </footer>
        </aside>
        <Show when={shareOpen()}>
          <ArtifactShareDialog artifact={a()} url={shareUrl()} returnTo={shareBtn} onClose={() => setShareOpen(false)} />
        </Show>
      </div>
    </Portal>
  );
}

// ---------------------------------------------------------------------------
// 链接分享弹窗：把只读阅读页地址复制给用户转发（不再用「独立阅读页」按钮跳走）。
// ---------------------------------------------------------------------------
function ArtifactShareDialog(props) {
  const a = () => props.artifact;
  let copyBtn;
  let urlInput;
  let returnFocus = null;
  const [copied, setCopied] = createSignal(false);
  const [copyErr, setCopyErr] = createSignal(null);

  onMount(() => {
    returnFocus = props.returnTo || (document.activeElement instanceof HTMLElement ? document.activeElement : null);
    queueMicrotask(() => copyBtn?.focus?.());
    const onKey = (e) => { if (e.key === 'Escape') { e.preventDefault(); props.onClose?.(); } };
    window.addEventListener('keydown', onKey);
    onCleanup(() => {
      window.removeEventListener('keydown', onKey);
      if (returnFocus && returnFocus.isConnected) returnFocus.focus?.({ preventScroll: true });
    });
  });

  const copy = async () => {
    let done = false;
    try {
      if (navigator.clipboard?.writeText) { await navigator.clipboard.writeText(props.url); done = true; }
    } catch { /* fall back to execCommand below */ }
    if (!done) {
      try {
        urlInput?.focus();
        urlInput?.select();
        done = !!document.execCommand?.('copy');
      } catch { done = false; }
    }
    if (done) { setCopied(true); setCopyErr(null); }
    else { setCopied(false); setCopyErr('自动复制失败，请选中链接后手动复制（⌘/Ctrl+C）。'); }
  };

  const trapFocus = (e) => {
    if (e.key !== 'Tab') return;
    const nodes = Array.from(e.currentTarget.querySelectorAll('button:not([disabled]), a[href], input:not([disabled])'))
      .filter((el) => el.offsetWidth > 0 || el.offsetHeight > 0);
    if (!nodes.length) return;
    const first = nodes[0];
    const last = nodes[nodes.length - 1];
    if (e.shiftKey && document.activeElement === first) { e.preventDefault(); last.focus(); }
    else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first.focus(); }
  };

  return (
    <Portal>
      <div class="artlib-share-backdrop" onMouseDown={(e) => { if (e.target === e.currentTarget) props.onClose?.(); }}>
        <div class="artlib-share-modal" role="dialog" aria-modal="true" aria-labelledby="artlib-share-title" aria-describedby="artlib-share-desc" onKeyDown={trapFocus}>
          <div class="artlib-share-head">
            <div>
              <h2 id="artlib-share-title">分享产物链接</h2>
              <p id="artlib-share-desc">只读链接，打开即可查看这份产物。</p>
            </div>
            <button type="button" class="artlib-share-x" aria-label="关闭分享" title="关闭（Esc）"
              onClick={() => props.onClose?.()}><Icon name="X" size={17} /></button>
          </div>
          <div class="artlib-share-body">
            <div class="artlib-share-file">
              <span class={`artlib-share-ico ${toneClass(a())}`}>{fileIcon(a().kind || 'file')}</span>
              <div class="artlib-share-filetext">
                <b>{a().name}</b>
                <span>{a().task_code} · {a().task_title}</span>
              </div>
              <span class="artlib-share-ro">只读</span>
            </div>
            <label class="artlib-share-label" for="artlib-share-url">分享链接</label>
            <div class="artlib-share-linkrow">
              <input id="artlib-share-url" class="artlib-share-url" type="text" readonly value={props.url}
                aria-label="只读阅读页分享链接" ref={(el) => { urlInput = el; }}
                onFocus={(e) => e.currentTarget.select()} />
              <button type="button" class="btn btn-primary btn-sm artlib-share-copy" ref={(el) => { copyBtn = el; }} onClick={copy}>
                <Icon name={copied() ? 'Check' : 'Copy'} size={14} /> {copied() ? '已复制' : '复制链接'}
              </button>
            </div>
            <Show when={copied()}>
              <div class="artlib-share-status is-ok" role="status"><Icon name="Check" size={13} /> 已复制到剪贴板</div>
            </Show>
            <Show when={copyErr()}>
              <div class="artlib-share-status is-err" role="alert"><Icon name="TriangleAlert" size={13} /> {copyErr()}</div>
            </Show>
            <div class="artlib-share-foot">
              <a class="artlib-share-open" href={props.url} target="_blank" rel="noopener"><Icon name="ExternalLink" size={13} /> 在新标签页打开链接</a>
              <button type="button" class="btn btn-ghost btn-sm" onClick={() => props.onClose?.()}>完成</button>
            </div>
          </div>
        </div>
      </div>
    </Portal>
  );
}

// ---------------------------------------------------------------------------
// 卡片视角
// ---------------------------------------------------------------------------
function ArtifactCard(props) {
  const a = () => props.a;
  const previewHref = () => artifactPreviewHref(a().task_code, a().id, a().task_group_id);
  const taskHref = () => artifactTaskHref(a().task_code, a().task_group_id);
  return (
    <article class={`artlib-card ${toneClass(a())} ${a().category === 'verification' ? 'is-ver' : ''}`}>
      <div class="artlib-cover">
        <span class="artlib-cover-mark">{fileIcon(a().kind || 'file')}</span>
        <span class={`artlib-cat ${a().category === 'verification' ? 'is-ver' : ''}`}>{catLabel(a().category)}</span>
        <span class="artlib-cover-ext" aria-hidden="true">{extOf(a()).toUpperCase()}</span>
        <span class="artlib-cover-kind">
          {a().category === 'verification' ? `${roleLabel(a())} · ` : ''}{kindLabel(a().kind || 'file')}
        </span>
      </div>
      <div class="artlib-body">
        <h3 class="artlib-name-wrap">
          <a class="artlib-name" href={previewHref()} title={`预览 ${a().name}`} aria-haspopup="dialog"
            onClick={(e) => { if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return; e.preventDefault(); props.onPreview?.(a(), e.currentTarget); }}>{a().name}</a>
        </h3>
        <div class="artlib-path" title={a().path}>{a().path}</div>
        <div class="artlib-taskline">
          <a class="artlib-code" href={taskHref()} title={`打开任务 ${a().task_code}`}>{a().task_code}</a>
          <span class="artlib-tasktitle" title={a().task_title}>{a().task_title}</span>
        </div>
        <div class="artlib-meta">
          <span class="artlib-who"><span class="artlib-avatar">{initialOf(a().requester_name)}</span>{a().requester_name || '—'}</span>
          <span class="artlib-time">{fmtRelative(a().created_at)}</span>
          <span class="artlib-size">{fmtSize(a().size)}</span>
        </div>
      </div>
      <div class="artlib-foot">
        <a class="artlib-download" href={a().download_url} download title={`下载 ${a().name}`}
          onClick={(e) => e.stopPropagation()}><Icon name="ArrowDownToLine" size={13} /> 下载原件</a>
      </div>
    </article>
  );
}

// ---------------------------------------------------------------------------
// 列表 / 按任务 视角共用的一行
// ---------------------------------------------------------------------------
function ArtifactRow(props) {
  const a = () => props.a;
  const previewHref = () => artifactPreviewHref(a().task_code, a().id, a().task_group_id);
  const taskHref = () => artifactTaskHref(a().task_code, a().task_group_id);
  return (
    <div class={`artlib-row ${toneClass(a())} ${a().category === 'verification' ? 'is-ver' : ''}`} role="listitem">
      <span class="artlib-row-ico">{fileIcon(a().kind || 'file')}</span>
      <div class="artlib-row-main">
        <a class="artlib-name" href={previewHref()} title={`预览 ${a().name}`} aria-haspopup="dialog"
          onClick={(e) => { if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return; e.preventDefault(); props.onPreview?.(a(), e.currentTarget); }}>{a().name}</a>
        <span class="artlib-row-sub">
          <span class={`artlib-tag ${a().category === 'verification' ? 'is-ver' : ''}`}>{catLabel(a().category)}</span>
          {a().category === 'verification' ? roleLabel(a()) : kindLabel(a().kind || 'file')}
          <span class="artlib-row-path">· {a().path}</span>
        </span>
      </div>
      <div class="artlib-row-task">
        <a class="artlib-code" href={taskHref()} title={`打开任务 ${a().task_code}`}>{a().task_code}</a>
        <span class="artlib-tasktitle" title={a().task_title}>{a().task_title}</span>
      </div>
      <span class="artlib-size">{fmtSize(a().size)}</span>
      <span class="artlib-time">{fmtRelative(a().created_at)}</span>
      <a class="artlib-dl-ico" href={a().download_url} download aria-label={`下载 ${a().name}`} title="下载原件"><Icon name="ArrowDownToLine" size={15} /></a>
    </div>
  );
}

// ---------------------------------------------------------------------------
// 页面
// ---------------------------------------------------------------------------
export function ArtifactsView(props) {
  const api = useApi('/api/artifacts', () => props.groupEpoch ?? 0);
  const [cat, setCat] = createSignal('all');
  const [kind, setKind] = createSignal('all');
  const [q, setQ] = createSignal('');
  const [view, setView] = createSignal(readPref(VIEW_KEY, defaultViewForViewport(), VIEW_IDS));
  const [sort, setSort] = createSignal(readPref(SORT_KEY, 'new', SORT_IDS));
  const [page, setPage] = createSignal(1);
  const [selectedId, setSelectedId] = createSignal(null);
  let previewTrigger = null;

  const items = () => api.data()?.items || [];
  const countOf = (c) => (c === 'all' ? items().length : (api.data()?.byCategory || {})[c] || 0);
  const taskCount = () => new Set(items().map((it) => it.task_code)).size;
  const totalSize = () => items().reduce((sum, it) => sum + (Number(it.size) || 0), 0);

  const kindOptions = createMemo(() => {
    const counts = new Map();
    for (const it of items()) {
      const k = it.kind || 'other';
      counts.set(k, (counts.get(k) || 0) + 1);
    }
    return [...counts].map(([value, count]) => ({ value, count }));
  });

  const filtered = createMemo(() => {
    const term = q().trim().toLowerCase();
    const list = items().filter((it) => {
      if (cat() !== 'all' && it.category !== cat()) return false;
      if (kind() !== 'all' && (it.kind || 'other') !== kind()) return false;
      if (!term) return true;
      return `${it.name || ''} ${it.path || ''} ${it.task_code || ''} ${it.task_title || ''} ${it.requester_name || ''}`
        .toLowerCase().includes(term);
    });
    const compare = {
      new: (a, b) => (b.created_at || 0) - (a.created_at || 0),
      old: (a, b) => (a.created_at || 0) - (b.created_at || 0),
      name: (a, b) => String(a.name || '').localeCompare(String(b.name || ''), 'zh-Hans-CN'),
      size: (a, b) => (b.size || 0) - (a.size || 0),
    }[sort()] || ((a, b) => (b.created_at || 0) - (a.created_at || 0));
    return [...list].sort(compare);
  });

  const grouped = createMemo(() => {
    const groups = new Map();
    for (const a of filtered()) {
      const key = a.task_code || '—';
      if (!groups.has(key)) groups.set(key, { code: key, title: a.task_title, status: a.task_status, latest: 0, items: [], task_group_id: a.task_group_id });
      const g = groups.get(key);
      g.items.push(a);
      g.latest = Math.max(g.latest, a.created_at || 0);
    }
    return [...groups.values()].sort((x, y) => y.latest - x.latest);
  });

  // ---- 分页 / 加载更多 -----------------------------------------------------------------
  // grid: 24 张/页；list: 36 行/页；group: 以“任务块”为单位凑满约 36 份/页（单个任务过大时
  // 按序拆成“续”块，标题里显示 37–72 / 74 份产物，保证首屏不会一次铺开 74 行）。
  const pageSize = () => (view() === 'grid' ? PAGE_SIZE.grid : PAGE_SIZE.list);
  const groupPages = createMemo(() => {
    const pages = [];
    let cur = [];
    let curCount = 0;
    const flush = () => { if (cur.length) { pages.push(cur); cur = []; curCount = 0; } };
    for (const g of grouped()) {
      let offset = 0;
      while (offset < g.items.length) {
        if (curCount >= GROUP_PAGE_ITEMS) { flush(); continue; }
        const left = g.items.length - offset;
        // 小任务整块保留；当前页剩余空间放不下整块时，直接换页（避免把 6 份的小任务拆成两页）。
        if (curCount > 0 && left <= GROUP_PAGE_ITEMS - curCount) {
          cur.push({ ...g, items: g.items.slice(offset), offset, total: g.items.length });
          curCount += left;
          offset = g.items.length;
          continue;
        }
        if (curCount > 0 && left <= GROUP_PAGE_ITEMS && curCount + left > GROUP_PAGE_ITEMS) { flush(); continue; }
        // 大任务（如 PUCK-4 有 74 份）按当前页剩余空间切片，标题显示 1–29 / 74 份产物 之类的区间。
        const take = Math.min(left, GROUP_PAGE_ITEMS - curCount);
        cur.push({ ...g, items: g.items.slice(offset, offset + take), offset, total: g.items.length });
        curCount += take;
        offset += take;
      }
    }
    flush();
    return pages;
  });
  const visibleGroupPages = createMemo(() => groupPages().slice(0, page()));
  const visibleItems = createMemo(() => (view() === 'group' ? [] : filtered().slice(0, page() * pageSize())));
  const shownCount = createMemo(() => {
    if (view() === 'group') return visibleGroupPages().reduce((sum, pg) => sum + pg.reduce((s, g) => s + g.items.length, 0), 0);
    return Math.min(filtered().length, page() * pageSize());
  });
  const remainingCount = () => Math.max(0, filtered().length - shownCount());
  const loadMore = () => setPage((p) => p + 1);
  const groupCountLabel = (g) => (g.offset > 0 || g.items.length < g.total
    ? `${g.offset + 1}–${g.offset + g.items.length} / ${g.total} 份产物`
    : `${g.items.length} 份产物`);
  // 任一筛选 / 搜索 / 排序 / 视图切换后回到第一页；加载更多只改 page，不会触发这里。
  createEffect(() => { cat(); kind(); q(); sort(); view(); setPage(1); });

  const hasFilter = () => cat() !== 'all' || kind() !== 'all' || !!q().trim();
  const clearFilters = () => { setCat('all'); setKind('all'); setQ(''); };

  const changeView = (id) => { setView(id); savePref(VIEW_KEY, id); };
  const changeSort = (id) => { setSort(id); savePref(SORT_KEY, id); };

  const selected = createMemo(() => items().find((it) => it.id === selectedId()) || null);
  const selectedIndex = createMemo(() => filtered().findIndex((it) => it.id === selectedId()));
  const openPreview = (a, el) => {
    previewTrigger = el || (document.activeElement instanceof HTMLElement ? document.activeElement : null);
    setSelectedId(a.id);
  };
  const closePreview = () => setSelectedId(null);
  // 预览里“上一份/下一份”可以跨页：若下一份尚未加载，先把对应页补出来，关闭预览后它就在页面上。
  const ensureLoaded = (id) => {
    if (!id) return;
    if (view() === 'group') {
      const pages = groupPages();
      for (let i = 0; i < pages.length; i++) {
        if (pages[i].some((g) => g.items.some((it) => it.id === id))) {
          if (page() < i + 1) setPage(i + 1);
          break;
        }
      }
      return;
    }
    const idx = filtered().findIndex((it) => it.id === id);
    if (idx >= 0) setPage((p) => Math.max(p, Math.ceil((idx + 1) / pageSize())));
  };
  const stepPreview = (dir) => {
    const list = filtered();
    const i = list.findIndex((it) => it.id === selectedId());
    if (i < 0) return;
    const next = list[i + dir];
    if (next) { ensureLoaded(next.id); setSelectedId(next.id); }
  };

  return (
    <div class="view artlib-view">
      <PageHead
        title="产物库"
      />

      <Show when={api.data()} fallback={
        <Show when={api.error()} fallback={<div class="card artlib-loading"><span class="loading-row"><Icon name="LoaderCircle" size={16} class="spin" /><span>加载产物…</span></span></div>}>
          <ErrorBox message={api.error()} onRetry={api.refetch} />
        </Show>
      }>
        <div class="artlib-stats" role="group" aria-label="按产物分类筛选">
          <button type="button" class={`artlib-stat artlib-stat-all ${cat() === 'all' ? 'is-on' : ''}`}
            aria-pressed={cat() === 'all'} onClick={() => setCat('all')}>
            <span class="artlib-stat-top">
              <span class="artlib-stat-ico"><Icon name="Layers" size={17} /></span>
              <span class="artlib-stat-name">全部产物</span>
              <Show when={cat() === 'all'}><span class="artlib-stat-check"><Icon name="Check" size={12} strokeWidth={3} /></span></Show>
            </span>
            <span class="artlib-stat-num">{items().length}<em>份</em></span>
            <span class="artlib-stat-hint">覆盖 {taskCount()} 个任务 · 合计 {fmtSize(totalSize())}</span>
          </button>
          <button type="button" class={`artlib-stat artlib-stat-deliverable ${cat() === 'deliverable' ? 'is-on' : ''}`}
            aria-pressed={cat() === 'deliverable'} onClick={() => setCat('deliverable')}>
            <span class="artlib-stat-top">
              <span class="artlib-stat-ico"><Icon name="PackageCheck" size={17} /></span>
              <span class="artlib-stat-name">交付物</span>
              <Show when={cat() === 'deliverable'}><span class="artlib-stat-check"><Icon name="Check" size={12} strokeWidth={3} /></span></Show>
            </span>
            <span class="artlib-stat-num">{countOf('deliverable')}<em>份</em></span>
          </button>
          <button type="button" class={`artlib-stat artlib-stat-verification ${cat() === 'verification' ? 'is-on' : ''}`}
            aria-pressed={cat() === 'verification'} onClick={() => setCat('verification')}>
            <span class="artlib-stat-top">
              <span class="artlib-stat-ico"><Icon name="ShieldCheck" size={17} /></span>
              <span class="artlib-stat-name">验收记录</span>
              <Show when={cat() === 'verification'}><span class="artlib-stat-check"><Icon name="Check" size={12} strokeWidth={3} /></span></Show>
            </span>
            <span class="artlib-stat-num">{countOf('verification')}<em>份</em></span>
          </button>
        </div>

        <section class="card artlib-bar" aria-label="产物筛选与展现方式">
          <div class="artlib-bar-row">
            <div class="artlib-search">
              <Icon name="Search" size={15} />
              <input type="search" placeholder="搜产物名 / 任务编号 / 标题…" aria-label="搜索产物"
                value={q()} onInput={(e) => setQ(e.currentTarget.value)} />
              <Show when={q()}>
                <button type="button" class="artlib-search-x" aria-label="清空搜索" onClick={() => setQ('')}><Icon name="X" size={13} /></button>
              </Show>
            </div>
            <div class="artlib-field">
              <span>类型</span>
              <SelectMenu value={kind()} onChange={setKind} options={[{ value: 'all', label: '全部类型' }, ...kindOptions().map((o) => ({ value: o.value, label: `${o.value === 'other' ? '其他' : kindLabel(o.value)} · ${o.count}` }))]} ariaLabel="按文件类型筛选" />
            </div>
            <div class="artlib-field">
              <span>排序</span>
              <SelectMenu value={sort()} onChange={changeSort} options={SORTS.map((s) => ({ value: s.id, label: s.label }))} ariaLabel="排序方式" />
            </div>
            <div class="artlib-viewswitch" role="group" aria-label="展现形式">
              <For each={VIEWS}>
                {(v) => (
                  <button type="button" class={view() === v.id ? 'is-on' : ''} aria-pressed={view() === v.id}
                    aria-label={v.label} title={v.hint} onClick={() => changeView(v.id)}>
                    <Icon name={v.icon} size={15} /><span>{v.label}</span>
                  </button>
                )}
              </For>
            </div>
          </div>
          <div class="artlib-bar-meta">
            <span>
              <Show when={hasFilter()} fallback={<><b>{filtered().length}</b> 份产物</>}>
                <b>{filtered().length}</b> / {items().length} 份产物（已筛选）
              </Show>
            </span>
            <Show when={hasFilter()}>
              <button type="button" class="artlib-clear" onClick={clearFilters}><Icon name="X" size={12} /> 清空筛选</button>
            </Show>
          </div>
        </section>

        <Show when={filtered().length > 0} fallback={
          <div class="card artlib-empty">
            <EmptyState icon={<Icon name="FolderOpen" size={20} />}
              title={hasFilter() ? '没有匹配的产物' : '还没有产物'}
              action={<Show when={hasFilter()}><button type="button" class="btn btn-ghost btn-sm" onClick={clearFilters}>清空筛选</button></Show>}>
              {hasFilter() ? '换个关键词、类型或分类，或清空筛选再看。' : '任务产出交付文件或验收记录后，会自动汇总到这里；也可以去任务里新建一个任务。'}
            </EmptyState>
          </div>
        }>
          <Switch>
            <Match when={view() === 'grid'}>
              <div class="artlib-grid">
                <For each={visibleItems()}>{(a) => <ArtifactCard a={a} onPreview={openPreview} />}</For>
              </div>
            </Match>
            <Match when={view() === 'list'}>
              <div class="card artlib-list">
                <div class="artlib-list-head">
                  <span /><span>产物</span><span>所属任务</span><span>大小</span><span>更新时间</span><span />
                </div>
                <div role="list">
                  <For each={visibleItems()}>{(a) => <ArtifactRow a={a} onPreview={openPreview} />}</For>
                </div>
              </div>
            </Match>
            <Match when={view() === 'group'}>
              <div class="artlib-groups">
                <For each={visibleGroupPages()}>
                  {(pg) => (
                    <For each={pg}>
                      {(g) => (
                        <section class="card artlib-group" data-group-code={g.code} data-group-offset={g.offset}>
                          <div class="artlib-group-head">
                            <span class="artlib-group-code">{g.code}</span>
                            <h2 class="artlib-group-title" title={g.title}>{g.title}</h2>
                            <span class="artlib-group-count">{groupCountLabel(g)}</span>
                            <Show when={g.status}><StatusPill status={g.status} size="sm" /></Show>
                            <a class="artlib-group-link" href={artifactTaskHref(g.code, g.task_group_id)}>查看任务 <Icon name="ChevronRight" size={13} /></a>
                          </div>
                          <div class="artlib-list is-grouped" role="list">
                            <For each={g.items}>{(a) => <ArtifactRow a={a} onPreview={openPreview} />}</For>
                          </div>
                        </section>
                      )}
                    </For>
                  )}
                </For>
              </div>
            </Match>
          </Switch>
          <div class="artlib-pager" data-testid="artlib-pager" data-shown={shownCount()} data-total={filtered().length}>
            <span class="artlib-pager-meta" role="status" aria-live="polite">已显示 <b>{shownCount()}</b> / 共 <b>{filtered().length}</b> 份</span>
            <Show when={remainingCount() > 0} fallback={<span class="artlib-pager-done"><Icon name="Check" size={13} /> 已全部加载</span>}>
              <button type="button" class="btn btn-ghost btn-sm artlib-more-btn" data-testid="artlib-more" onClick={loadMore}>
                <Icon name="ChevronDown" size={14} /> 加载更多（剩余 {remainingCount()} 份）
              </button>
            </Show>
          </div>
        </Show>
      </Show>

      <Show when={selected()}>
        {(sel) => (
          <ArtifactPreviewPanel
            artifact={sel()}
            index={selectedIndex()}
            total={filtered().length}
            trigger={previewTrigger}
            onStep={stepPreview}
            onClose={closePreview}
          />
        )}
      </Show>
    </div>
  );
}
