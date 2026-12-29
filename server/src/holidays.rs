//! Global Chinese statutory holiday calendar used by peak/off-peak pricing.
//!
//! Previous versions stored a holiday date list on every model price row. That duplicated
//! data and was awkward to edit, so the calendar is now global (`holiday_calendar` table):
//! a run whose Beijing date is in this calendar is always off-peak (谷时), regardless of
//! which model priced it (combined with the row's `peak_days`, which is Mon-Fri for
//! DeepSeek, weekends are already off-peak).
//!
//! Data source: the official State Council holiday notices on gov.cn (HTML, parsed by
//! [`parse_official_notice`]); for years without a known notice URL we fall back to the
//! `NateScarlet/holiday-cn` JSON mirror (generated from the same official notices).
//! 2026 and 2027 are bundled as a safe offline fallback. The calendar is refreshed after
//! startup and every 24 hours in the background, and can be refreshed manually via
//! `POST /api/holidays/refresh`.
use crate::db::*;
use crate::state::AppState;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

pub const AUTO_REFRESH_HOURS: u64 = 24;

/// Bundled fallback = the official State Council holiday ranges (all off days, incl.
/// weekends), 2026 (33 days) and 2027 (29 days).
pub const BUNDLED: &[(i64, &str)] = &[
    (2026, "2026-01-01,2026-01-02,2026-01-03,2026-02-15,2026-02-16,2026-02-17,2026-02-18,2026-02-19,2026-02-20,2026-02-21,2026-02-22,2026-02-23,2026-04-04,2026-04-05,2026-04-06,2026-05-01,2026-05-02,2026-05-03,2026-05-04,2026-05-05,2026-06-19,2026-06-20,2026-06-21,2026-09-25,2026-09-26,2026-09-27,2026-10-01,2026-10-02,2026-10-03,2026-10-04,2026-10-05,2026-10-06,2026-10-07"),
    (2027, "2027-01-01,2027-01-02,2027-01-03,2027-02-05,2027-02-06,2027-02-07,2027-02-08,2027-02-09,2027-02-10,2027-02-11,2027-02-12,2027-02-13,2027-04-03,2027-04-04,2027-04-05,2027-05-01,2027-05-02,2027-05-03,2027-05-04,2027-05-05,2027-06-09,2027-09-15,2027-10-01,2027-10-02,2027-10-03,2027-10-04,2027-10-05,2027-10-06,2027-10-07"),
];

/// Bundled State Council make-up workdays (调休补班) for the same years.
pub const BUNDLED_WORKDAYS: &[(i64, &str)] = &[
    (2026, "2026-01-04,2026-02-14,2026-02-28,2026-05-09,2026-09-20,2026-10-10"),
    (2027, "2027-01-31,2027-02-14,2027-05-08,2027-09-26,2027-10-09"),
];

/// Official gov.cn notices for years we know the URL of (国务院办公厅关于部分节假日安排的通知).
const OFFICIAL_NOTICES: &[(i64, &str)] = &[
    (2026, "https://www.gov.cn/zhengce/zhengceku/202511/content_7047091.htm"),
    (2027, "https://www.gov.cn/zhengce/zhengceku/202611/content_7085102.htm"),
];
const HOLIDAY_CN_URL: &str = "https://cdn.jsdelivr.net/gh/NateScarlet/holiday-cn@master/{year}.json";
const BUNDLED_SOURCE: &str = "内置：国务院办公厅 2026/2027 年部分节假日安排通知（gov.cn）";

/// Seed 2026/2027 from the bundled official fallback when the table has no row for them.
pub fn seed(conn: &Connection) {
    for (year, dates) in BUNDLED {
        let workdays = BUNDLED_WORKDAYS.iter().find(|(y, _)| y == year).map(|(_, w)| *w).unwrap_or("");
        let _ = conn.execute(
            "INSERT OR IGNORE INTO holiday_calendar(year, dates, workdays, source, fetched_at) VALUES(?,?,?,?,?)",
            rusqlite::params![year, dates, workdays, BUNDLED_SOURCE, now_ms()],
        );
    }
    // Existing DBs seeded by an older build have an empty `workdays` column: fill the
    // bundled make-up days once without touching fetched official calendars that already
    // contain workdays.
    for (year, workdays) in BUNDLED_WORKDAYS {
        let _ = conn.execute(
            "UPDATE holiday_calendar SET workdays=? WHERE year=? AND (workdays IS NULL OR TRIM(workdays)='')",
            rusqlite::params![workdays, year],
        );
    }
}

