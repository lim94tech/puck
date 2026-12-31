// Puck workbench shell rebuilt with SolidJS.
import { createEffect, createMemo, createSignal, For, Match, onCleanup, Show, Switch } from 'solid-js';
import { Icon } from './components/icons.jsx';
import { getJson, postJson, registerGroupUrlKeys, safeDecode, taskHref, useApi, useDebouncedTick, useHashRoute } from './lib/api.js';
import { BrandMark, BrandWordmark, GlobalTooltip, GroupLogo, Modal, SelectMenu, ToastStack } from './components/ui.jsx';
import { Dashboard } from './pages/dashboard.jsx';
import { ArchivedView, TasksView } from './pages/tasks.jsx';
import { RunningView } from './pages/running.jsx';
import { TodosView } from './pages/todos.jsx';
import { TaskDetailView } from './pages/task-detail.jsx';
import { SettingsView } from './pages/settings.jsx';
import { ToolsView, ReposView } from './pages/capabilities.jsx';
import { ProjectDetailView, ProjectsView } from './pages/projects.jsx';
import { UsageView } from './pages/usage.jsx';
import { FeedbackView } from './pages/feedback.jsx';
import { ArtifactsView } from './pages/artifacts.jsx';
import { PreviewPage } from './pages/preview.jsx';
import { SessionsView } from './pages/sessions.jsx';
import { SchedulesView, ScheduleEditorView } from './pages/schedules.jsx';
import { AgentsView } from './pages/agents.jsx';
import { PersonalView } from './pages/personal.jsx';

// Information architecture (2026-12-29):
//   总览（独立）
//   任务   → 待办 / 执行中 / 任务 / 已归档 / 定时任务
//   资源   → 项目 / 代码库 / 产物库 / 智能体（子 Agent + 工作流）/ 工具与技能
//   统计   → Session / 用量
//   空间设置 → 工作空间 / 运行策略 / 执行器与 Runtime
// 原设置页的子 tab 提升为侧栏子菜单；旧 /workflows、/capabilities?tab=… 链接保持可用。
const SETTINGS_NAV = [
  { key: 'settings-workspace', label: '工作空间', icon: 'FolderOpen', tab: 'workspace', path: '/settings?tab=workspace' },
  { key: 'settings-policy', label: '运行策略', icon: 'Zap', tab: 'policy', path: '/settings?tab=policy' },
  { key: 'settings-runtime', label: '执行器与 Runtime', icon: 'Cpu', tab: 'runtime', path: '/settings?tab=runtime' },
];
const SETTINGS_TABS = SETTINGS_NAV.map((s) => s.tab);
function settingsTabOf(route) {
  const raw = route?.initialTab;
  if (raw === 'group') return 'workspace';
  return SETTINGS_TABS.includes(raw) ? raw : 'workspace';
}

const NAV_GROUPS = [
  {
    title: '',
    items: [
      { key: 'dashboard', label: '总览', icon: 'LayoutDashboard', path: '/', match: (r) => r.name === 'dashboard' },
    ],
  },
  {
    title: '任务',
    icon: 'ListTodo',
    items: [
      { key: 'todos', label: '待办', icon: 'CircleDot', path: '/todos', match: (r) => r.name === 'todos' },
      { key: 'running', label: '执行中', icon: 'Activity', path: '/running', match: (r) => r.name === 'running' },
      { key: 'tasks', label: '任务', icon: 'ListTodo', path: '/tasks', match: (r) => r.name === 'tasks' || (r.name === 'task' && !r.fromArchived) },
      { key: 'archived', label: '已归档', icon: 'Archive', path: '/archived', match: (r) => r.name === 'archived' || (r.name === 'task' && r.fromArchived) },
      { key: 'schedules', label: '定时任务', icon: 'CalendarClock', path: '/schedules', match: (r) => r.name === 'schedules' || r.name === 'schedule-editor' },
    ],
  },
  {
    title: '资源',
    icon: 'LayoutGrid',
    items: [
      { key: 'projects', label: '项目', icon: 'Blocks', path: '/projects', match: (r) => r.name === 'projects' || r.name === 'project' },
      { key: 'repos', label: '代码库', icon: 'FolderGit2', path: '/repos', match: (r) => r.name === 'repos' },
      { key: 'artifacts', label: '产物库', icon: 'PackageCheck', path: '/artifacts', match: (r) => r.name === 'artifacts' },
      { key: 'agents', label: '智能体', icon: 'Bot', path: '/agents', match: (r) => r.name === 'agents' },
      { key: 'tools', label: '工具与技能', icon: 'Wrench', path: '/tools', match: (r) => r.name === 'tools' },
    ],
  },
  {
    title: '统计',
    icon: 'TrendingUp',
    items: [
      { key: 'sessions', label: 'Session', icon: 'Layers', path: '/sessions', match: (r) => r.name === 'sessions' },
      { key: 'usage', label: '用量', icon: 'Gauge', path: '/usage', match: (r) => r.name === 'usage' },
    ],
  },
  {
    title: '空间设置',
    icon: 'Settings',
    items: SETTINGS_NAV.map((s) => ({ key: s.key, label: s.label, icon: s.icon, path: s.path, match: (r) => r.name === 'settings' && settingsTabOf(r) === s.tab })),
  },
];

const NAV = NAV_GROUPS.flatMap((g) => g.items);
const UTIL_NAV = { key: 'feedback', label: '反馈', icon: 'Lightbulb', path: '/feedback', match: (p) => p.startsWith('/feedback') };
function activeNavKey(route) {
  if (route.name === 'feedback') return 'feedback';
  return NAV.find((n) => n.match?.(route))?.key || '';
}

// Sidebar group collapse state (persisted per browser). 总览 has no group header so it stays
// visible; navigating into a collapsed group auto-expands it, but collapsing the current group
// is respected until the route moves to another group.
const NAV_COLLAPSE_KEY = 'puck.nav.collapsed.v1';
const SIDEBAR_RAIL_KEY = 'puck.sidebar.rail.v1';
function readNavCollapsed() {
  try {
    if (typeof window === 'undefined') return {};
    const raw = window.localStorage.getItem(NAV_COLLAPSE_KEY);
    const v = raw ? JSON.parse(raw) : {};
    return v && typeof v === 'object' && !Array.isArray(v) ? v : {};
  } catch { return {}; }
}
function saveNavCollapsed(v) {
  try { if (typeof window !== 'undefined') window.localStorage.setItem(NAV_COLLAPSE_KEY, JSON.stringify(v)); } catch { /* ignore */ }
}
function readSidebarRail() {
  try { return typeof window !== 'undefined' && window.localStorage.getItem(SIDEBAR_RAIL_KEY) === '1'; } catch { return false; }
}
function saveSidebarRail(v) {
  try { if (typeof window !== 'undefined') window.localStorage.setItem(SIDEBAR_RAIL_KEY, v ? '1' : '0'); } catch { /* ignore */ }
}

