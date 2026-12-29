//! Workspace storage lifecycle.
//!
//! Two independent problems make per-task workspaces expensive:
//!   1. an archived task is a terminal, read-only record but keeps its full repo checkouts
//!      forever -> `sweep_archived_workspaces` reclaims `<workspace>/repos` after guards;
//!   2. every task full-clones every selected repo (its whole .git history) -> the shared
//!      bare object cache + `git clone --local` (hard-linked objects) avoids the duplication.
//!
//! Safety stance: only the `repos/` directory of an ALREADY archived task is ever deleted;
//! everything else (PLAN.md, verification/, artifacts, skills, ...) is kept. Any doubt
//! (dirty files, unpushed commits, symlink, git error) -> skip + record, never force.

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::db::{add_event, now_ms, q, q1, Db};
use crate::state::AppState;

const GC_INTERVAL_MS: u64 = 60 * 60 * 1000;
const GIT_TIMEOUT_MS: u64 = 120_000;
const CACHE_CLONE_TIMEOUT_MS: u64 = 600_000;
const CACHE_REFRESH_MS_DEFAULT: u64 = 5 * 60 * 1000;

// ---------------------------------------------------------------------------
// Archived workspace reclamation (workspace GC)
// ---------------------------------------------------------------------------

pub fn gc_enabled() -> bool {
    match std::env::var("PUCK_WORKSPACE_GC") {
        Ok(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"),
        Err(_) => true,
    }
}

pub fn gc_interval_ms() -> u64 {
    std::env::var("PUCK_WORKSPACE_GC_INTERVAL_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|v| *v > 0).unwrap_or(GC_INTERVAL_MS)
}

#[derive(Default, Debug)]
pub struct SweepSummary {
    pub scanned: usize,
    pub compacted: usize,
    pub freed_bytes: u64,
    pub skipped: usize,
}

/// Sweep every archived task that has not been handled yet. Idempotent: handled tasks
/// (compacted OR skipped with a recorded reason) are excluded by the candidate query.
pub async fn sweep_archived_workspaces(db: &Db, workspace_root: &Path) -> SweepSummary {
    static SWEEP_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    let _guard = SWEEP_LOCK.get_or_init(|| tokio::sync::Mutex::new(())).lock().await;

    let candidates: Vec<Value> = {
        let conn = db.lock().unwrap();
        q(&conn,
          "SELECT id FROM tasks WHERE status='archived' AND workspace_compacted_at IS NULL \
           AND COALESCE(workspace_compact_skip_reason,'')='' \
           ORDER BY COALESCE(archived_at, updated_at) ASC, id ASC", &[])
    };
    let mut summary = SweepSummary { scanned: candidates.len(), ..Default::default() };
    for c in candidates {
        let tid = c.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if tid.is_empty() { continue; }
        match compact_archived_workspace(db, workspace_root, &tid).await {
            Ok(freed) => { summary.compacted += 1; summary.freed_bytes += freed; }
            Err(reason) => { summary.skipped += 1; record_skip(db, &tid, &reason); }
        }
    }
    summary
}

fn record_skip(db: &Db, tid: &str, reason: &str) {
    let reason = tail_chars(reason.trim(), 500);
    let conn = db.lock().unwrap();
    let _ = conn.execute("UPDATE tasks SET workspace_compact_skip_reason=? WHERE id=? AND workspace_compacted_at IS NULL",
        rusqlite::params![reason, tid]);
    add_event(&conn, tid, "workspace_compact_skipped",
        &format!("未回收工作区代码副本（保留现场，不自动重试）：{}", reason),
        Some(json!({"reason": reason})));
}

fn mark_compacted(db: &Db, tid: &str, freed: u64, notify: bool) {
    let conn = db.lock().unwrap();
    let changed = conn.execute(
        "UPDATE tasks SET workspace_compacted_at=?, workspace_freed_bytes=? WHERE id=? AND status='archived'",
        rusqlite::params![now_ms(), freed as i64, tid]).unwrap_or(0);
    if changed == 0 || !notify { return; }
    add_event(&conn, tid, "workspace_compacted",
        &format!("已回收已归档任务的工作区代码副本（释放 {}）；PLAN / 验证记录 / 交付物保留", human_bytes(freed)),
        Some(json!({"freedBytes": freed, "removed": "repos/"})));
}

fn human_bytes(n: u64) -> String {
    if n >= 1024 * 1024 * 1024 { format!("{:.2} GiB", n as f64 / (1024.0 * 1024.0 * 1024.0)) }
    else if n >= 1024 * 1024 { format!("{:.1} MiB", n as f64 / (1024.0 * 1024.0)) }
    else if n >= 1024 { format!("{:.1} KiB", n as f64 / 1024.0) }
    else { format!("{} B", n) }
}

fn tail_chars(s: &str, n: usize) -> String {
    s.chars().rev().take(n).collect::<String>().chars().rev().collect()
}

/// Reclaim `<workspace>/repos` for ONE archived task.
/// Ok(freed_bytes) — task is handled (including "no repos" -> 0).
/// Err(reason) — leave the workspace untouched and record why.
async fn compact_archived_workspace(db: &Db, workspace_root: &Path, tid: &str) -> Result<u64, String> {
    let task = { let conn = db.lock().unwrap(); q1(&conn, "SELECT id, code, status, workspace FROM tasks WHERE id=?", &[&tid]) }
        .ok_or_else(|| "任务不存在".to_string())?;
    if task.get("status").and_then(|v| v.as_str()) != Some("archived") {
        return Err("任务不再处于已归档状态".into());
    }
    let ws_s = task.get("workspace").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if ws_s.trim().is_empty() { mark_compacted(db, tid, 0, false); return Ok(0); }
    let ws = PathBuf::from(&ws_s);

    let root = workspace_root.canonicalize().map_err(|e| format!("workspace_root 不可用：{e}"))?;
    let ws_c = match ws.canonicalize() {
        Ok(p) => p,
        Err(_) => { mark_compacted(db, tid, 0, false); return Ok(0); }
    };
    if !ws_c.starts_with(&root) {
        return Err(format!("workspace 不在 workspace_root 下：{}", ws_s));
    }

    // Defense in depth: the artifact index never includes repos/ (walk_files skips it), but
    // if any row points into repos/ we must not delete its content.
    {
        let conn = db.lock().unwrap();
        let hit: Vec<Value> = q(&conn, "SELECT path FROM artifacts WHERE task_id=? AND path LIKE 'repos/%' LIMIT 1", &[&tid]);
        if let Some(h) = hit.first() {
            return Err(format!("存在位于 repos/ 的 artifact（{}），保留现场", h.get("path").and_then(|v| v.as_str()).unwrap_or("")));
        }
    }

    let repos = ws_c.join("repos");
    match std::fs::symlink_metadata(&repos) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => { mark_compacted(db, tid, 0, false); return Ok(0); }
        Err(e) => return Err(format!("无法读取 repos：{e}")),
        Ok(md) => {
            if md.file_type().is_symlink() { return Err("repos 是符号链接，拒绝删除".into()); }
            if !md.is_dir() { return Err("repos 不是目录，拒绝删除".into()); }
        }
    }

    let mut entries: Vec<PathBuf> = match std::fs::read_dir(&repos) {
        Ok(rd) => rd.flatten().map(|e| e.path()).collect(),
        Err(e) => return Err(format!("无法列出 repos：{e}")),
    };
    entries.sort();
    for p in &entries {
        let name = p.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        if name.starts_with('.') { continue; } // .DS_Store etc.: irrelevant to the clone
        let md = std::fs::symlink_metadata(p).map_err(|e| format!("无法读取 repos/{name}：{e}"))?;
        if md.file_type().is_symlink() { return Err(format!("repos/{name} 是符号链接，拒绝删除")); }
        if !md.is_dir() { return Err(format!("repos/{name} 不是目录，保留现场")); }
        if !p.join(".git").exists() { return Err(format!("repos/{name} 不是 git 仓库，保留现场")); }
        ensure_repo_clean(p, &name).await?;
    }

    let freed = dir_stats(&repos).0;
    std::fs::remove_dir_all(&repos).map_err(|e| format!("删除 repos 失败：{e}"))?;
    mark_compacted(db, tid, freed, true);
    Ok(freed)
}

/// A repo may be deleted only when nothing in it is unavailable from the remote:
/// working tree clean (no modified/untracked files), every local branch has an upstream,
/// and no branch is ahead of its upstream. Archived tasks can never run again, but a
/// mid-flight archive may leave un-pushed work — that stays (skipped), never forcibly lost.
async fn ensure_repo_clean(repo: &Path, name: &str) -> Result<(), String> {
    let status = git_output(repo, &["status", "--porcelain"]).await
        .map_err(|e| format!("repos/{name}: {e}"))?;
    if !status.trim().is_empty() {
        let n = status.lines().filter(|l| !l.trim().is_empty()).count();
        return Err(format!("repos/{name} 有 {n} 处未提交改动/未跟踪文件"));
    }
    let refs = git_output(repo, &["for-each-ref", "--format=%(refname:short)%09%(upstream:short)", "refs/heads"]).await
        .map_err(|e| format!("repos/{name}: {e}"))?;
    for line in refs.lines().filter(|l| !l.trim().is_empty()) {
        let mut parts = line.splitn(2, '\t');
        let branch = parts.next().unwrap_or("").trim();
        let upstream = parts.next().unwrap_or("").trim();
        if branch.is_empty() { continue; }
        if upstream.is_empty() {
            return Err(format!("repos/{name} 分支 {branch} 没有 upstream（可能未 push）"));
        }
        let cnt = git_output(repo, &["rev-list", "--count", &format!("{}..{}", upstream, branch)]).await
            .map_err(|e| format!("repos/{name}: {e}"))?;
        let n: i64 = cnt.trim().parse().map_err(|_| format!("repos/{name} 分支 {branch}：无法解析未 push 计数"))?;
        if n != 0 {
            return Err(format!("repos/{name} 分支 {branch} 有 {n} 个未 push 交付提交，保留现场"));
        }
    }
    Ok(())
}

async fn git_output(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C").arg(dir).args(args).env("GIT_TERMINAL_PROMPT", "0");
    match tokio::time::timeout(Duration::from_millis(GIT_TIMEOUT_MS), cmd.output()).await {
        Ok(Ok(o)) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).to_string()),
        Ok(Ok(o)) => Err(format!("git {} 失败：{}", args.join(" "), tail_chars(String::from_utf8_lossy(&o.stderr).trim(), 200))),
        Ok(Err(e)) => Err(format!("无法运行 git：{e}")),
        Err(_) => Err(format!("git {} 超时", args.join(" "))),
    }
}