/// Calendar as exposed by `GET /api/holidays` and embedded in `GET /api/pricing` as `holidays`.
pub fn calendar_json(conn: &Connection) -> Value {
    let rows = q(conn, "SELECT year, dates, workdays, source, fetched_at FROM holiday_calendar ORDER BY year", &[]);
    let mut years: Vec<Value> = vec![];
    let mut total = 0usize;
    let mut updated_at = 0i64;
    for r in &rows {
        let dates: Vec<String> = get_value_str(r, "dates").split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect();
        let workdays: Vec<String> = get_value_str(r, "workdays").split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect();
        total += dates.len();
        let fetched = r.get("fetched_at").and_then(|v| v.as_i64()).unwrap_or(0);
        if fetched > updated_at { updated_at = fetched; }
        years.push(json!({
            "year": r.get("year").and_then(|v| v.as_i64()).unwrap_or(0),
            "count": dates.len(),
            "dates": dates,
            "workdays": workdays,
            "workdayCount": workdays.len(),
            "source": get_value_str(r, "source"),
            "fetchedAt": fetched,
        }));
    }
    let workdays_total: usize = years.iter().map(|y| y.get("workdayCount").and_then(|v| v.as_u64()).unwrap_or(0) as usize).sum();
    json!({"years": years, "total": total, "workdaysTotal": workdays_total, "updatedAt": updated_at, "autoRefreshHours": AUTO_REFRESH_HOURS})
}

fn strip_tags(html: &str) -> String {
    let tags = regex::Regex::new(r"<[^>]+>").unwrap();
    let text = tags.replace_all(html, "");
    let text = text.replace("&nbsp;", " ").replace("&amp;", "&").replace("&#39;", "'").replace("&quot;", "\"");
    let ws = regex::Regex::new(r"\s+").unwrap();
    ws.replace_all(&text, "").to_string()
}