const PAGE_TITLE = {
  dashboard: '总览', running: '执行中', tasks: '任务', archived: '已归档', todos: '待办', task: '任务详情', project: '项目详情', usage: '用量', feedback: '反馈', artifacts: '产物库', workflows: '工作流', agents: '智能体', tools: '工具与技能', projects: '项目', repos: '代码库', me: '个人管理',
  sessions: 'Session 运行时', schedules: '定时任务', 'schedule-editor': '定时任务', settings: '空间设置', preview: '交付物预览', notfound: '页面不存在',
};

function parseRoute(route) {
  const raw = String(route || '/');
  const qIndex = raw.indexOf('?');
  const pathPart = qIndex >= 0 ? raw.slice(0, qIndex) : raw;
  const queryPart = qIndex >= 0 ? raw.slice(qIndex + 1) : '';
  const q = new URLSearchParams(queryPart);
  const p = pathPart.replace(/\/+$/, '') || '/';
  if (p === '/') return { name: 'dashboard', query: q };
  // 已归档任务有独立入口；旧的 /tasks?status=archived 链接继续兼容，直接落到已归档页。
  if (p === '/tasks' && q.get('status') === 'archived') return { name: 'archived', legacyArchived: true, query: q };
  if (p === '/tasks') return { name: 'tasks', initialStatus: q.get('status') || null, query: q };
  if (p === '/running') return { name: 'running', query: q };
  if (p === '/archived') return { name: 'archived', query: q };
  if (p === '/todos') return { name: 'todos', query: q };
  let m = p.match(/^\/tasks\/([^/]+)$/);
  if (m) return { name: 'task', code: safeDecode(m[1]), initialTab: q.get('tab') || null, group: q.get('group') || null, fromProject: q.get('fromProject') || null, fromTodo: q.get('fromTodo') || null, fromArchived: q.get('fromArchived') || null, query: q };
  if (p === '/usage') return { name: 'usage', query: q };
  if (p === '/feedback') return { name: 'feedback', query: q };
  if (p === '/artifacts') return { name: 'artifacts', query: q };
  // 工作流已并入「资源 → 智能体」；旧 /workflows 链接落到智能体的工作流 tab。
  if (p === '/workflows') return { name: 'agents', initialTab: 'workflows', legacyWorkflows: true, query: q };
  // legacy: /capabilities?tab=… used to be one 能力 page; map each tab to its new first-class page
  if (p === '/capabilities') {
    const t = q.get('tab') || '';
    if (t === 'workflows') return { name: 'agents', initialTab: 'workflows', legacyWorkflows: true, query: q };
    if (t === 'roles') return { name: 'agents', initialTab: 'roles', query: q };
    if (t === 'repos') return { name: 'repos', query: q };
    return { name: 'tools', initialTab: t === 'skills' ? 'skills' : 'mcp', query: q };
  }
  if (p === '/agents') return { name: 'agents', initialTab: q.get('tab') === 'workflows' ? 'workflows' : 'roles', query: q };
  if (p === '/tools') return { name: 'tools', initialTab: q.get('tab') || null, query: q };
  if (p === '/projects') return { name: 'projects', query: q };
  if (p === '/me') return { name: 'me', query: q };
  m = p.match(/^\/projects\/([^/]+)$/);
  if (m) return { name: 'project', id: safeDecode(m[1]), query: q };
  if (p === '/repos') return { name: 'repos', query: q };
  // /runs 保留为旧链接兼容：统一落到 Session 运行时。
  if (p === '/runs') return { name: 'sessions', query: q };
  if (p === '/sessions') return { name: 'sessions', query: q };
  if (p === '/schedules/new') return { name: 'schedule-editor', scheduleId: null, templateKey: q.get('template') || null, query: q };
  m = p.match(/^\/schedules\/([^/]+)\/edit$/);
  if (m) return { name: 'schedule-editor', scheduleId: safeDecode(m[1]), templateKey: null, query: q };
  if (p === '/schedules') return { name: 'schedules', query: q };
  if (p === '/settings') return { name: 'settings', initialTab: q.get('tab') || null, query: q };
  m = p.match(/^\/preview\/([^/]+)(?:\/([^/]+))?$/);
  if (m) return { name: 'preview', code: safeDecode(m[1]), artifactId: q.get('artifact') || (m[2] ? safeDecode(m[2]) : null), group: q.get('group') || null, query: q };
  return { name: 'notfound', query: q };
}

