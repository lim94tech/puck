use rusqlite::{types::ValueRef, Connection};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::Config;

pub type Db = Arc<Mutex<Connection>>;

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

pub fn new_id(prefix: &str) -> String {
    let n = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let t = now_ms();
    let r = (t as u64).wrapping_mul(6364136223846793005).wrapping_add(n.wrapping_mul(1442695040888963407)) >> 16;
    format!("{}_{}_{:06x}{:04x}", prefix, t, r & 0xffffff, n & 0xffff)
}

fn val_from_ref(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).to_string()),
        ValueRef::Blob(_) => Value::Null,
    }
}

/// Run a SELECT and return each row as a JSON object (column name -> value).
pub fn q(conn: &Connection, sql: &str, params: &[&dyn rusqlite::ToSql]) -> Vec<Value> {
    let Ok(mut stmt) = conn.prepare(sql) else { return vec![] };
    let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut rows = match stmt.query(params) { Ok(r) => r, Err(_) => return vec![] };
    let mut out = Vec::new();
    while let Ok(Some(row)) = rows.next() {
        let mut m = Map::new();
        for (i, name) in names.iter().enumerate() {
            let v = row.get_ref(i).map(val_from_ref).unwrap_or(Value::Null);
            m.insert(name.clone(), v);
        }
        out.push(Value::Object(m));
    }
    out
}

pub fn q1(conn: &Connection, sql: &str, params: &[&dyn rusqlite::ToSql]) -> Option<Value> {
    q(conn, sql, params).into_iter().next()
}

pub fn exec(conn: &Connection, sql: &str, params: &[&dyn rusqlite::ToSql]) -> usize {
    conn.execute(sql, params).unwrap_or(0)
}

pub fn open_db(cfg: &Config) -> Connection {
    cfg.ensure_dirs();
    let path = cfg.data_dir.join("puck.sqlite");
    let conn = Connection::open(&path).expect("open sqlite");
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;").ok();
    init_schema(&conn);
    migrate_legacy_costs(&conn);
    migrate_peak_enabled_flag(&conn);
    seed_default_prices(&conn);
    seed_codex_model_prices(&conn);
    calibrate_deepseek_prices(&conn);
    crate::holidays::seed(&conn);
    backfill_dsh_models(&conn);
    conn
}

fn s(v: &Value, k: &str) -> String { v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string() }
fn n6(v: f64) -> f64 { (v * 1_000_000.0).round() / 1_000_000.0 }

// ---------------------------------------------------------------------------
// Model pricing v2 (+ v2.1 peak schedule: weekdays + Chinese statutory holidays)
//
// Every price row is keyed by (executor, model) with three billable buckets:
//   input_per_m  -> uncached input tokens
//   cache_per_m  -> cached input tokens
//   output_per_m -> output tokens AND thinking tokens (thinking has no separate price)
// Prices are per 1M tokens in the row's currency (USD or CNY). The *base* prices are
// the off-peak ("平时/谷时") prices. A row may enable peak pricing (`peak_enabled`):
// runs started inside a peak window in Asia/Shanghai use the peak_* prices (a NULL
// peak price falls back to the base price). A peak window is:
//   peak_periods (HH:MM-HH:MM[,..])  +  peak_days (ISO 1=Mon..7=Sun; empty = every day)
//   minus the global holiday calendar (`holiday_calendar` table, see holidays.rs):
//   dates in the official Chinese statutory-holiday calendar are always off-peak.
//
// Cost is always estimated from this table when a matching row exists (exact model
// first, then the executor `*` row). Executor-native cost is only a fallback when no
// row matches. `POST /api/pricing/recalculate` re-applies current prices to history.
// ---------------------------------------------------------------------------
pub const DEFAULT_USD_INPUT_PER_M: f64 = 0.30;
pub const DEFAULT_USD_OUTPUT_PER_M: f64 = 1.20;
pub const DEFAULT_USD_CACHE_PER_M: f64 = 0.006;

// DeepSeek official API pricing (https://api-docs.deepseek.com/zh-cn/quick_start/pricing,
// fetched 2026-12-25), in **CNY (人民币)** per 1M tokens — the official Chinese price list
// is denominated in RMB (the English page lists USD equivalents: Flash 0.15/0.003/0.6
// off-peak, 0.3/0.006/1.2 peak; Pro 0.66/0.022/1.98 off-peak, 1.32/0.044/3.96 peak).
// Off-peak is half of peak. Peak hours: Beijing time Mon-Fri 09:00-12:00 and 14:00-18:00,
// excluding Chinese statutory holidays; all other hours (incl. weekends and Chinese public
// holidays) are off-peak.
//   deepseek-flash  (DeepSeek-V4.1-Flash-1214; legacy deepseek-v4-flash aliases it)
//     off-peak: cache hit 0.02元 | cache miss 1元 | output 4元
//     peak:     cache hit 0.04元 | cache miss 2元 | output 8元
//   deepseek-v4-pro (DeepSeek-V4-Pro-0813)
//     off-peak: cache hit 0.15元 | cache miss 4.5元 | output 13.5元
//     peak:     cache hit 0.30元 | cache miss 9元 | output 27元
pub const DEEPSEEK_FLASH_OFFPEAK: (f64, f64, f64) = (1.0, 0.02, 4.0); // CNY (input uncached, input cached, output)
pub const DEEPSEEK_FLASH_PEAK: (f64, f64, f64) = (2.0, 0.04, 8.0);
pub const DEEPSEEK_PRO_OFFPEAK: (f64, f64, f64) = (4.5, 0.15, 13.5);
pub const DEEPSEEK_PRO_PEAK: (f64, f64, f64) = (9.0, 0.30, 27.0);
pub const DEEPSEEK_PEAK_PERIODS: &str = "09:00-12:00,14:00-18:00";
pub const DEEPSEEK_PEAK_DAYS: &str = "1,2,3,4,5";

#[derive(Debug, Clone)]
pub struct PriceInput {
    pub executor: String,
    pub model: String,
    pub currency: String,
    pub input_per_m: f64,
    pub output_per_m: f64,
    pub cache_per_m: f64,
    pub peak_enabled: bool,
    pub peak_days: String,
    pub peak_periods: String,
    pub peak_input_per_m: Option<f64>,
    pub peak_output_per_m: Option<f64>,
    pub peak_cache_per_m: Option<f64>,
    pub source: String,
}

#[derive(Debug, Clone)]
pub struct PriceQuote {
    pub amount: f64,
    pub currency: String,
    /// "flat" (no peak configured) | "peak" | "offpeak"
    pub tier: String,
    /// "{source}:{matched model}" e.g. "manual:deepseek/deepseek-flash" or "default:*"
    pub source: String,
}

pub fn normalize_currency(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "" | "USD" | "$" | "US$" | "美元" => Ok("USD"),
        "CNY" | "RMB" | "¥" | "￥" | "人民币" => Ok("CNY"),
        other => Err(format!("不支持的币种「{}」，仅支持 USD 或 CNY", other)),
    }
}

fn parse_hhmm(h: &str, m: &str) -> Option<u16> {
    let h: u16 = h.parse().ok()?;
    let m: u16 = m.parse().ok()?;
    if m >= 60 || h > 24 || (h == 24 && m != 0) { return None; }
    Some(h * 60 + m)
}

fn parse_peak_periods_strict(input: &str) -> Result<Vec<(u16, u16)>, String> {
    let raw = input.trim();
    if raw.is_empty() { return Ok(vec![]); }
    let re = regex::Regex::new(r"^([0-9]{1,2})\s*[:：]\s*([0-9]{2})\s*(?:-|~|～|－|–|—|至|到)\s*([0-9]{1,2})\s*[:：]\s*([0-9]{2})$").unwrap();
    let mut out: Vec<(u16, u16)> = vec![];
    for part in raw.split(|c| matches!(c, ',' | '，' | ';' | '；' | '\n' | '\r' | '、')) {
        let p = part.trim();
        if p.is_empty() { continue; }
        let Some(c) = re.captures(p) else {
            return Err(format!("峰时时段格式错误：「{}」。请填写 HH:MM-HH:MM，多条用逗号分隔，如 09:00-12:00,14:00-18:00（按北京时间）", p));
        };
        let Some(start) = parse_hhmm(&c[1], &c[2]) else { return Err(format!("峰时时段格式错误：「{}」", p)); };
        let Some(end) = parse_hhmm(&c[3], &c[4]) else { return Err(format!("峰时时段格式错误：「{}」", p)); };
        if start >= 1440 { return Err(format!("峰时时段开始时间不能是 24:00：「{}」", p)); }
        if start == end { return Err(format!("峰时时段开始与结束不能相同：「{}」", p)); }
        out.push((start, end));
    }
    Ok(out)
}

/// Normalize user-entered peak windows to canonical `HH:MM-HH:MM,HH:MM-HH:MM`.
/// Supports comma/semicolon/newline separated ranges, overnight ranges (22:00-02:00),
/// `24:00` as an end time, and full-width punctuation.
pub fn normalize_peak_periods(input: &str) -> Result<String, String> {
    let pairs = parse_peak_periods_strict(input)?;
    Ok(pairs.iter().map(|(a, b)| format!("{:02}:{:02}-{:02}:{:02}", a / 60, a % 60, b / 60, b % 60)).collect::<Vec<_>>().join(","))
}

/// Lenient parser used on stored values / cost calculation. Invalid data is treated as "no peak".
pub fn parse_peak_periods(input: &str) -> Vec<(u16, u16)> { parse_peak_periods_strict(input).unwrap_or_default() }

/// Minute-of-day (0..1439) in Asia/Shanghai (UTC+8, no DST) for an epoch-ms timestamp.
pub fn shanghai_minute_of_day(at_ms: i64) -> u16 {
    let local = at_ms.saturating_add(8 * 3600 * 1000);
    local.div_euclid(60_000).rem_euclid(1440) as u16
}

/// True when `minute` falls inside any period. A period with start > end wraps midnight.
pub fn in_peak_window(periods: &[(u16, u16)], minute: u16) -> bool {
    let m = minute as u32;
    periods.iter().any(|&(a, b)| {
        let (a, b) = (a as u32, b as u32);
        if a < b { m >= a && m < b } else { m >= a || m < b }
    })
}

pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub(crate) fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Local date (`YYYY-MM-DD`) and ISO weekday (1=Mon … 7=Sun) in Asia/Shanghai (UTC+8).
pub fn shanghai_date_weekday(at_ms: i64) -> (String, u8) {
    let local = at_ms.saturating_add(8 * 3600 * 1000);
    let days = local.div_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    let weekday = ((days + 3).rem_euclid(7) + 1) as u8;
    (format!("{:04}-{:02}-{:02}", y, m, d), weekday)
}

pub(crate) fn valid_date(s: &str) -> bool {
    if s.len() != 10 || !s.is_ascii() || &s[4..5] != "-" || &s[7..8] != "-" { return false; }
    let (Ok(y), Ok(m), Ok(d)) = (s[0..4].parse::<i64>(), s[5..7].parse::<i64>(), s[8..10].parse::<i64>()) else { return false; };
    if !(1900..=2200).contains(&y) || !(1..=12).contains(&m) || d < 1 { return false; }
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let dim = match m { 1 | 3 | 5 | 7 | 8 | 10 | 12 => 31, 4 | 6 | 9 | 11 => 30, 2 => if leap { 29 } else { 28 }, _ => 0 };
    d <= dim
}

fn push_day(set: &mut Vec<u8>, n: u8) {
    if (1..=7).contains(&n) && !set.contains(&n) { set.push(n); }
}

fn day_token(s: &str) -> Option<u8> {
    let lower = s.trim().to_ascii_lowercase();
    match lower.as_str() {
        "1" | "一" | "周一" | "星期一" | "mon" | "monday" => Some(1),
        "2" | "二" | "周二" | "星期二" | "tue" | "tues" | "tuesday" => Some(2),
        "3" | "三" | "周三" | "星期三" | "wed" | "wednesday" => Some(3),
        "4" | "四" | "周四" | "星期四" | "thu" | "thur" | "thurs" | "thursday" => Some(4),
        "5" | "五" | "周五" | "星期五" | "fri" | "friday" => Some(5),
        "6" | "六" | "周六" | "星期六" | "sat" | "saturday" => Some(6),
        "7" | "日" | "天" | "周日" | "周天" | "星期日" | "星期天" | "sun" | "sunday" => Some(7),
        _ => lower.parse::<u8>().ok().filter(|n| (1..=7).contains(n)),
    }
}

/// Normalize a peak weekday selection to sorted ISO weekday digits, e.g. `"1,2,3,4,5"`.
/// Empty input means "every day" (legacy rows). Accepts `每天` / `工作日` / `周末`,
/// digits 1–7, ranges like `1-5`, and Mon…Sun / 周一…周日 names.
pub fn normalize_peak_days(input: &str) -> Result<String, String> {
    let raw = input.trim();
    if raw.is_empty() { return Ok(String::new()); }
    let mut set: Vec<u8> = vec![];
    for part in raw.split(|c: char| matches!(c, ',' | '，' | ';' | '；' | '、' | ' ' | '\t' | '\n' | '\r')) {
        let p = part.trim();
        if p.is_empty() { continue; }
        let lower = p.to_ascii_lowercase();
        match lower.as_str() {
            "每天" | "每日" | "all" | "daily" | "*" => { for n in 1..=7 { push_day(&mut set, n); } }
            "工作日" | "weekday" | "weekdays" | "workday" | "workdays" => { for n in 1..=5 { push_day(&mut set, n); } }
            "周末" | "weekend" | "weekends" => { for n in 6..=7 { push_day(&mut set, n); } }
            "一" | "周一" | "星期一" | "mon" | "monday" => push_day(&mut set, 1),
            "二" | "周二" | "星期二" | "tue" | "tues" | "tuesday" => push_day(&mut set, 2),
            "三" | "周三" | "星期三" | "wed" | "wednesday" => push_day(&mut set, 3),
            "四" | "周四" | "星期四" | "thu" | "thur" | "thurs" | "thursday" => push_day(&mut set, 4),
            "五" | "周五" | "星期五" | "fri" | "friday" => push_day(&mut set, 5),
            "六" | "周六" | "星期六" | "sat" | "saturday" => push_day(&mut set, 6),
            "日" | "天" | "周日" | "周天" | "星期日" | "星期天" | "sun" | "sunday" => push_day(&mut set, 7),
            _ => {
                let range = lower.split_once('-').or_else(|| lower.split_once('~'));
                if let Some((a, b)) = range {
                    let (Some(a), Some(b)) = (day_token(a), day_token(b)) else {
                        return Err(format!("星期取值错误：「{}」。请用 1–7（1=周一 … 7=周日），或逗号分隔如 1,2,3,4,5", p));
                    };
                    if a < 1 || b > 7 || a > b {
                        return Err(format!("星期取值范围错误：「{}」。1=周一 … 7=周日", p));
                    }
                    for n in a..=b { push_day(&mut set, n); }
                } else if let Some(n) = day_token(&lower) {
                    push_day(&mut set, n);
                } else {
                    return Err(format!("星期取值错误：「{}」。请用 1–7（1=周一 … 7=周日），或逗号分隔如 1,2,3,4,5", p));
                }
            }
        }
    }
    set.sort_unstable();
    Ok(set.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(","))
}