/// Parse the 7 holiday sections from an official State Council notice HTML page.
/// Handles ranges that omit the end month (`2月15日…至23日`) and single-day holidays
/// (`6月9日（周三）放假`). Returns sorted, de-duplicated `YYYY-MM-DD` dates (all off days).
pub fn parse_official_notice(html: &str, year: i64) -> Vec<String> {
    let text = strip_tags(html);
    let item_re = regex::Regex::new(r"([一二三四五六七])、[^：:]{1,12}[：:]([^。]*?)放假").unwrap();
    let range_re = regex::Regex::new(r"(\d{1,2})月(\d{1,2})日[^至]*至(?:(\d{1,2})月)?(\d{1,2})日").unwrap();
    let single_re = regex::Regex::new(r"(\d{1,2})月(\d{1,2})日").unwrap();
    let mut out: Vec<String> = vec![];
    for cap in item_re.captures_iter(&text) {
        let seg = &cap[2];
        let mut add = |y: i64, m: i64, d: i64, out: &mut Vec<String>| {
            if m >= 1 && m <= 12 && d >= 1 && d <= 31 {
                let s = format!("{:04}-{:02}-{:02}", y, m, d);
                if valid_date(&s) && !out.contains(&s) { out.push(s); }
            }
        };
        if let Some(c) = range_re.captures(seg) {
            let (sm, sd): (i64, i64) = (c[1].parse().unwrap_or(0), c[2].parse().unwrap_or(0));
            let em: i64 = c.get(3).map(|m| m.as_str().parse().unwrap_or(sm)).unwrap_or(sm);
            let ed: i64 = c[4].parse().unwrap_or(0);
            if sm >= 1 && sm <= 12 && sd >= 1 && sd <= 31 && em >= 1 && em <= 12 && ed >= 1 && ed <= 31 {
                let a = days_from_civil(year, sm, sd);
                let b = days_from_civil(year, em, ed);
                if a <= b && b - a < 31 {
                    for day in a..=b {
                        let (y, m, d) = civil_from_days(day);
                        add(y, m, d, &mut out);
                    }
                }
            }
        } else if let Some(c) = single_re.captures(seg) {
            let m: i64 = c[1].parse().unwrap_or(0);
            let d: i64 = c[2].parse().unwrap_or(0);
            add(year, m, d, &mut out);
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Extract State Council make-up workdays (调休补班) from the same official notice text.
/// Workday clauses look like `1月4日（周日）上班` or `2月14日（周六）、2月28日（周六）上班`.
pub fn parse_official_notice_workdays(html: &str, year: i64) -> Vec<String> {
    let text = strip_tags(html);
    let date_re = regex::Regex::new(r"(\d{1,2})月(\d{1,2})日").unwrap();
    let mut out: Vec<String> = vec![];
    for seg in text.split(|c| c == '。' || c == '；' || c == ';') {
        if !seg.contains("上班") { continue; }
        // Only the clause that ends with 上班; when a holiday clause precedes it in the
        // same sentence, start after 放假 so the holiday dates are not misread as workdays.
        let first_work = seg.find("上班").unwrap_or(0);
        let start = seg[..first_work].rfind("放假").map(|i| i + "放假".len()).unwrap_or(0);
        let end = seg.rfind("上班").map(|i| i + "上班".len()).unwrap_or(seg.len());
        let work_part = &seg[start..end];
        for c in date_re.captures_iter(work_part) {
            let m: i64 = c[1].parse().unwrap_or(0);
            let d: i64 = c[2].parse().unwrap_or(0);
            if m >= 1 && m <= 12 && d >= 1 && d <= 31 {
                let s = format!("{:04}-{:02}-{:02}", year, m, d);
                if valid_date(&s) && !out.contains(&s) { out.push(s); }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Parse the `NateScarlet/holiday-cn` JSON (`days:[{date,isOffDay,...}]`) fallback.
/// Returns `(off_days, make_up_workdays)`.
pub fn parse_holiday_cn_days(v: &Value) -> (Vec<String>, Vec<String>) {
    let mut off: Vec<String> = vec![];
    let mut work: Vec<String> = vec![];
    for d in v.get("days").and_then(|d| d.as_array()).into_iter().flatten() {
        let Some(date) = d.get("date").and_then(|x| x.as_str()).map(|s| s.trim().to_string()).filter(|s| valid_date(s)) else { continue };
        if d.get("isOffDay").and_then(|x| x.as_bool()).unwrap_or(false) { off.push(date); } else { work.push(date); }
    }
    off.sort(); off.dedup();
    work.sort(); work.dedup();
    (off, work)
}

pub fn parse_holiday_cn_json(v: &Value) -> Vec<String> {
    parse_holiday_cn_days(v).0
}

async fn fetch_year(client: &reqwest::Client, year: i64) -> Result<(Vec<String>, Vec<String>, String), String> {
    let mut errs: Vec<String> = vec![];
    if let Some((_, url)) = OFFICIAL_NOTICES.iter().find(|(y, _)| *y == year) {
        match client.get(*url).send().await {
            Ok(r) if r.status().is_success() => match r.text().await {
                Ok(html) => {
                    let dates = parse_official_notice(&html, year);
                    if !dates.is_empty() {
                        let workdays = parse_official_notice_workdays(&html, year);
                        return Ok((dates, workdays, url.to_string()));
                    }
                    errs.push(format!("gov.cn {} 通知解析不到日期", year));
                }
                Err(e) => errs.push(format!("gov.cn {} 读取失败: {}", year, e)),
            },
            Ok(r) => errs.push(format!("gov.cn {} HTTP {}", year, r.status())),
            Err(e) => errs.push(format!("gov.cn {} 请求失败: {}", year, e)),
        }
    }
    let url = HOLIDAY_CN_URL.replace("{year}", &year.to_string());
    match client.get(&url).send().await {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => {
                let (dates, workdays) = parse_holiday_cn_days(&v);
                if !dates.is_empty() { return Ok((dates, workdays, url)); }
                errs.push(format!("holiday-cn {} 无数据", year));
            }
            Err(e) => errs.push(format!("holiday-cn {} 解析失败: {}", year, e)),
        },
        Ok(r) => errs.push(format!("holiday-cn {} HTTP {}", year, r.status())),
        Err(e) => errs.push(format!("holiday-cn {} 请求失败: {}", year, e)),
    }
    Err(errs.join("；"))
}

/// Fetch the official calendar for the current & next Beijing years (plus known notice
/// years around now) and upsert it. Returns a summary including the latest calendar.
pub async fn refresh(state: &AppState) -> Value {
    let (date, _) = shanghai_date_weekday(now_ms());
    let current: i64 = date.get(0..4).and_then(|x| x.parse().ok()).unwrap_or(2026);
    let mut years: Vec<i64> = vec![current, current + 1];
    for (y, _) in OFFICIAL_NOTICES {
        if *y >= current - 1 && *y <= current + 1 && !years.contains(y) { years.push(*y); }
    }
    years.sort_unstable();
    years.dedup();
    let client = reqwest::Client::builder().timeout(Duration::from_secs(20)).build().unwrap_or_else(|_| reqwest::Client::new());
    let mut updated = 0usize;
    let mut failed = 0usize;
    let mut errors: Vec<String> = vec![];
    for y in &years {
        match fetch_year(&client, *y).await {
            Ok((dates, workdays, source)) => {
                let conn = state.db.lock().unwrap();
                let dates_s = dates.join(",");
                let workdays_s = workdays.join(",");
                if conn.execute(
                    "INSERT INTO holiday_calendar(year, dates, workdays, source, fetched_at) VALUES(?,?,?,?,?) ON CONFLICT(year) DO UPDATE SET dates=excluded.dates, workdays=excluded.workdays, source=excluded.source, fetched_at=excluded.fetched_at",
                    rusqlite::params![y, dates_s, workdays_s, source, now_ms()],
                ).is_ok() { updated += 1; }
            }
            Err(e) => { failed += 1; errors.push(format!("{}: {}", y, e)); }
        }
    }
    let calendar = { let conn = state.db.lock().unwrap(); calendar_json(&conn) };
    json!({"ok": failed == 0 || updated > 0, "updated": updated, "failed": failed, "errors": errors, "calendar": calendar, "checkedAt": now_ms()})
}

/// Background refresh loop: first run shortly after startup, then every 24 hours.
pub fn start_auto_refresh(state: Arc<AppState>) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(10)).await;
        loop {
            let res = refresh(&state).await;
            eprintln!("[holidays] auto refresh updated={} failed={} total={}", res["updated"], res["failed"], res["calendar"]["total"]);
            if let Some(errs) = res["errors"].as_array() { for e in errs { eprintln!("[holidays] {}", e); } }
            tokio::time::sleep(Duration::from_secs(AUTO_REFRESH_HOURS * 3600)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    // Representative official notice text (same phrasing as gov.cn; tags stripped).
    const NOTICE_2026: &str = "<p><strong>一、元旦：</strong>1月1日（周四）至3日（周六）放假调休，共3天。1月4日（周日）上班。</p>\
<p><strong>二、春节：</strong>2月15日（农历腊月二十八、周日）至23日（农历正月初七、周一）放假调休，共9天。2月14日（周六）、2月28日（周六）上班。</p>\
<p><strong>三、清明节：</strong>4月4日（周六）至6日（周一）放假，共3天。</p>\
<p><strong>四、劳动节：</strong>5月1日（周五）至5日（周二）放假调休，共5天。5月9日（周六）上班。</p>\
<p><strong>五、端午节：</strong>6月19日（周五）至21日（周日）放假，共3天。</p>\
<p><strong>六、中秋节：</strong>9月25日（周五）至27日（周日）放假，共3天。</p>\
<p><strong>七、国庆节：</strong>10月1日（周四）至7日（周三）放假调休，共7天。9月20日（周日）、10月10日（周六）上班。</p>";
    const NOTICE_2027: &str = "<p><strong>一、元旦：</strong>1月1日（周五）至3日（周日）放假，共3天。</p>\
<p><strong>二、春节：</strong>2月5日（农历除夕、周五）至13日（农历正月初八、周六）放假调休，共9天。1月31日（周日）、2月14日（周日）上班。</p>\
<p><strong>三、清明节：</strong>4月3日（周六）至5日（周一）放假，共3天。</p>\
<p><strong>四、劳动节：</strong>5月1日（周六）至5日（周三）放假调休，共5天。5月8日（周六）上班。</p>\
<p><strong>五、端午节：</strong>6月9日（周三）放假，共1天。</p>\
<p><strong>六、中秋节：</strong>9月15日（周三）放假，共1天。</p>\
<p><strong>七、国庆节：</strong>10月1日（周五）至7日（周四）放假调休，共7天。9月26日（周日）、10月9日（周六）上班。</p>";

    #[test]
    fn official_notice_parser_reads_ranges_and_single_days() {
        let d26 = parse_official_notice(NOTICE_2026, 2026);
        assert_eq!(d26.len(), 33);
        assert_eq!(d26.first().unwrap(), "2026-01-01");
        assert_eq!(d26.last().unwrap(), "2026-10-07");
        assert!(d26.contains(&"2026-02-23".to_string()));
        assert!(d26.contains(&"2026-06-21".to_string()));
        let d27 = parse_official_notice(NOTICE_2027, 2027);
        assert_eq!(d27.len(), 29);
        assert_eq!(d27.first().unwrap(), "2027-01-01");
        assert_eq!(d27.last().unwrap(), "2027-10-07");
        assert!(d27.contains(&"2027-02-13".to_string()));
        assert!(d27.contains(&"2027-06-09".to_string()));
        assert!(d27.contains(&"2027-09-15".to_string()));
        // Weekdays only = the dates that actually flip a Mon-Fri peak_days row to off-peak.
        let wd = |s: &String| {
            let y: i64 = s[0..4].parse().unwrap();
            let m: i64 = s[5..7].parse().unwrap();
            let d: i64 = s[8..10].parse().unwrap();
            (days_from_civil(y, m, d) + 3).rem_euclid(7) + 1
        };
        assert_eq!(d26.iter().filter(|s| wd(s) <= 5).count(), 19);
        assert_eq!(d27.iter().filter(|s| wd(s) <= 5).count(), 18);
    }

    #[test]
    fn holiday_cn_json_parser_keeps_off_days_only() {
        let v: Value = serde_json::from_str(r#"{"days":[
            {"name":"元旦","date":"2026-01-01","isOffDay":true},
            {"name":"元旦","date":"2026-01-04","isOffDay":false},
            {"name":"春节","date":"2026-02-16","isOffDay":true}
        ]}"#).unwrap();
        assert_eq!(parse_holiday_cn_json(&v), vec!["2026-01-01".to_string(), "2026-02-16".to_string()]);
        let (off, work) = parse_holiday_cn_days(&v);
        assert_eq!(off, vec!["2026-01-01".to_string(), "2026-02-16".to_string()]);
        assert_eq!(work, vec!["2026-01-04".to_string()]);
    }

    #[test]
    fn official_notice_parser_reads_make_up_workdays() {
        let w26 = parse_official_notice_workdays(NOTICE_2026, 2026);
        assert_eq!(w26, vec![
            "2026-01-04".to_string(), "2026-02-14".to_string(), "2026-02-28".to_string(),
            "2026-05-09".to_string(), "2026-09-20".to_string(), "2026-10-10".to_string(),
        ]);
        let w27 = parse_official_notice_workdays(NOTICE_2027, 2027);
        assert_eq!(w27, vec![
            "2027-01-31".to_string(), "2027-02-14".to_string(), "2027-05-08".to_string(),
            "2027-09-26".to_string(), "2027-10-09".to_string(),
        ]);
        // The bundled make-up fallback equals the parser output from the official notices.
        let b26: Vec<String> = BUNDLED_WORKDAYS[0].1.split(',').map(|s| s.to_string()).collect();
        assert_eq!(b26, w26);
        let b27: Vec<String> = BUNDLED_WORKDAYS[1].1.split(',').map(|s| s.to_string()).collect();
        assert_eq!(b27, w27);
    }

    #[test]
    fn bundled_calendar_matches_official_counts_and_seed_is_idempotent() {
        let c = Connection::open_in_memory().unwrap();
        init_schema(&c);
        seed(&c);
        seed(&c);
        let cal = calendar_json(&c);
        assert_eq!(cal["total"], 62);
        assert_eq!(cal["workdaysTotal"], 11);
        assert_eq!(cal["years"][0]["year"], 2026);
        assert_eq!(cal["years"][0]["count"], 33);
        assert_eq!(cal["years"][0]["workdayCount"], 6);
        assert_eq!(cal["years"][1]["year"], 2027);
        assert_eq!(cal["years"][1]["count"], 29);
        assert_eq!(cal["years"][1]["workdayCount"], 5);
        assert_eq!(cal["autoRefreshHours"], 24);
        // Bundled equals the parser output from the official notices.
        let b26: Vec<String> = BUNDLED[0].1.split(',').map(|s| s.to_string()).collect();
        assert_eq!(b26, parse_official_notice(NOTICE_2026, 2026));
        let b27: Vec<String> = BUNDLED[1].1.split(',').map(|s| s.to_string()).collect();
        assert_eq!(b27, parse_official_notice(NOTICE_2027, 2027));
    }
}