/// Disk usage of a tree, counting a hard-linked inode only once (blocks, like du).
/// Returns (bytes, file_count). Symlinks are not followed.
pub fn dir_stats(root: &Path) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    let mut bytes = 0u64;
    let mut files = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue; };
        for ent in rd.flatten() {
            let Ok(ft) = ent.file_type() else { continue; };
            if ft.is_symlink() { continue; }
            if ft.is_dir() { stack.push(ent.path()); continue; }
            if ft.is_file() {
                let Ok(md) = ent.metadata() else { continue; };
                files += 1;
                if seen.insert((md.dev(), md.ino())) { bytes += md.blocks().saturating_mul(512); }
            }
        }
    }
    (bytes, files)
}

fn disk_stats(path: &Path) -> Option<Value> {
    let out = std::process::Command::new("df").arg("-Pk").arg(path).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let parts: Vec<&str> = text.lines().nth(1)?.split_whitespace().collect();
    if parts.len() < 4 { return None; }
    let kb = |s: &str| s.parse::<u64>().ok().map(|v| v.saturating_mul(1024));
    Some(json!({
        "totalBytes": kb(parts[1])?,
        "usedBytes": kb(parts[2])?,
        "availableBytes": kb(parts[3])?,
    }))
}

/// Read-only storage usage snapshot for `GET /api/storage/usage`.
pub fn workspace_usage(db: &Db, workspace_root: &Path, group_id: Option<&str>) -> Value {
    let tasks = {
        let conn = db.lock().unwrap();
        match group_id {
            Some(g) => q(&conn,
                "SELECT id, code, status, workspace, workspace_compacted_at, workspace_freed_bytes, workspace_compact_skip_reason \
                 FROM tasks WHERE group_id=? ORDER BY code", &[&g]),
            None => q(&conn,
                "SELECT id, code, status, workspace, workspace_compacted_at, workspace_freed_bytes, workspace_compact_skip_reason \
                 FROM tasks ORDER BY code", &[]),
        }
    };
    let (total_bytes, total_files) = dir_stats(workspace_root);
    let mut by_status: BTreeMap<String, (i64, u64)> = BTreeMap::new();
    let mut reclaimed: u64 = 0;
    let mut reclaimable: u64 = 0;
    let mut pending = 0i64;
    let mut skipped = 0i64;
    let mut per_task: Vec<Value> = Vec::new();
    for t in &tasks {
        let st = t.get("status").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let ws = t.get("workspace").and_then(|v| v.as_str()).unwrap_or("");
        let (bytes, _) = if ws.is_empty() { (0, 0) } else { dir_stats(Path::new(ws)) };
        let e = by_status.entry(st.clone()).or_insert((0, 0));
        e.0 += 1; e.1 += bytes;
        let freed = t.get("workspace_freed_bytes").and_then(|v| v.as_i64()).unwrap_or(0).max(0) as u64;
        reclaimed += freed;
        let is_pending = st == "archived" && t.get("workspace_compacted_at").map(|v| v.is_null()).unwrap_or(true)
            && t.get("workspace_compact_skip_reason").and_then(|v| v.as_str()).unwrap_or("").is_empty();
        if is_pending {
            pending += 1;
            if !ws.is_empty() { reclaimable += dir_stats(&Path::new(ws).join("repos")).0; }
        }
        if t.get("workspace_compact_skip_reason").and_then(|v| v.as_str()).map(|s| !s.is_empty()).unwrap_or(false) { skipped += 1; }
        per_task.push(json!({
            "code": t.get("code").cloned().unwrap_or(Value::Null),
            "status": st,
            "bytes": bytes,
            "compactedAt": t.get("workspace_compacted_at").cloned().unwrap_or(Value::Null),
            "freedBytes": freed,
            "skipReason": t.get("workspace_compact_skip_reason").cloned().unwrap_or(Value::Null),
        }));
    }
    per_task.sort_by(|a, b| b.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0).cmp(&a.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0)));
    per_task.truncate(10);
    let by_status: Vec<Value> = by_status.into_iter().map(|(s, (n, b))| json!({"status": s, "tasks": n, "bytes": b})).collect();
    let last_compacted_at = {
        let conn = db.lock().unwrap();
        q1(&conn, "SELECT MAX(created_at) AS ts FROM events WHERE type='workspace_compacted'", &[])
            .and_then(|r| r.get("ts").cloned()).unwrap_or(Value::Null)
    };
    json!({
        "workspaceRoot": workspace_root.to_string_lossy(),
        "group": group_id,
        "totalBytes": total_bytes,
        "totalFiles": total_files,
        "reclaimedBytes": reclaimed,
        "reclaimableBytes": reclaimable,
        "archivedPending": pending,
        "archivedSkipped": skipped,
        "byStatus": by_status,
        "topTasks": per_task,
        "lastCompactedAt": last_compacted_at,
        "disk": disk_stats(workspace_root),
    })
}

