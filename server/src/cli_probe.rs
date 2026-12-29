//! Runtime-host CLI availability / version probing.
//!
//! The Runtime (execution plane) owns the coding-agent CLIs, so the probe runs on the Runtime
//! host: each executor's command is resolved from `PATH` (or used as a direct path) and invoked
//! with `--version` under a short timeout. The result is exposed through the Runtime's
//! `/healthz`, `/v1/info` and `/v1/cli/refresh` endpoints and mirrored into the platform's
//! `runtimes` registry (`cli_info`). Nothing here mutates state or persists data.

use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::process::Command;

/// Wall-clock budget for one `--version` invocation.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(6);
/// `versionRaw` is capped at this many characters.
const VERSION_RAW_MAX_CHARS: usize = 240;

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// One executor CLI probe result. Serializes with the exact camelCase contract keys.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliProbeResult {
    pub executor: String,
    pub label: String,
    pub command: String,
    pub args: Vec<String>,
    pub available: bool,
    pub version: Option<String>,
    pub version_raw: Option<String>,
    pub path: Option<String>,
    pub error: Option<String>,
    pub checked_at: i64,
    pub duration_ms: i64,
}

/// Result of probing every executor CLI (`clis` in fixed order + aggregate `checkedAt`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliProbeAll {
    pub clis: Vec<CliProbeResult>,
    pub checked_at: i64,
}

/// Internal probe specification (one per executor).
#[derive(Debug, Clone)]
struct CliSpec {
    executor: &'static str,
    label: &'static str,
    command: String,
    args: Vec<String>,
}

impl CliSpec {
    fn new(executor: &'static str, label: &'static str, command: impl Into<String>) -> Self {
        CliSpec { executor, label, command: command.into(), args: vec!["--version".to_string()] }
    }
}

/// `dsh-acp` command: non-empty `DSH_BIN` env wins, otherwise plain `dsh` from PATH.
fn dsh_command(env_value: Option<&str>) -> String {
    match env_value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => v.to_string(),
        None => "dsh".to_string(),
    }
}

/// `codex-cli` command: non-empty `CODEX_BIN` env wins, otherwise plain `codex` from PATH.
fn codex_command(env_value: Option<&str>) -> String {
    match env_value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => v.to_string(),
        None => "codex".to_string(),
    }
}

/// The four executors in their fixed display/probe order.
fn default_specs() -> Vec<CliSpec> {
    let dsh = dsh_command(std::env::var("DSH_BIN").ok().as_deref());
    let codex = codex_command(std::env::var("CODEX_BIN").ok().as_deref());
    vec![
        CliSpec::new("dsh-acp", "DSH ACP", dsh),
        CliSpec::new("opencode-acp", "opencode ACP", "opencode"),
        CliSpec::new("pi-rpc", "pi RPC", "pi"),
        CliSpec::new("codex-cli", "Codex CLI", codex),
    ]
}

fn semver_regex() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?").expect("valid semver regex")
    })
}

/// Extract the first semver-like token (`1.2.3`, `1.2.3-rc.1`, `1.2.3+build.5`, ...) from output.
fn parse_version(output: &str) -> Option<String> {
    semver_regex().find(output).map(|m| m.as_str().to_string())
}

/// First non-empty output line, trimmed.
fn first_nonempty_line(output: &str) -> Option<&str> {
    output.lines().map(str::trim).find(|l| !l.is_empty())
}

/// stdout first, then stderr (both lossily decoded, edge whitespace trimmed).
fn combine_output(stdout: &[u8], stderr: &[u8]) -> String {
    let out = String::from_utf8_lossy(stdout);
    let err = String::from_utf8_lossy(stderr);
    let out = out.trim();
    let err = err.trim();
    match (out.is_empty(), err.is_empty()) {
        (true, true) => String::new(),
        (true, false) => err.to_string(),
        (false, true) => out.to_string(),
        (false, false) => format!("{}\n{}", out, err),
    }
}

fn absolute_path(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map(|cwd| cwd.join(p)).unwrap_or_else(|_| p.to_path_buf())
    }
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(m) => m.is_file() && (m.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path).map(|m| m.is_file()).unwrap_or(false)
}