pub fn parse_peak_days(input: &str) -> Vec<u8> {
    input.split(',').filter_map(|p| p.trim().parse::<u8>().ok()).filter(|n| (1..=7).contains(n)).collect()
}

/// All holiday dates from the global official calendar (off-peak when a run's Beijing date
/// matches one of them; normally only weekday dates matter because peak_days is Mon-Fri).
pub fn holiday_dates(conn: &Connection) -> HashSet<String> {
    let mut out: HashSet<String> = HashSet::new();
    for r in q(conn, "SELECT dates FROM holiday_calendar", &[]) {
        for d in s(&r, "dates").split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()) {
            out.insert(d);
        }
    }
    out
}

/// State Council make-up workdays (调休补班, normally weekends) from the global calendar.
pub fn workday_overrides(conn: &Connection) -> HashSet<String> {
    let mut out: HashSet<String> = HashSet::new();
    for r in q(conn, "SELECT workdays FROM holiday_calendar", &[]) {
        for d in s(&r, "workdays").split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()) {
            out.insert(d);
        }
    }
    out
}

/// `YYYY-MM-DD HH:MM` in Asia/Shanghai for an epoch-ms timestamp.
pub fn shanghai_datetime(at_ms: i64) -> String {
    let local = at_ms.saturating_add(8 * 3600 * 1000);
    let days = local.div_euclid(86_400_000);
    let minute = local.rem_euclid(86_400_000) / 60_000;
    let (y, m, d) = civil_from_days(days);
    format!("{:04}-{:02}-{:02} {:02}:{:02}", y, m, d, minute / 60, minute % 60)
}

/// `YYYY-MM-DDTHH:MM:SS+08:00` in Asia/Shanghai for an epoch-ms timestamp.
pub fn shanghai_rfc3339(at_ms: i64) -> String {
    let local = at_ms.saturating_add(8 * 3600 * 1000);
    let days = local.div_euclid(86_400_000);
    let sec = local.rem_euclid(86_400_000) / 1000;
    let (y, m, d) = civil_from_days(days);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}+08:00", y, m, d, sec / 3600, (sec % 3600) / 60, sec % 60)
}

/// Epoch ms for a Beijing wall-clock date (`YYYY-MM-DD`) + minute-of-day.
pub fn shanghai_local_ms(date: &str, minute_of_day: u16) -> Option<i64> {
    if !valid_date(date) { return None; }
    let y: i64 = date[0..4].parse().ok()?;
    let m: i64 = date[5..7].parse().ok()?;
    let d: i64 = date[8..10].parse().ok()?;
    Some(days_from_civil(y, m, d) * 86_400_000 + (minute_of_day as i64) * 60_000 - 8 * 3_600_000)
}

/// Shift a `YYYY-MM-DD` date by whole days.
pub fn shanghai_date_add_days(date: &str, delta: i64) -> Option<String> {
    if !valid_date(date) { return None; }
    let y: i64 = date[0..4].parse().ok()?;
    let m: i64 = date[5..7].parse().ok()?;
    let d: i64 = date[8..10].parse().ok()?;
    let (y, m, d) = civil_from_days(days_from_civil(y, m, d) + delta);
    Some(format!("{:04}-{:02}-{:02}", y, m, d))
}

