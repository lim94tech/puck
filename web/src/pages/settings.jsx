// 设置：原设置页的 tab 已提升为侧栏「设置」下的子菜单（工作空间 / 运行策略 / 执行器与 Runtime）。
import { createEffect, createSignal, For, onCleanup, Show } from 'solid-js';
import { Icon } from '../components/icons.jsx';
import { ContextBar, ErrorBox, GroupLogo, PageHead, Panel, SelectMenu, Spinner, Toggle } from '../components/ui.jsx';
import { deleteJson, fmtDateTime, getJson, postJson, putJson, ROLE_META, useApi } from '../lib/api.js';

const RUNTIME_ADD_CMD = [
  '# 1) 构建 Runtime（已有二进制可跳过）',
  'cd product/server-rs && cargo build --release',
  '',
  '# 2) 启动 Runtime（同机默认 :8011；Platform 需已在 :8000 运行）',
  'cd product',
  'PUCK_PLATFORM_URL=http://127.0.0.1:8000 \\',
  'PUCK_RUNTIME_PORT=8011 PUCK_RUNTIME_ID=rt-local PUCK_RUNTIME_NAME=本机Runtime \\',
  'nohup ./server-rs/target/release/puck-runtime > data/logs/runtime.log 2>&1 &',
  'echo $! > data/runtime.pid',
  '',
  '# 3) 健康检查 / 确认已注册（启动后 1~2 秒自动注册，每 8 秒心跳）',
  'curl http://127.0.0.1:8011/healthz',
  'curl http://127.0.0.1:8000/api/runtimes',
  '',
  '# 4) 让 Platform 使用这个 Runtime（启动 puck-server 时设置）',
  'export PUCK_RUNTIME_URL=http://127.0.0.1:8011',
  '# 单进程开发模式可用 PUCK_RUNTIME_URL=local（不启动 Runtime，内嵌执行）',
  '',
  '# 5) 新增一台远端 Runtime（目标机器需能访问 Platform；同一份 Rust 二进制）',
  'PUCK_PLATFORM_URL=http://<platform-host>:8000 PUCK_RUNTIME_PORT=8011 \\',
  'PUCK_RUNTIME_ID=rt-remote-1 PUCK_RUNTIME_NAME=远端构建机 \\',
  'PUCK_RUNTIME_ENDPOINT=http://<runtime-host>:8011 ./puck-runtime',
  '# 远程 Runtime 需与 Platform 共享任务工作区、DSH 会话/opencode DB/pi auth/codex 会话与认证（目前建议同机或共享盘）',
].join('\n');

const SETTINGS_TABS = ['workspace', 'policy', 'runtime'];
const SETTINGS_TAB_META = {
  workspace: { label: '工作空间', desc: '当前工作空间的名称、编号前缀、Logo 与自动归档周期。' },
  policy: { label: '运行策略', desc: '上下文交接阈值、质量门禁开关与平台反馈迭代目标。' },
  runtime: { label: '执行器与 Runtime', desc: '执行器 CLI 可用性、Runtime 执行平面与角色执行器入口。' },
};
function settingsTabOf(raw) {
  if (raw === 'group') return 'workspace';
  return SETTINGS_TABS.includes(raw) ? raw : 'workspace';
}
const GROUP_LOGO_TYPES = ['image/png', 'image/jpeg', 'image/webp', 'image/gif', 'image/svg+xml'];

function groupSlugOk(slug) {
  return /^[a-z][a-z0-9-]{0,15}$/.test(slug) && !slug.endsWith('-') && !slug.includes('--') && slug !== 't';
}

function readFileAsDataUrl(file) {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result || ''));
    reader.onerror = () => reject(new Error('读取图片失败'));
    reader.readAsDataURL(file);
  });
}

// ---- Runtime CLI availability/version helpers (executor chips + Runtime tab CLI block) ----
const CLI_FALLBACK_COMMANDS = { 'dsh-acp': 'dsh', 'opencode-acp': 'opencode', 'pi-rpc': 'pi', 'codex-cli': 'codex' };
const CLI_FALLBACK_EXECUTORS = [
  { id: 'dsh-acp', label: 'DSH ACP', hint: '' },
  { id: 'opencode-acp', label: 'opencode ACP', hint: '' },
  { id: 'pi-rpc', label: 'pi RPC', hint: '' },
  { id: 'codex-cli', label: 'Codex CLI', hint: '' },
];

function cliVersionText(cli) {
  const v = cli?.version == null ? '' : String(cli.version).trim().replace(/^v/i, '');
  return v ? `v${v}` : '';
}

function cliTone(cli) {
  if (!cli) return 'unknown';
  if (cli.available === false) return 'missing';
  return cliVersionText(cli) ? 'ok' : 'unknown';
}

function cliStatusText(cli) {
  if (!cli) return '未知';
  if (cli.available === false) return '未安装';
  const v = cliVersionText(cli);
  return v ? `可用（${v}）` : '已安装，版本未知';
}

function cliChipText(cli) {
  if (!cli) return '';
  if (cli.available === false) return '未安装';
  return cliVersionText(cli) || '已安装';
}

function cliChipAria(cli) {
  if (!cli) return '未知';
  if (cli.available === false) return '未安装';
  const v = cliVersionText(cli);
  return v ? `可用，版本 ${v}` : '已安装，版本未知';
}

function cliCommandText(e, cli) {
  const cmd = (cli?.command || CLI_FALLBACK_COMMANDS[e?.id] || '').trim();
  if (!cmd) return '—';
  const args = Array.isArray(cli?.args) ? cli.args.filter(Boolean).join(' ') : '';
  return args ? `${cmd} ${args}` : cmd;
}