export default function App() {
  const [route, navigate] = useHashRoute();
  const tick = useDebouncedTick();
  const parsed = createMemo(() => parseRoute(route()));
  // Canonicalize legacy URLs: #/tasks?status=archived → #/archived; #/workflows → #/agents?tab=workflows.
  createEffect(() => {
    if (parsed().legacyArchived) navigate('/archived');
    else if (parsed().legacyWorkflows) navigate('/agents?tab=workflows');
  });
  const [toasts, setToasts] = createSignal([]);
  const [groupEpoch, setGroupEpoch] = createSignal(0);
  const [newOpen, setNewOpen] = createSignal(false);
  const [groupMenuOpen, setGroupMenuOpen] = createSignal(false);
  const [navOpen, setNavOpen] = createSignal(false);
  const [newGroupOpen, setNewGroupOpen] = createSignal(false);
  const [switching, setSwitching] = createSignal(null);
  const [health, setHealth] = createSignal(null);
  const [navCollapsed, setNavCollapsed] = createSignal(readNavCollapsed());
  const [sidebarRail, setSidebarRail] = createSignal(readSidebarRail());
  function toggleSidebarRail() {
    setSidebarRail((v) => {
      const next = !v;
      saveSidebarRail(next);
      return next;
    });
  }
  const isNavCollapsed = (title) => Boolean(title && navCollapsed()[title]);
  function toggleNavGroup(title) {
    setNavCollapsed((cur) => {
      const next = { ...cur, [title]: !cur[title] };
      saveNavCollapsed(next);
      return next;
    });
  }
  let lastNavGroup = null;
  createEffect(() => {
    const key = activeNavKey(parsed());
    const grp = NAV_GROUPS.find((g) => g.title && g.items.some((i) => i.key === key));
    if (!grp) { lastNavGroup = null; return; }
    if (lastNavGroup === grp.title) return;
    lastNavGroup = grp.title;
    if (isNavCollapsed(grp.title)) {
      setNavCollapsed((cur) => {
        const next = { ...cur, [grp.title]: false };
        saveNavCollapsed(next);
        return next;
      });
    }
  });

  const renderTick = () => tick() + groupEpoch() * 100;
  // Workspace identity changes rarely; don't re-fetch/cancel it on every SSE tick. Under
  // slow mobile networks a >1s groups response could be cancelled by the next tick forever,
  // leaving the mobile header stuck on its "? 工作空间" fallback. Explicit refetch calls
  // (switch/create/menu-open/settings) keep it fresh; the fallback is neutral while loading.
  const groupsApi = useApi('/api/groups', () => groupEpoch());
  const overviewApi = useApi('/api/overview', renderTick);
  const groups = () => groupsApi.data()?.groups || [];
  const activeGroup = () => groups().find((g) => g.id === groupsApi.data()?.activeGroupId) || groupsApi.data()?.activeGroup || null;
  const chromeGroup = () => activeGroup() || { name: 'P', color: '#64748b' };
  // Slow/stalled mobile connections: retry workspace identity while we have none yet,
  // but don't tie it to the 1.5s SSE tick (which would cancel a >1s request repeatedly).
  createEffect(() => {
    if (groupsApi.data()) return;
    const timer = setInterval(() => groupsApi.refetch(), 4000);
    onCleanup(() => clearInterval(timer));
  });
  createEffect(() => registerGroupUrlKeys(groups()));
  const groupByKey = (key) => key ? groups().find((g) => g.id === key || (g.slug && g.slug === key)) || null : null;
  const activeGroupName = () => activeGroup()?.name || '工作空间';
  const activeCount = () => overviewApi.data()?.counts?.active || 0;
  const todoCount = () => overviewApi.data()?.counts?.todo || 0;
  const autoArchiveDays = () => {
    const n = Number(activeGroup()?.autoArchiveDays);
    return Number.isFinite(n) && n >= 1 && n <= 365 ? Math.round(n) : 7;
  };
  const ownerName = () => health()?.owner?.name || '本地用户';
  const ownerInitial = () => ownerName().trim().slice(0, 1) || '本';
  // ---- dynamic executor/runtime status (never hardcode "DSH ACP": the current group may use any mix) ----
  const EXEC_LABEL = { 'dsh-acp': 'DSH ACP', 'opencode-acp': 'opencode ACP', 'pi-rpc': 'pi RPC', 'codex-cli': 'Codex CLI' };
  const ROLE_LABEL = { main: '主 Agent', builder: 'Builder', reviewer: 'Reviewer', tester: 'Tester' };
  const roleExecs = () => health()?.roleExecutors || [];
  const execLabel = (id) => (health()?.executors || []).find((e) => e.id === id)?.label || EXEC_LABEL[id] || id || '执行器';
  const execsInUse = () => { const seen = []; for (const r of roleExecs()) { if (r.executor && !seen.includes(r.executor)) seen.push(r.executor); } return seen; };
  const execSummary = () => execsInUse().map(execLabel).join(' / ');
  const runtimeOnline = () => health()?.runtime?.online === true || health()?.runtime?.mode === 'embedded';
  const execTooltip = () => {
    const roles = roleExecs().map((r) => `${ROLE_LABEL[r.role] || r.role}=${execLabel(r.executor)}${r.model ? `（${r.model}）` : ''}`).join('；') || '未读取到角色配置';
    const rt = health()?.runtime || {};
    return `当前工作空间「${activeGroupName()}」角色执行器：${roles}。Runtime：${runtimeOnline() ? '在线' : '未连接'} · ${rt.runtimes?.[0]?.id || '—'} @ ${rt.url || '—'}。点击前往配置。`;
  };
  const topbarExecText = () => {
    if (!runtimeOnline()) return 'Runtime 未连接';
    const ids = execsInUse();
    if (!ids.length) return '执行器就绪';
    if (ids.length <= 2) return `${ids.map(execLabel).join(' + ')} 就绪`;
    return `${execLabel(ids[0])} 等 ${ids.length} 个执行器就绪`;
  };
  // Compact label shown under the active workspace in the mobile header.
  const mobilePageLabel = () => {
    const p = parsed();
    if (p.name === 'task') return p.code ? `任务 · ${p.code}` : '任务详情';
    return PAGE_TITLE[p.name] || '工作台';
  };

  createEffect(() => {
    renderTick();
    let alive = true;
    getJson('/api/health').then((h) => { if (alive) setHealth(h); }).catch(() => {});
    onCleanup(() => { alive = false; });
  });

  createEffect(() => {
    if (!groupMenuOpen()) return;
    const onKey = (e) => { if (e.key === 'Escape') setGroupMenuOpen(false); };
    window.addEventListener('keydown', onKey);
    onCleanup(() => window.removeEventListener('keydown', onKey));
  });

  // Mobile navigation drawer: close when the route changes, lock background scroll while
  // open, and release everything on Escape or when the viewport returns to desktop width.
  createEffect(() => { parsed(); setNavOpen(false); });
  createEffect(() => {
    if (!navOpen()) return;
    const onKey = (e) => { if (e.key === 'Escape') setNavOpen(false); };
    window.addEventListener('keydown', onKey);
    document.body.classList.add('mobile-nav-open');
    onCleanup(() => {
      window.removeEventListener('keydown', onKey);
      document.body.classList.remove('mobile-nav-open');
    });
  });
  createEffect(() => {
    const mq = window.matchMedia('(min-width: 961px)');
    const onChange = (e) => { if (e.matches) setNavOpen(false); };
    mq.addEventListener?.('change', onChange);
    onCleanup(() => mq.removeEventListener?.('change', onChange));
  });

  // A group-scoped task/preview link is a group context: if it targets another group,
  // switch the workspace to it so the sidebar, lists and task never mix two groups.
  let lastAutoGroup = null;
  let autoSwitchedFor = '';
  createEffect(() => {
    const g = parsed().group;
    if (g !== lastAutoGroup) { lastAutoGroup = g; autoSwitchedFor = ''; }
    const cur = groupsApi.data()?.activeGroupId;
    if (!g || !cur || switching() || autoSwitchedFor === g) return;
    const gg = groupByKey(g);
    if (!gg || gg.id === cur) return;
    autoSwitchedFor = g;
    switchGroup(gg);
  });

  function toast(text, kind = 'ok') {
    const id = `${Date.now()}_${Math.random().toString(36).slice(2, 6)}`;
    setToasts((l) => [...l, { id, text, kind }]);
    setTimeout(() => setToasts((l) => l.filter((t) => t.id !== id)), kind === 'error' ? 5600 : 3800);
  }
  function dismiss(id) {
    setToasts((l) => l.filter((t) => t.id !== id));
  }

  async function switchGroup(g) {
    if (switching()) return;
    setGroupMenuOpen(false);
    setNavOpen(false);
    if (!g || g.id === activeGroup()?.id) return;
    setSwitching(g.id);
    try {
      await postJson(`/api/groups/${encodeURIComponent(g.id)}/activate`);
      // A group-scoped task link belongs to its group; if the user manually switches away,
      // leave that task page for the group's task list rather than bouncing back.
      const routeGroup = groupByKey(parsed().group);
      if (routeGroup && routeGroup.id !== g.id) navigate('/tasks');
      setGroupEpoch((e) => e + 1);
      toast(`已切换到「${g.name}」`);
      groupsApi.refetch();
    } catch (e) { toast(e?.message || '切换工作空间失败', 'error'); }
    finally { setSwitching(null); }
  }

  function handleGroupCreated(group) {
    setNewGroupOpen(false);
    setGroupMenuOpen(false);
    setNavOpen(false);
    setGroupEpoch((e) => e + 1);
    groupsApi.refetch();
    navigate('/');
  }

  const isPreview = () => parsed().name === 'preview';

  return (
    <>
      <Show when={!isPreview()} fallback={<PreviewPage parsed={parsed} />}>
        <div class={`app ${sidebarRail() ? 'is-sidebar-rail' : ''}`}>
          <Show when={navOpen()}>
            <div class="mobile-nav-backdrop" aria-hidden="true" onClick={() => setNavOpen(false)} />
          </Show>
          <aside id="app-sidebar" class={`sidebar ${navOpen() ? 'is-open' : ''} ${sidebarRail() ? 'is-rail' : ''}`} aria-label="主导航">
            <button type="button" class="mobile-nav-close" aria-label="关闭导航" onClick={() => setNavOpen(false)}>
              <Icon name="X" size={18} />
            </button>
            <div class="sidebar-top">
              <div class="sidebar-brand-row">
                <a class="brand" href="#/" onClick={(e) => { e.preventDefault(); setNavOpen(false); navigate('/'); }} title="返回总览">
                  <BrandMark size={30} class="brand-symbol" />
                  <BrandWordmark />
                </a>
              </div>
              <button type="button" class="sidebar-collapse-btn" data-testid="sidebar-collapse" aria-label={sidebarRail() ? '展开侧边栏' : '收起侧边栏'}
                title={sidebarRail() ? '展开侧边栏' : '收起侧边栏'} aria-expanded={!sidebarRail()} onClick={toggleSidebarRail}>
                <Icon name={sidebarRail() ? 'ChevronRight' : 'ChevronLeft'} size={14} strokeWidth={2.2} />
              </button>

              <button type="button" class={`ws-switch ${groupMenuOpen() ? 'is-open' : ''}`} aria-haspopup="listbox" aria-expanded={groupMenuOpen()}
                title={sidebarRail() ? `切换工作空间：${activeGroupName()}` : '切换工作空间'} onClick={() => { setGroupMenuOpen((o) => !o); groupsApi.refetch(); }}>
                <GroupLogo group={chromeGroup()} size={sidebarRail() ? 28 : 20} />
                <span class="ws-name">{activeGroupName()}</span>
                <Icon name="ChevronDown" size={13} />
              </button>
            </div>

            <div class="sidebar-scroll">
            <nav class="nav nav-groups">
              <For each={NAV_GROUPS}>
                {(g, gi) => {
                  const groupId = `nav-group-${gi()}`;
                  const hasActive = () => Boolean(g.title) && g.items.some((n) => n.key === activeNavKey(parsed()));
                  return (
                    <div class={`nav-group ${!g.title ? 'is-root-group' : ''} ${isNavCollapsed(g.title) ? 'is-collapsed' : ''}`}>
                      <Show when={g.title}>
                        <button type="button" class={`nav-group-toggle ${hasActive() ? 'is-current' : ''}`}
                          aria-expanded={!isNavCollapsed(g.title)} aria-controls={groupId}
                          title={`${isNavCollapsed(g.title) ? '展开' : '收起'}「${g.title}」`}
                          onClick={() => toggleNavGroup(g.title)}>
                          <span class="nav-group-heading">
                            <Show when={g.icon}><Icon name={g.icon} size={17} strokeWidth={1.8} /></Show>
                            <span>{g.title}</span>
                          </span>
                          <Icon name="ChevronDown" size={13} class={`nav-group-chevron ${isNavCollapsed(g.title) ? 'is-collapsed' : ''}`} />
                        </button>
                      </Show>
                      <Show when={!g.title || !isNavCollapsed(g.title) || sidebarRail()}>
                        <div class="nav-group-items" id={g.title ? groupId : undefined}>
                          <Show when={g.title === '任务'}>
                            <button type="button" class="nav-item nav-new-task" data-testid="sidebar-new-task" title="新建任务"
                              onClick={() => { setNavOpen(false); setNewOpen(true); }}>
                              <span class="nav-new-ico"><Icon name="Plus" size={14} strokeWidth={2.4} /></span>
                              <span class="nav-label">新建任务</span>
                            </button>
                          </Show>
                          <For each={g.items}>
                            {(n) => {
                              const on = () => activeNavKey(parsed()) === n.key;
                              return (
                                <a href={`#${n.path}`} class={`nav-item ${!g.title ? 'is-root' : ''} ${on() ? 'is-on' : ''}`} aria-current={on() ? 'page' : undefined} title={n.label} onClick={(e) => { e.preventDefault(); setNavOpen(false); navigate(n.path); }}>
                                  <Icon name={n.icon} size={17} strokeWidth={1.8} />
                                  <span class="nav-label">{n.label}</span>
                                  <Show when={n.key === 'running' && activeCount() > 0}><em class="nav-badge">{activeCount()}</em></Show>
                                  <Show when={n.key === 'todos' && todoCount() > 0}><em class="nav-badge nav-badge-todo">{todoCount()}</em></Show>
                                </a>
                              );
                            }}
                          </For>
                        </div>
                      </Show>
                    </div>
                  );
                }}
              </For>
            </nav>
            </div>
            <div class="sidebar-footer">
              <a href="#/feedback" class={`nav-item side-util ${parsed().name === 'feedback' ? 'is-on' : ''}`}
                aria-current={parsed().name === 'feedback' ? 'page' : undefined} title="反馈"
                onClick={(e) => { e.preventDefault(); setNavOpen(false); navigate(UTIL_NAV.path); }}>
                <Icon name={UTIL_NAV.icon} size={16} strokeWidth={1.8} /><span class="nav-label">{UTIL_NAV.label}</span>
              </a>
              <div class="side-health" aria-label="系统状态">
                <button type="button" class={`side-health-item ${runtimeOnline() ? 'is-ok' : 'is-off'}`} title={runtimeOnline() ? 'Runtime 在线' : 'Runtime 未连接'} onClick={() => { setNavOpen(false); navigate('/settings?tab=runtime'); }}>
                  <span class="health-dot" /><span class="health-label">Runtime {runtimeOnline() ? '在线' : '离线'}</span>
                </button>
              </div>
              <a href="#/me" class={`side-user ${parsed().name === 'me' ? 'is-on' : ''}`} title={`${ownerName()} · 个人管理`}
                aria-current={parsed().name === 'me' ? 'page' : undefined}
                onClick={(e) => { e.preventDefault(); setNavOpen(false); navigate('/me'); }}>
                <span class="user-avatar">{ownerInitial()}</span>
                <div><b>{ownerName()}</b><em>管理员 · 个人管理</em></div>
                <Icon name="ChevronRight" size={14} class="side-user-chevron" />
              </a>
            </div>
          </aside>

          <Show when={groupMenuOpen()}>
            <div class="ws-backdrop" onClick={() => setGroupMenuOpen(false)} />
            <div class="ws-menu" role="listbox" aria-label="切换工作空间">
              <div class="ws-menu-head"><span>工作空间</span><span class="count-chip">{groups().length}</span></div>
              <Show when={groups().length > 0} fallback={<div class="ws-menu-empty">{groupsApi.loading() ? '读取中…' : '还没有工作空间'}</div>}>
                <For each={groups()}>
                  {(g) => {
                    const isOn = () => g.id === activeGroup()?.id;
                    return (
                      <button type="button" class={`ws-item ${isOn() ? 'is-on' : ''}`} role="option" aria-selected={isOn()}
                        disabled={switching() === g.id} onClick={() => switchGroup(g)}>
                        <GroupLogo group={g} size={24} class="ws-item-logo" />
                        <span class="ws-item-body">
                          <span class="ws-item-name">{g.name}</span>
                          <span class="ws-item-desc">{g.description || '暂无描述'}{g.slug || g.task_prefix ? ` · 前缀 ${(g.slug || g.task_prefix).toUpperCase()}` : ''}{g.taskCount ? ` · ${g.taskCount} 个任务` : ''}{g.activeCount ? ` · ${g.activeCount} 个进行中` : ''}</span>
                        </span>
                        <Show when={switching() === g.id}><Icon name="LoaderCircle" size={14} class="spin" /></Show>
                        <Show when={isOn() && switching() !== g.id}><span class="ws-item-check"><Icon name="Check" size={14} strokeWidth={2.4} /></span></Show>
                      </button>
                    );
                  }}
                </For>
              </Show>
              <div class="ws-menu-foot">
                <button type="button" class="ws-menu-new" onClick={() => { setGroupMenuOpen(false); setNavOpen(false); setNewGroupOpen(true); }}>
                  <span class="ws-new-plus">＋</span> 新建工作空间
                </button>
                <button type="button" class="ws-menu-new" onClick={() => { setGroupMenuOpen(false); setNavOpen(false); navigate('/settings?tab=workspace'); }}>
                  <Icon name="Settings" size={14} /> 工作空间设置（Logo / 前缀）
                </button>
              </div>
              <div class="ws-menu-tip">切换后，任务、会话与配置均按新工作空间展示。</div>
            </div>
          </Show>

          <div class="main">
            <header class="topbar">
              <button type="button" class="mobile-nav-btn" aria-label="打开导航菜单" aria-controls="app-sidebar" aria-expanded={navOpen()}
                onClick={() => { setGroupMenuOpen(false); setNavOpen(true); }}>
                <Icon name="Menu" size={20} strokeWidth={2.2} />
              </button>
              <div class="topbar-crumb" aria-label="面包屑导航">
                <a href="#/" class="crumb-link crumb-brand" onClick={(e) => { e.preventDefault(); navigate('/'); }} title="返回总览">Puck</a>
                <span class="crumb-sep">/</span>
                <Show when={parsed().name === 'task'} fallback={
                  <Show when={parsed().name === 'project' || parsed().name === 'preview'} fallback={<span class="crumb-current">{PAGE_TITLE[parsed().name] || '页面'}</span>}>
                    <a href={`#${parsed().name === 'project' ? '/projects' : '/artifacts'}`} class="crumb-link"
                      onClick={(e) => { e.preventDefault(); navigate(parsed().name === 'project' ? '/projects' : '/artifacts'); }}
                      title={`返回${parsed().name === 'project' ? '项目列表' : '产物库'}`}>{PAGE_TITLE[parsed().name] || '页面'}</a>
                  </Show>
                }>
                  <a href={`#${parsed().fromArchived ? '/archived' : parsed().fromProject ? `/projects/${encodeURIComponent(parsed().fromProject)}` : parsed().fromTodo ? '/todos' : '/tasks'}`}
                    class="crumb-link" onClick={(e) => { e.preventDefault(); navigate(parsed().fromArchived ? '/archived' : parsed().fromProject ? `/projects/${encodeURIComponent(parsed().fromProject)}` : parsed().fromTodo ? '/todos' : '/tasks'); }}
                    title={parsed().fromArchived ? '返回已归档' : parsed().fromProject ? '返回该项目' : parsed().fromTodo ? '返回待办' : '返回任务列表'}>
                    {parsed().fromArchived ? '已归档' : parsed().fromProject ? '项目' : parsed().fromTodo ? '待办' : '任务'}
                  </a>
                </Show>
                <Show when={parsed().name === 'task' && parsed().code}>
                  <span class="crumb-sep">/</span><span class="mono crumb-code">{parsed().code}</span>
                </Show>
              </div>
              <button type="button" class={`mobile-topbar-ws ${groupMenuOpen() ? 'is-open' : ''}`} aria-haspopup="listbox" aria-expanded={groupMenuOpen()}
                aria-label={`切换工作空间，当前 ${activeGroupName()}`}
                onClick={() => { setNavOpen(false); setGroupMenuOpen((o) => !o); groupsApi.refetch(); }}>
                <GroupLogo group={chromeGroup()} size={24} />
                <span class="mobile-topbar-ws-copy"><b>{activeGroupName()}</b><em>{mobilePageLabel()}</em></span>
                <Icon name="ChevronDown" size={13} />
              </button>
              <button type="button" class="mobile-new-btn" data-testid="mobile-new-task" aria-label="新建任务" onClick={() => setNewOpen(true)}>
                <Icon name="Plus" size={16} strokeWidth={2.4} /><span>新建</span>
              </button>
            </header>

            <main class="content">
              <Switch fallback={<NotFound navigate={navigate} />}>
                <Match when={parsed().name === 'dashboard'}>
                  <Dashboard tick={renderTick} navigate={navigate} activeGroup={activeGroup} health={health()} />
                </Match>
                <Match when={parsed().name === 'tasks'}>
                  <TasksView tick={renderTick} navigate={navigate} initialStatus={parsed().initialStatus} autoArchiveDays={autoArchiveDays()} />
                </Match>
                <Match when={parsed().name === 'running'}>
                  <RunningView tick={renderTick} navigate={navigate} />
                </Match>
                <Match when={parsed().name === 'archived'}>
                  <ArchivedView tick={renderTick} navigate={navigate} autoArchiveDays={autoArchiveDays()} />
                </Match>
                <Match when={parsed().name === 'todos'}>
                  <TodosView tick={renderTick} navigate={navigate} />
                </Match>
                <Match when={parsed().name === 'task'}>
                  <Show when={parsed().code} keyed>
                    {(code) => (
                      <TaskDetailView code={code} group={parsed().group || null} fromProject={parsed().fromProject || null} fromTodo={parsed().fromTodo || null} fromArchived={parsed().fromArchived || null} tick={renderTick} navigate={navigate} toast={toast}
                        initialTab={parsed().initialTab} />
                    )}
                  </Show>
                </Match>
                <Match when={parsed().name === 'usage'}>
                  <UsageView groupEpoch={groupEpoch()} navigate={navigate} activeGroup={activeGroup} />
                </Match>
                <Match when={parsed().name === 'feedback'}>
                  <FeedbackView groupEpoch={groupEpoch()} navigate={navigate} activeGroup={activeGroup} toast={toast} />
                </Match>
                <Match when={parsed().name === 'artifacts'}>
                  <ArtifactsView groupEpoch={groupEpoch()} navigate={navigate} activeGroup={activeGroup} toast={toast} initialSource={parsed().query?.get('source')} />
                </Match>
                <Match when={parsed().name === 'agents'}>
                  <AgentsView initialTab={parsed().initialTab} tick={renderTick} groupEpoch={groupEpoch()} navigate={navigate} toast={toast} activeGroup={activeGroup} />
                </Match>
                <Match when={parsed().name === 'tools'}>
                  <ToolsView tick={renderTick} groupEpoch={groupEpoch()} navigate={navigate} toast={toast} initialTab={parsed().initialTab} activeGroup={activeGroup} />
                </Match>
                <Match when={parsed().name === 'me'}>
                  <PersonalView ownerName={ownerName()} toast={toast} />
                </Match>
                <Match when={parsed().name === 'projects'}>
                  <ProjectsView tick={renderTick} groupEpoch={groupEpoch()} navigate={navigate} toast={toast} activeGroup={activeGroup} />
                </Match>
                <Match when={parsed().name === 'project'}>
                  <ProjectDetailView id={parsed().id} tick={renderTick} groupEpoch={groupEpoch()} navigate={navigate} toast={toast} activeGroup={activeGroup} />
                </Match>
                <Match when={parsed().name === 'repos'}>
                  <ReposView tick={renderTick} groupEpoch={groupEpoch()} navigate={navigate} toast={toast} activeGroup={activeGroup} />
                </Match>
                <Match when={parsed().name === 'sessions'}>
                  <SessionsView tick={renderTick} navigate={navigate} toast={toast} />
                </Match>
                <Match when={parsed().name === 'schedules'}>
                  <SchedulesView tick={renderTick} navigate={navigate} toast={toast} />
                </Match>
                <Match when={parsed().name === 'schedule-editor'}>
                  <ScheduleEditorView scheduleId={parsed().scheduleId} templateKey={parsed().templateKey} navigate={navigate} toast={toast} />
                </Match>
                <Match when={parsed().name === 'settings'}>
                  <SettingsView tick={renderTick} groupEpoch={groupEpoch()} navigate={navigate} toast={toast} activeGroup={activeGroup} initialTab={parsed().initialTab}
                    onGroupsChanged={() => groupsApi.refetch()} onSelectGroup={switchGroup} />
                </Match>
              </Switch>
            </main>
          </div>

          <Show when={newOpen()}>
            <NewTaskModal initialWorkflow="auto" onClose={() => setNewOpen(false)} navigate={navigate} toast={toast} activeGroupName={activeGroupName()} />
          </Show>
          <Show when={newGroupOpen()}>
            <NewGroupModal onClose={() => setNewGroupOpen(false)} toast={toast} onDone={handleGroupCreated} />
          </Show>
        </div>
      </Show>
      <GlobalTooltip />
      <ToastStack toasts={toasts()} dismiss={dismiss} />
    </>
  );
}