/// Resolve `command` to an absolute executable path.
///
/// - Commands containing `/` are treated as direct paths (relative ones are anchored at cwd).
/// - Otherwise every entry of `path_env` (or the process `PATH` when `None`) is searched in order.
/// - On Unix a candidate must be a regular file with at least one executable bit set.
fn resolve_executable(command: &str, path_env: Option<&OsStr>) -> Result<PathBuf, String> {
    let command = command.trim();
    if command.is_empty() {
        return Err("未配置可执行命令".to_string());
    }
    if command.contains('/') || (cfg!(windows) && command.contains('\\')) {
        let abs = absolute_path(Path::new(command));
        if !abs.exists() {
            return Err(format!("未找到可执行文件：{}", command));
        }
        if !abs.is_file() {
            return Err(format!("不是可执行文件：{}", command));
        }
        if !is_executable_file(&abs) {
            return Err(format!("文件不可执行（缺少执行权限）：{}", command));
        }
        return Ok(abs);
    }
    let path_var = match path_env {
        Some(p) => p.to_os_string(),
        None => std::env::var_os("PATH").unwrap_or_default(),
    };
    for dir in std::env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = absolute_path(&dir).join(command);
        if is_executable_file(&candidate) {
            return Ok(candidate);
        }
    }
    Err(format!("未找到可执行文件：{}（未安装或不在 PATH 中）", command))
}

async fn probe_one(spec: &CliSpec, path_env: Option<&OsStr>) -> CliProbeResult {
    probe_one_with_timeout(spec, path_env, PROBE_TIMEOUT).await
}