function cliTooltip(e, cli) {
  const lines = [];
  if (e?.hint) lines.push(e.hint);
  if (!cli) { lines.push('尚未收到 CLI 检测结果'); return lines.join('\n'); }
  const tone = cliTone(cli);
  const cmd = cli.command || CLI_FALLBACK_COMMANDS[e?.id] || '—';
  if (tone === 'missing') lines.push(`未安装：在 Runtime 主机上未找到命令 ${cmd}`);
  else if (tone === 'ok') lines.push(`可用 · 版本 ${cliVersionText(cli)}`);
  else lines.push('已安装 · 版本未知');
  lines.push(`命令：${cliCommandText(e, cli)}`);
  if (cli.path) lines.push(`路径：${cli.path}`);
  if (cli.error) lines.push(`检测信息：${cli.error}`);
  if (cli.versionRaw && cli.versionRaw !== cli.version) lines.push(`版本输出：${cli.versionRaw}`);
  if (cli.checkedAt) lines.push(`检测时间：${fmtDateTime(cli.checkedAt)}`);
  if (cli.durationMs != null && Number.isFinite(Number(cli.durationMs))) lines.push(`检测耗时：${Math.max(0, Math.round(Number(cli.durationMs)))} ms`);
  return lines.join('\n');
}

// ===========================================================================
// 工作空间设置（固定在设置页顶部）：Logo / 名称 / 编号前缀 / 描述
// ===========================================================================
function GroupIdentityPanel(props) {
  const api = useApi('/api/groups', props.tick);
  const groups = () => api.data()?.groups || [];
  const active = () => groups().find((g) => g.id === api.data()?.activeGroupId) || api.data()?.activeGroup || null;
  const [form, setForm] = createSignal({ name: '', description: '', slug: '', autoArchiveDays: '7', scheduleArtifactRetentionDays: '30' });
  const [loadedId, setLoadedId] = createSignal(null);
  const [saveErr, setSaveErr] = createSignal('');
  const [saving, setSaving] = createSignal(false);
  const [uploading, setUploading] = createSignal(false);
  const [removing, setRemoving] = createSignal(false);
  const [dragOver, setDragOver] = createSignal(false);
  let fileEl;

  createEffect(() => {
    const g = active();
    if (g && loadedId() !== g.id) {
      setForm({ name: g.name || '', description: g.description || '', slug: g.slug || String(g.task_prefix || '').toLowerCase(), autoArchiveDays: String(g.autoArchiveDays ?? 7), scheduleArtifactRetentionDays: String(g.scheduleArtifactRetentionDays ?? 30) });
      setLoadedId(g.id);
      setSaveErr('');
    }
  });

  const slug = () => (form().slug || '').trim().toLowerCase();
  const slugValid = () => groupSlugOk(slug());
  const archiveDaysValid = () => {
    const raw = String(form().autoArchiveDays ?? '').trim();
    if (!/^\d+$/.test(raw)) return false;
    const n = Number(raw);
    return Number.isInteger(n) && n >= 1 && n <= 365;
  };
  const archiveDaysHint = () => {
    const raw = String(form().autoArchiveDays ?? '').trim();
    const n = Number(raw);
    const shown = /^\d+$/.test(raw) && n >= 1 && n <= 365 ? n : 'N';
    return `已签收 / 已停止超过 ${shown} 天后自动归档`;
  };
  const retentionDaysValid = () => {
    const raw = String(form().scheduleArtifactRetentionDays ?? '').trim();
    if (!/^\d+$/.test(raw)) return false;
    const n = Number(raw);
    return Number.isInteger(n) && n >= 0 && n <= 3650;
  };
  const retentionDaysHint = () => {
    const raw = String(form().scheduleArtifactRetentionDays ?? '').trim();
    const n = Number(raw);
    if (raw === '0') return '不自动清理定时任务产物；仍可在产物库按条件手动清理';
    const shown = /^\d+$/.test(raw) && n >= 0 && n <= 3650 ? n : 'N';
    return `定时任务产物超过 ${shown} 天后自动删除（文件 + 产物记录；普通任务产物不受影响）`;
  };
  const nextCode = () => `${(slug() || '…').toUpperCase()}-${(Number(active()?.task_seq) || 0) + 1}`;
  const slugHint = () => !slug() ? '请填写工作空间前缀（slug）' : !slugValid() ? '需以小写字母开头，1–16 位，仅含小写字母 / 数字 / 连字符，不能以连字符结尾' : '之后新建的任务使用这个编号前缀；历史任务编号不变';

  async function saveGroup(e) {
    e?.preventDefault?.();
    const g = active();
    if (!g || saving()) return;
    if (!form().name.trim()) { setSaveErr('请填写工作空间名称'); return; }
    if (!slugValid()) { setSaveErr(slugHint()); return; }
    if (!archiveDaysValid()) { setSaveErr('自动归档周期需为 1–365 的整数天'); return; }
    if (!retentionDaysValid()) { setSaveErr('定时任务产物保留天数需为 0–3650 的整数天（0=不自动清理）'); return; }
    setSaving(true); setSaveErr('');
    try {
      const days = Number(String(form().autoArchiveDays).trim());
      const retentionDays = Number(String(form().scheduleArtifactRetentionDays).trim());
      const r = await putJson(`/api/groups/${encodeURIComponent(g.id)}`, { name: form().name.trim(), description: form().description.trim(), slug: slug(), autoArchiveDays: days, scheduleArtifactRetentionDays: retentionDays });
      if (r.group) setForm({ name: r.group.name || '', description: r.group.description || '', slug: r.group.slug || '', autoArchiveDays: String(r.group.autoArchiveDays ?? days), scheduleArtifactRetentionDays: String(r.group.scheduleArtifactRetentionDays ?? retentionDays) });
      await api.refetch();
      props.onGroupsChanged?.();
      props.toast('工作空间设置已保存');
    } catch (err) {
      const msg = err?.message || '保存失败';
      setSaveErr(msg); props.toast(msg, 'error');
    } finally { setSaving(false); }
  }

  async function uploadFile(file) {
    const g = active();
    if (!g || !file || uploading()) return;
    const clearFileInput = () => { if (fileEl) fileEl.value = ''; };
    if (!GROUP_LOGO_TYPES.includes(file.type)) { clearFileInput(); props.toast('仅支持 PNG、JPG、WebP、GIF、SVG 图片', 'error'); return; }
    if (file.size > 2 * 1024 * 1024) { clearFileInput(); props.toast('Logo 图片不能超过 2 MB', 'error'); return; }
    setUploading(true);
    try {
      const dataUrl = await readFileAsDataUrl(file);
      await postJson(`/api/groups/${encodeURIComponent(g.id)}/logo`, { dataUrl });
      await api.refetch();
      props.onGroupsChanged?.();
      props.toast('工作空间 Logo 已更新');
    } catch (err) { props.toast(err?.message || 'Logo 上传失败', 'error'); }
    finally { setUploading(false); clearFileInput(); }
  }

  async function removeLogo() {
    const g = active();
    if (!g || !g.logoUrl || removing()) return;
    if (typeof window !== 'undefined' && !window.confirm(`移除「${g.name}」的工作空间 Logo？`)) return;
    setRemoving(true);
    try {
      await deleteJson(`/api/groups/${encodeURIComponent(g.id)}/logo`);
      await api.refetch();
      props.onGroupsChanged?.();
      props.toast('已移除工作空间 Logo');
    } catch (err) { props.toast(err?.message || '移除失败', 'error'); }
    finally { setRemoving(false); }
  }

  return (
    <Show when={active()} fallback={api.loading() ? <div class="card"><Spinner /></div> : <ErrorBox message={api.error()} onRetry={api.refetch} />}>
      <Panel class="ws-settings-panel group-identity-panel">
        <div class="card-head ws-settings-head">
          <div><h2>工作空间设置</h2></div>
        </div>
        <div class="ws-settings-grid group-identity-grid">
          <div class={`group-id-hero ws-logo-card ${dragOver() ? 'is-drag' : ''}`}
            onDragOver={(e) => { e.preventDefault(); setDragOver(true); }}
            onDragLeave={() => setDragOver(false)}
            onDrop={(e) => { e.preventDefault(); setDragOver(false); uploadFile(e.dataTransfer?.files?.[0]); }}>
            <div class="group-id-logo" title="拖入图片即可上传">
              <Show when={active()?.logoUrl} fallback={<GroupLogo group={active()} size={72} />}>
                <img src={active().logoUrl} alt={`${active().name} Logo`} width="72" height="72" />
              </Show>
            </div>
            <div class="group-id-hero-body">
              <b>工作空间 Logo</b>
              <div class="group-id-hero-actions">
                <input ref={(el) => { fileEl = el; }} type="file" accept="image/png,image/jpeg,image/webp,image/gif,image/svg+xml" style={{ display: 'none' }} onChange={(e) => uploadFile(e.currentTarget.files?.[0])} aria-label="选择工作空间 Logo 图片" />
                <button type="button" class="btn btn-primary btn-sm" onClick={() => fileEl?.click()} disabled={uploading()}>
                  <Show when={uploading()} fallback={<Icon name="ArrowUpFromLine" size={14} />}><Icon name="LoaderCircle" size={14} class="spin" /></Show>
                  {active()?.logoUrl ? '更换 Logo' : '上传 Logo'}
                </button>
                <Show when={active()?.logoUrl}>
                  <button type="button" class="btn btn-ghost btn-sm" onClick={removeLogo} disabled={removing()}>
                    <Icon name="Trash2" size={14} /> 移除
                  </button>
                </Show>
              </div>
              <span class="field-hint">PNG / JPG / WebP / GIF / SVG，≤ 2 MB；可拖入图片。</span>
            </div>
          </div>
          <form class="group-identity-form ws-settings-form" onSubmit={saveGroup}>
            <div class="field-row two">
              <div class="field">
                <label for="group-name-input">工作空间名称</label>
                <input id="group-name-input" type="text" autocomplete="off" maxlength={40} value={form().name} onInput={(e) => setForm({ ...form(), name: e.currentTarget.value })} />
              </div>
              <div class="field">
                <label for="group-slug-input">编号前缀（slug）</label>
                <input id="group-slug-input" type="text" class="mono" autocomplete="off" autocapitalize="none" spellcheck={false} maxlength={16}
                  value={form().slug} placeholder="例如 growth"
                  aria-invalid={slug() && !slugValid() ? 'true' : 'false'}
                  onInput={(e) => setForm({ ...form(), slug: e.currentTarget.value.toLowerCase().replace(/[^a-z0-9-]/g, '') })} />
              </div>
            </div>
            <div class="field">
              <label for="group-desc-input">描述 <span class="optional">可选</span></label>
              <textarea id="group-desc-input" rows={2} maxlength={200} value={form().description} onInput={(e) => setForm({ ...form(), description: e.currentTarget.value })} />
            </div>
            <div class="field">
              <label for="group-auto-archive-days">自动归档周期（天）</label>
              <input id="group-auto-archive-days" data-testid="group-auto-archive-days" name="autoArchiveDays" type="number" min="1" max="365" step="1" inputmode="numeric"
                value={form().autoArchiveDays} aria-invalid={!archiveDaysValid() ? 'true' : 'false'} aria-describedby="group-auto-archive-days-hint"
                onInput={(e) => { setForm({ ...form(), autoArchiveDays: e.currentTarget.value }); if (saveErr()) setSaveErr(''); }} />
              <span class="field-hint" id="group-auto-archive-days-hint">{archiveDaysHint()}</span>
              <Show when={!archiveDaysValid() && saveErr() !== '自动归档周期需为 1–365 的整数天'}><div class="form-warn"><Icon name="AlertTriangle" size={14} /> 自动归档周期需为 1–365 的整数天</div></Show>
            </div>
            <div class="field">
              <label for="group-schedule-artifact-retention-days">定时任务产物保留（天）</label>
              <input id="group-schedule-artifact-retention-days" data-testid="group-schedule-artifact-retention-days" name="scheduleArtifactRetentionDays" type="number" min="0" max="3650" step="1" inputmode="numeric"
                value={form().scheduleArtifactRetentionDays} aria-invalid={!retentionDaysValid() ? 'true' : 'false'} aria-describedby="group-schedule-artifact-retention-days-hint"
                onInput={(e) => { setForm({ ...form(), scheduleArtifactRetentionDays: e.currentTarget.value }); if (saveErr()) setSaveErr(''); }} />
              <span class="field-hint" id="group-schedule-artifact-retention-days-hint">{retentionDaysHint()}</span>
              <Show when={!retentionDaysValid() && saveErr() !== '定时任务产物保留天数需为 0–3650 的整数天（0=不自动清理）'}><div class="form-warn"><Icon name="AlertTriangle" size={14} /> 定时任务产物保留天数需为 0–3650 的整数天（0=不自动清理）</div></Show>
            </div>
            <div class={`group-slug-preview ${slugValid() ? '' : 'is-bad'}`}>
              <span class="group-slug-preview-label">下一个任务编号</span>
              <code>{nextCode()}</code>
              <span class="group-slug-hint">{slugHint()}</span>
            </div>
            <Show when={saveErr()}><div class="form-warn"><Icon name="AlertTriangle" size={14} /> {saveErr()}</div></Show>
            <div class="settings-actions ws-settings-actions">
              <button type="submit" class="btn btn-primary" disabled={saving() || !form().name.trim() || !slugValid()}>
                <Show when={saving()} fallback={<Icon name="Save" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show> 保存工作空间设置
              </button>
              <span class="save-note">小写字母、数字与连字符；历史编号不变</span>
            </div>
          </form>
        </div>
      </Panel>
    </Show>
  );
}


// ===========================================================================
// Settings
// ===========================================================================
export function SettingsView(props) {
  // 原设置页的 tab 已提升为侧栏「设置」下的子菜单；这里直接按路由 ?tab= 渲染对应面板。
  const tab = () => settingsTabOf(props.initialTab);
  const api = useApi('/api/settings', props.tick);
  const data = () => api.data();
  const [form, setForm] = createSignal(null);
  const [saving, setSaving] = createSignal(false);
  const [rotating, setRotating] = createSignal(false);
  // ---- platform feedback iteration target (Settings → 运行策略) ----
  const [fbGroups, setFbGroups] = createSignal([]);
  const [fbProjects, setFbProjects] = createSignal([]);
  const [fbSaving, setFbSaving] = createSignal(false);
  const [fbErr, setFbErr] = createSignal('');
  let fbProjectsGid = null;
  createEffect(() => {
    const d = data();
    if (d?.settings && form() === null) setForm({ ...d.settings });
  });
  const s = () => form() || data()?.settings || {};
  const h = () => data()?.health || {};
  createEffect(() => {
    props.groupEpoch;
    (async () => {
      try { const r = await getJson('/api/groups'); setFbGroups(r.groups || []); } catch { /* keep previous */ }
    })();
  });
  createEffect(() => {
    const gid = String(s().feedbackTargetGroupId || '');
    if (gid === fbProjectsGid) return;
    fbProjectsGid = gid;
    setFbProjects([]);
    if (!gid) return;
    (async () => {
      try { const r = await getJson('/api/projects?group=' + encodeURIComponent(gid)); if (fbProjectsGid === gid) setFbProjects(r.projects || []); } catch { /* ignore */ }
    })();
  });
  async function saveFeedbackTarget() {
    if (fbSaving()) return;
    setFbSaving(true); setFbErr('');
    try {
      const r = await putJson('/api/settings', { feedbackTargetGroupId: String(s().feedbackTargetGroupId || ''), feedbackTargetProjectId: String(s().feedbackTargetProjectId || '') });
      setForm({ ...r.settings });
      props.toast('平台反馈迭代目标已保存');
      api.refetch();
    } catch (e) { const m = e?.message || '保存失败'; setFbErr(m); props.toast(m, 'error'); }
    finally { setFbSaving(false); }
  }
  // Runtime execution plane: selected runtime + Runtime-host CLI probe results.
  const runtime0 = () => h().runtime?.runtimes?.[0] || {};
  const runtimeHost = () => runtime0().host || h().runtime?.host || '—';
  const runtimeEndpoint = () => runtime0().endpoint || h().runtime?.url || '—';
  const apiClis = () => { const v = runtime0().clis; return Array.isArray(v) ? v : []; };
  const apiCliCheckedAt = () => {
    const ts = Number(runtime0().cliCheckedAt) || 0;
    if (ts > 0) return ts;
    return apiClis().reduce((max, c) => Math.max(max, Number(c?.checkedAt) || 0), 0);
  };
  // The refresh response is applied immediately, so embedded Runtime mode (where the probe
  // result is not persisted to the registry) still reflects the fresh CLIs; once the regular
  // /api/settings poll reports the same-or-newer snapshot, the API data takes over again.
  const [cliRefreshResult, setCliRefreshResult] = createSignal(null);
  const cliSnapshot = () => {
    const ov = cliRefreshResult();
    const apiTs = apiCliCheckedAt();
    if (ov && ov.endpoint === runtimeEndpoint() && ov.checkedAt > apiTs) return ov;
    return { clis: apiClis(), checkedAt: apiTs };
  };
  const clis = () => cliSnapshot().clis;
  const cliByExec = (id) => clis().find((c) => c && c.executor === id) || null;
  const cliExecutors = () => { const list = h().executors || []; return list.length ? list : CLI_FALLBACK_EXECUTORS; };
  const [cliRefreshing, setCliRefreshing] = createSignal(false);
  const [cliNow, setCliNow] = createSignal(Date.now());
  // Keep "检测于 N 秒前" live without depending on the global poll tick.
  createEffect(() => {
    if (tab() !== 'runtime') return;
    setCliNow(Date.now());
    const timer = setInterval(() => setCliNow(Date.now()), 1000);
    onCleanup(() => clearInterval(timer));
  });
  const cliCheckedAt = () => cliSnapshot().checkedAt;
  const cliCheckedText = () => {
    const ts = cliCheckedAt();
    if (!ts) return '尚未检测';
    const diff = Math.max(0, Math.floor((cliNow() - ts) / 1000));
    if (diff < 2) return '刚刚检测';
    if (diff < 60) return `检测于 ${diff} 秒前`;
    if (diff < 3600) return `检测于 ${Math.floor(diff / 60)} 分钟前`;
    if (diff < 86400) return `检测于 ${Math.floor(diff / 3600)} 小时前`;
    return `检测于 ${fmtDateTime(ts)}`;
  };
  const cliCheckedTitle = () => (cliCheckedAt() ? `最近检测：${fmtDateTime(cliCheckedAt())}` : '尚未收到 CLI 检测结果');
  const cliAvailableCount = () => clis().filter((c) => c && c.available === true).length;
  const cliRuntimeGate = () => {
    const rt = h().runtime || {};
    if (rt.mode === 'remote' && !rt.online) return 'Runtime 离线或未注册，暂无法重新检测';
    return '';
  };
  const cliRefreshDisabled = () => cliRefreshing() || !!cliRuntimeGate();
  const cliEmptyHint = () => {
    const rt = h().runtime || {};
    if (rt.mode === 'remote' && !rt.online) return '请确认 Runtime 已启动并上线；上报后会自动显示，离线期间暂无法重新检测。';
    return '等待 Runtime 上报，或点击「重新检测」立即探测 Runtime 主机上的 CLI。';
  };
  const execName = (id) => (h().executors || []).find((e) => e.id === id)?.label || ({ 'dsh-acp': 'DSH ACP', 'opencode-acp': 'opencode ACP', 'pi-rpc': 'pi RPC', 'codex-cli': 'Codex CLI' }[id] || id || 'DSH ACP');
  const execHint = (id) => (h().executors || []).find((e) => e.id === id)?.hint || '';
  const roleExecs = () => h().roleExecutors || [];
  const set = (k, v) => setForm((f) => ({ ...(f || {}), [k]: v }));
  const valid = () => Number(s().softHandoffPct) > 0 && Number(s().softHandoffPct) < Number(s().hardHandoffPct) && Number(s().hardHandoffPct) <= 100;

  async function save() {
    if (!valid()) { props.toast('软阈值必须大于 0 且小于硬阈值（硬阈值 ≤ 100）', 'error'); return; }
    setSaving(true);
    try {
      const r = await putJson('/api/settings', {
        softHandoffPct: Number(s().softHandoffPct), hardHandoffPct: Number(s().hardHandoffPct), reuseSession: Boolean(s().reuseSession),
        reviewer: Boolean(s().reviewer), tester: Boolean(s().tester), maxReviewRounds: Number(s().maxReviewRounds), maxTestRounds: Number(s().maxTestRounds),
        estimateTriggerPct: Number(s().estimateTriggerPct), coalesceSec: Number(s().coalesceSec), maxSteerPerRun: Number(s().maxSteerPerRun), archiveOldSessions: Boolean(s().archiveOldSessions),
      });
      setForm({ ...r.settings });
      props.toast('设置已保存');
      api.refetch();
    } catch (e) { props.toast(e?.message || '保存失败', 'error'); }
    finally { setSaving(false); }
  }

  async function rotate() {
    if (rotating()) return;
    setRotating(true);
    try {
      const r = await postJson('/api/main/rotate');
      props.toast(`Main Session 已轮替：${r.from} → ${r.to}`);
      api.refetch();
    } catch (e) { props.toast(e?.message || '轮替失败', 'error'); }
    finally { setRotating(false); }
  }

  async function copyRuntimeCmd() {
    let ok = false;
    try {
      if (navigator.clipboard?.writeText) { await navigator.clipboard.writeText(RUNTIME_ADD_CMD); ok = true; }
    } catch { ok = false; }
    if (!ok) {
      try {
        const ta = document.createElement('textarea');
        ta.value = RUNTIME_ADD_CMD;
        ta.setAttribute('readonly', '');
        ta.style.position = 'fixed';
        ta.style.top = '-9999px';
        ta.style.opacity = '0';
        document.body.appendChild(ta);
        ta.select();
        ok = document.execCommand('copy');
        ta.remove();
      } catch { ok = false; }
    }
    if (ok) props.toast('已复制 Runtime 启动/注册命令');
    else props.toast('复制失败，请手动选择命令', 'error');
  }

  async function refreshCliEnv() {
    if (cliRefreshing() || cliRuntimeGate()) return;
    setCliRefreshing(true);
    try {
      const r = await postJson('/api/runtimes/cli/refresh', {});
      if (r?.ok === false) {
        props.toast(r?.error || 'CLI 环境重新检测失败', 'error');
      } else {
        const rows = Array.isArray(r?.clis) ? r.clis : [];
        const ts = Number(r?.checkedAt) || rows.reduce((max, c) => Math.max(max, Number(c?.checkedAt) || 0), 0);
        if (ts > 0) setCliRefreshResult({ clis: rows, checkedAt: ts, endpoint: runtimeEndpoint() });
        const okN = rows.filter((c) => c && c.available === true).length;
        props.toast(rows.length ? `CLI 环境已重新检测：${okN} / ${rows.length} 可用` : 'CLI 环境已重新检测');
      }
      await api.refetch();
    } catch (e) {
      props.toast(e?.message || 'CLI 环境重新检测失败', 'error');
    } finally {
      setCliRefreshing(false);
    }
  }

  return (
    <Show when={data()} fallback={api.loading() ? <div class="view"><Spinner /></div> : <div class="view"><ErrorBox message={api.error()} onRetry={api.refetch} /></div>}>
      <div class="view settings-view">
        <PageHead eyebrow="空间设置" title={SETTINGS_TAB_META[tab()].label} desc={SETTINGS_TAB_META[tab()].desc} />

        <Show when={tab() === 'workspace'}>
          <section class="settings-workspace" aria-label="工作空间设置">
            <GroupIdentityPanel tick={props.tick} toast={props.toast} onGroupsChanged={props.onGroupsChanged} />
          </section>
        </Show>

        <Show when={tab() === 'policy'}>
          <div class="settings-grid">
            <div class="settings-main">
<Panel class="fb-target-panel">
              <div class="card-head"><div><h2>平台反馈迭代（平台管理员）</h2></div></div>
              <div class="settings-form">
                <p class="field-hint">平台级共享反馈池；转为迭代任务后自动归入下面的空间与项目，普通用户无感。仅平台管理员维护。</p>
                <div class="field-row two">
                  <div class="field">
                    <label for="set-fb-target-group">平台迭代工作空间</label>
                    <SelectMenu value={String(s().feedbackTargetGroupId || '')} onChange={(v) => { set('feedbackTargetGroupId', v); set('feedbackTargetProjectId', ''); setFbErr(''); }} options={[{ value: '', label: '未设置（反馈转任务会提示未配置）' }, ...fbGroups().map((g) => ({ value: g.id, label: g.name }))]} ariaLabel="平台反馈迭代目标工作空间" />
                    <span class="field-hint">平台团队自己的工作空间</span>
                  </div>
                  <div class="field">
                    <label for="set-fb-target-project">平台迭代项目</label>
                    <SelectMenu value={String(s().feedbackTargetProjectId || '')} onChange={(v) => { set('feedbackTargetProjectId', v); setFbErr(''); }} options={[{ value: '', label: '不指定（按反馈描述自动识别）' }, ...fbProjects().map((p) => ({ value: p.id, label: p.name }))]} ariaLabel="平台反馈迭代目标项目" />
                    <span class="field-hint">自动绑定该项目默认代码库</span>
                  </div>
                </div>
                <Show when={fbErr()}><div class="form-warn"><Icon name="AlertTriangle" size={14} /> {fbErr()}</div></Show>
                <div class="settings-actions">
                  <button type="button" class="btn btn-primary" onClick={saveFeedbackTarget} disabled={fbSaving()}>
                    <Show when={fbSaving()} fallback={<Icon name="Check" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show> 保存平台反馈迭代目标
                  </button>
                  <span class="save-note">保存后对新转任务生效</span>
                </div>
              </div>
            </Panel>
<Panel>
              <div class="card-head"><div><h2>Session 与 handoff</h2></div></div>
              <div class="settings-form">
                <div class="field-row two">
                  <div class="field">
                    <label for="set-soft-handoff">软阈值（%）— 主动 handoff / 轮替</label>
                    <input id="set-soft-handoff" type="number" min="10" max="95" value={s().softHandoffPct} onInput={(e) => set('softHandoffPct', e.currentTarget.value)} />
                    <span class="field-hint">达到后下一轮换新会话并交接摘要。</span>
                  </div>
                  <div class="field">
                    <label for="set-hard-handoff">硬阈值（%）— 临近上限强制交接</label>
                    <input id="set-hard-handoff" type="number" min="20" max="100" value={s().hardHandoffPct} onInput={(e) => set('hardHandoffPct', e.currentTarget.value)} />
                    <span class="field-hint">临近上限强制交接；无原生用量时按估算，兜底 {s().estimateTriggerPct}%。</span>
                  </div>
                </div>
                <Show when={!valid()}>
                  <div class="form-warn"><Icon name="AlertTriangle" size={14} /> 软阈值必须大于 0 且小于硬阈值（硬阈值 ≤ 100）。</div>
                </Show>
                <div class="field-row two">
                  <div class="field">
                    <label for="set-max-review">Reviewer 最大返工轮次</label>
                    <input id="set-max-review" type="number" min="0" max="5" value={s().maxReviewRounds} onInput={(e) => set('maxReviewRounds', e.currentTarget.value)} />
                  </div>
                  <div class="field">
                    <label for="set-max-test">Tester 最大返工轮次</label>
                    <input id="set-max-test" type="number" min="0" max="5" value={s().maxTestRounds} onInput={(e) => set('maxTestRounds', e.currentTarget.value)} />
                  </div>
                </div>
                <div class="toggle-block">
                  <Toggle checked={Boolean(s().reuseSession)} onChange={(v) => set('reuseSession', v)} label="同任务同角色复用 Agent Session" hint="同任务同角色复用会话，只发增量。" />
                  <Toggle checked={Boolean(s().reviewer)} onChange={(v) => set('reviewer', v)} label="启用 Reviewer（独立审核）" hint="独立审核产出，问题退回 Builder。" />
                  <Toggle checked={Boolean(s().tester)} onChange={(v) => set('tester', v)} label="启用 Tester（独立验收）" hint="独立验收，通过后交付待签收。" />
                  <Toggle checked={Boolean(s().archiveOldSessions)} onChange={(v) => set('archiveOldSessions', v)} label="保留旧会话（归档，不删除）" hint="保留血缘与上下文。" />
                </div>
                <div class="settings-actions">
                  <button type="button" class="btn btn-primary" onClick={save} disabled={saving() || !valid()}>
                    <Show when={saving()} fallback={<Icon name="Check" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show> 保存设置
                  </button>
                  <span class="save-note">保存后对后续运行生效</span>
                </div>
              </div>
            </Panel>
            </div>
            <div class="settings-side">
<Panel class="ms-card">
              <div class="card-head"><div><h2>本工作空间 Main Session</h2></div></div>
              <div class="main-mini"><div class="mono main-mini-id">{h().mainSession?.id || 'main-global-s1'}</div><ContextBar pct={h().mainSession?.contextPct || 0} soft={s().softHandoffPct} hard={s().hardHandoffPct} /></div>
              <p class="ms-hint">达到软阈值自动轮替；路由与任务索引保留。</p>
              <button type="button" class="btn btn-soft btn-sm" onClick={rotate} disabled={rotating()}>
                <Show when={rotating()} fallback={<Icon name="History" size={14} />}><Icon name="LoaderCircle" size={14} class="spin" /></Show> 手动轮替 Main Session
              </button>
            </Panel>
            </div>
          </div>
        </Show>

        <Show when={tab() === 'runtime'}>
          <div class="settings-stack">
<Panel class="executor-panel">
              <div class="card-head"><div><h2>执行器（当前工作空间）</h2><span class="sub">按角色选择，统一由 Runtime 执行</span></div>
                <span class={`rt-state ${h().runtime?.online ? 'is-ok' : 'is-idle'}`}><span />{h().runtime?.online ? 'Runtime 在线' : 'Runtime 离线'}</span>
              </div>
              <div class="exec-role-list">
                <For each={roleExecs()}>
                  {(r) => (
                    <div class="exec-role-row">
                      <span class="exec-role-role">{ROLE_META[r.role]?.label || r.role}</span>
                      <div class="exec-role-main">
                        <b>{execName(r.executor)}</b>
                        <span>{execHint(r.executor)}</span>
                      </div>
                      <span class="exec-role-model mono" title={r.model ? `已选模型：${r.model}` : '未指定模型，使用执行器默认模型'}>{r.model || '默认模型'}</span>
                    </div>
                  )}
                </For>
              </div>
              <div class="exec-available">
                <span class="exec-avail-label">可选执行器</span>
                <For each={h().executors || []}>
                  {(e) => {
                    const cli = () => cliByExec(e.id);
                    return (
                      <Show when={cli()} fallback={<span class="exec-chip" title={e.hint}>{e.label}</span>}>
                        <span
                          class={`exec-chip exec-chip-cli is-${cliTone(cli())}`}
                          title={cliTooltip(e, cli())}
                          aria-label={`${e.label}：${cliChipAria(cli())}`}
                        >
                          <span class="exec-chip-dot" aria-hidden="true" />
                          <span class="exec-chip-text">
                            <span class="exec-chip-name">{e.label}</span>{' '}
                            <span class={`exec-chip-ver ${cliTone(cli()) === 'ok' ? 'mono' : ''}`}>{cliChipText(cli())}</span>
                          </span>
                        </span>
                      </Show>
                    );
                  }}
                </For>
              </div>
              <dl class="info-dl">
                <div><dt>注入能力</dt><dd>平台 MCP + Skills + 模型目录</dd></div>
                <div><dt>工作区</dt><dd class="mono workspace-path" title={h().workspaceRoot || '工作区根目录'}>{h().workspaceRoot ? `${h().workspaceRoot}/<任务编号>` : '—'}</dd></div>
              </dl>
              <div class="exec-info-footer">
                <span>角色执行器与模型在「子 Agent」里维护</span>
                <button type="button" class="btn btn-ghost btn-sm" onClick={() => props.navigate('/agents?tab=roles')}><Icon name="Cpu" size={13} /> 修改角色执行器 / 模型 <Icon name="ChevronRight" size={12} /></button>
              </div>
            </Panel>
            <Panel>
              <div class="card-head"><div><h2>Runtime 执行平面</h2><span class="sub">平台 / Runtime 分离；Agent CLI 在 Runtime 执行并回传 trace</span></div>
                <Show when={h().runtime?.online} fallback={<span class="rt-state is-idle"><span />未注册</span>}><span class="rt-state is-ok"><span />在线</span></Show>
              </div>
              <dl class="info-dl runtime-info-dl">
                <div><dt>运行模式</dt><dd>{h().runtime?.mode === 'remote' ? '分离：Platform + Runtime' : '内嵌（local）'}</dd></div>
                <div><dt>Runtime</dt><dd>{runtime0().name || '—'} <span class="mono">{runtime0().id || ''}</span></dd></div>
                <div><dt>主机</dt><dd class="mono" title={runtime0().host ? `Runtime 上报主机：${runtime0().host}` : 'Runtime 尚未上报主机名'}>{runtimeHost()}</dd></div>
                <div><dt>端点</dt><dd class="mono" title={runtimeEndpoint()}>{runtimeEndpoint()}</dd></div>
                <div><dt>可执行器</dt><dd>{(runtime0().executors || []).join(' · ') || '—'}</dd></div>
                <div><dt>心跳</dt><dd>{h().runtime?.online ? `${runtime0().lastHeartbeatAgoSec ?? 0} 秒前` : '等待 puck-runtime 注册'}</dd></div>
              </dl>
              <section class="cli-env" aria-label="CLI 环境" data-testid="cli-env">
                <div class="cli-env-head">
                  <div class="cli-env-head-main">
                    <div class="cli-env-title-line">
                      <h3><Icon name="Terminal" size={15} /> CLI 环境</h3>
                      <span class="cli-env-scope">在 Runtime 主机上检测</span>
                    </div>
                    <div class="cli-env-meta">
                      <span title={cliCheckedTitle()}>{cliCheckedText()}</span>
                      <Show when={clis().length > 0}>
                        <span class="cli-env-count">{cliAvailableCount()} / {clis().length} 可用</span>
                      </Show>
                      <Show when={cliRuntimeGate()}>
                        <span class="cli-env-gate"><Icon name="Info" size={11} /> {cliRuntimeGate()}</span>
                      </Show>
                    </div>
                  </div>
                  <button
                    type="button"
                    class="btn btn-ghost btn-sm cli-refresh-btn"
                    onClick={refreshCliEnv}
                    disabled={cliRefreshDisabled()}
                    aria-label="重新检测 Runtime 主机上的 CLI 环境"
                    aria-busy={cliRefreshing() ? 'true' : 'false'}
                    title={cliRuntimeGate() || '在 Runtime 主机上重新检测 dsh / opencode / pi / codex 的安装状态与版本'}
                    data-testid="cli-refresh"
                  >
                    <Show when={cliRefreshing()} fallback={<Icon name="RefreshCw" size={14} />}>
                      <Icon name="LoaderCircle" size={14} class="spin" />
                    </Show>
                    {cliRefreshing() ? '检测中…' : '重新检测'}
                  </button>
                </div>
                <Show
                  when={clis().length > 0}
                  fallback={
                    <div class="cli-empty">
                      <span class="cli-empty-ico"><Icon name="Terminal" size={16} /></span>
                      <div class="cli-empty-body">
                        <b>尚未收到 CLI 检测结果</b>
                        <p>{cliEmptyHint()}</p>
                      </div>
                    </div>
                  }
                >
                  <ul class="cli-env-list">
                    <For each={cliExecutors()}>
                      {(e) => {
                        const cli = () => cliByExec(e.id);
                        const tone = () => cliTone(cli());
                        const cmd = () => cli()?.command || CLI_FALLBACK_COMMANDS[e.id] || e.id || '—';
                        const ver = () => (tone() === 'ok' ? cliVersionText(cli()) : tone() === 'missing' ? '未安装' : '版本未知');
                        const errText = () => cli()?.error || (tone() === 'missing' ? `在 Runtime 主机上未找到命令 ${cmd()}` : '');
                        return (
                          <li class={`cli-row is-${tone()}`} title={cliTooltip(e, cli())} data-testid={`cli-row-${e.id}`}>
                            <span class={`cli-status-dot is-${tone()}`} role="img" aria-label={`CLI 状态：${cliStatusText(cli())}`} />
                            <div class="cli-row-main">
                              <div class="cli-row-top">
                                <b class="cli-row-label">{e.label}</b>
                                <code class="cli-row-cmd mono" title={cliCommandText(e, cli())}>{cmd()}</code>
                                <span class={`cli-ver-badge is-${tone()}`}>{ver()}</span>
                              </div>
                              <div class="cli-row-sub">
                                <Show when={cli()?.path}>
                                  <span class="cli-row-path mono" title={cli()?.path}>{cli()?.path}</span>
                                </Show>
                                <Show when={!cli()}>
                                  <span class="cli-row-err is-soft">尚未收到该执行器的检测结果</span>
                                </Show>
                                <Show when={errText()}>
                                  <span class={`cli-row-err ${tone() === 'missing' ? '' : 'is-soft'}`}>{errText()}</span>
                                </Show>
                                <Show when={cli() && !cli()?.version && cli()?.versionRaw && cli()?.versionRaw !== cli()?.error}>
                                  <span class="cli-row-raw mono" title={cli()?.versionRaw}>版本输出：{cli()?.versionRaw}</span>
                                </Show>
                                <Show when={tone() === 'unknown' && cli() && !cli()?.error && !cli()?.versionRaw}>
                                  <span class="cli-row-raw">已安装，未解析出版本号</span>
                                </Show>
                                <Show when={tone() === 'ok' && !cli()?.path}>
                                  <span class="cli-row-raw">路径未上报</span>
                                </Show>
                              </div>
                            </div>
                          </li>
                        );
                      }}
                    </For>
                  </ul>
                </Show>
              </section>
              <details class="runtime-guide">
                <summary><Icon name="BookOpen" size={13} /> 怎么添加 Runtime？</summary>
                <div class="runtime-guide-body">
                  <div class="runtime-guide-head">
                    <span>启动 <span class="mono">puck-runtime</span> 后自动注册，每 8 秒心跳。</span>
                    <button type="button" class="btn btn-ghost btn-sm" onClick={copyRuntimeCmd}>复制命令</button>
                  </div>
                  <pre class="runtime-guide-cmd">{RUNTIME_ADD_CMD}</pre>
                  <div class="runtime-guide-tips">
                    <span>· 环境变量：<span class="mono">PUCK_PLATFORM_URL</span>、<span class="mono">PUCK_RUNTIME_PORT</span>（默认 8011）、<span class="mono">PUCK_RUNTIME_ID</span>/<span class="mono">PUCK_RUNTIME_NAME</span>、<span class="mono">PUCK_RUNTIME_ENDPOINT</span>。</span>
                    <span>· Platform 通过 <span class="mono">PUCK_RUNTIME_URL</span> 选择 Runtime（默认 <span class="mono">http://127.0.0.1:8011</span>；<span class="mono">local</span> 为内嵌单进程）。</span>
                    <span>· 多 Runtime 共享 Platform 时，注册表展示全部在线/离线 Runtime，执行仍由 <span class="mono">PUCK_RUNTIME_URL</span> 指定。</span>
                  </div>
                </div>
              </details>
            </Panel>
          </div>
        </Show>

      </div>
    </Show>
  );
}