pub fn init_workspace_gc(state: &AppState) {
    if !gc_enabled() {
        eprintln!("[workspace-gc] disabled by PUCK_WORKSPACE_GC");
        return;
    }
    let st = state.clone();
    let every = gc_interval_ms();
    tokio::spawn(async move {
        loop {
            let db = st.db.clone();
            let root = st.cfg.workspace_root.clone();
            let summary = sweep_archived_workspaces(&db, &root).await;
            if summary.scanned > 0 {
                eprintln!("[workspace-gc] scanned={} compacted={} freed={} skipped={}",
                    summary.scanned, summary.compacted, summary.freed_bytes, summary.skipped);
            }
            tokio::time::sleep(Duration::from_millis(every.max(50))).await;
        }
    });
}

// ---------------------------------------------------------------------------
// Shared Git object cache (P1)
// ---------------------------------------------------------------------------

pub fn repo_cache_enabled() -> bool {
    match std::env::var("PUCK_REPO_CACHE") {
        Ok(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"),
        Err(_) => true,
    }
}

pub fn repo_cache_refresh_ms() -> u64 {
    std::env::var("PUCK_REPO_CACHE_REFRESH_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(CACHE_REFRESH_MS_DEFAULT)
}

pub fn repo_cache_root(data_dir: &Path) -> PathBuf { data_dir.join("repo-cache") }

/// FNV-1a 64-bit (stable across runs; DefaultHasher is not guaranteed stable).
fn url_hash(url: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in url.as_bytes() { h ^= *b as u64; h = h.wrapping_mul(0x100000001b3); }
    format!("{:016x}", h)[..8].to_string()
}

fn cache_dir_for(cache_root: &Path, repo_id: &str, url: &str) -> PathBuf {
    let safe: String = repo_id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    let safe = if safe.is_empty() { "repo".to_string() } else { safe };
    cache_root.join(format!("{}-{}.git", safe, url_hash(url)))
}

fn now_epoch_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

async fn git_run(args: &[&str], timeout_ms: u64) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(args).env("GIT_TERMINAL_PROMPT", "0");
    match tokio::time::timeout(Duration::from_millis(timeout_ms), cmd.output()).await {
        Ok(Ok(o)) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).to_string()),
        Ok(Ok(o)) => Err(format!("git {} 失败：{}", args.join(" "), tail_chars(String::from_utf8_lossy(&o.stderr).trim(), 300))),
        Ok(Err(e)) => Err(format!("无法运行 git：{e}")),
        Err(_) => Err(format!("git {} 超时", args.join(" "))),
    }
}