/// Default estimated model prices: USD per 1M tokens for tokens not covered by a more
/// specific row. Stored as `*` rows (one per executor) so they show up in the editor.
pub fn seed_default_prices(conn: &Connection) {
    let ts = now_ms();
    for ex in ["dsh-acp", "opencode-acp", "pi-rpc", "codex-cli"] {
        let id = format!("{}|*", ex);
        let _ = conn.execute("INSERT OR IGNORE INTO model_prices(id, executor, model, currency, input_per_m, output_per_m, cache_per_m, peak_enabled, peak_days, peak_periods, peak_input_per_m, peak_output_per_m, peak_cache_per_m, source, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params![id, ex, "*", "USD", DEFAULT_USD_INPUT_PER_M, DEFAULT_USD_OUTPUT_PER_M, DEFAULT_USD_CACHE_PER_M, 0, "", "", None::<f64>, None::<f64>, None::<f64>, "default", ts]);
    }
}

/// Seed auto price rows for Codex models whose tariff is known to Puck (currently DeepSeek
/// models exposed through the deployment's `CODEX_HOME` model catalog / `PUCK_CODEX_MODELS`).
/// Rows start as generic USD placeholders; `calibrate_deepseek_prices` (run right after by the
/// caller) rewrites them to the official CNY peak/off-peak prices. Existing rows — in
/// particular manual edits — are never touched.
pub fn seed_codex_model_prices(conn: &Connection) -> usize {
    let ts = now_ms();
    let mut inserted = 0usize;
    for slug in crate::codex::configured_model_slugs() {
        let model = slug.trim();
        if model.is_empty() || model == "*" { continue; }
        // Only models with a known tariff get a seeded row; other providers stay on the generic
        // executor `*` default (or a manual row the user adds).
        if deepseek_tier("codex-cli", model).is_none() { continue; }
        let id = format!("codex-cli|{}", model);
        if q1(conn, "SELECT id FROM model_prices WHERE id=?", &[&id]).is_some() { continue; }
        let _ = conn.execute(
            "INSERT OR IGNORE INTO model_prices(id, executor, model, currency, input_per_m, output_per_m, cache_per_m, peak_enabled, peak_days, peak_periods, peak_input_per_m, peak_output_per_m, peak_cache_per_m, source, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params![id, "codex-cli", model, "USD", DEFAULT_USD_INPUT_PER_M, DEFAULT_USD_OUTPUT_PER_M, DEFAULT_USD_CACHE_PER_M, 0, "", "", None::<f64>, None::<f64>, None::<f64>, "auto", ts],
        );
        inserted += 1;
    }
    inserted
}

pub fn upsert_price(conn: &Connection, p: &PriceInput) {
    let id = format!("{}|{}", p.executor, p.model);
    let _ = conn.execute(
        "INSERT INTO model_prices(id, executor, model, currency, input_per_m, output_per_m, cache_per_m, peak_enabled, peak_days, peak_periods, peak_input_per_m, peak_output_per_m, peak_cache_per_m, source, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET currency=excluded.currency, input_per_m=excluded.input_per_m, output_per_m=excluded.output_per_m, cache_per_m=excluded.cache_per_m, peak_enabled=excluded.peak_enabled, peak_days=excluded.peak_days, peak_periods=excluded.peak_periods, peak_input_per_m=excluded.peak_input_per_m, peak_output_per_m=excluded.peak_output_per_m, peak_cache_per_m=excluded.peak_cache_per_m, source=excluded.source, updated_at=excluded.updated_at",
        rusqlite::params![id, p.executor, p.model, p.currency, p.input_per_m, p.output_per_m, p.cache_per_m, if p.peak_enabled { 1 } else { 0 }, p.peak_days, p.peak_periods, p.peak_input_per_m, p.peak_output_per_m, p.peak_cache_per_m, p.source, now_ms()],
    );
}

/// Compute the estimated cost of one run from configured per-1M-token prices.
///
/// - Exact (executor, model) row wins; otherwise the executor's `*` row.
/// - Tier: only when `peak_enabled` is true does a run started inside a peak window
///   (peak_periods, matched weekdays peak_days, not in the global holiday calendar) use `peak_*`
///   prices; a NULL peak price inherits the base price. Outside the window (or with
///   peak disabled) the base `*_per_m` prices apply.
/// - Thinking tokens are NOT priced separately: they are added to output tokens and
///   billed at the output rate.
pub fn price_for_run(conn: &Connection, executor: &str, model: &str, in_tok: i64, out_tok: i64, cached_tok: i64, thought_tok: i64, at_ms: i64) -> Option<PriceQuote> {
    let ex = if executor.trim().is_empty() { "dsh-acp" } else { executor.trim() };
    let model = model.trim();
    let row = q1(conn, "SELECT * FROM model_prices WHERE executor=? AND model IN (?, '*') ORDER BY CASE WHEN model=? THEN 0 ELSE 1 END LIMIT 1", &[&ex, &model, &model])?;
    let n = |k: &str| row.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
    let opt = |k: &str| row.get(k).and_then(|v| v.as_f64());
    let peak_on = row.get("peak_enabled").and_then(|v| v.as_i64()).unwrap_or(0) == 1;
    let periods = parse_peak_periods(&s(&row, "peak_periods"));
    let (date, weekday) = shanghai_date_weekday(at_ms);
    let days = parse_peak_days(&s(&row, "peak_days"));
    let excluded = holiday_dates(conn);
    let is_peak = peak_on && !periods.is_empty()
        && (days.is_empty() || days.contains(&weekday))
        && !excluded.contains(&date)
        && in_peak_window(&periods, shanghai_minute_of_day(at_ms));
    let tier = if !peak_on || periods.is_empty() { "flat" } else if is_peak { "peak" } else { "offpeak" };
    let in_rate = if is_peak { opt("peak_input_per_m").unwrap_or_else(|| n("input_per_m")) } else { n("input_per_m") };
    let out_rate = if is_peak { opt("peak_output_per_m").unwrap_or_else(|| n("output_per_m")) } else { n("output_per_m") };
    let cache_rate = if is_peak { opt("peak_cache_per_m").unwrap_or_else(|| n("cache_per_m")) } else { n("cache_per_m") };
    let billed_output = out_tok.max(0) as f64 + thought_tok.max(0) as f64;
    let cost = ((in_tok.max(0) as f64) * in_rate + billed_output * out_rate + (cached_tok.max(0) as f64) * cache_rate) / 1_000_000.0;
    let currency = normalize_currency(&s(&row, "currency")).unwrap_or("USD").to_string();
    Some(PriceQuote {
        amount: n6(cost),
        currency,
        tier: tier.to_string(),
        source: format!("{}:{}", s(&row, "source"), s(&row, "model")),
    })
}

pub fn pricing_item_json(row: &Value, inherited: bool) -> Value {
    let peak_periods = s(row, "peak_periods");
    json!({
        "id": s(row, "id"),
        "executor": s(row, "executor"),
        "model": s(row, "model"),
        "currency": normalize_currency(&s(row, "currency")).unwrap_or("USD"),
        "input_per_m": row.get("input_per_m").and_then(|v| v.as_f64()).unwrap_or(0.0),
        "cache_per_m": row.get("cache_per_m").and_then(|v| v.as_f64()).unwrap_or(0.0),
        "output_per_m": row.get("output_per_m").and_then(|v| v.as_f64()).unwrap_or(0.0),
        "peak_periods": peak_periods,
        "peak_input_per_m": row.get("peak_input_per_m").and_then(|v| v.as_f64()),
        "peak_cache_per_m": row.get("peak_cache_per_m").and_then(|v| v.as_f64()),
        "peak_output_per_m": row.get("peak_output_per_m").and_then(|v| v.as_f64()),
        "peak_enabled": row.get("peak_enabled").and_then(|v| v.as_i64()).unwrap_or(0) == 1,
        "peak_days": s(row, "peak_days"),
        "source": if inherited { "inherited".to_string() } else { s(row, "source") },
        "inherited": inherited,
        "updated_at": if inherited { Value::Null } else { row.get("updated_at").cloned().unwrap_or(Value::Null) },
    })
}

/// Distinct (executor, model) pairs observed in runs, ordered by total tokens.
/// Empty models and placeholders (e.g. an old run stored model='pi-rpc', or the legacy
/// DSH default marker 'dsh-default' whose transcript is no longer available) are skipped:
/// those runs use the executor's `*` default row.
pub fn observed_models(conn: &Connection) -> Vec<Value> {
    let rows = q(conn, "SELECT COALESCE(NULLIF(executor,''),'dsh-acp') AS executor, TRIM(COALESCE(model,'')) AS model, COUNT(*) AS runs, COALESCE(SUM(total_tokens),0) AS total_tokens FROM runs WHERE TRIM(COALESCE(model,'')) <> '' GROUP BY 1,2 ORDER BY total_tokens DESC, runs DESC, model", &[]);
    let mut out: Vec<Value> = vec![];
    for r in rows {
        let ex = s(&r, "executor"); let m = s(&r, "model");
        if m.is_empty() || m == ex || m == "dsh-default" || m == "codex-default" { continue; }
        out.push(json!({"executor": ex, "model": m, "runs": r.get("runs").cloned().unwrap_or(json!(0)), "totalTokens": r.get("total_tokens").cloned().unwrap_or(json!(0))}));
    }
    out
}

/// Pricing table rows for GET /api/pricing.
/// Explicit rows come from model_prices; observed models without an explicit row get a
/// virtual `inherited` row whose values are those of the executor's `*` default row.
/// Per executor, real model rows come first (observed models by usage, then by name) and
/// the `*` default row comes last.
pub fn pricing_items(conn: &Connection) -> Vec<Value> {
    let rows = q(conn, "SELECT * FROM model_prices ORDER BY executor, CASE WHEN model='*' THEN 1 ELSE 0 END, model", &[]);
    let observed = observed_models(conn);
    let obs_rank: HashMap<(String, String), usize> = observed.iter().enumerate()
        .map(|(i, o)| ((s(o, "executor"), s(o, "model")), i)).collect();
    let mut explicit: HashMap<(String, String), Value> = HashMap::new();
    let mut executors: Vec<String> = vec![];
    for r in &rows {
        let ex = s(r, "executor"); let m = s(r, "model");
        if !executors.contains(&ex) { executors.push(ex.clone()); }
        explicit.insert((ex, m), r.clone());
    }
    for o in &observed {
        let ex = s(o, "executor");
        if !executors.contains(&ex) { executors.push(ex); }
    }
    let ex_order = |e: &str| match e { "dsh-acp" => 0, "opencode-acp" => 1, "pi-rpc" => 2, "codex-cli" => 3, _ => 4 };
    executors.sort_by(|a, b| ex_order(a).cmp(&ex_order(b)).then(a.cmp(b)));

    let mut out: Vec<Value> = vec![];
    for ex in &executors {
        let mut models: Vec<(String, Value)> = explicit.iter()
            .filter(|((e, m), _)| e == ex && m != "*")
            .map(|((_, m), r)| (m.clone(), r.clone()))
            .collect();
        models.sort_by(|(ma, _), (mb, _)| {
            let ra = obs_rank.get(&(ex.clone(), ma.clone())).copied().unwrap_or(usize::MAX);
            let rb = obs_rank.get(&(ex.clone(), mb.clone())).copied().unwrap_or(usize::MAX);
            ra.cmp(&rb).then(ma.cmp(mb))
        });
        for (_, r) in models { out.push(pricing_item_json(&r, false)); }

        let default_row = explicit.get(&(ex.clone(), "*".to_string())).cloned();
        for o in observed.iter().filter(|o| &s(o, "executor") == ex) {
            let m = s(o, "model");
            if explicit.contains_key(&(ex.clone(), m.clone())) { continue; }
            let mut v = match &default_row {
                Some(r) => r.clone(),
                None => json!({
                    "executor": ex, "model": m, "currency": "USD",
                    "input_per_m": DEFAULT_USD_INPUT_PER_M, "output_per_m": DEFAULT_USD_OUTPUT_PER_M, "cache_per_m": DEFAULT_USD_CACHE_PER_M,
                    "peak_enabled": 0, "peak_days": "",
                    "peak_periods": "", "peak_input_per_m": Value::Null, "peak_output_per_m": Value::Null, "peak_cache_per_m": Value::Null,
                    "source": "default", "updated_at": Value::Null,
                }),
            };
            if let Some(o2) = v.as_object_mut() {
                o2.insert("id".into(), json!(format!("{}|{}", ex, m)));
                o2.insert("executor".into(), json!(ex));
                o2.insert("model".into(), json!(m));
                o2.insert("updated_at".into(), Value::Null);
            }
            out.push(pricing_item_json(&v, true));
        }

        if let Some(r) = default_row { out.push(pricing_item_json(&r, false)); }
    }
    out
}

/// Re-apply the current price table to every priced run. Any matching price row wins
/// (including for runs that previously carried executor-native cost); native cost is kept
/// only when no row matches. Returns the number of rows updated and the resulting totals.
pub fn recalculate_costs(conn: &Connection) -> (usize, f64, f64) {
    let runs = q(conn, "SELECT id, COALESCE(executor,'') AS executor, COALESCE(model,'') AS model, COALESCE(input_tokens,0) AS input_tokens, COALESCE(output_tokens,0) AS output_tokens, COALESCE(cached_tokens,0) AS cached_tokens, COALESCE(thought_tokens,0) AS thought_tokens, COALESCE(started_at,0) AS started_at, COALESCE(meta,'') AS meta FROM runs WHERE COALESCE(total_tokens,0) > 0 OR (COALESCE(input_tokens,0)+COALESCE(output_tokens,0)+COALESCE(cached_tokens,0)+COALESCE(thought_tokens,0)) > 0", &[]);
    let mut updated = 0usize;
    for r in &runs {
        let id = s(r, "id");
        let ex = s(r, "executor"); let model = s(r, "model");
        let in_tok = r.get("input_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
        let out_tok = r.get("output_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
        let cached_tok = r.get("cached_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
        let thought_tok = r.get("thought_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
        let at_ms = r.get("started_at").and_then(|v| v.as_i64()).unwrap_or(0);
        let Some(quote) = price_for_run(conn, &ex, &model, in_tok, out_tok, cached_tok, thought_tok, at_ms) else { continue; };
        let (cost_usd, cost_cny) = if quote.currency == "CNY" { (0.0, quote.amount) } else { (quote.amount, 0.0) };
        let mut meta: Value = serde_json::from_str(&s(r, "meta")).unwrap_or_else(|_| json!({}));
        if !meta.is_object() { meta = json!({}); }
        if let Some(o) = meta.as_object_mut() {
            o.insert("pricingSource".into(), json!(quote.source));
            o.insert("pricingTier".into(), json!(quote.tier));
            o.insert("pricingCurrency".into(), json!(quote.currency));
            if let Some(t) = o.get_mut("tokens").and_then(|v| v.as_object_mut()) {
                t.insert("costUsd".into(), json!(cost_usd));
                t.insert("costCny".into(), json!(cost_cny));
                t.insert("costCurrency".into(), json!(quote.currency));
            }
        }
        let _ = conn.execute("UPDATE runs SET cost_usd=?, cost_cny=?, cost_currency=?, cost_source='estimated', cost_tier=?, meta=? WHERE id=?",
            rusqlite::params![cost_usd, cost_cny, quote.currency, quote.tier, meta.to_string(), id]);
        updated += 1;
    }
    let t = q1(conn, "SELECT COALESCE(SUM(cost_usd),0) AS u, COALESCE(SUM(cost_cny),0) AS c FROM runs", &[]).unwrap_or_else(|| json!({}));
    (updated, n6(t.get("u").and_then(|v| v.as_f64()).unwrap_or(0.0)), n6(t.get("c").and_then(|v| v.as_f64()).unwrap_or(0.0)))
}

/// Backfill legacy runs' cost_source so recalc/reporting can distinguish native vs estimated.
fn migrate_legacy_costs(conn: &Connection) {
    let rows = q(conn, "SELECT id, COALESCE(executor,'') AS executor, COALESCE(meta,'') AS meta FROM runs WHERE COALESCE(cost_source,'')='' AND COALESCE(cost_usd,0)>0", &[]);
    for r in &rows {
        let ex = s(r, "executor");
        let meta: Value = serde_json::from_str(&s(r, "meta")).unwrap_or(Value::Null);
        let has_pricing_source = meta.get("pricingSource").map(|v| !v.is_null()).unwrap_or(false);
        let estimated = has_pricing_source || ex.is_empty() || ex == "dsh-acp";
        let _ = conn.execute("UPDATE runs SET cost_source=? WHERE id=?", rusqlite::params![if estimated { "estimated" } else { "native" }, s(r, "id")]);
    }
}

/// One-time backfill for the explicit `peak_enabled` flag: rows that already had
/// `peak_periods` (created before the flag existed) are treated as peak-enabled. Later
/// startups respect whatever the user saved (including disabling peak while keeping times).
fn migrate_peak_enabled_flag(conn: &Connection) {
    if q1(conn, "SELECT value FROM settings WHERE key='migration.peak_enabled_flag_v1'", &[]).is_some() { return; }
    let _ = conn.execute("UPDATE model_prices SET peak_enabled=1 WHERE COALESCE(peak_periods,'')<>''", []);
    let _ = conn.execute("INSERT INTO settings(key,value) VALUES('migration.peak_enabled_flag_v1',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", rusqlite::params![now_ms().to_string()]);
}

/// DeepSeek official price tier for a row: (tier name, currency, off-peak rates, peak rates)
/// where rates are (input uncached, input cached, output) per 1M tokens. Official Chinese
/// prices are in CNY.
fn deepseek_tier(executor: &str, model: &str) -> Option<(&'static str, &'static str, (f64, f64, f64), (f64, f64, f64))> {
    let m = model.trim().to_ascii_lowercase();
    if m == "*" {
        // DSH ACP only serves DeepSeek models and its default model is DeepSeek Flash; use
        // the official Flash peak/off-peak prices as the executor default. Other executors'
        // generic `*` rows stay flat (they can serve non-DeepSeek models).
        if executor == "dsh-acp" { return Some(("flash", "CNY", DEEPSEEK_FLASH_OFFPEAK, DEEPSEEK_FLASH_PEAK)); }
        return None;
    }
    if !m.contains("deepseek") { return None; }
    if m.contains("v4-pro") || m.contains("v4pro") || m.contains("deepseek-pro") { return Some(("pro", "CNY", DEEPSEEK_PRO_OFFPEAK, DEEPSEEK_PRO_PEAK)); }
    if m.contains("flash") { return Some(("flash", "CNY", DEEPSEEK_FLASH_OFFPEAK, DEEPSEEK_FLASH_PEAK)); }
    None
}

/// Calibrate non-manual DeepSeek rows to the official peak/off-peak pricing and schedule
/// (weekdays 09:00-12:00 / 14:00-18:00 Beijing time, Chinese statutory holidays off-peak).
/// Only `auto` / `default` rows are touched, so hand-edited rows are never overwritten.
/// Runs at startup and after `POST /api/pricing/refresh`.
pub fn calibrate_deepseek_prices(conn: &Connection) {
    let rows = q(conn, "SELECT * FROM model_prices", &[]);
    let mut n = 0usize;
    for r in &rows {
        let ex = s(r, "executor"); let model = s(r, "model"); let src = s(r, "source");
        if src == "manual" || src == "inherited" { continue; }
        let Some((_, currency, off, peak)) = deepseek_tier(&ex, &model) else { continue; };
        let _ = conn.execute(
            "UPDATE model_prices SET currency=?, input_per_m=?, cache_per_m=?, output_per_m=?, peak_enabled=1, peak_days=?, peak_periods=?, peak_input_per_m=?, peak_cache_per_m=?, peak_output_per_m=?, updated_at=? WHERE id=?",
            rusqlite::params![currency, off.0, off.1, off.2, DEEPSEEK_PEAK_DAYS, DEEPSEEK_PEAK_PERIODS, peak.0, peak.1, peak.2, now_ms(), s(r, "id")],
        );
        n += 1;
    }
    if n > 0 { eprintln!("[pricing] calibrated DeepSeek peak/off-peak pricing on {} rows", n); }
}

/// Old DSH runs were stored with model='dsh-default' because the executor default was not
/// recorded. DSH session transcripts carry the real model (`request/header.config.model`),
/// so backfill those once and let usage/pricing show real model names.
fn backfill_dsh_models(conn: &Connection) {
    if q1(conn, "SELECT value FROM settings WHERE key='migration.dsh_model_backfill_v1'", &[]).is_some() { return; }
    // Legacy DSH runs either stored the placeholder 'dsh-default', an empty model, or the raw
    // ACP selection value (a JSON array such as ["deepseek-official","deepseek-flash"]).
    let rows = q(conn, "SELECT r.id, COALESCE(r.model,'') AS model, COALESCE(r.started_at,0) AS started_at, COALESCE(r.ended_at,0) AS ended_at, COALESCE(r.external_session_id,'') AS external_session_id, COALESCE(r.meta,'') AS meta, t.workspace FROM runs r JOIN tasks t ON t.id=r.task_id WHERE r.executor='dsh-acp' AND ((COALESCE(r.external_session_id,'')!='' AND (r.model IS NULL OR TRIM(r.model)='' OR r.model='dsh-default')) OR r.model LIKE '[%')", &[]);
    let mut updated = 0usize;
    for r in &rows {
        let ws = s(r, "workspace"); let sid = s(r, "external_session_id");
        let started = r.get("started_at").and_then(|v| v.as_i64()).unwrap_or(0);
        let ended = r.get("ended_at").and_then(|v| v.as_i64()).unwrap_or(0);
        let info = if sid.is_empty() { crate::pipeline::DshSessionInfo::default() } else { crate::pipeline::dsh_session_info(&ws, &sid, started, ended) };
        let mut model = info.model.clone();
        if model.is_empty() {
            // Fallback: the legacy JSON selection value's last element is the model id.
            let raw = s(r, "model");
            if raw.trim_start().starts_with('[') {
                if let Ok(arr) = serde_json::from_str::<Vec<String>>(raw.trim()) {
                    if let Some(last) = arr.iter().rev().find(|x| !x.trim().is_empty()) { model = last.trim().to_string(); }
                }
            }
        }
        if model.is_empty() { continue; }
        let mut meta: Value = serde_json::from_str(&s(r, "meta")).unwrap_or_else(|_| json!({}));
        if !meta.is_object() { meta = json!({}); }
        if let Some(o) = meta.as_object_mut() {
            o.insert("model".into(), json!(model));
            if !info.provider.is_empty() { o.insert("modelProvider".into(), json!(info.provider)); }
        }
        let _ = conn.execute("UPDATE runs SET model=?, meta=? WHERE id=?", rusqlite::params![model, meta.to_string(), s(r, "id")]);
        updated += 1;
    }
    if updated > 0 { eprintln!("[pricing] backfilled DSH model names on {} historical runs", updated); }
    let _ = conn.execute("INSERT INTO settings(key,value) VALUES('migration.dsh_model_backfill_v1',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", rusqlite::params![now_ms().to_string()]);
}

/// Parse opencode's local model catalog cache (`~/.cache/opencode/models.json`) into
/// `provider/model -> (input, output, cache_read)` USD per-1M-token prices.
pub fn parse_opencode_catalog(v: &Value) -> HashMap<String, (f64, f64, f64)> {
    let mut out: HashMap<String, (f64, f64, f64)> = HashMap::new();
    let Some(provs) = v.as_object() else { return out; };
    for (prov_id, prov) in provs {
        let Some(models) = prov.get("models").and_then(|m| m.as_object()) else { continue; };
        for (mid, m) in models {
            let Some(c) = m.get("cost").filter(|c| c.is_object()) else { continue; };
            let input = c.get("input").and_then(|x| x.as_f64()).unwrap_or(0.0).max(0.0);
            let output = c.get("output").and_then(|x| x.as_f64()).unwrap_or(0.0).max(0.0);
            let cache = c.get("cache_read").and_then(|x| x.as_f64()).or_else(|| c.get("cache_write").and_then(|x| x.as_f64())).unwrap_or(0.0).max(0.0);
            if input == 0.0 && output == 0.0 && cache == 0.0 { continue; }
            out.insert(format!("{}/{}", prov_id, mid), (input, output, cache));
        }
    }
    out
}

pub fn opencode_catalog_costs() -> HashMap<String, (f64, f64, f64)> {
    let mut candidates: Vec<std::path::PathBuf> = vec![];
    if let Ok(p) = std::env::var("OPENCODE_MODELS_CACHE") { if !p.trim().is_empty() { candidates.push(p.into()); } }
    if let Ok(cache) = std::env::var("XDG_CACHE_HOME") { if !cache.trim().is_empty() { candidates.push(std::path::Path::new(&cache).join("opencode/models.json")); } }
    if let Ok(home) = std::env::var("HOME") { if !home.trim().is_empty() { candidates.push(std::path::Path::new(&home).join(".cache/opencode/models.json")); } }
    let Some(path) = candidates.into_iter().find(|p| p.is_file()) else { return HashMap::new(); };
    let Ok(raw) = std::fs::read_to_string(&path) else { return HashMap::new(); };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else { return HashMap::new(); };
    parse_opencode_catalog(&v)
}

fn add_col(conn: &Connection, table: &str, column: &str, ddl: &str) {
    let cols = q(conn, &format!("PRAGMA table_info({})", table), &[]);
    if !cols.iter().any(|c| c.get("name").and_then(|v| v.as_str()) == Some(column)) {
        let _ = conn.execute(&format!("ALTER TABLE {} ADD COLUMN {}", table, ddl), []);
    }
}

pub(crate) fn init_schema(conn: &Connection) {
    conn.execute_batch(r#"
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS tasks (
  id TEXT PRIMARY KEY, code TEXT UNIQUE NOT NULL, title TEXT NOT NULL, prompt TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'queued', stage TEXT, error TEXT, conversation_id TEXT,
  requester_id TEXT, requester_name TEXT, workspace TEXT, created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL, delivered_at INTEGER, signed_at INTEGER,
  revision INTEGER NOT NULL DEFAULT 0, review_round INTEGER NOT NULL DEFAULT 0, test_round INTEGER NOT NULL DEFAULT 0,
  builder_summary TEXT, review_summary TEXT, test_summary TEXT, post_script TEXT,
  group_id TEXT, repo_ids TEXT, repo_dir_map TEXT, schedule_id TEXT, schedule_run_id TEXT
);
CREATE TABLE IF NOT EXISTS sessions (
  id TEXT PRIMARY KEY, kind TEXT NOT NULL, task_id TEXT, role TEXT, lineage_id TEXT,
  external_session_id TEXT, executor TEXT DEFAULT 'dsh-acp', model TEXT, status TEXT NOT NULL DEFAULT 'active',
  context_used INTEGER DEFAULT 0, context_window INTEGER DEFAULT 0, context_pct REAL DEFAULT 0,
  context_source TEXT DEFAULT 'native', handoff_from TEXT, handoff_reason TEXT,
  created_at INTEGER NOT NULL, last_active_at INTEGER, summary TEXT
);
CREATE INDEX IF NOT EXISTS idx_sessions_task ON sessions(task_id, kind);
CREATE TABLE IF NOT EXISTS runs (
  id TEXT PRIMARY KEY, task_id TEXT NOT NULL, session_id TEXT, role TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'running', prompt TEXT, output TEXT, error TEXT, stop_reason TEXT,
  context_used INTEGER DEFAULT 0, context_window INTEGER DEFAULT 0, context_pct REAL DEFAULT 0,
  started_at INTEGER NOT NULL, ended_at INTEGER, input_kind TEXT, external_session_id TEXT, meta TEXT,
  input_tokens INTEGER DEFAULT 0, output_tokens INTEGER DEFAULT 0, cached_tokens INTEGER DEFAULT 0, thought_tokens INTEGER DEFAULT 0, total_tokens INTEGER DEFAULT 0, cost_usd REAL DEFAULT 0,
  cost_cny REAL DEFAULT 0, cost_currency TEXT DEFAULT 'USD', cost_source TEXT DEFAULT '', cost_tier TEXT DEFAULT '',
  executor TEXT, model TEXT
);
CREATE INDEX IF NOT EXISTS idx_runs_task ON runs(task_id, started_at);
CREATE TABLE IF NOT EXISTS task_inputs (
  id TEXT PRIMARY KEY, task_id TEXT NOT NULL, message_id TEXT, text TEXT NOT NULL,
  kind TEXT NOT NULL DEFAULT 'steer', status TEXT NOT NULL DEFAULT 'pending', created_at INTEGER NOT NULL,
  applied_at INTEGER, run_id TEXT
);
CREATE INDEX IF NOT EXISTS idx_inputs_task ON task_inputs(task_id, status);
CREATE TABLE IF NOT EXISTS events (
  id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT, type TEXT NOT NULL, text TEXT, meta TEXT, created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_events_task ON events(task_id, id);
CREATE TABLE IF NOT EXISTS handoffs (
  id TEXT PRIMARY KEY, task_id TEXT, role TEXT, from_session_id TEXT, to_session_id TEXT,
  reason TEXT, trigger_pct REAL, packet TEXT, created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS artifacts (
  id TEXT PRIMARY KEY, task_id TEXT NOT NULL, name TEXT NOT NULL, path TEXT NOT NULL,
  kind TEXT, category TEXT NOT NULL DEFAULT 'deliverable', size INTEGER DEFAULT 0, role TEXT,
  created_at INTEGER NOT NULL, preview_url TEXT
);
CREATE INDEX IF NOT EXISTS idx_artifacts_task ON artifacts(task_id);
CREATE TABLE IF NOT EXISTS groups (
  id TEXT PRIMARY KEY, name TEXT UNIQUE NOT NULL, description TEXT, color TEXT,
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS role_configs (
  group_id TEXT NOT NULL, role TEXT NOT NULL, instructions TEXT NOT NULL,
  executor TEXT NOT NULL DEFAULT 'dsh-acp', model TEXT, updated_at INTEGER NOT NULL,
  PRIMARY KEY (group_id, role)
);
CREATE TABLE IF NOT EXISTS mcp_servers (
  id TEXT PRIMARY KEY, group_id TEXT NOT NULL, name TEXT NOT NULL, description TEXT,
  transport TEXT NOT NULL DEFAULT 'http', url TEXT, headers TEXT, command TEXT, args TEXT, env TEXT,
  enabled INTEGER NOT NULL DEFAULT 1, source TEXT DEFAULT 'manual', created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS browser_credentials (
  id TEXT PRIMARY KEY, group_id TEXT NOT NULL DEFAULT '', user_id TEXT NOT NULL DEFAULT '', name TEXT NOT NULL,
  sites TEXT NOT NULL DEFAULT '[]', login_url TEXT NOT NULL DEFAULT '',
  username TEXT NOT NULL, password_enc TEXT NOT NULL,
  username_selector TEXT NOT NULL DEFAULT '#username',
  password_selector TEXT NOT NULL DEFAULT '#password',
  submit_selector TEXT NOT NULL DEFAULT '', notes TEXT NOT NULL DEFAULT '',
  enabled INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS skills (
  id TEXT PRIMARY KEY, group_id TEXT NOT NULL, name TEXT NOT NULL, description TEXT, content TEXT,
  source TEXT NOT NULL DEFAULT 'custom', runtime_path TEXT, enabled INTEGER NOT NULL DEFAULT 1,
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, files TEXT NOT NULL DEFAULT '[]'
);
CREATE TABLE IF NOT EXISTS workflow_configs (
  group_id TEXT NOT NULL, workflow_id TEXT NOT NULL, spec TEXT NOT NULL, updated_at INTEGER NOT NULL,
  PRIMARY KEY (group_id, workflow_id)
);
CREATE TABLE IF NOT EXISTS repositories (
  id TEXT PRIMARY KEY, group_id TEXT NOT NULL, name TEXT NOT NULL, url TEXT, local_path TEXT,
  default_branch TEXT, description TEXT, is_default INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS projects (
  id TEXT PRIMARY KEY, group_id TEXT NOT NULL, name TEXT NOT NULL, slug TEXT,
  description TEXT DEFAULT '', aliases TEXT DEFAULT '[]', default_workflow TEXT DEFAULT '',
  e2e_mode TEXT NOT NULL DEFAULT 'local', e2e_config TEXT DEFAULT '{}', e2e_guide TEXT DEFAULT '',
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_projects_group ON projects(group_id, created_at);
CREATE TABLE IF NOT EXISTS project_repos (
  project_id TEXT NOT NULL, repo_id TEXT NOT NULL, is_default INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (project_id, repo_id)
);
CREATE TABLE IF NOT EXISTS model_prices (
  id TEXT PRIMARY KEY, executor TEXT NOT NULL, model TEXT NOT NULL, currency TEXT NOT NULL DEFAULT 'USD',
  input_per_m REAL DEFAULT 0, output_per_m REAL DEFAULT 0, cache_per_m REAL DEFAULT 0,
  peak_enabled INTEGER NOT NULL DEFAULT 0, peak_days TEXT NOT NULL DEFAULT '', peak_exclude_dates TEXT NOT NULL DEFAULT '',
  peak_periods TEXT NOT NULL DEFAULT '', peak_input_per_m REAL, peak_output_per_m REAL, peak_cache_per_m REAL,
  source TEXT DEFAULT 'manual', updated_at INTEGER
);
CREATE TABLE IF NOT EXISTS holiday_calendar (
  year INTEGER PRIMARY KEY, dates TEXT NOT NULL DEFAULT '', workdays TEXT NOT NULL DEFAULT '', source TEXT NOT NULL DEFAULT '', fetched_at INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS feedback (
  id TEXT PRIMARY KEY, group_id TEXT, title TEXT, detail TEXT, category TEXT DEFAULT 'idea', page TEXT,
  status TEXT DEFAULT 'open', votes INTEGER DEFAULT 1, task_code TEXT, task_id TEXT, created_at INTEGER, updated_at INTEGER, resolved_at INTEGER
);
CREATE TABLE IF NOT EXISTS runtimes (
  id TEXT PRIMARY KEY, name TEXT, endpoint TEXT, version TEXT, executors TEXT, host TEXT, pid INTEGER,
  started_at INTEGER, status TEXT, last_heartbeat_at INTEGER, created_at INTEGER, updated_at INTEGER, cli_info TEXT
);
CREATE TABLE IF NOT EXISTS run_events (
  id INTEGER PRIMARY KEY AUTOINCREMENT, run_id TEXT NOT NULL, task_id TEXT, seq INTEGER NOT NULL DEFAULT 0,
  kind TEXT NOT NULL, title TEXT, status TEXT, input TEXT, output TEXT, text TEXT,
  created_at INTEGER NOT NULL, updated_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_run_events_run ON run_events(run_id, seq, id);
CREATE TABLE IF NOT EXISTS verify_envs (
  id TEXT PRIMARY KEY, task_id TEXT NOT NULL, profile_path TEXT, root TEXT,
  status TEXT NOT NULL DEFAULT 'starting', base_url TEXT, ports TEXT, services TEXT,
  error TEXT, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, stopped_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_verify_envs_task ON verify_envs(task_id, created_at);
CREATE TABLE IF NOT EXISTS task_deliverables (
  id TEXT PRIMARY KEY, task_id TEXT NOT NULL, stage_id TEXT NOT NULL, stage_seq INTEGER DEFAULT 0,
  type TEXT NOT NULL, label TEXT, required INTEGER NOT NULL DEFAULT 1,
  status TEXT NOT NULL DEFAULT 'pending', value TEXT, url TEXT, external_id TEXT, title TEXT,
  detail TEXT, evidence TEXT, attempt_no INTEGER DEFAULT 0, run_id TEXT,
  checked_at INTEGER, created_at INTEGER NOT NULL,
  UNIQUE(task_id, stage_id, type)
);
CREATE INDEX IF NOT EXISTS idx_task_deliverables_task ON task_deliverables(task_id, stage_seq);
CREATE TABLE IF NOT EXISTS task_stages (
  id TEXT PRIMARY KEY, task_id TEXT NOT NULL, seq INTEGER NOT NULL, stage_key TEXT NOT NULL,
  title TEXT NOT NULL, detail TEXT, role TEXT NOT NULL, mode TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL DEFAULT 'pending', attempt_count INTEGER NOT NULL DEFAULT 0,
  max_attempts INTEGER NOT NULL DEFAULT 0, feedback TEXT DEFAULT '', feedback_kind TEXT DEFAULT '',
  verdict TEXT, summary TEXT, started_at INTEGER, ended_at INTEGER,
  UNIQUE(task_id, seq)
);
CREATE INDEX IF NOT EXISTS idx_task_stages_task ON task_stages(task_id, seq);
CREATE TABLE IF NOT EXISTS stage_attempts (
  id TEXT PRIMARY KEY, task_id TEXT NOT NULL, stage_id TEXT NOT NULL, attempt_no INTEGER NOT NULL,
  role TEXT, run_id TEXT, status TEXT NOT NULL DEFAULT 'running', verdict TEXT,
  gate_kind TEXT, gate TEXT, summary TEXT, started_at INTEGER NOT NULL, ended_at INTEGER,
  UNIQUE(stage_id, attempt_no)
);
CREATE INDEX IF NOT EXISTS idx_stage_attempts_task ON stage_attempts(task_id, started_at);
CREATE TABLE IF NOT EXISTS decision_requests (
  id TEXT PRIMARY KEY, task_id TEXT NOT NULL, stage_id TEXT, kind TEXT NOT NULL,
  question TEXT NOT NULL, options TEXT, resume_to TEXT, status TEXT NOT NULL DEFAULT 'open',
  answer TEXT, created_at INTEGER NOT NULL, answered_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_decision_requests_task ON decision_requests(task_id, created_at);
CREATE TABLE IF NOT EXISTS verify_runs (
  id TEXT PRIMARY KEY, task_id TEXT NOT NULL, env_id TEXT, status TEXT NOT NULL DEFAULT 'running',
  command TEXT, log_path TEXT, exit_code INTEGER, error TEXT,
  started_at INTEGER NOT NULL, ended_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_verify_runs_task ON verify_runs(task_id, started_at);
CREATE TABLE IF NOT EXISTS schedules (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  preset TEXT NOT NULL DEFAULT 'custom',
  mode TEXT NOT NULL DEFAULT 'task',
  rule_kind TEXT NOT NULL DEFAULT 'daily',
  time_of_day TEXT NOT NULL DEFAULT '09:00',
  weekday INTEGER,
  cron_expr TEXT NOT NULL DEFAULT '',
  timezone TEXT NOT NULL DEFAULT 'Asia/Shanghai',
  group_id TEXT NOT NULL DEFAULT 'default',
  project_id TEXT NOT NULL DEFAULT '',
  workflow TEXT NOT NULL DEFAULT 'answer',
  prompt TEXT NOT NULL DEFAULT '',
  output_template TEXT NOT NULL DEFAULT '',
  title_template TEXT NOT NULL DEFAULT '',
  options TEXT NOT NULL DEFAULT '{}',
  enabled INTEGER NOT NULL DEFAULT 1,
  next_run_at INTEGER,
  last_run_at INTEGER,
  last_status TEXT NOT NULL DEFAULT '',
  last_error TEXT NOT NULL DEFAULT '',
  run_count INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_schedules_enabled ON schedules(enabled, next_run_at);
CREATE TABLE IF NOT EXISTS schedule_runs (
  id TEXT PRIMARY KEY,
  schedule_id TEXT NOT NULL,
  scheduled_for INTEGER NOT NULL,
  trigger TEXT NOT NULL DEFAULT 'auto',
  status TEXT NOT NULL DEFAULT 'running',
  task_id TEXT,
  error TEXT,
  result TEXT,
  started_at INTEGER NOT NULL,
  finished_at INTEGER,
  UNIQUE(schedule_id, scheduled_for)
);
CREATE INDEX IF NOT EXISTS idx_schedule_runs_schedule ON schedule_runs(schedule_id, started_at DESC);
CREATE INDEX IF NOT EXISTS idx_schedule_runs_task ON schedule_runs(task_id);
CREATE INDEX IF NOT EXISTS idx_schedule_runs_status ON schedule_runs(status, started_at);
"#).ok();
    add_col(conn, "skills", "files", "files TEXT NOT NULL DEFAULT '[]'");
    add_col(conn, "browser_credentials", "user_id", "user_id TEXT NOT NULL DEFAULT ''");
    add_col(conn, "tasks", "group_id", "group_id TEXT");
    add_col(conn, "tasks", "repo_ids", "repo_ids TEXT");
    add_col(conn, "tasks", "repo_dir_map", "repo_dir_map TEXT");
    add_col(conn, "artifacts", "preview_url", "preview_url TEXT");
    add_col(conn, "runs", "input_tokens", "input_tokens INTEGER DEFAULT 0");
    add_col(conn, "runs", "output_tokens", "output_tokens INTEGER DEFAULT 0");
    add_col(conn, "runs", "cached_tokens", "cached_tokens INTEGER DEFAULT 0");
    add_col(conn, "runs", "thought_tokens", "thought_tokens INTEGER DEFAULT 0");
    add_col(conn, "runs", "total_tokens", "total_tokens INTEGER DEFAULT 0");
    add_col(conn, "runs", "cost_usd", "cost_usd REAL DEFAULT 0");
    add_col(conn, "runs", "cost_cny", "cost_cny REAL DEFAULT 0");
    add_col(conn, "runs", "cost_currency", "cost_currency TEXT DEFAULT 'USD'");
    add_col(conn, "runs", "cost_source", "cost_source TEXT DEFAULT ''");
    add_col(conn, "runs", "cost_tier", "cost_tier TEXT DEFAULT ''");
    add_col(conn, "runs", "executor", "executor TEXT");
    add_col(conn, "runs", "model", "model TEXT");
    // Model pricing v2: per-row currency, optional peak windows (Asia/Shanghai) and peak prices
    // (NULL peak price inherits the base price; thinking has no separate price).
    add_col(conn, "model_prices", "currency", "currency TEXT NOT NULL DEFAULT 'USD'");
    add_col(conn, "model_prices", "peak_enabled", "peak_enabled INTEGER NOT NULL DEFAULT 0");
    add_col(conn, "model_prices", "peak_days", "peak_days TEXT NOT NULL DEFAULT ''");
    add_col(conn, "model_prices", "peak_exclude_dates", "peak_exclude_dates TEXT NOT NULL DEFAULT ''");
    add_col(conn, "model_prices", "peak_periods", "peak_periods TEXT NOT NULL DEFAULT ''");
    add_col(conn, "model_prices", "peak_input_per_m", "peak_input_per_m REAL");
    add_col(conn, "model_prices", "peak_output_per_m", "peak_output_per_m REAL");
    add_col(conn, "model_prices", "peak_cache_per_m", "peak_cache_per_m REAL");
    add_col(conn, "role_configs", "reasoning", "reasoning TEXT");
    add_col(conn, "tasks", "workflow", "workflow TEXT DEFAULT 'standard'");
    add_col(conn, "tasks", "workflow_config", "workflow_config TEXT");
    add_col(conn, "tasks", "project_id", "project_id TEXT");
    add_col(conn, "tasks", "project_source", "project_source TEXT DEFAULT ''");
    add_col(conn, "tasks", "project_snapshot", "project_snapshot TEXT");
    add_col(conn, "tasks", "e2e_mode", "e2e_mode TEXT DEFAULT 'local'");
    add_col(conn, "tasks", "e2e_deploy", "e2e_deploy TEXT");
    add_col(conn, "decision_requests", "payload", "payload TEXT");
    add_col(conn, "verify_envs", "remote", "remote TEXT");
    add_col(conn, "tasks", "plan_round", "plan_round INTEGER DEFAULT 0");
    add_col(conn, "tasks", "plan_summary", "plan_summary TEXT");
    add_col(conn, "sessions", "group_id", "group_id TEXT");
    add_col(conn, "handoffs", "group_id", "group_id TEXT");
    add_col(conn, "groups", "task_prefix", "task_prefix TEXT");
    add_col(conn, "groups", "task_seq", "task_seq INTEGER NOT NULL DEFAULT 0");
    add_col(conn, "groups", "slug", "slug TEXT");
    add_col(conn, "groups", "logo", "logo TEXT");
    add_col(conn, "task_stages", "requires", "requires TEXT DEFAULT '[]'");
    add_col(conn, "task_stages", "when_cond", "when_cond TEXT DEFAULT ''");
    add_col(conn, "verify_envs", "compose", "compose TEXT");
    // Human E2E waiver: a user can explicitly exempt a task from the dev/standard E2E gate
    // (e.g. ops inspection / report-only work). Recorded with the user's wording for audit.
    add_col(conn, "tasks", "e2e_waived", "e2e_waived INTEGER NOT NULL DEFAULT 0");
    add_col(conn, "tasks", "e2e_waiver_reason", "e2e_waiver_reason TEXT");
    add_col(conn, "tasks", "e2e_waived_at", "e2e_waived_at INTEGER");
    // Runtime steering: how a task input was delivered (interrupt_resume etc.) and when.
    add_col(conn, "task_inputs", "mode", "mode TEXT DEFAULT ''");
    add_col(conn, "task_inputs", "delivered_at", "delivered_at INTEGER");
    // Auto workflow selection: semantic (main-Agent classification) vs explicit / keyword fallback.
    add_col(conn, "tasks", "workflow_source", "workflow_source TEXT DEFAULT ''");
    add_col(conn, "tasks", "workflow_reason", "workflow_reason TEXT");
    add_col(conn, "tasks", "workflow_confidence", "workflow_confidence REAL DEFAULT 0");
    // AI task titles: creation-time summarisation + progress/iteration-driven refinement.
    add_col(conn, "tasks", "title_source", "title_source TEXT DEFAULT ''");
    add_col(conn, "tasks", "title_updated_at", "title_updated_at INTEGER");
    add_col(conn, "tasks", "title_note", "title_note TEXT");
    add_col(conn, "tasks", "title_sig", "title_sig TEXT");
    // Archive lifecycle: an archived task is a read-only record (process history +
    // deliverables). `archived_from_status` keeps the last active workflow state for audit.
    add_col(conn, "tasks", "archived_at", "archived_at INTEGER");
    add_col(conn, "tasks", "archived_from_status", "archived_from_status TEXT");
    // Archived workspace reclamation (storage.rs): an archived task is terminal + read-only,
    // so its repo checkouts are reclaimable disk cache. `workspace_compacted_at` is set after
    // the clean-guard passed and <workspace>/repos was removed (freed_bytes records the win).
    // `workspace_compact_skip_reason` non-empty means "looked but did not delete — keep + don't retry".
    add_col(conn, "tasks", "workspace_compacted_at", "workspace_compacted_at INTEGER");
    add_col(conn, "tasks", "workspace_freed_bytes", "workspace_freed_bytes INTEGER NOT NULL DEFAULT 0");
    add_col(conn, "tasks", "workspace_compact_skip_reason", "workspace_compact_skip_reason TEXT");
    // Per-workspace auto-archive retention: done/cancelled tasks older than this many days
    // are swept into the archived terminal state. Configurable in 工作空间设置.
    add_col(conn, "groups", "auto_archive_days", "auto_archive_days INTEGER NOT NULL DEFAULT 7");
    // Scheduled-task artifacts are retained for this many days and then swept (0 = keep
    // forever). Normal task artifacts are only removed through the explicit cleanup dialog.
    add_col(conn, "groups", "schedule_artifact_retention_days", "schedule_artifact_retention_days INTEGER NOT NULL DEFAULT 30");
    // Runtime-host executor CLI availability/version snapshot (JSON array, see cli_probe.rs).
    add_col(conn, "runtimes", "cli_info", "cli_info TEXT");
    // diagnose workflow: stages owned by a branch (`fix` = only runs when the user confirms
    // follow-up repair; empty = always), the human decision, and the final task outcome.
    add_col(conn, "task_stages", "branch", "branch TEXT DEFAULT ''");
    add_col(conn, "tasks", "diagnosis_choice", "diagnosis_choice TEXT DEFAULT ''");
    add_col(conn, "tasks", "diagnosis_status", "diagnosis_status TEXT DEFAULT ''");
    add_col(conn, "tasks", "outcome", "outcome TEXT DEFAULT ''");
    // Feedback is a platform-level inbox: `group_id` is where it was reported (origin),
    // while `task_group_id` is the workspace of the iteration task it was converted into.
    // The reporter is stored separately from the task requester for traceability.
    add_col(conn, "feedback", "task_group_id", "task_group_id TEXT");
    add_col(conn, "feedback", "reporter_id", "reporter_id TEXT");
    add_col(conn, "feedback", "reporter_name", "reporter_name TEXT");
    // Scheduled tasks: a task created by a schedule keeps the schedule/run ids for origin
    // display and audit. A run snapshot also lives in `schedule_runs`.
    add_col(conn, "tasks", "schedule_id", "schedule_id TEXT");
    add_col(conn, "tasks", "schedule_run_id", "schedule_run_id TEXT");
    // Chinese workday calendar: `workdays` holds State Council make-up workdays (调休补班),
    // needed by the "last workday of week" / "every workday" schedule rules.
    add_col(conn, "holiday_calendar", "workdays", "workdays TEXT NOT NULL DEFAULT ''");
    let _ = conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_tasks_schedule ON tasks(schedule_id);");
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------
pub fn get_settings(conn: &Connection, cfg: &Config) -> HashMap<String, Value> {
    let mut m = cfg.default_settings();
    for row in q(conn, "SELECT key, value FROM settings", &[]) {
        if let (Some(k), Some(v)) = (row.get("key").and_then(|x| x.as_str()), row.get("value").and_then(|x| x.as_str())) {
            if let Ok(parsed) = serde_json::from_str::<Value>(v) { m.insert(k.to_string(), parsed); }
        }
    }
    m
}

pub fn update_settings(conn: &Connection, cfg: &Config, patch: &Map<String, Value>) -> Result<HashMap<String, Value>, String> {
    let allowed = cfg.default_settings();
    let mut clean: Vec<(String, Value)> = vec![];
    for (k, v) in patch {
        if allowed.contains_key(k) { clean.push((k.clone(), v.clone())); }
    }
    let cur = get_settings(conn, cfg);
    if patch.contains_key("softHandoffPct") || patch.contains_key("hardHandoffPct") {
        let soft = patch.get("softHandoffPct").and_then(|v| v.as_f64()).or_else(|| cur.get("softHandoffPct").and_then(|v| v.as_f64())).unwrap_or(70.0);
        let hard = patch.get("hardHandoffPct").and_then(|v| v.as_f64()).or_else(|| cur.get("hardHandoffPct").and_then(|v| v.as_f64())).unwrap_or(85.0);
        if !(soft > 0.0 && hard <= 100.0 && soft < hard) {
            return Err("软阈值必须大于 0 且小于硬阈值（硬阈值 ≤ 100）".into());
        }
        for (k, v) in clean.iter_mut() {
            if k == "softHandoffPct" { *v = json!(soft); }
            if k == "hardHandoffPct" { *v = json!(hard); }
        }
    }
    for (k, v) in clean {
        let _ = conn.execute("INSERT INTO settings(key, value) VALUES(?, ?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", rusqlite::params![k, v.to_string()]);
    }
    Ok(get_settings(conn, cfg))
}

// ---------------------------------------------------------------------------
// Small row helpers
// ---------------------------------------------------------------------------
pub fn get_task_by_code(conn: &Connection, code: &str) -> Option<Value> {
    q1(conn, "SELECT * FROM tasks WHERE code = ?", &[&code.to_uppercase()])
}
pub fn get_task(conn: &Connection, id_or_code: &str) -> Option<Value> {
    q1(conn, "SELECT * FROM tasks WHERE id = ? OR code = ?", &[&id_or_code, &id_or_code.to_uppercase()])
}
pub fn task_id(task: &Value) -> String { task.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string() }
pub fn task_code(task: &Value) -> String { task.get("code").and_then(|v| v.as_str()).unwrap_or("").to_string() }

pub fn add_event(conn: &Connection, task_id: &str, kind: &str, text: &str, meta: Option<Value>) {
    let _ = conn.execute("INSERT INTO events(task_id, type, text, meta, created_at) VALUES(?,?,?,?,?)",
        rusqlite::params![task_id, kind, text, meta.map(|m| m.to_string()), now_ms()]);
}
pub fn touch_task(conn: &Connection, task_id: &str) {
    let _ = conn.execute("UPDATE tasks SET updated_at=? WHERE id=?", rusqlite::params![now_ms(), task_id]);
}
pub fn list_artifacts(conn: &Connection, task_id: &str) -> Vec<Value> {
    q(conn, "SELECT * FROM artifacts WHERE task_id=? ORDER BY category, name", &[&task_id])
}

pub fn parse_json_field(v: Option<&Value>) -> Option<Value> {
    match v { Some(Value::String(s)) => serde_json::from_str(s).ok(), Some(other) => Some(other.clone()), None => None }
}

// ---------------------------------------------------------------------------
// Task detail
// ---------------------------------------------------------------------------
pub fn get_task_detail(conn: &Connection, id_or_code: &str) -> Option<Value> {
    let task = get_task(conn, id_or_code)?;
    let tid = task_id(&task);
    let runs: Vec<Value> = q(conn, "SELECT * FROM runs WHERE task_id=? ORDER BY started_at", &[&tid]).into_iter().map(|mut r| {
        if let Some(s) = r.get("meta").and_then(|v| v.as_str()).and_then(|s| serde_json::from_str::<Value>(s).ok()) { r["meta"] = s; } else { r["meta"] = Value::Null; }
        r
    }).collect();
    let sessions = q(conn, "SELECT * FROM sessions WHERE task_id=? ORDER BY created_at", &[&tid]);
    let inputs = q(conn, "SELECT * FROM task_inputs WHERE task_id=? ORDER BY created_at DESC", &[&tid]);
    let handoffs = q(conn, "SELECT * FROM handoffs WHERE task_id=? ORDER BY created_at DESC", &[&tid]);
    let events: Vec<Value> = q(conn, "SELECT * FROM events WHERE task_id=? ORDER BY id DESC LIMIT 80", &[&tid]).into_iter().map(|mut e| { e["meta"] = parse_json_field(e.get("meta")).unwrap_or(Value::Null); e }).collect();
    let artifacts = list_artifacts(conn, &tid);
    Some(json!({"task": task, "runs": runs, "sessions": sessions, "inputs": inputs, "handoffs": handoffs, "events": events, "artifacts": artifacts}))
}

pub fn active_main_session(conn: &Connection, gid: Option<&str>) -> Option<Value> {
    match gid {
        Some(g) => q1(conn, "SELECT * FROM sessions WHERE kind='main' AND status='active' AND group_id=? ORDER BY created_at DESC LIMIT 1", &[&g]),
        None => q1(conn, "SELECT * FROM sessions WHERE kind='main' AND status='active' ORDER BY created_at DESC LIMIT 1", &[]),
    }
}
pub fn session_by_id(conn: &Connection, id: &str) -> Option<Value> {
    q1(conn, "SELECT * FROM sessions WHERE id=?", &[&id])
}
pub fn active_agent_session(conn: &Connection, task_id: &str, role: &str) -> Option<Value> {
    q1(conn, "SELECT * FROM sessions WHERE task_id=? AND role=? AND kind='agent' AND status='active' ORDER BY created_at DESC LIMIT 1", &[&task_id, &role])
}

/// One Main Session per workspace.
pub fn ensure_main_session(conn: &Connection, cfg: &Config, gid: &str) -> Value {
    if let Some(existing) = active_main_session(conn, Some(gid)) { return existing; }
    let ts = now_ms();
    let count = q(conn, "SELECT id FROM sessions WHERE kind='main' AND group_id=?", &[&gid]).len() as i64;
    let id = format!("main-{}-s{}", gid, count + 1);
    let lineage = format!("main-{}", gid);
    let _ = conn.execute(
        "INSERT INTO sessions(id, kind, lineage_id, status, executor, context_used, context_window, context_pct, context_source, created_at, last_active_at, summary, group_id) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
        rusqlite::params![id, "main", lineage, "active", "orchestrator", 0, 128000, 0.0, "estimated", ts, ts, "工作空间的主 Agent Session：语义分类与标题提炼；上下文快满时自动轮替。", gid],
    );
    let _ = cfg;
    q1(conn, "SELECT * FROM sessions WHERE id=?", &[&id]).unwrap_or(Value::Null)
}

/// Assign a distinct task-number prefix to every group (once) and seed its per-group counter.
/// Legacy codes are never rewritten: the counter starts from the highest numeric suffix this
/// group already used for its prefix, and next_task_code skips any code already taken elsewhere.
pub fn ensure_group_task_prefixes(conn: &Connection) {
    let groups = q(conn, "SELECT id,name,task_prefix,task_seq FROM groups ORDER BY created_at, id", &[]);
    let mut used: HashSet<String> = groups.iter().filter_map(|g| g.get("task_prefix").and_then(|v| v.as_str()).filter(|x| !x.is_empty()).map(|x| x.to_string())).collect();
    for g in &groups {
        let gid = g.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let existing = g.get("task_prefix").and_then(|v| v.as_str()).unwrap_or("");
        if !existing.is_empty() { continue; }
        let name = g.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let _ = name;
        let mut cand = if gid == "default" { "PUCK".to_string() }
            else {
                let mut n = 1usize;
                loop { let c = format!("G{}", n); if !used.contains(&c) { break c; } n += 1; }
            };
        if used.contains(&cand) { let mut n = 1usize; loop { let c = format!("G{}", n); if !used.contains(&c) { cand = c; break; } n += 1; } }
        used.insert(cand.clone());
        // seed counter from this group's existing codes with the assigned prefix (usually 0)
        let mut max_seq: i64 = 0;
        for t in q(conn, "SELECT code FROM tasks WHERE group_id=?", &[&gid]) {
            let code = t.get("code").and_then(|v| v.as_str()).unwrap_or("");
            if let Some(rest) = code.strip_prefix(&(cand.clone() + "-")) {
                if let Ok(n) = rest.parse::<i64>() { if n > max_seq { max_seq = n; } }
            }
        }
        let _ = conn.execute("UPDATE groups SET task_prefix=?, task_seq=? WHERE id=?", rusqlite::params![cand, max_seq, gid]);
    }
    // Every group also gets a URL/编号 friendly slug. `task_prefix` stays the uppercase
    // compatibility field (used by older APIs/UI); `slug` is the editable source of truth.
    let _ = conn.execute("UPDATE groups SET slug=LOWER(task_prefix) WHERE slug IS NULL OR TRIM(slug)=''", []);
}

/// Per-group task code: `<GROUP-PREFIX>-<per-group sequence>`.
pub fn next_task_code(conn: &Connection, cfg: &Config, gid: &str) -> String {
    let _ = cfg;
    let g = q1(conn, "SELECT slug, task_prefix, task_seq FROM groups WHERE id=?", &[&gid]);
    let prefix = g.as_ref().and_then(|v| v.get("slug")).and_then(|v| v.as_str()).filter(|x| !x.is_empty()).map(|x| x.to_ascii_uppercase())
        .or_else(|| g.as_ref().and_then(|v| v.get("task_prefix")).and_then(|v| v.as_str()).filter(|x| !x.is_empty()).map(|x| x.to_string()))
        .unwrap_or_else(|| "T".to_string());
    let mut seq = g.as_ref().and_then(|v| v.get("task_seq")).and_then(|v| v.as_i64()).unwrap_or(0);
    loop {
        seq += 1;
        let code = format!("{}-{}", prefix, seq);
        let taken = q1(conn, "SELECT id FROM tasks WHERE code=?", &[&code]).is_some();
        if !taken {
            let _ = conn.execute("UPDATE groups SET task_seq=? WHERE id=?", rusqlite::params![seq, gid]);
            return code;
        }
    }
}

pub fn last_builder_output(conn: &Connection, task_id: &str) -> String {
    q1(conn, "SELECT output FROM runs WHERE task_id=? AND role='builder' AND status='succeeded' ORDER BY started_at DESC LIMIT 1", &[&task_id])
        .and_then(|r| r.get("output").and_then(|v| v.as_str()).map(|s| s.to_string())).unwrap_or_default()
}

pub fn get_value_str<'a>(row: &'a Value, key: &str) -> &'a str { row.get(key).and_then(|v| v.as_str()).unwrap_or("") }
pub fn get_value_i64(row: &Value, key: &str) -> i64 { row.get(key).and_then(|v| v.as_i64()).unwrap_or(0) }
pub fn get_value_f64(row: &Value, key: &str) -> f64 { row.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0) }

#[cfg(test)]
mod group_numbering_tests {
    use super::*;

    #[test]
    fn group_task_numbering_is_independent() {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn);
        let ts = now_ms();
        conn.execute("INSERT INTO groups(id,name,description,color,created_at,updated_at) VALUES(?,?,?,?,?,?)",
            rusqlite::params!["default", "默认空间", "", "#c2542c", ts, ts]).unwrap();
        conn.execute("INSERT INTO groups(id,name,description,color,created_at,updated_at) VALUES(?,?,?,?,?,?)",
            rusqlite::params!["grp_rd", "团队空间", "", "#c2542c", ts, ts]).unwrap();
        ensure_group_task_prefixes(&conn);
        let cfg = Config::load();
        let p1 = q1(&conn, "SELECT task_prefix FROM groups WHERE id=?", &[&"default"]).unwrap().get("task_prefix").and_then(|v| v.as_str()).unwrap().to_string();
        let p2 = q1(&conn, "SELECT task_prefix FROM groups WHERE id=?", &[&"grp_rd"]).unwrap().get("task_prefix").and_then(|v| v.as_str()).unwrap().to_string();
        assert!(!p1.is_empty() && !p2.is_empty() && p1 != p2);
        assert_eq!(next_task_code(&conn, &cfg, "default"), format!("{}-1", p1));
        assert_eq!(next_task_code(&conn, &cfg, "grp_rd"), format!("{}-1", p2));
        assert_eq!(next_task_code(&conn, &cfg, "default"), format!("{}-2", p1));
        assert_eq!(next_task_code(&conn, &cfg, "grp_rd"), format!("{}-2", p2));
    }

    #[test]
    fn group_slug_is_editable_validated_and_drives_new_task_codes() {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn);
        let ts = now_ms();
        conn.execute("INSERT INTO groups(id,name,description,color,created_at,updated_at) VALUES(?,?,?,?,?,?)",
            rusqlite::params!["default", "默认空间", "", "#c2542c", ts, ts]).unwrap();
        conn.execute("INSERT INTO groups(id,name,description,color,created_at,updated_at) VALUES(?,?,?,?,?,?)",
            rusqlite::params!["grp_rd", "团队空间", "", "#c2542c", ts, ts]).unwrap();
        ensure_group_task_prefixes(&conn);
        assert_eq!(q1(&conn, "SELECT slug FROM groups WHERE id=?", &[&"default"]).unwrap()["slug"], "puck");
        assert_eq!(q1(&conn, "SELECT slug FROM groups WHERE id=?", &[&"grp_rd"]).unwrap()["slug"], "g1");

        let cfg = Config::load();
        let mut patch = Map::new();
        patch.insert("slug".into(), json!("Growth-Lab"));
        let g = crate::resources::update_group(&conn, "grp_rd", &patch).unwrap();
        assert_eq!(g["slug"], "growth-lab");
        assert_eq!(g["task_prefix"], "GROWTH-LAB");
        assert_eq!(next_task_code(&conn, &cfg, "grp_rd"), "GROWTH-LAB-1");
        assert_eq!(next_task_code(&conn, &cfg, "grp_rd"), "GROWTH-LAB-2");
        assert_eq!(next_task_code(&conn, &cfg, "default"), "PUCK-1");

        let mut conflict = Map::new();
        conflict.insert("slug".into(), json!("puck"));
        assert!(crate::resources::update_group(&conn, "grp_rd", &conflict).is_err());
        for bad in ["", "9abc", "ab c", "abc-", "a--b", "t", "中文"] {
            assert!(crate::resources::normalize_group_slug(bad).is_err(), "should reject {bad:?}");
        }
        assert_eq!(crate::resources::normalize_group_slug("  GROWTH ").unwrap(), "growth");
    }
}

#[cfg(test)]
mod pricing_v2_tests {
    use super::*;

    fn mem() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        init_schema(&c);
        c
    }
    /// Epoch ms for a local Asia/Shanghai wall-clock time on an arbitrary day.
    fn sh_ms(h: i64, m: i64) -> i64 {
        let day = 20_000i64;
        (day * 86_400 + h * 3600 + m * 60 - 8 * 3600) * 1000
    }
    /// Epoch ms for a Beijing wall-clock time on a civil date.
    fn bj_ms(y: i64, mo: i64, d: i64, h: i64, m: i64) -> i64 {
        (days_from_civil(y, mo, d) * 86_400 + h * 3600 + m * 60 - 8 * 3600) * 1000
    }
    fn price(ex: &str, model: &str, currency: &str, i: f64, o: f64, c: f64, peak: &str, pi: Option<f64>, po: Option<f64>, pc: Option<f64>, source: &str) -> PriceInput {
        PriceInput { executor: ex.into(), model: model.into(), currency: currency.into(), input_per_m: i, output_per_m: o, cache_per_m: c, peak_enabled: !peak.is_empty(), peak_days: String::new(), peak_periods: peak.into(), peak_input_per_m: pi, peak_output_per_m: po, peak_cache_per_m: pc, source: source.into() }
    }
    fn insert_run(c: &Connection, id: &str, ex: &str, model: &str, i: i64, o: i64, ca: i64, th: i64, cost_usd: f64, at: i64) {
        let total = i + o + ca + th;
        c.execute("INSERT INTO runs(id, task_id, role, status, started_at, input_tokens, output_tokens, cached_tokens, thought_tokens, total_tokens, cost_usd, executor, model) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params![id, "t1", "builder", "succeeded", at, i, o, ca, th, total, cost_usd, ex, model]).unwrap();
    }

    #[test]
    fn peak_period_parsing_normalizes_and_rejects_bad_input() {
        assert_eq!(normalize_peak_periods("").unwrap(), "");
        assert_eq!(normalize_peak_periods("  ").unwrap(), "");
        assert_eq!(normalize_peak_periods("09:00-12:00, 14:00-18:00").unwrap(), "09:00-12:00,14:00-18:00");
        assert_eq!(normalize_peak_periods("9：00～18：00").unwrap(), "09:00-18:00");
        assert_eq!(normalize_peak_periods("22:00-02:00；00:00-24:00").unwrap(), "22:00-02:00,00:00-24:00");
        assert_eq!(normalize_peak_periods("09:00-12:00\n14:00-18:00").unwrap(), "09:00-12:00,14:00-18:00");
        for bad in ["09:00-09:00", "25:00-26:00", "09:60-18:00", "abc", "09:00", "24:00-02:00", "09:00-25:00"] {
            assert!(normalize_peak_periods(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn shanghai_minute_and_peak_windows_handle_midnight() {
        assert_eq!(shanghai_minute_of_day(sh_ms(9, 0)), 540);
        assert_eq!(shanghai_minute_of_day(sh_ms(23, 59)), 1439);
        assert_eq!(shanghai_minute_of_day(sh_ms(0, 0)), 0);
        let day = parse_peak_periods("09:00-18:00");
        assert!(in_peak_window(&day, 540));
        assert!(in_peak_window(&day, 1079));
        assert!(!in_peak_window(&day, 1080));
        assert!(!in_peak_window(&day, 539));
        let overnight = parse_peak_periods("22:00-02:00");
        assert!(in_peak_window(&overnight, 22 * 60));
        assert!(in_peak_window(&overnight, 23 * 60 + 59));
        assert!(in_peak_window(&overnight, 0));
        assert!(in_peak_window(&overnight, 119));
        assert!(!in_peak_window(&overnight, 120));
        assert!(!in_peak_window(&overnight, 12 * 60));
        let allday = parse_peak_periods("00:00-24:00");
        assert!(in_peak_window(&allday, 0));
        assert!(in_peak_window(&allday, 1439));
    }

    #[test]
    fn currency_aliases_and_validation() {
        assert_eq!(normalize_currency("usd").unwrap(), "USD");
        assert_eq!(normalize_currency("CNY").unwrap(), "CNY");
        assert_eq!(normalize_currency("rmb").unwrap(), "CNY");
        assert_eq!(normalize_currency("¥").unwrap(), "CNY");
        assert_eq!(normalize_currency("").unwrap(), "USD");
        assert!(normalize_currency("EUR").is_err());
    }

    #[test]
    fn quote_bills_three_buckets_and_puts_thinking_on_output() {
        let c = mem();
        upsert_price(&c, &price("opencode-acp", "m1", "USD", 1.0, 2.0, 0.1, "", None, None, None, "manual"));
        // in 1M, cached 2M, output 0.5M + thought 0.5M => 1 + 0.2 + (0.5+0.5)*2 = 3.2
        let q = price_for_run(&c, "opencode-acp", "m1", 1_000_000, 500_000, 2_000_000, 500_000, sh_ms(12, 0)).unwrap();
        assert!((q.amount - 3.2).abs() < 1e-9, "amount={}", q.amount);
        assert_eq!(q.currency, "USD");
        assert_eq!(q.tier, "flat");
        assert_eq!(q.source, "manual:m1");
        // Thinking alone is billed at the output rate (no separate thinking price).
        let q2 = price_for_run(&c, "opencode-acp", "m1", 0, 0, 0, 1_000_000, sh_ms(12, 0)).unwrap();
        assert!((q2.amount - 2.0).abs() < 1e-9, "amount={}", q2.amount);
    }

    #[test]
    fn quote_uses_peak_window_and_cny_currency() {
        let c = mem();
        upsert_price(&c, &price("dsh-acp", "dsh-model", "CNY", 1.0, 2.0, 0.1, "09:00-12:00,14:00-18:00", Some(2.0), Some(4.0), Some(0.2), "manual"));
        let peak = price_for_run(&c, "dsh-acp", "dsh-model", 1_000_000, 500_000, 0, 500_000, sh_ms(10, 30)).unwrap();
        // in 1M*2 + (out .5M + thought .5M)*4 = 6 CNY
        assert!((peak.amount - 6.0).abs() < 1e-9, "amount={}", peak.amount);
        assert_eq!(peak.currency, "CNY");
        assert_eq!(peak.tier, "peak");
        let off = price_for_run(&c, "dsh-acp", "dsh-model", 1_000_000, 500_000, 0, 500_000, sh_ms(13, 0)).unwrap();
        // in 1*1 + 1M*2 = 3 CNY
        assert!((off.amount - 3.0).abs() < 1e-9, "amount={}", off.amount);
        assert_eq!(off.tier, "offpeak");
        // boundary: 18:00 is outside, 14:00 is inside
        assert_eq!(price_for_run(&c, "dsh-acp", "dsh-model", 0, 0, 0, 0, sh_ms(18, 0)).unwrap().tier, "offpeak");
        assert_eq!(price_for_run(&c, "dsh-acp", "dsh-model", 0, 0, 0, 0, sh_ms(14, 0)).unwrap().tier, "peak");
    }

    #[test]
    fn peak_price_null_inherits_base_and_overnight_window_works() {
        let c = mem();
        upsert_price(&c, &price("opencode-acp", "m2", "USD", 1.0, 2.0, 0.1, "22:00-02:00", None, None, None, "manual"));
        let in_peak = price_for_run(&c, "opencode-acp", "m2", 1_000_000, 1_000_000, 0, 0, sh_ms(23, 30)).unwrap();
        assert!((in_peak.amount - 3.0).abs() < 1e-9, "amount={}", in_peak.amount);
        assert_eq!(in_peak.tier, "peak");
        let after_midnight = price_for_run(&c, "opencode-acp", "m2", 1_000_000, 1_000_000, 0, 0, sh_ms(1, 0)).unwrap();
        assert_eq!(after_midnight.tier, "peak");
        assert!((after_midnight.amount - 3.0).abs() < 1e-9);
        let outside = price_for_run(&c, "opencode-acp", "m2", 1_000_000, 1_000_000, 0, 0, sh_ms(2, 0)).unwrap();
        assert_eq!(outside.tier, "offpeak");
        assert!((outside.amount - 3.0).abs() < 1e-9);
        // A zero peak price is a real free price (not "inherit"): only NULL inherits.
        upsert_price(&c, &price("opencode-acp", "m3", "USD", 1.0, 2.0, 0.1, "09:00-18:00", Some(0.0), Some(0.0), Some(0.0), "manual"));
        let free_peak = price_for_run(&c, "opencode-acp", "m3", 1_000_000, 1_000_000, 0, 0, sh_ms(10, 0)).unwrap();
        assert_eq!(free_peak.tier, "peak");
        assert_eq!(free_peak.amount, 0.0);
    }

    #[test]
    fn exact_model_row_wins_over_executor_wildcard() {
        let c = mem();
        seed_default_prices(&c);
        upsert_price(&c, &price("opencode-acp", "m1", "USD", 1.0, 2.0, 0.1, "", None, None, None, "manual"));
        assert!((price_for_run(&c, "opencode-acp", "m1", 1_000_000, 0, 0, 0, sh_ms(12, 0)).unwrap().amount - 1.0).abs() < 1e-9);
        assert!((price_for_run(&c, "opencode-acp", " m1 ", 1_000_000, 0, 0, 0, sh_ms(12, 0)).unwrap().amount - 1.0).abs() < 1e-9);
        // unknown model / empty model -> executor '*' default (0.30 USD input)
        assert!((price_for_run(&c, "opencode-acp", "unknown-model", 1_000_000, 0, 0, 0, sh_ms(12, 0)).unwrap().amount - 0.30).abs() < 1e-9);
        assert!((price_for_run(&c, "opencode-acp", "", 1_000_000, 0, 0, 0, sh_ms(12, 0)).unwrap().amount - 0.30).abs() < 1e-9);
        assert!((price_for_run(&c, "", "", 1_000_000, 0, 0, 0, sh_ms(12, 0)).unwrap().amount - 0.30).abs() < 1e-9);
        assert!(price_for_run(&c, "no-such-executor", "x", 1_000_000, 0, 0, 0, sh_ms(12, 0)).is_none());
    }

    #[test]
    fn observed_rows_are_virtual_inherited_and_wildcard_sorts_last() {
        let c = mem();
        seed_default_prices(&c);
        insert_run(&c, "r1", "opencode-acp", "deepseek/deepseek-flash", 1000, 100, 0, 0, 0.0, sh_ms(12, 0));
        insert_run(&c, "r2", "dsh-acp", "deepseek-v4-flash", 2000, 100, 0, 0, 0.0, sh_ms(12, 0));
        insert_run(&c, "r3", "opencode-acp", "opencode-acp", 100, 10, 0, 0, 0.0, sh_ms(12, 0));
        insert_run(&c, "r4", "dsh-acp", "", 100, 10, 0, 0, 0.0, sh_ms(12, 0));
        let obs = observed_models(&c);
        let keys: Vec<String> = obs.iter().map(|o| format!("{}|{}", s(o, "executor"), s(o, "model"))).collect();
        assert!(keys.contains(&"opencode-acp|deepseek/deepseek-flash".to_string()));
        assert!(keys.contains(&"dsh-acp|deepseek-v4-flash".to_string()));
        assert!(!keys.iter().any(|k| k == "opencode-acp|opencode-acp"));
        assert_eq!(obs.len(), 2);

        let items = pricing_items(&c);
        let find = |ex: &str, m: &str| items.iter().find(|i| s(i, "executor") == ex && s(i, "model") == m).cloned();
        let oc = find("opencode-acp", "deepseek/deepseek-flash").unwrap();
        assert_eq!(oc["inherited"], true);
        assert_eq!(oc["source"], "inherited");
        assert_eq!(oc["currency"], "USD");
        assert!((oc["input_per_m"].as_f64().unwrap() - 0.30).abs() < 1e-9);
        assert_eq!(oc["peak_periods"], "");
        let ds = find("dsh-acp", "deepseek-v4-flash").unwrap();
        assert_eq!(ds["inherited"], true);
        // per executor, the '*' default row is last
        for ex in ["dsh-acp", "opencode-acp", "pi-rpc", "codex-cli"] {
            let rows: Vec<&Value> = items.iter().filter(|i| s(i, "executor") == ex).collect();
            assert_eq!(s(rows.last().unwrap(), "model"), "*", "wildcard last for {ex}");
        }
        // saving a manual row replaces the virtual row
        upsert_price(&c, &price("opencode-acp", "deepseek/deepseek-flash", "CNY", 1.0, 2.0, 0.1, "09:00-18:00", Some(2.0), Some(4.0), Some(0.2), "manual"));
        let items2 = pricing_items(&c);
        let oc2 = items2.iter().find(|i| s(i, "executor") == "opencode-acp" && s(i, "model") == "deepseek/deepseek-flash").unwrap();
        assert_eq!(oc2["inherited"], false);
        assert_eq!(oc2["source"], "manual");
        assert_eq!(oc2["currency"], "CNY");
        assert_eq!(oc2["peak_enabled"], true);
        assert_eq!(oc2["peak_input_per_m"], 2.0);
        assert_eq!(items2.len(), items.len());
    }

    #[test]
    fn recalc_overwrites_native_cost_uses_peak_and_keeps_unmatched_native() {
        let c = mem();
        upsert_price(&c, &price("opencode-acp", "m1", "CNY", 1.0, 2.0, 0.1, "09:00-18:00", Some(2.0), Some(4.0), Some(0.2), "manual"));
        insert_run(&c, "r1", "opencode-acp", "m1", 1_000_000, 500_000, 0, 500_000, 99.0, sh_ms(10, 0));
        insert_run(&c, "r2", "opencode-acp", "m1", 1_000_000, 500_000, 0, 500_000, 77.0, sh_ms(20, 0));
        insert_run(&c, "r3", "opencode-acp", "m1", 0, 0, 0, 1_000_000, 3.0, sh_ms(20, 0));
        insert_run(&c, "r4", "custom-acp", "x", 0, 1_000_000, 0, 0, 5.0, sh_ms(10, 0));
        c.execute("UPDATE runs SET cost_source='native' WHERE id IN ('r1','r2','r3','r4')", []).unwrap();
        let (updated, total_usd, total_cny) = recalculate_costs(&c);
        assert_eq!(updated, 3);
        assert!((total_usd - 5.0).abs() < 1e-9, "usd={total_usd}");
        assert!((total_cny - 11.0).abs() < 1e-9, "cny={total_cny}");
        let r1 = q1(&c, "SELECT * FROM runs WHERE id='r1'", &[]).unwrap();
        assert_eq!(r1["cost_usd"], 0.0);
        assert!((r1["cost_cny"].as_f64().unwrap() - 6.0).abs() < 1e-9);
        assert_eq!(r1["cost_currency"], "CNY");
        assert_eq!(r1["cost_source"], "estimated");
        assert_eq!(r1["cost_tier"], "peak");
        let meta: Value = serde_json::from_str(r1["meta"].as_str().unwrap()).unwrap();
        assert_eq!(meta["pricingTier"], "peak");
        assert_eq!(meta["pricingCurrency"], "CNY");
        assert_eq!(meta["pricingSource"], "manual:m1");
        let r2 = q1(&c, "SELECT * FROM runs WHERE id='r2'", &[]).unwrap();
        assert!((r2["cost_cny"].as_f64().unwrap() - 3.0).abs() < 1e-9);
        assert_eq!(r2["cost_tier"], "offpeak");
        let r3 = q1(&c, "SELECT * FROM runs WHERE id='r3'", &[]).unwrap();
        assert!((r3["cost_cny"].as_f64().unwrap() - 2.0).abs() < 1e-9, "thinking billed as output");
        let r4 = q1(&c, "SELECT * FROM runs WHERE id='r4'", &[]).unwrap();
        assert_eq!(r4["cost_usd"], 5.0);
        assert_eq!(r4["cost_source"], "native");
    }

    #[test]
    fn legacy_model_prices_table_is_migrated_in_place() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE model_prices (id TEXT PRIMARY KEY, executor TEXT NOT NULL, model TEXT NOT NULL, input_per_m REAL DEFAULT 0, output_per_m REAL DEFAULT 0, cache_per_m REAL DEFAULT 0, thought_per_m REAL DEFAULT 0, source TEXT DEFAULT 'manual', updated_at INTEGER);
            INSERT INTO model_prices(id,executor,model,input_per_m,output_per_m,cache_per_m,thought_per_m,source,updated_at) VALUES('dsh-acp|*','dsh-acp','*',0.3,1.2,0.006,1.2,'default',1);").unwrap();
        init_schema(&c);
        init_schema(&c); // idempotent
        let cols: Vec<String> = q(&c, "PRAGMA table_info(model_prices)", &[]).iter().map(|r| s(r, "name")).collect();
        for want in ["currency", "peak_periods", "peak_input_per_m", "peak_output_per_m", "peak_cache_per_m"] {
            assert!(cols.contains(&want.to_string()), "missing migrated column {want}");
        }
        let row = q1(&c, "SELECT * FROM model_prices WHERE id='dsh-acp|*'", &[]).unwrap();
        assert_eq!(row["currency"], "USD");
        assert_eq!(row["peak_periods"], "");
        assert!((row["input_per_m"].as_f64().unwrap() - 0.3).abs() < 1e-9);
        // The legacy thought_per_m (1.2) must be ignored: thinking is billed at the output price.
        let q1v = price_for_run(&c, "dsh-acp", "", 0, 0, 0, 1_000_000, sh_ms(12, 0)).unwrap();
        assert!((q1v.amount - 1.2).abs() < 1e-9);
        assert!(q(&c, "PRAGMA table_info(runs)", &[]).iter().any(|r| s(r, "name") == "cost_cny"));
    }

    #[test]
    fn opencode_catalog_parser_reads_usd_cost_fields() {
        let v: Value = serde_json::from_str(r#"{
            "deepseek": {"models": {"deepseek-flash": {"cost": {"input": 0.15, "output": 0.6, "cache_read": 0.003}}}},
            "acme": {"models": {"m": {"cost": {"input": 1.0, "output": 2.0, "cache_write": 0.5}}}},
            "free": {"models": {"f": {"cost": {"input": 0, "output": 0}}}}
        }"#).unwrap();
        let map = parse_opencode_catalog(&v);
        assert_eq!(map.get("deepseek/deepseek-flash"), Some(&(0.15, 0.6, 0.003)));
        assert_eq!(map.get("acme/m"), Some(&(1.0, 2.0, 0.5)));
        assert!(!map.contains_key("free/f"));
    }
}

#[cfg(test)]
mod pricing_v21_tests {
    use super::*;

    fn mem() -> Connection { let c = Connection::open_in_memory().unwrap(); init_schema(&c); c }
    fn bj_ms(y: i64, mo: i64, d: i64, h: i64, m: i64) -> i64 {
        (days_from_civil(y, mo, d) * 86_400 + h * 3600 + m * 60 - 8 * 3600) * 1000
    }
    fn price(ex: &str, model: &str, currency: &str, i: f64, o: f64, c: f64, peak: &str, pi: Option<f64>, po: Option<f64>, pc: Option<f64>, source: &str) -> PriceInput {
        PriceInput { executor: ex.into(), model: model.into(), currency: currency.into(), input_per_m: i, output_per_m: o, cache_per_m: c, peak_enabled: !peak.is_empty(), peak_days: String::new(), peak_periods: peak.into(), peak_input_per_m: pi, peak_output_per_m: po, peak_cache_per_m: pc, source: source.into() }
    }

    #[test]
    fn shanghai_date_weekday_and_calendar_helpers() {
        assert_eq!(shanghai_date_weekday(bj_ms(2026, 12, 25, 10, 0)), ("2026-12-25".to_string(), 5));
        assert_eq!(shanghai_date_weekday(bj_ms(2026, 10, 1, 10, 0)), ("2026-10-01".to_string(), 4));
        assert_eq!(shanghai_date_weekday(bj_ms(2027, 1, 1, 10, 0)), ("2027-01-01".to_string(), 5));
        assert_eq!(shanghai_date_weekday(bj_ms(2026, 12, 27, 10, 0)).1, 7);
        assert!(valid_date("2026-10-01"));
        assert!(valid_date("2024-02-29"));
        assert!(!valid_date("2026-02-29"));
        assert!(!valid_date("2026-1-1"));
        assert!(!valid_date("2026/10/01"));
    }

    #[test]
    fn normalize_peak_days_accepts_workdays_ranges_and_names() {
        assert_eq!(normalize_peak_days("").unwrap(), "");
        assert_eq!(normalize_peak_days("工作日").unwrap(), "1,2,3,4,5");
        assert_eq!(normalize_peak_days("周末").unwrap(), "6,7");
        assert_eq!(normalize_peak_days("每天").unwrap(), "1,2,3,4,5,6,7");
        assert_eq!(normalize_peak_days("1, 3,5").unwrap(), "1,3,5");
        assert_eq!(normalize_peak_days("mon-fri").unwrap(), "1,2,3,4,5");
        assert_eq!(normalize_peak_days("周五，周一").unwrap(), "1,5");
        for bad in ["0", "8", "abc", "5-2", "0-3", "1-9"] {
            assert!(normalize_peak_days(bad).is_err(), "should reject {bad:?}");
        }
        assert_eq!(parse_peak_days("1,2,3,4,5"), vec![1, 2, 3, 4, 5]);
        assert_eq!(parse_peak_days(""), Vec::<u8>::new());
    }

    #[test]
    fn global_holiday_calendar_controls_offpeak_dates() {
        let c = mem();
        assert!(holiday_dates(&c).is_empty());
        c.execute("INSERT INTO holiday_calendar(year, dates, source, fetched_at) VALUES(2026, '2026-10-01,2026-10-05', 'test', 1)", []).unwrap();
        let h = holiday_dates(&c);
        assert_eq!(h.len(), 2);
        assert!(h.contains("2026-10-01") && h.contains("2026-10-05"));
    }

    #[test]
    fn peak_days_and_holidays_control_peak_tier() {
        let c = mem();
        upsert_price(&c, &price("opencode-acp", "m1", "USD", 1.0, 2.0, 0.1, "09:00-12:00,14:00-18:00", Some(2.0), Some(4.0), Some(0.2), "manual"));
        c.execute("UPDATE model_prices SET peak_days='1,2,3,4,5' WHERE id='opencode-acp|m1'", []).unwrap();
        c.execute("INSERT INTO holiday_calendar(year, dates, source, fetched_at) VALUES(2026, '2026-10-01,2026-10-05', 'test', 1)", []).unwrap();
        let quote = |y: i64, mo: i64, d: i64, h: i64| price_for_run(&c, "opencode-acp", "m1", 1_000_000, 1_000_000, 0, 0, bj_ms(y, mo, d, h, 0)).unwrap();
        // Wed 2026-09-30 10:00 -> peak at 2x rates: 1M*2 + 1M*4 = 6 USD
        let p = quote(2026, 9, 30, 10);
        assert_eq!(p.tier, "peak");
        assert!((p.amount - 6.0).abs() < 1e-9, "amount={}", p.amount);
        // Wed 2026-09-30 13:00 (lunch gap) -> offpeak: 1+2 = 3 USD
        let off = quote(2026, 9, 30, 13);
        assert_eq!(off.tier, "offpeak");
        assert!((off.amount - 3.0).abs() < 1e-9);
        // Thu 2026-10-01 10:00 is a statutory holiday -> offpeak
        assert_eq!(quote(2026, 10, 1, 10).tier, "offpeak");
        // Mon 2026-10-05 10:00 holiday -> offpeak
        assert_eq!(quote(2026, 10, 5, 10).tier, "offpeak");
        // Sat 2026-10-03 10:00 weekend -> offpeak even though inside period
        assert_eq!(quote(2026, 10, 3, 10).tier, "offpeak");
        // Thu 2026-10-08 10:00 normal weekday -> peak
        assert_eq!(quote(2026, 10, 8, 10).tier, "peak");
        // Fri 2026-12-25 15:00 -> peak (official afternoon window)
        assert_eq!(quote(2026, 12, 25, 15).tier, "peak");
        // Sat 2026-12-26 15:00 -> offpeak
        assert_eq!(quote(2026, 12, 26, 15).tier, "offpeak");
        // Every day when peak_days is empty: Saturday 10:00 -> peak
        c.execute("UPDATE model_prices SET peak_days='' WHERE id='opencode-acp|m1'", []).unwrap();
        assert_eq!(quote(2026, 10, 3, 10).tier, "peak");
        // peak_enabled=false ignores periods/days entirely -> flat base price
        c.execute("UPDATE model_prices SET peak_enabled=0 WHERE id='opencode-acp|m1'", []).unwrap();
        let flat = quote(2026, 9, 30, 10);
        assert_eq!(flat.tier, "flat");
        assert!((flat.amount - 3.0).abs() < 1e-9);
    }

    #[test]
    fn deepseek_calibration_applies_official_flash_and_pro_prices() {
        let c = mem();
        seed_default_prices(&c);
        // Catalog-style auto rows (flat, USD): opencode flash uses off-peak already; pi rows use peak.
        upsert_price(&c, &price("opencode-acp", "deepseek/deepseek-flash", "USD", 0.15, 0.60, 0.003, "", None, None, None, "auto"));
        upsert_price(&c, &price("pi-rpc", "deepseek/deepseek-flash", "USD", 0.30, 1.20, 0.006, "", None, None, None, "auto"));
        upsert_price(&c, &price("pi-rpc", "deepseek/deepseek-v4-pro", "USD", 1.32, 3.96, 0.044, "", None, None, None, "auto"));
        upsert_price(&c, &price("pi-rpc", "glm-5.3", "USD", 1.40, 4.40, 0.26, "", None, None, None, "auto"));
        upsert_price(&c, &price("pi-rpc", "deepseek/flash-manual", "USD", 9.0, 9.0, 9.0, "", None, None, None, "manual"));
        calibrate_deepseek_prices(&c);
        let row = |ex: &str, m: &str| q1(&c, "SELECT * FROM model_prices WHERE id=?", &[&format!("{}|{}", ex, m)]).unwrap();
        let f = row("opencode-acp", "deepseek/deepseek-flash");
        assert_eq!(f["peak_enabled"], 1);
        assert_eq!(f["currency"], "CNY");
        assert_eq!(f["peak_days"], "1,2,3,4,5");
        assert_eq!(f["peak_periods"], "09:00-12:00,14:00-18:00");
        assert_eq!(f["peak_exclude_dates"], "");
        assert!((f["input_per_m"].as_f64().unwrap() - 1.0).abs() < 1e-9);
        assert!((f["cache_per_m"].as_f64().unwrap() - 0.02).abs() < 1e-9);
        assert!((f["output_per_m"].as_f64().unwrap() - 4.0).abs() < 1e-9);
        assert!((f["peak_input_per_m"].as_f64().unwrap() - 2.0).abs() < 1e-9);
        assert!((f["peak_cache_per_m"].as_f64().unwrap() - 0.04).abs() < 1e-9);
        assert!((f["peak_output_per_m"].as_f64().unwrap() - 8.0).abs() < 1e-9);
        assert_eq!(f["source"], "auto");

        let pi_flash = row("pi-rpc", "deepseek/deepseek-flash");
        assert_eq!(pi_flash["peak_enabled"], 1);
        assert_eq!(pi_flash["currency"], "CNY");
        assert!((pi_flash["input_per_m"].as_f64().unwrap() - 1.0).abs() < 1e-9, "pi catalog peak price becomes the calibrated peak rate; base is off-peak");

        let pro = row("pi-rpc", "deepseek/deepseek-v4-pro");
        assert_eq!(pro["peak_enabled"], 1);
        assert_eq!(pro["currency"], "CNY");
        assert!((pro["input_per_m"].as_f64().unwrap() - 4.5).abs() < 1e-9);
        assert!((pro["cache_per_m"].as_f64().unwrap() - 0.15).abs() < 1e-9);
        assert!((pro["output_per_m"].as_f64().unwrap() - 13.5).abs() < 1e-9);
        assert!((pro["peak_input_per_m"].as_f64().unwrap() - 9.0).abs() < 1e-9);
        assert!((pro["peak_cache_per_m"].as_f64().unwrap() - 0.30).abs() < 1e-9);
        assert!((pro["peak_output_per_m"].as_f64().unwrap() - 27.0).abs() < 1e-9);

        let glm = row("pi-rpc", "glm-5.3");
        assert_eq!(glm["peak_enabled"], 0);
        assert!((glm["input_per_m"].as_f64().unwrap() - 1.40).abs() < 1e-9);
        assert_eq!(glm["peak_periods"], "");

        // Manual rows are never overwritten by calibration.
        let manual = row("pi-rpc", "deepseek/flash-manual");
        assert_eq!(manual["source"], "manual");
        assert_eq!(manual["peak_enabled"], 0);
        assert!((manual["input_per_m"].as_f64().unwrap() - 9.0).abs() < 1e-9);

        // DSH `*` default is calibrated as DeepSeek Flash; `deepseek-v4-flash` inherits it.
        let dsh_star = row("dsh-acp", "*");
        assert_eq!(dsh_star["peak_enabled"], 1);
        assert_eq!(dsh_star["currency"], "CNY");
        assert!((dsh_star["input_per_m"].as_f64().unwrap() - 1.0).abs() < 1e-9);
        let peak = price_for_run(&c, "dsh-acp", "deepseek-v4-flash", 1_000_000, 0, 1_000_000, 0, bj_ms(2026, 12, 25, 10, 0)).unwrap();
        assert_eq!(peak.tier, "peak");
        assert_eq!(peak.currency, "CNY");
        assert!((peak.amount - (2.0 + 0.04)).abs() < 1e-9, "amount={}", peak.amount);
        let off = price_for_run(&c, "dsh-acp", "deepseek-v4-flash", 1_000_000, 0, 1_000_000, 0, bj_ms(2026, 12, 26, 10, 0)).unwrap();
        assert_eq!(off.tier, "offpeak");
        assert!((off.amount - (1.0 + 0.02)).abs() < 1e-9, "amount={}", off.amount);
        // opencode/pi generic `*` rows stay flat.
        assert_eq!(row("opencode-acp", "*")["peak_enabled"], 0);
        assert_eq!(row("pi-rpc", "*")["peak_enabled"], 0);
    }

    #[test]
    fn legacy_peak_flag_migration_marks_rows_with_periods() {
        let c = mem();
        upsert_price(&c, &price("opencode-acp", "m1", "USD", 1.0, 2.0, 0.1, "", None, None, None, "manual"));
        // simulate a pre-v2.1 row: periods stored, peak_enabled defaulted to 0
        c.execute("UPDATE model_prices SET peak_periods='09:00-18:00', peak_enabled=0 WHERE id='opencode-acp|m1'", []).unwrap();
        migrate_peak_enabled_flag(&c);
        let r = q1(&c, "SELECT peak_enabled FROM model_prices WHERE id='opencode-acp|m1'", &[]).unwrap();
        assert_eq!(r["peak_enabled"], 1);
        // Disabling later is respected: the migration marker prevents re-enabling.
        c.execute("UPDATE model_prices SET peak_enabled=0 WHERE id='opencode-acp|m1'", []).unwrap();
        migrate_peak_enabled_flag(&c);
        let r2 = q1(&c, "SELECT peak_enabled FROM model_prices WHERE id='opencode-acp|m1'", &[]).unwrap();
        assert_eq!(r2["peak_enabled"], 0);
    }
}