function NotFound(props) {
  return (
    <div class="view">
      <div class="not-found">
        <div class="nf-code">404</div>
        <h1>这里没有内容</h1>
        <p>页面不存在。回到工作台，或看一下你的任务。</p>
        <div><button type="button" class="btn btn-primary" onClick={() => props.navigate('/')}>回到工作台</button></div>
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------
// New task modal
// ---------------------------------------------------------------------------
function NewTaskModal(props) {
  const [prompt, setPrompt] = createSignal('');
  const [title, setTitle] = createSignal('');
  const [repoIds, setRepoIds] = createSignal([]);
  const [projectId, setProjectId] = createSignal('');
  const [workflow, setWorkflow] = createSignal(props.initialWorkflow || 'auto');
  const [busy, setBusy] = createSignal(false);
  const [err, setErr] = createSignal(null);
  const caps = useApi('/api/capabilities', 0);
  const wfsApi = useApi('/api/workflows', 0);
  const workflows = () => wfsApi.data()?.workflows || [];
  const wfSel = () => workflows().find((w) => w.id === workflow()) || null;
  let initRepos = false;
  createEffect(() => { const w = props.initialWorkflow; if (w) setWorkflow(w); });

  createEffect(() => {
    const d = caps.data();
    if (d && !initRepos) {
      initRepos = true;
      setRepoIds((d.repos || []).filter((r) => r.is_default).map((r) => r.id));
    }
  });

  const repos = () => caps.data()?.repos || [];
  const projects = () => caps.data()?.projects || [];
  const groupName = () => caps.data()?.group?.name || props.activeGroupName || '当前工作空间';
  const toggleRepo = (id, on) => setRepoIds((prev) => (on ? (prev.includes(id) ? prev : [...prev, id]) : prev.filter((x) => x !== id)));
  function pickProject(pid) {
    setProjectId(pid);
    const p = projects().find((x) => x.id === pid);
    if (p) {
      const defaults = p.defaultRepoIds || [];
      if (defaults.length) setRepoIds(defaults);
    }
  }

  // 项目默认工作流只是兜底：只有自动识别为通用交付（standard）或不可用时才生效，
  // 因此选项目时不再把「工作流」下拉强制改成默认值，避免覆盖清晰的语义识别结果。
  const selectedProjectDefaultWf = () => {
    const p = projects().find((x) => x.id === projectId());
    if (!p || !p.defaultWorkflow) return '';
    return workflows().find((w) => w.id === p.defaultWorkflow)?.name || p.defaultWorkflow;
  };

  const examples = [
    '请写一份《Q4 客户成功复盘》演示文稿（12 页），重点突出续约与流失分析，并给出下季度行动建议。',
    '调研 3 个竞品的定价策略，输出一份对比表（markdown + xlsx），标注来源与日期。',
    '写一份面向新员工的《Puck 使用说明》，约 500 字，保存为 markdown。',
  ];

  async function submit() {
    const p = prompt().trim();
    if (!p) { setErr('先写一下要做什么'); return; }
    if (busy()) return;
    setBusy(true); setErr(null);
    try {
      const r = await postJson('/api/tasks', {
        prompt: p,
        title: title().trim() || undefined,
        repoIds: repoIds(),
        projectId: projectId() || undefined,
        workflow: workflow(),
      });
      props.toast(`已创建 ${r.task.code} · ${r.task.workflowLabel || r.task.workflow}，Puck 开始执行`);
      props.onClose();
      props.navigate(taskHref(r.task.code, r.task.group_id));
    } catch (e) {
      setErr(e?.message || '创建失败');
      setBusy(false);
    }
  }

  return (
    <Modal
      title="新建任务"
      subtitle="写清目标、范围与交付形态；Puck 会按工作流自动推进。"
      onClose={() => { if (!busy()) props.onClose(); }}
      width={680}
    >
      <div class="newtask-group">
        <span class="newtask-group-label">将创建于</span>
        <span class="group-pill"><span class="ws-dot" style={{ background: caps.data()?.group?.color || 'var(--accent)' }} /><span>{groupName()}</span></span>
      </div>
      <div class="field">
        <label>任务标题 <span class="optional">可选；AI 会结合任务内容总结提炼，可填标题倾向</span></label>
        <input type="text" autofocus placeholder="留空由 AI 提炼，或填写关键词 / 标题倾向" value={title()} onInput={(e) => setTitle(e.currentTarget.value)} />
      </div>
      <div class="field">
        <label>要做的事</label>
        <textarea rows={5} placeholder="把目标、范围、交付形态和验收标准说清楚…" value={prompt()} onInput={(e) => setPrompt(e.currentTarget.value)} />
      </div>
      <div class="example-row">
        <span>试试：</span>
        <For each={examples}>
          {(ex, i) => <button type="button" class="example-chip" onClick={() => setPrompt(ex)}>{i() === 0 ? '复盘 PPT' : i() === 1 ? '竞品调研表' : '使用说明'}</button>}
        </For>
      </div>
      <div class="field">
        <label>所属项目 <span class="optional">自动识别按仓库 / 描述匹配；也可以手动选</span></label>
        <SelectMenu value={projectId()} onChange={pickProject} ariaLabel="所属项目"
          options={[{ value: '', label: '自动识别项目' }, ...projects().map((p) => ({ value: p.id, label: `${p.name} · ${p.e2eMode === 'deploy' ? '测试环境部署后验收' : '本地全栈联调'}` }))]} />
        <Show when={projectId() && projects().find((p) => p.id === projectId())}>
          {(p) => {
            const proj = () => p();
            return <div class="workflow-preview newtask-project-preview">
              <span class={`project-mode-badge is-${proj().e2eMode}`}><span class="project-mode-dot" />{proj().e2eMode === 'deploy' ? '测试环境部署后验收' : '本地全栈联调'}</span>
              <span class="workflow-preview-desc">{proj().description || '已按项目默认仓库预选，可继续调整。'}</span>
            </div>;
          }}
        </Show>
        <Show when={!projectId()}>
          <span class="field-hint">不指定时，Puck 会按已选仓库、项目别名与任务描述自动识别所属项目；识别不到可在任务详情指定。</span>
        </Show>
      </div>
      <div class="field">
        <label>工作流</label>
        <SelectMenu value={workflow()} onChange={setWorkflow} ariaLabel="工作流"
          options={workflows().map((w) => ({ value: w.id, label: w.name }))} />
        <Show when={wfSel()}>
          <div class="workflow-preview">
            <span class="workflow-preview-desc">{wfSel().desc}</span>
            <div class="workflow-steps">
              <For each={wfSel().steps || []}>{(st, i) => <><span class="workflow-step">{st}</span><Show when={i() < (wfSel().steps || []).length - 1}><Icon name="ChevronRight" size={11} /></Show></>}</For>
            </div>
            <span class="workflow-roles">参与 Agent：{(wfSel().roles || []).map((r) => ({ builder: 'Builder', reviewer: 'Reviewer', tester: 'Tester' })[r] || r).join(' · ') || '—'}</span>
          </div>
        </Show>
        <Show when={workflow() === 'auto' && selectedProjectDefaultWf()} fallback={<span class="field-hint">自动识别由主 Agent 按任务语义判断（识别为通用交付或不可用时，使用所属项目的默认工作流；关键词规则仅兜底）；工作流决定参与角色、阶段与返工。</span>}>
          <span class="field-hint">自动识别由主 Agent 按任务语义判断；识别为通用交付或不可用时，使用项目默认工作流「{selectedProjectDefaultWf()}」；关键词规则仅兜底。</span>
        </Show>
      </div>
      <div class="field">
        <label>关联代码库 <span class="optional">可选 · 已选 {repoIds().length} 个</span></label>
        <Show when={caps.data()} fallback={
          <Show when={caps.loading()} fallback={<div class="repo-empty is-err"><Icon name="AlertTriangle" size={14} /> 代码库列表加载失败，仍可创建不含代码库的任务。</div>}>
            <div class="repo-empty"><Icon name="LoaderCircle" size={13} class="spin" /> 读取代码库…</div>
          </Show>
        }>
          <Show when={repos().length > 0} fallback={
            <div class="repo-empty"><Icon name="FolderGit2" size={14} /> 当前工作空间还没有配置代码库。可在「代码库」中添加。</div>
          }>
            <div class="repo-picker">
              <For each={repos()}>
                {(r) => {
                  const checked = () => repoIds().includes(r.id);
                  return (
                    <label class={`repo-option ${checked() ? 'is-on' : ''}`}>
                      <input type="checkbox" checked={checked()} onChange={(e) => toggleRepo(r.id, e.currentTarget.checked)} />
                      <span class="repo-option-body">
                        <span class="repo-option-name">
                          <b>{r.name}</b>
                          <Show when={r.is_default}><span class="cap-badge is-default"><Icon name="Check" size={10} strokeWidth={3} /> 默认</span></Show>
                          <Show when={r.default_branch}><span class="cap-badge is-branch"><Icon name="GitBranch" size={10} /> {r.default_branch}</span></Show>
                        </span>
                        <span class="repo-option-desc">{r.description || r.url || r.local_path || '—'}</span>
                      </span>
                    </label>
                  );
                }}
              </For>
            </div>
          </Show>
        </Show>
        <span class="field-hint">选中仓库会 clone 到任务工作区；不勾选则不挂载代码库。</span>
      </div>
      <Show when={err()}><div class="form-warn"><Icon name="Sparkles" size={14} /> {err()}</div></Show>
      <div class="modal-actions">
        <span class="modal-note"><Icon name="Bot" size={13} /> 按角色配置的真实执行器运行</span>
        <div class="modal-actions-right">
          <button type="button" class="btn btn-ghost" onClick={() => props.onClose()} disabled={busy()}>取消</button>
          <button type="button" class="btn btn-primary" onClick={submit} disabled={busy() || !prompt().trim()}>
            <Show when={busy()} fallback={<Icon name="ArrowUpRight" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show> 创建并开始
          </button>
        </div>
      </div>
    </Modal>
  );
}

// ---------------------------------------------------------------------------
// New group modal
// ---------------------------------------------------------------------------
function NewGroupModal(props) {
  const [name, setName] = createSignal('');
  const [desc, setDesc] = createSignal('');
  const [slug, setSlug] = createSignal('');
  const [busy, setBusy] = createSignal(false);
  const [err, setErr] = createSignal(null);

  async function submit() {
    const n = name().trim();
    if (!n) { setErr('请填写组名称'); return; }
    const sl = slug().trim().toLowerCase();
    if (sl && (!/^[a-z][a-z0-9-]{0,15}$/.test(sl) || sl.endsWith('-') || sl.includes('--') || sl === 't')) { setErr('前缀需以小写字母开头，1–16 位，仅含小写字母、数字或连字符'); return; }
    if (busy()) return;
    setBusy(true); setErr(null);
    try {
      const r = await postJson('/api/groups', { name: n, description: desc().trim(), ...(sl ? { slug: sl } : {}) });
      const group = r.group;
      await postJson(`/api/groups/${encodeURIComponent(group.id)}/activate`);
      props.toast(`已创建并切换到「${group.name}」`);
      props.onDone(group);
    } catch (e) {
      setErr(e?.message || '创建失败');
      setBusy(false);
    }
  }

  return (
    <Modal
      title="新建工作空间"
      subtitle="任务、会话与配置按工作空间隔离；创建后自动切换到新工作空间。"
      onClose={() => { if (!busy()) props.onClose(); }}
      width={540}
    >
      <div class="newgroup-hero">
        <div class="newgroup-ico"><Icon name="Layers" size={20} /></div>
        <div>
          <b>独立的工作空间</b>
          <p>自动初始化本工作空间的 MCP 配置与运行时 Skills。</p>
        </div>
      </div>
      <div class="field">
        <label>工作空间名称</label>
        <input type="text" autofocus maxlength={50} placeholder="例如：增长实验 / 客户成功" value={name()} onInput={(e) => setName(e.currentTarget.value)} onKeyDown={(e) => { if (e.key === 'Enter') submit(); }} />
      </div>
      <div class="field">
        <label>工作空间前缀（slug） <span class="optional">可选</span></label>
        <input type="text" class="mono" maxlength={16} autocomplete="off" autocapitalize="none" spellcheck={false} placeholder="留空自动生成，例如 growth" value={slug()}
          onInput={(e) => setSlug(e.currentTarget.value.toLowerCase().replace(/[^a-z0-9-]/g, ''))} onKeyDown={(e) => { if (e.key === 'Enter') submit(); }} />
        <span class="field-hint">用作本工作空间的任务编号前缀，例如 {slug().trim() ? `${slug().trim().toUpperCase()}-1` : 'GROWTH-1'}；创建后可在「设置 → 工作空间设置」修改并上传 Logo。</span>
      </div>
      <div class="field">
        <label>描述 <span class="optional">可选</span></label>
        <textarea rows={3} maxlength={200} placeholder="这个工作空间负责什么？例如：增长实验与投放策略相关交付。" value={desc()} onInput={(e) => setDesc(e.currentTarget.value)} />
      </div>
      <Show when={err()}><div class="form-warn"><Icon name="AlertTriangle" size={14} /> {err()}</div></Show>
      <div class="modal-actions">
        <span class="modal-note"><Icon name="Info" size={13} /> 可随时在导航菜单切换工作空间</span>
        <div class="modal-actions-right">
          <button type="button" class="btn btn-ghost" onClick={() => props.onClose()} disabled={busy()}>取消</button>
          <button type="button" class="btn btn-primary" onClick={submit} disabled={busy() || !name().trim()}>
            <Show when={busy()} fallback={<Icon name="Plus" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show> 创建并切换
          </button>
        </div>
      </div>
    </Modal>
  );
}