async fn probe_one_with_timeout(spec: &CliSpec, path_env: Option<&OsStr>, timeout: Duration) -> CliProbeResult {
    let started = Instant::now();
    let mut item = CliProbeResult {
        executor: spec.executor.to_string(),
        label: spec.label.to_string(),
        command: spec.command.clone(),
        args: spec.args.clone(),
        available: false,
        version: None,
        version_raw: None,
        path: None,
        error: None,
        checked_at: 0,
        duration_ms: 0,
    };
    match resolve_executable(&spec.command, path_env) {
        Err(e) => {
            item.error = Some(e);
        }
        Ok(path) => {
            item.path = Some(path.to_string_lossy().to_string());
            // A resolved executable is "available" even if its version output is unparseable.
            item.available = true;
            let mut cmd = Command::new(&path);
            cmd.args(&spec.args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            match tokio::time::timeout(timeout, cmd.output()).await {
                Err(_) => {
                    item.version = None;
                    item.version_raw = None;
                    item.error = Some(if timeout.as_secs() >= 1 {
                        format!("版本检测超时（{}s），无法获取版本信息", timeout.as_secs())
                    } else {
                        format!("版本检测超时（{}ms），无法获取版本信息", timeout.as_millis())
                    });
                }
                Ok(Err(e)) => {
                    // Resolved on disk but could not be spawned (bad interpreter, permission, ...).
                    item.available = false;
                    item.error = Some(format!("启动 {} 失败：{}", path.display(), e));
                }
                Ok(Ok(out)) => {
                    let combined = combine_output(&out.stdout, &out.stderr);
                    item.version_raw = first_nonempty_line(&combined).map(|l| l.chars().take(VERSION_RAW_MAX_CHARS).collect());
                    item.version = parse_version(&combined);
                    if out.status.success() || item.version.is_some() {
                        // Non-zero exit with a parseable version still counts as available, no error.
                        item.error = None;
                    } else {
                        let desc = match out.status.code() {
                            Some(code) => format!("退出码 {}", code),
                            None => "进程被信号终止".to_string(),
                        };
                        item.error = Some(match &item.version_raw {
                            Some(raw) if !raw.is_empty() => format!("版本检测失败（{}）：{}", desc, raw),
                            _ => format!("版本检测失败（{}），没有输出", desc),
                        });
                    }
                    item.available = true;
                }
            }
        }
    }
    item.duration_ms = started.elapsed().as_millis() as i64;
    item.checked_at = now_ms();
    item
}

async fn probe_specs(specs: &[CliSpec], path_env: Option<&OsStr>) -> CliProbeAll {
    let clis: Vec<CliProbeResult> = futures_util::future::join_all(specs.iter().map(|s| probe_one(s, path_env))).await;
    let checked_at = clis.iter().map(|c| c.checked_at).max().unwrap_or_else(now_ms);
    CliProbeAll { clis, checked_at }
}

/// Probe every executor CLI concurrently on this host.
///
/// Returns `clis` in fixed order (`dsh-acp`, `opencode-acp`, `pi-rpc`, `codex-cli`) plus the aggregate
/// `checkedAt` (= the newest item `checkedAt`, ms since epoch).
pub async fn probe_all() -> CliProbeAll {
    let specs = default_specs();
    probe_specs(&specs, None).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("puck-cli-probe-{}-{}-{}-{}", tag, std::process::id(), now_ms(), n));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[cfg(unix)]
    fn write_exe(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::write(&p, body).expect("write temp executable");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).expect("chmod temp executable");
        p
    }

    #[test]
    fn parses_semver_like_versions_from_messy_output() {
        assert_eq!(parse_version("0.3.0-rc.4\n").as_deref(), Some("0.3.0-rc.4"));
        assert_eq!(parse_version("dsh 0.3.0 (commit abc)\n").as_deref(), Some("0.3.0"));
        assert_eq!(parse_version("opencode v1.2.3-beta.1+build.5\n").as_deref(), Some("1.2.3-beta.1+build.5"));
        assert_eq!(parse_version("pi version 10.20.30\n").as_deref(), Some("10.20.30"));
        assert_eq!(parse_version("build 1.0.0+abc.1\n").as_deref(), Some("1.0.0+abc.1"));
        assert_eq!(parse_version("no version here"), None);
        assert_eq!(parse_version("1.2"), None);
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn version_raw_is_first_nonempty_trimmed_line_capped_at_240_chars() {
        assert_eq!(first_nonempty_line("\n  \n  0.3.0-rc.4  \nsecond line\n"), Some("0.3.0-rc.4"));
        let long = format!("  {}\n", "x".repeat(400));
        let raw: String = first_nonempty_line(&long).map(|l| l.chars().take(VERSION_RAW_MAX_CHARS).collect()).unwrap();
        assert_eq!(raw.chars().count(), 240);
        assert_eq!(first_nonempty_line("  \n\t\n"), None);
    }

    #[test]
    fn dsh_command_prefers_nonempty_dsh_bin_env() {
        assert_eq!(dsh_command(None), "dsh");
        assert_eq!(dsh_command(Some("")), "dsh");
        assert_eq!(dsh_command(Some("   ")), "dsh");
        assert_eq!(dsh_command(Some("/opt/dsh/bin/dsh")), "/opt/dsh/bin/dsh");
        assert_eq!(dsh_command(Some("  dsh-custom  ")), "dsh-custom");
    }

    #[test]
    fn codex_command_prefers_nonempty_codex_bin_env() {
        assert_eq!(codex_command(None), "codex");
        assert_eq!(codex_command(Some("")), "codex");
        assert_eq!(codex_command(Some("   ")), "codex");
        assert_eq!(codex_command(Some("/opt/codex/bin/codex")), "/opt/codex/bin/codex");
        assert_eq!(codex_command(Some("  codex-custom  ")), "codex-custom");
    }

    #[test]
    fn serialized_item_has_exact_contract_keys() {
        let item = CliProbeResult {
            executor: "dsh-acp".into(), label: "DSH ACP".into(), command: "dsh".into(), args: vec!["--version".into()],
            available: true, version: Some("0.3.0-rc.4".into()), version_raw: Some("0.3.0-rc.4".into()),
            path: Some("/abs/path".into()), error: None, checked_at: 123, duration_ms: 4,
        };
        let v = serde_json::to_value(&item).unwrap();
        let obj = v.as_object().unwrap();
        let mut keys: Vec<&str> = obj.keys().map(|k| k.as_str()).collect();
        keys.sort();
        assert_eq!(keys, vec!["args", "available", "checkedAt", "command", "durationMs", "error", "executor", "label", "path", "version", "versionRaw"]);
        assert_eq!(obj["checkedAt"], 123);
        assert_eq!(obj["durationMs"], 4);
        assert!(obj["error"].is_null());
    }

    #[tokio::test]
    async fn missing_command_is_unavailable_with_explanatory_error() {
        let dir = temp_dir("missing");
        let spec = CliSpec::new("dsh-acp", "DSH ACP", "puck-definitely-missing-cli-xyz");
        let r = probe_one(&spec, Some(dir.as_os_str())).await;
        assert!(!r.available);
        assert!(r.path.is_none());
        assert!(r.version.is_none());
        assert!(r.version_raw.is_none());
        let err = r.error.expect("missing command needs an error");
        assert!(err.contains("puck-definitely-missing-cli-xyz"), "error should name the command: {err}");
        assert_eq!(r.executor, "dsh-acp");
        assert_eq!(r.label, "DSH ACP");
        assert_eq!(r.command, "puck-definitely-missing-cli-xyz");
        assert_eq!(r.args, vec!["--version".to_string()]);
        assert!(r.checked_at > 0);
        assert!(r.duration_ms >= 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn resolves_command_from_path_and_parses_its_version() {
        let dir = temp_dir("path");
        let exe = write_exe(&dir, "puck-test-dsh", "#!/bin/sh\necho '0.3.0-rc.4'\n");
        let spec = CliSpec::new("dsh-acp", "DSH ACP", "puck-test-dsh");
        let r = probe_one(&spec, Some(dir.as_os_str())).await;
        assert!(r.available, "error={:?}", r.error);
        assert_eq!(r.path.as_deref(), Some(exe.to_string_lossy().as_ref()));
        assert_eq!(r.version.as_deref(), Some("0.3.0-rc.4"));
        assert_eq!(r.version_raw.as_deref(), Some("0.3.0-rc.4"));
        assert!(r.error.is_none());
        assert!(r.duration_ms >= 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn resolves_direct_path_when_command_contains_slash() {
        let dir = temp_dir("direct");
        let exe = write_exe(&dir, "custom-dsh", "#!/bin/sh\necho '4.5.6'\n");
        let spec = CliSpec::new("dsh-acp", "DSH ACP", exe.to_string_lossy().to_string());
        let r = probe_one(&spec, Some(OsStr::new(""))).await;
        assert!(r.available, "error={:?}", r.error);
        assert_eq!(r.path.as_deref(), Some(exe.to_string_lossy().as_ref()));
        assert_eq!(r.version.as_deref(), Some("4.5.6"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_path_resolution_skips_non_executable_files() {
        let dir = temp_dir("noexec");
        std::fs::write(dir.join("puck-test-noexec"), "#!/bin/sh\necho 0.1.0\n").unwrap();
        let spec = CliSpec::new("pi-rpc", "pi RPC", "puck-test-noexec");
        let r = probe_one(&spec, Some(dir.as_os_str())).await;
        assert!(!r.available);
        assert!(r.path.is_none());
        assert!(r.error.unwrap_or_default().contains("puck-test-noexec"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn nonzero_exit_still_reports_parseable_version() {
        let dir = temp_dir("nonzero");
        write_exe(&dir, "puck-test-nonzero", "#!/bin/sh\necho 'opencode 2.1.0'\nexit 3\n");
        let spec = CliSpec::new("opencode-acp", "opencode ACP", "puck-test-nonzero");
        let r = probe_one(&spec, Some(dir.as_os_str())).await;
        assert!(r.available);
        assert_eq!(r.version.as_deref(), Some("2.1.0"));
        assert_eq!(r.version_raw.as_deref(), Some("opencode 2.1.0"));
        assert!(r.error.is_none(), "parseable version should not be an error: {:?}", r.error);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn success_without_parseable_version_stays_available_and_reports_raw() {
        let dir = temp_dir("noversion");
        write_exe(&dir, "puck-test-noversion", "#!/bin/sh\necho 'installed ok'\n");
        let spec = CliSpec::new("opencode-acp", "opencode ACP", "puck-test-noversion");
        let r = probe_one(&spec, Some(dir.as_os_str())).await;
        assert!(r.available);
        assert!(r.version.is_none());
        assert_eq!(r.version_raw.as_deref(), Some("installed ok"));
        assert!(r.error.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_failure_is_unavailable_with_explanatory_error() {
        let dir = temp_dir("spawnfail");
        write_exe(&dir, "puck-test-badinterp", "#!/nonexistent/puck-interpreter\necho '1.2.3'\n");
        let spec = CliSpec::new("pi-rpc", "pi RPC", "puck-test-badinterp");
        let r = probe_one(&spec, Some(dir.as_os_str())).await;
        assert!(!r.available, "spawn failure must not be reported as available: {:?}", r.error);
        assert!(r.path.is_some(), "resolved path is still reported for diagnostics");
        assert!(r.version.is_none());
        let err = r.error.unwrap_or_default();
        assert!(err.contains("启动"), "unexpected spawn error: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn nonzero_exit_without_version_reports_raw_and_error() {
        let dir = temp_dir("fail");
        write_exe(&dir, "puck-test-fail", "#!/bin/sh\necho 'fatal: broken install' >&2\nexit 2\n");
        let spec = CliSpec::new("pi-rpc", "pi RPC", "puck-test-fail");
        let r = probe_one(&spec, Some(dir.as_os_str())).await;
        assert!(r.available);
        assert!(r.version.is_none());
        assert_eq!(r.version_raw.as_deref(), Some("fatal: broken install"));
        let err = r.error.unwrap_or_default();
        assert!(err.contains("退出码 2"), "error should mention exit code: {err}");
        assert!(err.contains("fatal: broken install"), "error should include raw output: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_keeps_available_true_and_reports_timeout_error() {
        let dir = temp_dir("timeout");
        write_exe(&dir, "puck-test-hang", "#!/bin/sh\nexec sleep 30\n");
        let spec = CliSpec::new("dsh-acp", "DSH ACP", "puck-test-hang");
        let r = probe_one_with_timeout(&spec, Some(dir.as_os_str()), Duration::from_millis(200)).await;
        assert!(r.available);
        assert!(r.path.is_some());
        assert!(r.version.is_none());
        assert!(r.version_raw.is_none());
        let err = r.error.unwrap_or_default();
        assert!(err.starts_with("版本检测超时"), "unexpected timeout error: {err}");
        assert!(r.duration_ms >= 150, "durationMs should cover the timeout window: {}", r.duration_ms);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_all_returns_ordered_items_and_checked_at() {
        let dir = temp_dir("all");
        write_exe(&dir, "dsh", "#!/bin/sh\necho '0.3.0-rc.4'\n");
        write_exe(&dir, "opencode", "#!/bin/sh\necho 'opencode 1.2.3'\n");
        write_exe(&dir, "codex", "#!/bin/sh\necho 'codex-cli 0.180.0'\n");
        // `pi` is intentionally absent from this PATH.
        let specs = vec![
            CliSpec::new("dsh-acp", "DSH ACP", "dsh"),
            CliSpec::new("opencode-acp", "opencode ACP", "opencode"),
            CliSpec::new("pi-rpc", "pi RPC", "pi"),
            CliSpec::new("codex-cli", "Codex CLI", "codex"),
        ];
        let all = probe_specs(&specs, Some(dir.as_os_str())).await;
        assert_eq!(all.clis.len(), 4);
        let ids: Vec<&str> = all.clis.iter().map(|c| c.executor.as_str()).collect();
        assert_eq!(ids, vec!["dsh-acp", "opencode-acp", "pi-rpc", "codex-cli"]);
        assert!(all.clis[0].available && all.clis[1].available && all.clis[3].available);
        assert!(!all.clis[2].available);
        assert_eq!(all.clis[0].version.as_deref(), Some("0.3.0-rc.4"));
        assert_eq!(all.clis[1].version.as_deref(), Some("1.2.3"));
        assert_eq!(all.clis[3].version.as_deref(), Some("0.180.0"));
        let max_item = all.clis.iter().map(|c| c.checked_at).max().unwrap();
        assert_eq!(all.checked_at, max_item);
        assert!(all.checked_at > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probes_run_concurrently() {
        let dir = temp_dir("concurrent");
        for (name, ver) in [("dsh", "0.1.0"), ("opencode", "0.2.0"), ("pi", "0.3.0"), ("codex", "0.4.0")] {
            write_exe(&dir, name, &format!("#!/bin/sh\nsleep 0.8\necho '{}'\n", ver));
        }
        let specs = vec![
            CliSpec::new("dsh-acp", "DSH ACP", "dsh"),
            CliSpec::new("opencode-acp", "opencode ACP", "opencode"),
            CliSpec::new("pi-rpc", "pi RPC", "pi"),
            CliSpec::new("codex-cli", "Codex CLI", "codex"),
        ];
        let started = Instant::now();
        let all = probe_specs(&specs, Some(dir.as_os_str())).await;
        let elapsed = started.elapsed();
        assert!(all.clis.iter().all(|c| c.available && c.version.is_some()), "{:?}", all.clis);
        assert!(elapsed < Duration::from_millis(2500), "probes should run concurrently (4x800ms sequential would be >=3200ms), took {:?}", elapsed);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