async fn create_cache(cache: &Path, url: &str) -> Result<(), String> {
    let parent = cache.parent().ok_or_else(|| "cache 路径没有父目录".to_string())?;
    std::fs::create_dir_all(parent).map_err(|e| format!("建 repo-cache 目录失败：{e}"))?;
    let fname = cache.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| "repo.git".into());
    let tmp = parent.join(format!(".{}.tmp-{}", fname, now_ms()));
    let _ = std::fs::remove_dir_all(&tmp);
    let tmp_s = tmp.to_string_lossy().to_string();
    let r = git_run(&["clone", "--bare", "--quiet", "--", url, &tmp_s], CACHE_CLONE_TIMEOUT_MS).await;
    if let Err(e) = r {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(format!("建 cache 失败：{e}"));
    }
    if let Err(e) = std::fs::rename(&tmp, cache) {
        let _ = std::fs::remove_dir_all(&tmp);
        // Another process may have won the race; treat an existing cache dir as usable.
        if !cache.exists() { return Err(format!("建 cache 失败（rename）：{e}")); }
    }
    let _ = std::fs::write(cache.join("puck-fetched-at"), now_epoch_ms().to_string());
    Ok(())
}

fn cache_stamp(cache: &Path) -> u64 {
    std::fs::read_to_string(cache.join("puck-fetched-at")).ok().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0)
}

