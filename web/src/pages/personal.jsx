// 个人管理：仅属于当前登录用户的配置（网站登录凭据等），不随工作空间共享。
import { createSignal, For, Show } from 'solid-js';
import { Icon } from '../components/icons.jsx';
import { ConfirmModal, EmptyState, ErrorBox, Modal, PageHead, Spinner } from '../components/ui.jsx';
import { deleteJson, postJson, putJson, useApi } from '../lib/api.js';

function safeError(e, fallback) {
  return e?.message || fallback || '操作失败';
}

// 适用域名支持逗号（中英文）/换行 / 顿号 / 分号分隔；提交时转成去重数组。
function parseLoginSites(text) {
  const seen = new Set();
  const out = [];
  for (const part of String(text ?? '').split(/[\n,，、;；]+/)) {
    const site = part.trim();
    if (!site) continue;
    const dedupe = site.toLowerCase();
    if (seen.has(dedupe)) continue;
    seen.add(dedupe);
    out.push(site);
  }
  return out;
}

// 列表 / 编辑回填都走这里：兼容后端返回数组，也容忍旧的逗号分隔字符串。
function loginSitesOf(value) {
  if (Array.isArray(value)) return parseLoginSites(value.map((v) => String(v ?? '')).join('\n'));
  if (typeof value === 'string') return parseLoginSites(value);
  return [];
}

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

const LOGIN_DEFAULT_USERNAME_SELECTOR = '#username';
const LOGIN_DEFAULT_PASSWORD_SELECTOR = '#password';

