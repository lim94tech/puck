// Full-page artifact reader at #/preview/<taskCode>?artifact=<artifactId>.
// Designed for share links: opens rendered Markdown directly.
import { createEffect, createMemo, createSignal, For, onCleanup, Show } from 'solid-js';
import { Icon } from '../components/icons.jsx';
import { EmptyState, ErrorBox, Markdown, PuckAvatar, Spinner, fileIcon, kindLabel } from '../components/ui.jsx';
import { fmtDateTime, fmtSize, getJson, previewHref, taskHref, useApi, withGroup } from '../lib/api.js';

const IMAGE_EXTS = ['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'bmp', 'avif'];

function extOf(name) {
  return String(name || '').toLowerCase().split('?')[0].split('.').pop() || '';
}

export function isImageArtifact(meta) {
  if (!meta) return false;
  if (meta.kind === 'image') return true;
  return IMAGE_EXTS.includes(extOf(meta.name || meta.path));
}

function isJsonArtifact(meta) {
  if (!meta) return false;
  return ['json', 'jsonc'].includes(extOf(meta.name || meta.path));
}

export function isMarkdownArtifact(meta) {
  if (!meta) return false;
  if (meta.kind === 'markdown') return true;
  return ['md', 'markdown'].includes(extOf(meta.name || meta.path));
}

export function PreviewPage(props) {
  const code = () => props.parsed().code || '';
  const artifactParam = () => props.parsed().artifactId || null;
  const routeGroup = () => props.parsed().group || null;

  const taskApi = useApi(() => (code() ? withGroup(`/api/tasks/${encodeURIComponent(code())}`, routeGroup()) : null), 0);
  const task = () => taskApi.data()?.task || null;
  const artifacts = () => taskApi.data()?.artifacts || [];
  const group = () => routeGroup() || task()?.group_id || '';

  const [selectedId, setSelectedId] = createSignal(null);

  // Resolve the artifact id: explicit ?artifact= wins, else first deliverable.
  createEffect(() => {
    const p = artifactParam();
    if (p) { setSelectedId(p); return; }
    const list = taskApi.data()?.artifacts;
    if (list) {
      const first = list.find((a) => a.category === 'deliverable') || list[0];
      setSelectedId(first?.id || null);
    }
  });

  const selected = createMemo(() => artifacts().find((a) => a.id === selectedId()) || null);

  const [art, setArt] = createSignal(null);
  const [artErr, setArtErr] = createSignal(null);
  const [artLoading, setArtLoading] = createSignal(false);

  const isImage = () => isImageArtifact(selected());

  // Fetch artifact body (JSON for text-ish artifacts; images are loaded via <img>).
  createEffect(() => {
    const id = selectedId();
    const c = code();
    const loaded = task();
    if (!id || !loaded || isImage()) {
      setArt(null); setArtErr(null); setArtLoading(false);
      return;
    }
    let alive = true;
    setArt(null); setArtErr(null); setArtLoading(true);
    getJson(withGroup(`/api/tasks/${encodeURIComponent(c)}/artifacts/${encodeURIComponent(id)}`, group()))
      .then((d) => { if (alive) { setArt(() => d); setArtLoading(false); } })
      .catch((e) => { if (alive) { setArtErr(e?.message || '读取文件失败'); setArtLoading(false); } });
    onCleanup(() => { alive = false; });
  });

  const meta = () => art()?.artifact || selected();
  // JSON reports are machine-readable; pretty-print them in the reader instead of one long line.
  const prettyContent = createMemo(() => {
    const c = art()?.content;
    if (typeof c !== 'string' || !isJsonArtifact(meta())) return c;
    try { return JSON.stringify(JSON.parse(c), null, 2); } catch { return c; }
  });
  const fileName = () => meta()?.name || meta()?.path || '交付物';
  const size = () => art()?.size ?? meta()?.size ?? 0;
  // Scheduled executions have no task card: the reader is opened from a schedule's
  // execution record, so hide the internal task code and lead back to 定时任务.
  const scheduled = () => Boolean(task()?.scheduleId);
  const scheduleName = () => task()?.scheduleName || '定时任务';
  const workbenchHref = () => (scheduled() ? '#/schedules' : taskHref(code(), group()));
  const backHref = () => {
    if (taskApi.error() && !task()) return '#/';
    if (scheduled()) return '#/schedules';
    return withGroup(`#/tasks/${encodeURIComponent(code())}?tab=artifacts`, group());
  };
  const downloadHref = () => withGroup(`/api/tasks/${encodeURIComponent(code())}/artifacts/${encodeURIComponent(selectedId())}?download=1`, group());
  const imageSrc = () => withGroup(`/api/tasks/${encodeURIComponent(code())}/artifacts/${encodeURIComponent(selectedId())}`, group());
  const orderedArtifacts = () => [...artifacts()].sort((a, b) => (a.category === 'deliverable' ? 0 : 1) - (b.category === 'deliverable' ? 0 : 1));

  createEffect(() => {
    const t = task();
    const f = fileName();
    document.title = t ? `${f} · ${scheduled() ? scheduleName() : t.code} · Puck` : '交付物预览 · Puck';
  });
  onCleanup(() => { document.title = 'Puck · 工作台'; });

  const loadingBody = () => !isImage() && (artLoading() || (!art() && !artErr()));

  return (
    <div class="preview-page">
      <header class="reader-bar">
        <div class="reader-bar-inner">
          <div class="reader-bar-left">
            <a class="reader-brand" href="#/" title="返回 Puck 工作台">
              <PuckAvatar size={28} />
              <span>Puck</span>
            </a>
            <span class="reader-bar-sep" />
            <a class="reader-back" href={backHref()} aria-label={scheduled() ? '返回定时任务' : '返回任务'} title={scheduled() ? '返回定时任务' : '返回任务'}><Icon name="ArrowLeft" size={15} /> {scheduled() ? '返回定时任务' : '返回任务'}</a>
            <a class="reader-back" href="#/artifacts" title="打开产物库"><Icon name="Layers" size={14} /> 产物库</a>
          </div>
          <div class="reader-bar-mid">
            <div class="reader-file">
              <span class="reader-file-ico">{fileIcon(meta()?.kind || 'file')}</span>
              <div class="reader-file-text">
                <b title={fileName()}>{taskApi.loading() && !task() ? '加载中…' : fileName()}</b>
                <span>
                  <Show when={task()}>
                    <span class="mono">{scheduled() ? '定时任务' : task().code}</span> · {task().title}
                    <span class="reader-dot">·</span>
                  </Show>
                  {fmtSize(size())}
                  <span class="reader-dot">·</span>
                  {kindLabel(meta()?.kind || 'file')}
                  <Show when={art()?.truncated}><span class="reader-dot">·</span> 已截断预览</Show>
                </span>
              </div>
            </div>
          </div>
          <div class="reader-bar-actions">
            <a class="btn btn-ghost btn-sm reader-btn" href={workbenchHref()} aria-label={scheduled() ? '查看执行记录' : '打开工作台'} title={scheduled() ? '查看执行记录' : '打开工作台'}><Icon name={scheduled() ? 'CalendarClock' : 'LayoutDashboard'} size={14} /> {scheduled() ? '执行记录' : '打开工作台'}</a>
            <Show when={selectedId()}>
              <a class="btn btn-primary btn-sm reader-btn" href={downloadHref()} download><Icon name="Download" size={14} /> 下载原件</a>
            </Show>
          </div>
        </div>
      </header>

      <main class="reader-main">
        <Show when={task() || taskApi.loading()} fallback={
          <div class="reader-error">
            <div class="reader-error-ico"><Icon name="AlertTriangle" size={26} /></div>
            <div class="reader-error-code">404</div>
            <h1>找不到这份交付物</h1>
            <p>{taskApi.error() || '任务可能已被删除，或链接里的任务编号有误。'}</p>
            <div class="reader-error-actions">
              <a class="btn btn-primary" href="#/"><Icon name="LayoutDashboard" size={15} /> 回到工作台</a>
              <a class="btn btn-ghost" href="#/tasks"><Icon name="ListTodo" size={15} /> 全部任务</a>
            </div>
          </div>
        }>
          <Show when={task()} fallback={<div class="reader-loading"><Spinner label="加载交付物…" /></div>}>
            <div class="reader-head">
              <div class="reader-eyebrow">
                <span class="mono">{scheduled() ? '定时任务' : task().code}</span>
                <span class="reader-eyebrow-sep">·</span>
                <span>{meta()?.category === 'verification' ? '验收留档' : '交付物预览'}</span>
                <Show when={meta()?.category === 'verification'}>
                  <span class="cap-badge is-soft"><Icon name="ShieldCheck" size={10} /> {meta()?.role === 'tester' ? 'Tester 验收' : meta()?.role === 'reviewer' ? 'Reviewer 审核' : '验收记录'}</span>
                </Show>
              </div>
              <h1 class="reader-title">{fileName()}</h1>
              <div class="reader-meta">
                <span><Icon name="FileText" size={13} /> {kindLabel(meta()?.kind || 'file')}</span>
                <span><Icon name="HardDrive" size={13} /> {fmtSize(size())}</span>
                <Show when={meta()?.created_at}><span><Icon name="Clock3" size={13} /> {fmtDateTime(meta().created_at)}</span></Show>
                <a class="reader-meta-link" href={workbenchHref()}>
                  <Show when={!scheduled()} fallback={<><span class="mono">定时任务</span> · {scheduleName()}</>}>
                    <span class="mono">{task().code}</span> · {task().title}
                  </Show>
                  <Icon name="ChevronRight" size={12} />
                </a>
              </div>
              <Show when={meta()?.path && meta()?.name && meta().path !== meta().name}>
                <div class="reader-path mono"><Icon name="FolderOpen" size={12} /> {meta().path}</div>
              </Show>
              <Show when={meta()?.path === 'verification/report.json' && !scheduled()}>
                <div class="reader-report-hint"><Icon name="ShieldCheck" size={13} /> 这是平台校验用的机器可读报告；结构化阅读请看 <a href={withGroup(`#/tasks/${encodeURIComponent(task().code)}?tab=verify`, group())}>任务详情 · 验证 tab</a>。</div>
              </Show>
            </div>

            <Show when={selectedId()} fallback={
              <div class="reader-paper is-empty">
                <EmptyState icon={<Icon name="FileText" size={20} />} title={scheduled() ? '本次执行还没有可预览的交付物' : '本任务还没有可预览的交付物'}
                  action={<div class="empty-actions"><a class="btn btn-primary btn-sm" href={workbenchHref()}><Icon name={scheduled() ? 'CalendarClock' : 'LayoutDashboard'} size={14} /> {scheduled() ? '执行记录' : '打开工作台'}</a></div>}>
                  交付物生成后会出现在这里，并可通过链接直接打开。
                </EmptyState>
              </div>
            }>
              <article class={`reader-paper ${meta()?.kind === 'markdown' || isMarkdownArtifact(meta()) ? 'is-markdown' : ''}`}>
                <Show when={isImage()}>
                  <div class="reader-image">
                    <img src={imageSrc()} alt={meta()?.name || '交付物图片'} />
                  </div>
                </Show>
                <Show when={!isImage()}>
                  <Show when={loadingBody()}>
                    <div class="reader-loading"><Spinner label="读取文件…" /></div>
                  </Show>
                  <Show when={artErr()}>
                    <ErrorBox message={artErr()} onRetry={() => { const id = selectedId(); setSelectedId(null); queueMicrotask(() => setSelectedId(id)); }} />
                    <div class="reader-error-actions">
                      <a class="btn btn-ghost btn-sm" href={downloadHref()} download><Icon name="Download" size={14} /> 下载原件</a>
                      <a class="btn btn-ghost btn-sm" href={workbenchHref()}><Icon name="LayoutDashboard" size={14} /> 打开工作台</a>
                    </div>
                  </Show>
                  <Show when={art() && !artErr()}>
                    <Show when={art().content === null || art().content === undefined} fallback={
                      <Show when={isMarkdownArtifact(meta())} fallback={<pre class="reader-pre">{prettyContent()}</pre>}>
                        <Markdown class="reader-md">{art().content}</Markdown>
                      </Show>
                    }>
                      <div class="reader-binary">
                        <div class="reader-binary-ico">{fileIcon(meta()?.kind || 'file')}</div>
                        <h3>此文件为二进制格式，无法在浏览器内直接预览</h3>
                        <p>{art().note || '请在本地下载后查看。'} 文件大小 {fmtSize(art().size ?? size())}。</p>
                        <a class="btn btn-primary" href={downloadHref()} download><Icon name="Download" size={15} /> 下载原件</a>
                      </div>
                    </Show>
                  </Show>
                  <Show when={art()?.truncated}>
                    <div class="reader-truncated"><Icon name="AlertTriangle" size={13} /> 内容过长，仅展示前 400,000 字符；完整内容请下载原件。</div>
                  </Show>
                </Show>
              </article>
            </Show>

            <Show when={orderedArtifacts().length > 0}>
              <section class="reader-related">
                <div class="reader-related-head">
                  <span class="reader-related-title"><Icon name="Layers" size={14} /> {scheduled() ? '本次执行交付物' : '本任务文件'}</span>
                  <span class="reader-related-sub">{scheduled() ? scheduleName() : task().code} · 共 {orderedArtifacts().length} 个 · 点击切换预览</span>
                </div>
                <div class="reader-related-list">
                  <For each={orderedArtifacts()}>
                    {(a) => (
                      <a class={`reader-related-item ${a.id === selectedId() ? 'is-on' : ''}`}
                        href={previewHref(task().code, a.id, group())}>
                        <span class={`reader-rel-ico ${a.category === 'verification' ? 'is-verify' : ''}`}>
                          {a.category === 'verification' ? <Icon name="ShieldCheck" size={15} /> : fileIcon(a.kind)}
                        </span>
                        <span class="reader-rel-body">
                          <b>{a.path || a.name}</b>
                          <em>
                            {a.category === 'verification'
                              ? (a.role === 'tester' ? 'Tester 验收记录' : a.role === 'reviewer' ? 'Reviewer 审核记录' : '验收记录')
                              : kindLabel(a.kind)} · {fmtSize(a.size)}
                          </em>
                        </span>
                        <Show when={a.id === selectedId()}><span class="reader-rel-current">正在预览</span></Show>
                        <Icon name="ChevronRight" size={14} />
                      </a>
                    )}
                  </For>
                </div>
              </section>
            </Show>

            <footer class="reader-foot">
              <span>Puck · 交付物阅读页 · {scheduled() ? '定时任务' : task().code}</span>
              <span>{scheduled() ? '文件保存在任务隔离工作区；执行记录与交付物保留在定时任务中。' : '所有文件保存在任务隔离工作区；签收时以当前版本为准。'}</span>
            </footer>
          </Show>
        </Show>
      </main>
    </div>
  );
}