async fn maybe_refresh_cache(cache: &Path, refresh_ms: u64) -> Result<(), String> {
    let age = now_epoch_ms().saturating_sub(cache_stamp(cache));
    if refresh_ms > 0 && age < refresh_ms { return Ok(()); }
    match git_run(&["-C", &cache.to_string_lossy(), "fetch", "--prune", "--quiet", "origin", "+refs/heads/*:refs/heads/*"], GIT_TIMEOUT_MS).await {
        Ok(_) => { let _ = std::fs::write(cache.join("puck-fetched-at"), now_epoch_ms().to_string()); Ok(()) }
        Err(e) => { eprintln!("[repo-cache] 刷新失败，使用已有缓存：{}", tail_chars(&e, 300)); Ok(()) }
    }
}

/// Clone a task repo via the shared object cache. Returns Err when the cache path cannot
/// be used; the caller then falls back to the direct clone path. Ok(()) means `dest` is
/// a complete, independent clone whose `origin` points at the real URL.
pub async fn clone_repo_via_cache(
    cache_root: &Path,
    repo_id: &str,
    url: &str,
    branch: &str,
    dest: &Path,
    refresh_ms: u64,
) -> Result<(), String> {
    let cache = cache_dir_for(cache_root, repo_id, url);
    if cache.join("HEAD").exists() {
        maybe_refresh_cache(&cache, refresh_ms).await?;
    } else {
        create_cache(&cache, url).await?;
    }

    let cache_s = cache.to_string_lossy().to_string();
    let dest_s = dest.to_string_lossy().to_string();
    let mut args: Vec<&str> = vec!["clone", "--quiet", "--local"];
    if !branch.is_empty() { args.push("--branch"); args.push(branch); }
    args.push("--"); args.push(&cache_s); args.push(&dest_s);
    if let Err(e) = git_run(&args, CACHE_CLONE_TIMEOUT_MS).await {
        let _ = std::fs::remove_dir_all(dest);
        return Err(format!("从 cache clone 失败：{e}"));
    }
    // A local clone from a path sets origin to the cache path. The task repo must talk to
    // the real remote for pushes / ls-remote / fetch.
    if let Err(e) = git_run(&["-C", &dest_s, "remote", "set-url", "origin", url], GIT_TIMEOUT_MS).await {
        let _ = std::fs::remove_dir_all(dest);
        return Err(format!("纠正 origin 失败：{e}"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use std::process::Command;
    use std::sync::{Arc, Mutex};

    fn memory_db() -> Db {
        let conn = Connection::open_in_memory().unwrap();
        crate::db::init_schema(&conn);
        Arc::new(Mutex::new(conn))
    }

    fn tmp_dir(tag: &str) -> PathBuf {
        let n = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let p = std::env::temp_dir().join(format!("puck-storage-{}-{}-{}", tag, std::process::id(), n));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn run(dir: &Path, args: &[&str]) -> String {
        let o = Command::new("git").arg("-C").arg(dir).args(args).env("GIT_TERMINAL_PROMPT", "0").output().unwrap();
        assert!(o.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    /// A bare origin with one commit on `main`, plus a user identity for commits.
    fn make_origin(root: &Path, name: &str) -> PathBuf {
        let bare = root.join(format!("{}origin.git", name));
        let seed = root.join(format!("{}seed", name));
        std::fs::create_dir_all(&seed).unwrap();
        run(&seed, &["init", "-q", "-b", "main"]);
        run(&seed, &["config", "user.email", "t@example.com"]);
        run(&seed, &["config", "user.name", "t"]);
        std::fs::write(seed.join("README.md"), "hello\n").unwrap();
        run(&seed, &["add", "."]);
        run(&seed, &["commit", "-qm", "init"]);
        run(root, &["init", "--bare", "-q", "-b", "main", bare.to_str().unwrap()]);
        run(&seed, &["remote", "add", "origin", bare.to_str().unwrap()]);
        run(&seed, &["push", "-q", "-u", "origin", "main"]);
        std::mem::forget(seed);
        bare
    }

    fn clone_into(origin: &Path, ws: &Path, name: &str) -> PathBuf {
        let dest = ws.join("repos").join(name);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        let o = Command::new("git").args(["clone", "-q", origin.to_str().unwrap(), dest.to_str().unwrap()]).output().unwrap();
        assert!(o.status.success(), "clone failed: {}", String::from_utf8_lossy(&o.stderr));
        dest
    }

    fn insert_task(db: &Db, id: &str, code: &str, status: &str, ws: &Path) {
        let conn = db.lock().unwrap();
        conn.execute("INSERT INTO tasks(id,code,title,prompt,status,stage,workspace,archived_at,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params![id, code, "t", "p", status, status, ws.to_string_lossy(), if status == "archived" { Some(1i64) } else { None }, 1i64, 1i64]).unwrap();
    }

    #[tokio::test]
    async fn sweep_compacts_only_archived_and_keeps_docs_and_artifacts() {
        let root = tmp_dir("archived");
        let origin = make_origin(&root, "a");
        let db = memory_db();
        let ws_a = root.join("ws-archived");
        let ws_d = root.join("ws-done");
        for ws in [&ws_a, &ws_d] {
            std::fs::create_dir_all(ws).unwrap();
            std::fs::write(ws.join("PLAN.md"), "plan").unwrap();
            clone_into(&origin, ws, "repo");
        }
        insert_task(&db, "t-a", "PUCK-A", "archived", &ws_a);
        insert_task(&db, "t-d", "PUCK-D", "done", &ws_d);
        { let conn = db.lock().unwrap();
          conn.execute("INSERT INTO artifacts(id,task_id,name,path,category,created_at) VALUES('a1','t-a','PLAN.md','PLAN.md','deliverable',1)", []).unwrap(); }

        let s = sweep_archived_workspaces(&db, &root).await;
        assert_eq!(s.scanned, 1);
        assert_eq!(s.compacted, 1);
        assert_eq!(s.skipped, 0);
        assert!(s.freed_bytes > 0);
        assert!(!ws_a.join("repos").exists(), "archived repos must be reclaimed");
        assert!(ws_a.join("PLAN.md").exists(), "docs must survive");
        assert!(ws_d.join("repos").join("repo").join(".git").exists(), "non-archived task untouched");
        { let conn = db.lock().unwrap();
          let t = q1(&conn, "SELECT workspace_compacted_at, workspace_freed_bytes FROM tasks WHERE id='t-a'", &[]).unwrap();
          assert!(t.get("workspace_compacted_at").map(|v| !v.is_null()).unwrap_or(false));
          assert_eq!(t.get("workspace_freed_bytes").and_then(|v| v.as_i64()), Some(s.freed_bytes as i64));
          assert_eq!(q(&conn, "SELECT * FROM artifacts WHERE id='a1'", &[]).len(), 1);
          assert_eq!(q(&conn, "SELECT * FROM events WHERE task_id='t-a' AND type='workspace_compacted'", &[]).len(), 1); }

        let s2 = sweep_archived_workspaces(&db, &root).await;
        assert_eq!(s2.scanned, 0, "second sweep is a no-op");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn sweep_skips_dirty_and_unpushed_repos_then_does_not_retry() {
        let root = tmp_dir("guard");
        let origin = make_origin(&root, "b");
        let db = memory_db();

        let ws_dirty = root.join("ws-dirty");
        let repo_d = clone_into(&origin, &ws_dirty, "repo");
        std::fs::write(repo_d.join("README.md"), "changed\n").unwrap();
        insert_task(&db, "t-dirty", "PUCK-B", "archived", &ws_dirty);

        let ws_unpushed = root.join("ws-unpushed");
        let repo_u = clone_into(&origin, &ws_unpushed, "repo");
        run(&repo_u, &["config", "user.email", "t@example.com"]);
        run(&repo_u, &["config", "user.name", "t"]);
        std::fs::write(repo_u.join("new.txt"), "x").unwrap();
        run(&repo_u, &["add", "."]);
        run(&repo_u, &["commit", "-qm", "local only"]);
        insert_task(&db, "t-unpushed", "PUCK-U", "archived", &ws_unpushed);

        let s = sweep_archived_workspaces(&db, &root).await;
        assert_eq!(s.skipped, 2, "{:?}", s);
        assert!(repo_d.join(".git").exists());
        assert!(repo_u.join(".git").exists());
        { let conn = db.lock().unwrap();
          let r = q1(&conn, "SELECT workspace_compact_skip_reason FROM tasks WHERE id='t-dirty'", &[]).unwrap();
          let reason = r.get("workspace_compact_skip_reason").and_then(|v| v.as_str()).unwrap_or("");
          assert!(reason.contains("未提交") || reason.contains("未跟踪"), "{}", reason);
          assert_eq!(q(&conn, "SELECT * FROM events WHERE task_id='t-dirty' AND type='workspace_compact_skipped'", &[]).len(), 1);
          let r2 = q1(&conn, "SELECT workspace_compact_skip_reason FROM tasks WHERE id='t-unpushed'", &[]).unwrap();
          let reason2 = r2.get("workspace_compact_skip_reason").and_then(|v| v.as_str()).unwrap_or("");
          assert!(reason2.contains("未 push"), "{}", reason2);
        }
        let s2 = sweep_archived_workspaces(&db, &root).await;
        assert_eq!(s2.scanned, 0, "skipped tasks are not retried every hour");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn sweep_marks_archived_without_repos_and_rejects_symlink_escape() {
        let root = tmp_dir("misc");
        let db = memory_db();
        let ws_empty = root.join("ws-empty");
        std::fs::create_dir_all(&ws_empty).unwrap();
        insert_task(&db, "t-empty", "PUCK-E", "archived", &ws_empty);

        let outside = root.join("outside");
        std::fs::create_dir_all(outside.join("x")).unwrap();
        std::fs::write(outside.join("x").join("keep.txt"), "keep").unwrap();
        let ws_link = root.join("ws-link");
        std::fs::create_dir_all(&ws_link).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, ws_link.join("repos")).unwrap();
        insert_task(&db, "t-link", "PUCK-L", "archived", &ws_link);

        let s = sweep_archived_workspaces(&db, &root).await;
        assert_eq!(s.compacted, 1, "empty archived workspace is marked handled");
        assert_eq!(s.skipped, 1, "symlinked repos must be skipped");
        assert!(outside.join("x").join("keep.txt").exists(), "symlink target must not be deleted");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn workspace_usage_reports_totals_and_reclaimable() {
        let root = tmp_dir("usage");
        let origin = make_origin(&root, "u");
        let db = memory_db();
        let ws = root.join("ws-u");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("PLAN.md"), "plan plan").unwrap();
        clone_into(&origin, &ws, "repo");
        insert_task(&db, "t-u", "PUCK-X", "archived", &ws);

        let before = workspace_usage(&db, &root, None);
        assert!(before["totalBytes"].as_u64().unwrap() > 0);
        assert_eq!(before["archivedPending"].as_i64(), Some(1));
        assert!(before["reclaimableBytes"].as_u64().unwrap() > 0);

        let s = sweep_archived_workspaces(&db, &root).await;
        assert_eq!(s.compacted, 1);
        let after = workspace_usage(&db, &root, None);
        assert_eq!(after["archivedPending"].as_i64(), Some(0));
        assert_eq!(after["reclaimedBytes"].as_u64(), Some(s.freed_bytes));
        assert!(after["lastCompactedAt"].as_i64().is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn repo_cache_clone_shares_objects_and_points_origin_at_real_url() {
        let root = tmp_dir("cache");
        let origin = make_origin(&root, "c");
        let cache_root = root.join("repo-cache");
        let ws1 = root.join("ws1");
        let ws2 = root.join("ws2");
        let d1 = ws1.join("repos").join("repo");
        let d2 = ws2.join("repos").join("repo");
        std::fs::create_dir_all(d1.parent().unwrap()).unwrap();
        std::fs::create_dir_all(d2.parent().unwrap()).unwrap();
        let url = origin.to_string_lossy().to_string();

        clone_repo_via_cache(&cache_root, "repo_x", &url, "main", &d1, 0).await.unwrap();
        clone_repo_via_cache(&cache_root, "repo_x", &url, "", &d2, 0).await.unwrap();
        assert!(d1.join("README.md").exists());
        assert_eq!(run(&d1, &["rev-parse", "HEAD"]), run(&d2, &["rev-parse", "HEAD"]));
        assert_eq!(run(&d1, &["remote", "get-url", "origin"]), url);
        assert_eq!(run(&d1, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]), "origin/main");

        // An object file in the task clone is the same inode as in the cache (hard-linked).
        use std::os::unix::fs::MetadataExt;
        let cache = cache_dir_for(&cache_root, "repo_x", &url);
        let mut linked = false;
        let mut stack = vec![cache.join("objects")];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() { stack.push(p); continue; }
                if !p.is_file() { continue; }
                let relp = p.strip_prefix(&cache).unwrap();
                let q = d1.join(".git").join(relp);
                if let (Ok(a), Ok(b)) = (std::fs::metadata(&p), std::fs::metadata(&q)) {
                    if a.ino() == b.ino() && a.dev() == b.dev() { linked = true; break; }
                }
            }
            if linked { break; }
        }
        assert!(linked, "task clone should hard-link objects from the shared cache");

        // A new commit on origin is visible on the next clone after refreshing the cache.
        let seed = root.join("cseed");
        std::fs::write(seed.join("README.md"), "hello v2\n").unwrap();
        run(&seed, &["commit", "-qam", "two"]);
        run(&seed, &["push", "-q", "origin", "main"]);
        let d3 = ws2.join("repos").join("repo3");
        clone_repo_via_cache(&cache_root, "repo_x", &url, "", &d3, 0).await.unwrap();
        assert_eq!(run(&d3, &["rev-parse", "HEAD"]), run(&seed, &["rev-parse", "HEAD"]));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn repo_cache_broken_url_returns_error_without_partial_dest() {
        let root = tmp_dir("cachefail");
        let dest = root.join("dest");
        let r = clone_repo_via_cache(&root.join("repo-cache"), "nope", "/definitely/not/a/repo", "", &dest, 0).await;
        assert!(r.is_err());
        assert!(!dest.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