function LoginModal(props) {
  const init = props.state?.login || null;
  const isEdit = Boolean(init);
  const [name, setName] = createSignal(init?.name || '');
  const [sitesText, setSitesText] = createSignal(loginSitesOf(init?.sites).join('\n'));
  const [loginUrl, setLoginUrl] = createSignal(init?.loginUrl || '');
  const [username, setUsername] = createSignal(init?.username || '');
  const [password, setPassword] = createSignal('');
  const [usernameSelector, setUsernameSelector] = createSignal(init?.usernameSelector || '');
  const [passwordSelector, setPasswordSelector] = createSignal(init?.passwordSelector || '');
  const [submitSelector, setSubmitSelector] = createSignal(init?.submitSelector || '');
  const [notes, setNotes] = createSignal(init?.notes || '');
  const [enabled, setEnabled] = createSignal(init ? Boolean(init.enabled) : true);
  const [busy, setBusy] = createSignal(false);
  const [err, setErr] = createSignal(null);

  function validateForm() {
    if (!name().trim()) { setErr('请填写名称'); return false; }
    if (!parseLoginSites(sitesText()).length) { setErr('请至少填写一个适用域名（逗号或换行分隔）'); return false; }
    if (!username().trim()) { setErr('请填写用户名'); return false; }
    if (!isEdit && !password()) { setErr('请填写密码'); return false; }
    const url = loginUrl().trim();
    if (url && !/^https?:\/\//i.test(url)) { setErr('登录入口 URL 需以 http:// 或 https:// 开头'); return false; }
    return true;
  }

  async function submit() {
    if (!validateForm()) return;
    setBusy(true); setErr(null);
    try {
      const nm = name().trim();
      const payload = {
        name: nm,
        sites: parseLoginSites(sitesText()),
        loginUrl: loginUrl().trim(),
        username: username().trim(),
        usernameSelector: usernameSelector().trim() || LOGIN_DEFAULT_USERNAME_SELECTOR,
        passwordSelector: passwordSelector().trim() || LOGIN_DEFAULT_PASSWORD_SELECTOR,
        submitSelector: submitSelector().trim(),
        notes: notes().trim(),
        enabled: enabled(),
      };
      if (isEdit) {
        if (password()) payload.password = password();
      } else {
        payload.password = password();
      }
      if (isEdit) await putJson(`/api/browser-logins/${encodeURIComponent(init.id)}`, payload);
      else await postJson('/api/browser-logins', payload);
      props.onSaved({ name: nm }, !isEdit);
    } catch (e) {
      setErr(safeError(e, '保存失败'));
      setBusy(false);
    }
  }

  return (
    <Modal
      title={isEdit ? '编辑网站登录凭据' : '新增网站登录凭据'}
      subtitle="凭据只保存给当前登录用户，不随工作空间共享；密码加密保存，真实值只注入浏览器，不进入模型上下文或日志。保存后从下一次运行开始生效。"
      onClose={props.onClose}
      width={720}
    >
      <div class="field-row two">
        <div class="field">
          <label>名称</label>
          <input type="text" autofocus autocomplete="off" placeholder="例如：示例站点测试账号" value={name()} onInput={(e) => setName(e.currentTarget.value)} />
        </div>
        <div class="field">
          <label>适用域名 <span class="optional">逗号或换行分隔，可填多个</span></label>
          <textarea rows={2} class="mono" spellcheck={false} placeholder={'例如：login.example.com\nexample.com'}
            value={sitesText()} onInput={(e) => setSitesText(e.currentTarget.value)} />
          <span class="field-hint">只填主机名（不带协议与路径），逗号或换行分隔；Agent 只在这些域名的登录页自动填写。若登录会跳转 SSO，请把 SSO 域名也列出（例如 <span class="mono">sso.example.com</span>、<span class="mono">auth.example.com</span>）。</span>
        </div>
      </div>
      <div class="field">
        <label>登录入口 URL <span class="optional">可选</span></label>
        <input type="url" class="mono" autocomplete="off" spellcheck={false} placeholder="https://example.com/login"
          value={loginUrl()} onInput={(e) => setLoginUrl(e.currentTarget.value)} />
        <span class="field-hint">用于访问并触发跳转登录；留空时由 Agent 在访问站点被重定向到登录页时自动填写。</span>
      </div>
      <div class="field-row two">
        <div class="field">
          <label>用户名</label>
          <input type="text" class="mono" autocomplete="off" spellcheck={false} placeholder="登录账号，例如工号 / 邮箱"
            value={username()} onInput={(e) => setUsername(e.currentTarget.value)} />
        </div>
        <div class="field">
          <label>密码 <span class="optional">{isEdit ? '留空表示不修改已保存的密码' : '加密保存，不回显'}</span></label>
          <input type="password" autocomplete="new-password" spellcheck={false}
            placeholder={isEdit ? '留空＝不修改已保存的密码' : '请输入登录密码'}
            value={password()} onInput={(e) => setPassword(e.currentTarget.value)} />
          <Show when={isEdit}>
            <span class="field-hint">留空保存不会修改已保存的密码{init?.hasPassword === false ? '（当前尚未保存密码）' : ''}；填写新密码才会覆盖。</span>
          </Show>
        </div>
      </div>
      <div class="field-row three">
        <div class="field">
          <label>用户名选择器</label>
          <input type="text" class="mono" autocomplete="off" spellcheck={false} placeholder={LOGIN_DEFAULT_USERNAME_SELECTOR}
            value={usernameSelector()} onInput={(e) => setUsernameSelector(e.currentTarget.value)} />
        </div>
        <div class="field">
          <label>密码选择器</label>
          <input type="text" class="mono" autocomplete="off" spellcheck={false} placeholder={LOGIN_DEFAULT_PASSWORD_SELECTOR}
            value={passwordSelector()} onInput={(e) => setPasswordSelector(e.currentTarget.value)} />
        </div>
        <div class="field">
          <label>提交按钮选择器 <span class="optional">可选</span></label>
          <input type="text" class="mono" autocomplete="off" spellcheck={false} placeholder="留空 = 按 Enter 提交"
            value={submitSelector()} onInput={(e) => setSubmitSelector(e.currentTarget.value)} />
        </div>
      </div>
      <div class="form-note login-form-note">
        <Icon name="Info" size={13} />
        <span>选择器用于定位登录表单中的用户名 / 密码输入框与提交按钮，仅在适用域名的登录页使用；用户名 / 密码选择器留空时分别使用 <span class="mono">#username</span>、<span class="mono">#password</span>，提交按钮留空则按 Enter。遇到短信验证码、扫码、MFA 等二次验证会停止并提示，不会自动绕过。</span>
      </div>
      <div class="field">
        <label>备注 <span class="optional">可选</span></label>
        <textarea rows={2} placeholder="例如：仅用于测试环境；账号由 QA 共用…" value={notes()} onInput={(e) => setNotes(e.currentTarget.value)} />
      </div>
      <label class="checkline">
        <input type="checkbox" checked={enabled()} onChange={(e) => setEnabled(e.currentTarget.checked)} />
        <span><b>启用此网站登录凭据</b><em>关闭后保留配置，但 Playwright 不会自动填写；可随时重新启用</em></span>
      </label>
      <Show when={err()}><div class="form-warn"><Icon name="AlertTriangle" size={14} /> {err()}</div></Show>
      <div class="modal-actions">
        <span class="modal-note"><Icon name="ShieldCheck" size={13} /> 仅当前用户可见 · 密码加密保存 · 不回显</span>
        <div class="modal-actions-right">
          <button class="btn btn-ghost" type="button" onClick={props.onClose} disabled={busy()}>取消</button>
          <button class="btn btn-primary" type="button" onClick={submit} disabled={busy()}>
            <Show when={busy()} fallback={<Icon name="Save" size={15} />}><Icon name="LoaderCircle" size={15} class="spin" /></Show>
            {isEdit ? '保存修改' : '创建凭据'}
          </button>
        </div>
      </div>
    </Modal>
  );
}

export function PersonalView(props) {
  const api = useApi('/api/browser-logins');
  const data = () => api.data() || { browserLogins: [] };
  const list = () => data().browserLogins || [];
  const enabledCount = () => list().filter((l) => l.enabled).length;
  const userName = () => data().userName || props.ownerName || '当前用户';
  const initial = () => String(userName()).trim().slice(0, 1) || '我';
  const [busy, setBusy] = createSignal(null);
  const [modal, setModal] = createSignal(null);
  const [confirm, setConfirm] = createSignal(null);

  async function toggleLogin(l) {
    if (busy()) return;
    setBusy(`login:${l.id}`);
    try {
      await putJson(`/api/browser-logins/${encodeURIComponent(l.id)}`, { enabled: !l.enabled });
      props.toast(`${l.enabled ? '已停用' : '已启用'}网站登录凭据「${l.name}」`);
      api.refetch();
    } catch (e) { props.toast(safeError(e, '操作失败'), 'error'); }
    finally { setBusy(null); }
  }

  async function confirmDelete() {
    const c = confirm();
    if (!c || busy()) return;
    setBusy('delete');
    try {
      await deleteJson(`/api/browser-logins/${encodeURIComponent(c.id)}`);
      props.toast(`已删除网站登录凭据「${c.name}」`);
      setConfirm(null);
      api.refetch();
    } catch (e) { props.toast(safeError(e, '删除失败'), 'error'); }
    finally { setBusy(null); }
  }

  return (
    <div class="view capabilities-view personal-view">
      <PageHead title="个人管理" desc="仅属于当前登录用户的个人配置；不随工作空间共享，也不会出现在团队空间的工具与技能里。" />

      <div class="personal-profile">
        <span class="personal-avatar">{initial()}</span>
        <div class="personal-profile-body">
          <b>{userName()}</b>
          <em>当前登录用户 · 个人配置</em>
        </div>
        <div class="personal-profile-note">
          网站登录凭据按用户隔离保存，不随工作空间切换或共享给团队；任务运行时只会注入你自己的凭据，模型上下文只看到占位名。
        </div>
      </div>

      <Show when={data()} fallback={api.loading() ? <Spinner /> : <ErrorBox message={api.error()} onRetry={api.refetch} />}>
        <div class="cap-section personal-section">
          <div class="cap-toolbar">
            <div class="cap-intro">
              <span class="cap-intro-ico is-login"><Icon name="LockKeyhole" size={17} /></span>
              <div class="cap-intro-body">
                <h2>网站登录凭据 <span class="cap-intro-count">已启用 {enabledCount()} / {list().length}</span></h2>
                <p>登记后，Agent 的 Playwright 在访问这些站点被重定向到登录页时，可自动填写账号密码；真实值只注入浏览器，不进入模型上下文或日志</p>
              </div>
            </div>
            <div class="cap-actions">
              <button class="btn btn-primary btn-sm" type="button" onClick={() => setModal({ mode: 'create' })}>
                <Icon name="Plus" size={14} /> 新增网站登录
              </button>
            </div>
          </div>

          <div class="login-security-note" role="note" aria-label="安全提示">
            <Icon name="TriangleAlert" size={16} />
            <div class="login-security-body">
              <b>安全提示</b>
              <span>仅用于登录，建议登记专用/测试账号；短信验证码、扫码、MFA 等二次验证无法全自动，Agent 会停下并提示</span>
            </div>
          </div>

          <Show when={list().length > 0} fallback={
            <EmptyState icon={<Icon name="LockKeyhole" size={20} />} title="还没有登记网站登录凭据"
              action={<div class="empty-actions"><button class="btn btn-primary btn-sm" type="button" onClick={() => setModal({ mode: 'create' })}><Icon name="Plus" size={14} /> 新增网站登录</button></div>}>
              登记站点账号后，Playwright 访问这些站点被重定向到登录页时会自动填写；凭据只属于当前用户，加密保存，真实值不进入模型上下文或日志。
            </EmptyState>
          }>
            <div class="cap-list">
              <For each={list()}>
                {(l) => {
                  const sites = () => loginSitesOf(l.sites);
                  const secretNames = () => l.secretNames || {};
                  return (
                    <div class={`cap-card login-card ${l.enabled ? '' : 'is-off'}`}>
                      <div class="cap-card-head">
                        <span class="cap-card-ico is-login"><Icon name="LockKeyhole" size={16} /></span>
                        <div class="cap-card-title">
                          <div class="cap-name-row">
                            <b class="cap-name">{l.name}</b>
                            <span class={`cap-badge is-${l.enabled ? 'on' : 'off'}`}><span class="cap-badge-dot" />{l.enabled ? '已启用' : '未启用'}</span>
                            <Show when={l.hasPassword}><span class="cap-badge is-soft"><Icon name="LockKeyhole" size={10} /> 密码已保存</span></Show>
                            <Show when={l.hasPassword === false}><span class="cap-badge is-warn-dot"><span class="cap-badge-dot" /> 缺少密码</span></Show>
                          </div>
                          <Show when={l.notes}>
                            <p class="cap-desc login-notes" title={l.notes}><span class="login-notes-label">备注</span>{l.notes}</p>
                          </Show>
                        </div>
                        <div class="cap-card-controls">
                          <button type="button" role="switch" aria-checked={Boolean(l.enabled)} aria-label={`${l.enabled ? '停用' : '启用'} ${l.name}`}
                            class={`switch ${l.enabled ? 'is-on' : ''}`} title={l.enabled ? '点击停用' : '点击启用'}
                            disabled={busy() === `login:${l.id}`} onClick={() => toggleLogin(l)}><span /></button>
                          <button type="button" class="cap-icon-btn" title="编辑网站登录凭据" aria-label={`编辑 ${l.name}`} onClick={() => setModal({ mode: 'edit', login: l })}>
                            <Icon name="Pencil" size={14} />
                          </button>
                          <button type="button" class="cap-icon-btn is-danger" title="删除网站登录凭据" aria-label={`删除 ${l.name}`} onClick={() => setConfirm({ kind: 'login', id: l.id, name: l.name })}>
                            <Icon name="Trash2" size={14} />
                          </button>
                        </div>
                      </div>
                      <div class="cap-facts">
                        <span class="cap-fact">
                          <span class="cap-fact-label">适用域名</span>
                          <Show when={sites().length} fallback={<span class="cap-fact-val login-fact-empty">—</span>}>
                            <span class="mono cap-fact-val" title={sites().join(', ')}>{breakablePath(sites().join(' · '))}</span>
                          </Show>
                        </span>
                        <span class="cap-fact">
                          <span class="cap-fact-label">用户名</span>
                          <span class="mono cap-fact-val">{l.username || '—'}</span>
                        </span>
                        <span class="cap-fact">
                          <span class="cap-fact-label">登录入口</span>
                          <Show when={l.loginUrl} fallback={<span class="cap-fact-val login-fact-empty">未填写</span>}>
                            <span class="mono cap-fact-val" title={l.loginUrl}>{breakablePath(l.loginUrl)}</span>
                          </Show>
                        </span>
                        <span class="cap-fact">
                          <span class="cap-fact-label">占位名</span>
                          <span class="cap-fact-val login-secret-names">
                            <span>用户名 <code class="mono">{secretNames().username || '—'}</code></span>
                            <span>密码 <code class="mono">{secretNames().password || '—'}</code></span>
                          </span>
                        </span>
                      </div>
                    </div>
                  );
                }}
              </For>
            </div>
            <div class="cap-footnote">
              <Icon name="Info" size={13} />
              <span>凭据按用户隔离保存，接口不回显密码明文；运行时真实账号密码通过 Playwright secrets 注入浏览器，模型上下文只看到占位名。</span>
            </div>
          </Show>
        </div>
      </Show>

      <Show when={modal()}>
        <LoginModal
          state={modal()}
          onClose={() => setModal(null)}
          onSaved={(login, isNew) => {
            setModal(null);
            props.toast(isNew ? `已新增网站登录凭据「${login.name}」` : `已保存网站登录凭据「${login.name}」`);
            api.refetch();
          }}
        />
      </Show>
      <Show when={confirm()}>
        <ConfirmModal
          title={`删除网站登录凭据「${confirm().name}」？`}
          subtitle="删除后该站点账号密码不再保存；Playwright 访问被重定向到登录页时不会自动填写。"
          confirmLabel="确认删除" danger busy={busy() === 'delete'}
          onClose={() => { if (busy() !== 'delete') setConfirm(null); }} onConfirm={confirmDelete}
        >
          此操作不可撤销。该凭据只属于当前登录用户，不会影响团队空间其他成员。
        </ConfirmModal>
      </Show>
    </div>
  );
}
