// 反馈板：平台级反馈池（跨工作空间共享）→ 排期/处理 → 转入平台自己的迭代空间（目标由平台隐含配置，用户不选）。
import { createEffect, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import { Icon } from '../components/icons.jsx';
import { EmptyState, ErrorBox, Modal, PageHead, Panel, SelectMenu, Spinner } from '../components/ui.jsx';
import { deleteJson, fmtRelative, postJson, putJson, taskHref, useApi } from '../lib/api.js';

const CATS = [['bug', 'Bug'], ['ux', '体验'], ['idea', '功能建议'], ['other', '其他']];
const CAT_LABEL = Object.fromEntries(CATS);
const STATUSES = [['open', '待处理'], ['planned', '已排期'], ['in_progress', '迭代中'], ['done', '已完成'], ['wontfix', '暂不做']];
const STATUS_LABEL = Object.fromEntries(STATUSES);
const STATUS_TONE = { open: 'is-warn', planned: 'is-soft', in_progress: 'is-custom', done: 'is-default', wontfix: 'is-muted' };
const FILTERS = [['all', '全部'], ...STATUSES];
const VIEWS = [
  { id: 'card', label: '卡片', icon: 'LayoutGrid', hint: '卡片视图，完整查看描述' },
  { id: 'list', label: '列表', icon: 'List', hint: '紧凑列表，一屏看更多' },
];
const VIEW_KEY = 'puck.feedback.view';
const VIEW_IDS = VIEWS.map((v) => v.id);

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

function FeedbackItem(props) {
  const it = () => props.item;
  const busy = () => props.acting === it().id;
  return (
    <article class={`fb-item ${props.view === 'card' ? 'fb-item-card' : 'fb-item-row'}`}>
      <div class="fb-item-main">
        <div class="fb-item-head">
          <span class={`fb-cat is-${it().category}`}>{CAT_LABEL[it().category] || it().category}</span>
          <b class="fb-item-title">{it().title}</b>
          <span class={`cap-badge ${STATUS_TONE[it().status] || 'is-soft'}`}>{STATUS_LABEL[it().status] || it().status}</span>
        </div>
        <Show when={it().detail}><div class="fb-item-detail" title={it().detail}>{it().detail}</div></Show>
        <div class="fb-item-meta">
          <span>{fmtRelative(it().created_at)}</span>
          <Show when={it().origin_group_name}><span class="fb-origin" title="反馈来源工作空间">来自 {it().origin_group_name}</span></Show>
          <Show when={it().page}><span class="mono fb-page" title={it().page}>{it().page}</span></Show>
        </div>
      </div>
      <div class="fb-item-actions">
        <SelectMenu value={it().status} disabled={busy()} onChange={(v) => props.onStatus(it(), v)} options={STATUSES.map((s) => ({ value: s[0], label: s[1] }))} title="更新处理状态" ariaLabel="更新处理状态" />
        <Show when={!it().task_code} fallback={
          <button type="button" class="btn btn-ghost btn-sm" title={it().task_group_name ? `任务所在工作空间：${it().task_group_name}` : ''} onClick={() => props.navigate?.(taskHref(it().task_code, it().task_group_id || it().group_id))}>
            查看迭代任务 <span class="mono fb-task-code">{it().task_code}</span>
          </button>
        }>
          <button type="button" class="btn btn-primary btn-sm" disabled={busy()} onClick={() => props.onToTask(it())} title="转为平台迭代任务（自动归入平台迭代空间）">
            <Show when={busy()} fallback={<Icon name="Sparkles" size={13} />}><Icon name="LoaderCircle" size={13} class="spin" /></Show> 转为迭代任务
          </button>
        </Show>
        <button type="button" class="icon-btn fb-del" title="删除" aria-label="删除反馈" disabled={busy()} onClick={() => props.onRemove(it())}><Icon name="Trash2" size={14} /></button>
      </div>
    </article>
  );
}

export function FeedbackView(props) {
  const api = useApi('/api/feedback', () => props.groupEpoch ?? 0);
  const data = () => api.data() || { items: [], counts: [] };
  const items = () => data().items || [];
  const [title, setTitle] = createSignal('');
  const [detail, setDetail] = createSignal('');
  const [category, setCategory] = createSignal('ux');
  const [busy, setBusy] = createSignal(false);
  const [acting, setActing] = createSignal(null);
  const [err, setErr] = createSignal('');
  const [composeOpen, setComposeOpen] = createSignal(false);
  const [catOpen, setCatOpen] = createSignal(false);
  let catWrap;
  // Convert confirmation: the platform target space/project is an implicit, fixed mapping
  // owned by the platform (settings); ordinary users never pick it here.
  const [convertItem, setConvertItem] = createSignal(null);
  const [convBusy, setConvBusy] = createSignal(false);
  const [convErr, setConvErr] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal('all');
  const [q, setQ] = createSignal('');
  const [view, setView] = createSignal(readPref(VIEW_KEY, 'card', VIEW_IDS));

  const count = (st) => {
    if (st === 'all') return items().length;
    const row = (data().counts || []).find((x) => x.status === st);
    const fromApi = row ? Number(row.n) || 0 : 0;
    if (fromApi > 0) return fromApi;
    return items().filter((x) => x.status === st).length;
  };
  const filtered = () => {
    const term = q().trim().toLowerCase();
    const st = statusFilter();
    return items().filter((it) => {
      if (st !== 'all' && it.status !== st) return false;
      if (!term) return true;
      return `${it.title || ''}\n${it.detail || ''}`.toLowerCase().includes(term);
    });
  };
  const noItems = () => items().length === 0;
  const hasFilter = () => statusFilter() !== 'all' || !!q().trim();
  const clearFilters = () => { setStatusFilter('all'); setQ(''); };
  const changeView = (id) => { setView(id); savePref(VIEW_KEY, id); };
  const openCompose = () => { setErr(''); setCatOpen(false); setComposeOpen(true); };
  const closeCompose = () => { if (busy()) return; setComposeOpen(false); setCatOpen(false); setErr(''); };
  onMount(() => {
    const onDocClick = (e) => { if (catOpen() && catWrap && !catWrap.contains(e.target)) setCatOpen(false); };
    document.addEventListener('mousedown', onDocClick);
    onCleanup(() => document.removeEventListener('mousedown', onDocClick));
  });
  let titleInput;
  createEffect(() => { if (composeOpen()) titleInput?.focus(); });

  async function submit() {
    if (!detail().trim() && !title().trim()) { setErr('请填写标题或描述'); return; }
    if (busy()) return;
    setBusy(true); setErr('');
    try {
      await postJson('/api/feedback', { title: title().trim(), detail: detail().trim(), category: category(), page: location.hash || '#/' });
      setTitle(''); setDetail(''); clearFilters(); setComposeOpen(false); props.toast?.('已提交反馈');
      api.refetch();
    } catch (e) { setErr(e?.message || '提交失败'); }
    finally { setBusy(false); }
  }

  async function setStatus(item, status) {
    setActing(item.id);
    try { await putJson(`/api/feedback/${item.id}`, { status }); api.refetch(); }
    catch (e) { props.toast?.(e?.message || '更新失败', 'error'); }
    finally { setActing(null); }
  }
  function openConvert(item) {
    if (acting() || item?.task_code) return;
    setConvErr('');
    setConvertItem(item);
  }
  function closeConvert() {
    if (convBusy()) return;
    setConvertItem(null); setConvErr('');
  }
  async function submitConvert() {
    const item = convertItem();
    if (!item || convBusy()) return;
    setConvBusy(true); setConvErr('');
    try {
      const r = await postJson(`/api/feedback/${item.id}/to-task`);
      props.toast?.(`已转为平台迭代任务${r.task?.code ? ` ${r.task.code}` : ''}`);
      setConvertItem(null);
      api.refetch();
      if (r.task?.code) props.navigate?.(taskHref(r.task.code, r.task.group_id || item.group_id));
    } catch (e) { setConvErr(e?.message || '转为任务失败'); }
    finally { setConvBusy(false); }
  }
  async function remove(item) {
    if (!window.confirm(`删除反馈「${item.title}」？`)) return;
    setActing(item.id);
    try { await deleteJson(`/api/feedback/${item.id}`); api.refetch(); }
    catch (e) { props.toast?.(e?.message || '删除失败', 'error'); }
    finally { setActing(null); }
  }

  return (
    <div class="view feedback-view">
      <PageHead title="反馈" desc="Bug、体验问题与功能建议；全工作空间共享。">
        <button type="button" class="btn btn-primary" onClick={openCompose}><Icon name="Plus" size={15} /> 提个反馈</button>
      </PageHead>

      <div class="fb-main">
        <Show when={items().length > 0}>
          <section class="card artlib-bar fb-toolbar" aria-label="反馈筛选与展现方式">
            <div class="fb-toolbar-row">
              <div class="filter-row fb-status-chips" role="group" aria-label="按状态筛选">
                <For each={FILTERS}>
                  {([key, label]) => (
                    <button type="button" class={`filter-pill ${statusFilter() === key ? 'is-on' : ''}`} aria-pressed={statusFilter() === key} onClick={() => setStatusFilter(key)}>
                      {label}<span>{count(key)}</span>
                    </button>
                  )}
                </For>
              </div>
              <div class="fb-toolbar-tools">
                <div class="artlib-search">
                  <Icon name="Search" size={15} />
                  <input type="search" placeholder="搜标题或描述…" aria-label="搜索反馈" value={q()} onInput={(e) => setQ(e.currentTarget.value)} />
                  <Show when={q()}>
                    <button type="button" class="artlib-search-x" aria-label="清空搜索" onClick={() => setQ('')}><Icon name="X" size={13} /></button>
                  </Show>
                </div>
                <div class="artlib-viewswitch" role="group" aria-label="展现形式">
                  <For each={VIEWS}>
                    {(v) => (
                      <button type="button" class={view() === v.id ? 'is-on' : ''} aria-pressed={view() === v.id} aria-label={v.label} title={v.hint} onClick={() => changeView(v.id)}>
                        <Icon name={v.icon} size={15} /><span>{v.label}</span>
                      </button>
                    )}
                  </For>
                </div>
              </div>
            </div>
            <Show when={hasFilter()}>
              <div class="artlib-bar-meta">
                <span aria-live="polite"><b>{filtered().length}</b> / {items().length} 条反馈（已筛选）</span>
                <button type="button" class="artlib-clear" onClick={clearFilters}><Icon name="X" size={12} /> 清空筛选</button>
              </div>
            </Show>
          </section>
        </Show>

        <Show when={api.loading() && !api.data()} fallback={
          <Show when={api.error()} fallback={
            <Show when={filtered().length > 0} fallback={
              <Panel class="fb-empty-panel">
                <EmptyState
                  icon={<Icon name={noItems() ? 'Lightbulb' : 'Search'} size={20} />}
                  title={noItems() ? '还没有反馈' : '没有匹配的反馈'}
                  action={<Show when={!noItems()}><button type="button" class="btn btn-ghost btn-sm" onClick={clearFilters}><Icon name="X" size={13} /> 清空筛选</button></Show>}
                >
                  {noItems() ? '发现 Bug、体验问题或想要的功能？写一条，可直接转为迭代任务。' : '换个关键词或状态筛选试试。'}
                </EmptyState>
              </Panel>
            }>
              <Show when={view() === 'card'} fallback={
                <Panel class="fb-list-panel">
                  <div class="fb-items">
                    <For each={filtered()}>{(it) => <FeedbackItem item={it} view="list" acting={acting()} onStatus={setStatus} onToTask={openConvert} onRemove={remove} navigate={props.navigate} />}</For>
                  </div>
                </Panel>
              }>
                <div class="fb-cards">
                  <For each={filtered()}>{(it) => <FeedbackItem item={it} view="card" acting={acting()} onStatus={setStatus} onToTask={openConvert} onRemove={remove} navigate={props.navigate} />}</For>
                </div>
              </Show>
            </Show>
          }>
            <ErrorBox message={api.error()} onRetry={api.refetch} />
          </Show>
        }>
          <Panel class="fb-loading-panel"><Spinner /></Panel>
        </Show>
      </div>

      <Show when={composeOpen()}>
        <Modal title="提个反馈" onClose={closeCompose} width={560}>
          <div class="feedback-view fb-compose-modal">
            <div class="fb-form">
              <div class="fb-row">
                <label class="fb-field">
                  <span>一句话标题 <em>可选</em></span>
                  <input ref={titleInput} type="text" maxlength="80" placeholder="一句话概括问题或建议" value={title()} onInput={(e) => setTitle(e.currentTarget.value)} />
                </label>
                <div class="fb-field fb-cat-field" ref={(el) => { catWrap = el; }} onKeyDown={(e) => { if (e.key === 'Escape' && catOpen()) { e.preventDefault(); e.stopPropagation(); setCatOpen(false); } }}>
                  <span>类型</span>
                  <div class={`fb-select ${catOpen() ? 'is-open' : ''}`}>
                    <button type="button" class="fb-select-trigger" aria-haspopup="listbox" aria-expanded={catOpen()} aria-label="反馈类型" onClick={() => setCatOpen((v) => !v)}>
                      <span>{CAT_LABEL[category()] || '其他'}</span>
                      <Icon name="ChevronDown" size={14} class="fb-select-chev" />
                    </button>
                    <Show when={catOpen()}>
                      <div class="fb-select-menu" role="listbox" aria-label="反馈类型">
                        <For each={CATS}>{(c) => (
                          <button type="button" role="option" aria-selected={category() === c[0]} class={`fb-select-option ${category() === c[0] ? 'is-on' : ''}`} onClick={() => { setCategory(c[0]); setCatOpen(false); }}>
                            <span>{c[1]}</span>
                            <Show when={category() === c[0]}><Icon name="Check" size={13} /></Show>
                          </button>
                        )}</For>
                      </div>
                    </Show>
                  </div>
                </div>
              </div>
              <label class="fb-field">
                <span>详细描述</span>
                <textarea rows={5} placeholder="在哪个页面？做了什么、实际怎样、期望怎样？" value={detail()} onInput={(e) => setDetail(e.currentTarget.value)} />
              </label>
              <Show when={err()}><div class="form-warn"><Icon name="AlertTriangle" size={14} /> {err()}</div></Show>
              <div class="fb-modal-actions">
                <button type="button" class="btn btn-ghost" onClick={closeCompose} disabled={busy()}>取消</button>
                <button type="button" class="btn btn-primary" onClick={submit} disabled={busy()}>
                  <Show when={busy()} fallback={<Icon name="Send" size={14} />}><Icon name="LoaderCircle" size={14} class="spin" /></Show> 提交反馈
                </button>
              </div>
            </div>
          </div>
        </Modal>
      </Show>

      <Show when={convertItem()}>
        <Modal title="转为平台迭代任务" onClose={closeConvert} width={520}>
          <div class="feedback-view fb-compose-modal fb-convert-modal">
            <div class="fb-form">
              <div class="fb-convert-source">
                <b>{convertItem().title}</b>
                <span>来源工作空间：{convertItem().origin_group_name || '—'}</span>
              </div>
              <p class="field-hint">反馈是平台级输入，将自动归入平台自己的迭代空间，由平台团队统一安排处理；无需选择工作空间或项目。</p>
              <Show when={convErr()}><div class="form-warn"><Icon name="AlertTriangle" size={14} /> {convErr()}</div></Show>
              <div class="fb-modal-actions">
                <button type="button" class="btn btn-ghost" onClick={closeConvert} disabled={convBusy()}>取消</button>
                <button type="button" class="btn btn-primary" onClick={submitConvert} disabled={convBusy()}>
                  <Show when={convBusy()} fallback={<Icon name="Sparkles" size={14} />}><Icon name="LoaderCircle" size={14} class="spin" /></Show> 转为迭代任务
                </button>
              </div>
            </div>
          </div>
        </Modal>
      </Show>
    </div>
  );
}
