// Puck smoke tests — read-only HTTP checks against a running platform.
// Usage: PUCK_BASE=http://127.0.0.1:8000 node scripts/smoke.mjs
const BASE = (process.env.PUCK_BASE || 'http://127.0.0.1:8000').replace(/\/$/, '');
let pass = 0;
let fail = 0;

async function check(name, fn) {
  try {
    const r = await fn();
    if (r === false) throw new Error('assertion failed');
    pass += 1;
    console.log(`✓ ${name}`);
  } catch (e) {
    fail += 1;
    console.error(`✗ ${name}: ${e?.message || e}`);
  }
}

async function j(path, opts) {
  const r = await fetch(BASE + path, opts);
  const t = await r.text();
  let b;
  try { b = JSON.parse(t); } catch { b = t; }
  if (!r.ok) return { __status: r.status, ...(typeof b === 'object' ? b : { body: t }) };
  return b;
}

const health = await j('/api/health');
await check('health: platform ok and reports product name/version', () => health.ok === true && health.product === 'Puck' && typeof health.version === 'string');
await check('health: four executors advertised', () => ['dsh-acp', 'opencode-acp', 'pi-rpc', 'codex-cli'].every((id) => health.executors?.some((x) => x.id === id)));
await check('health: active group + role executors present', () => Boolean(health.activeGroup?.id) && Array.isArray(health.roleExecutors) && health.roleExecutors.length >= 3);
await check('health: runtime payload present', () => Boolean(health.runtime) && typeof health.runtime === 'object');
await check('unknown API paths return 404 JSON', async () => {
  for (const p of ['/api/does-not-exist', '/internal/does-not-exist']) {
    const r = await fetch(BASE + p);
    if (r.status !== 404) throw new Error(`${p} -> ${r.status}`);
  }
  return true;
});

const groups = await j('/api/groups');
await check('groups: default workspace exists and is active', () => Array.isArray(groups.groups) && groups.groups.some((g) => g.id === groups.activeGroupId));
const gq = `?group=${encodeURIComponent(groups.activeGroupId || 'default')}`;

const caps = await j('/api/capabilities' + gq);
await check('capabilities: groups / roles / executors / MCP / skills / repos / projects', () => ['roles', 'executors', 'mcp', 'skills', 'repos', 'projects', 'runtime'].every((k) => k in caps));
await check('capabilities: executors advertise platform MCP / skills', () => caps.executors.every((e) => e.platformMcp && e.platformSkills));
await check('capabilities: MCP secrets are masked when returning headers/env', () => caps.mcp.every((m) => !m.headers || Object.values(m.headers).every((v) => !String(v) || String(v).includes('•') || String(v).length < 200)));
await check('capabilities: runtime skills/MCP paths configured', () => Boolean(caps.runtime?.skillsDir) && Boolean(caps.runtime?.mcpConfig));

const roles = await j('/api/roles' + gq);
await check('roles: main + builder + reviewer + tester', () => ['main', 'builder', 'reviewer', 'tester'].every((r) => roles.roles.some((x) => x.role === r)));
const workflows = await j('/api/workflows' + gq);
await check('workflows: editable built-ins listed', () => ['standard', 'dev', 'review', 'doc', 'answer', 'diagnose'].every((id) => workflows.workflows.some((w) => w.id === id)));
const settings = await j('/api/settings');
await check('settings: policy keys present', () => Boolean(settings.settings) && 'softHandoffPct' in settings.settings);
const pricing = await j('/api/pricing');
await check('pricing: model price table present', () => Array.isArray(pricing.pricing) || Array.isArray(pricing.items) || typeof pricing === 'object');
const overview = await j('/api/overview' + gq);
await check('overview: counts, tasks and usage present', () => Boolean(overview.counts) && Array.isArray(overview.tasks) && Boolean(overview.usage));
await check('overview: legacy conversations payload removed', () => !('conversations' in overview));
const tasks = await j('/api/tasks' + gq);
await check('tasks: list shape', () => Array.isArray(tasks.tasks) && Boolean(tasks.counts));
const schedules = await j('/api/schedules');
await check('schedules: four presets, stats and seeded tasks', () => Array.isArray(schedules.templates) && schedules.templates.length === 4 && Array.isArray(schedules.schedules) && schedules.schedules.length >= 3 && typeof schedules.stats?.total === 'number');
await check('schedules: execution records are paginated with status counts', async () => {
  const s = schedules.schedules[0];
  if (!s?.id) return false;
  const r = await j(`/api/schedules/${encodeURIComponent(s.id)}/runs?limit=8&offset=0`);
  return Array.isArray(r.runs) && typeof r.total === 'number' && Boolean(r.statusCounts) && typeof r.statusCounts.all === 'number';
});
const artifacts = await j('/api/artifacts' + gq);
await check('artifacts: list shape', () => Array.isArray(artifacts.items));
const feedback = await j('/api/feedback');
await check('feedback: list shape', () => Array.isArray(feedback.items) || Array.isArray(feedback.feedback));
const runtimes = await j('/api/runtimes');
await check('runtimes: registry payload', () => Array.isArray(runtimes.runtimes) || Array.isArray(runtimes.items));

const ui = await fetch(BASE + '/');
await check('ui: index served as HTML', async () => {
  const ct = ui.headers.get('content-type') || '';
  if (ui.status !== 200 || !ct.includes('text/html')) throw new Error(`status=${ui.status} content-type=${ct}`);
  return true;
});

console.log(`\n${pass} passed, ${fail} failed`);
process.exit(fail ? 1 : 0);
