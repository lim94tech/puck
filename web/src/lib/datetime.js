// Beijing-time date helpers for date/time form fields.
// The form wire format stays `YYYY-MM-DD HH:mm` — wall-clock time in Asia/Shanghai
// (UTC+8), never a UTC instant — so all display/calendar math works on plain parts.

export const BEIJING_TIME_ZONE = 'Asia/Shanghai';

const pad2 = (n) => String(n).padStart(2, '0');
const DATE_TIME_RE = /^(\d{4})-(\d{2})-(\d{2})(?:[ T](\d{2}):(\d{2}))?$/;

/** Parse `YYYY-MM-DD HH:mm` (or `YYYY-MM-DD` → 00:00) into validated parts. */
export function parseDateTime(value) {
  const m = DATE_TIME_RE.exec(String(value ?? '').trim());
  if (!m) return null;
  const y = Number(m[1]);
  const mo = Number(m[2]);
  const d = Number(m[3]);
  const h = m[4] === undefined ? 0 : Number(m[4]);
  const mi = m[5] === undefined ? 0 : Number(m[5]);
  if (mo < 1 || mo > 12 || d < 1 || d > 31 || h > 23 || mi > 59) return null;
  // Reject impossible calendar days (e.g. 2026-02-31).
  const probe = new Date(Date.UTC(y, mo - 1, d));
  if (probe.getUTCFullYear() !== y || probe.getUTCMonth() !== mo - 1 || probe.getUTCDate() !== d) return null;
  return { y, mo, d, h, mi };
}

/** Canonical wire format `YYYY-MM-DD HH:mm`. */
export function formatDateTime(parts) {
  if (!parts) return '';
  return `${String(parts.y).padStart(4, '0')}-${pad2(parts.mo)}-${pad2(parts.d)} ${pad2(parts.h)}:${pad2(parts.mi)}`;
}

export function dateKey(parts) {
  return parts.y * 10000 + parts.mo * 100 + parts.d;
}

export function dateTimeKey(parts) {
  // Ordering key only (not an absolute timestamp); month lengths do not matter as long
  // as the day component stays below 31 so every comparison is monotonic.
  return ((parts.y * 12 + (parts.mo - 1)) * 31 + (parts.d - 1)) * 1440 + parts.h * 60 + parts.mi;
}

export function isDateTimeBefore(a, b) {
  const pa = typeof a === 'string' ? parseDateTime(a) : a;
  const pb = typeof b === 'string' ? parseDateTime(b) : b;
  return Boolean(pa && pb && dateTimeKey(pa) < dateTimeKey(pb));
}

/** Current wall-clock parts in Beijing, regardless of the viewer's local timezone. */
export function beijingNowParts(now = new Date()) {
  try {
    const fmt = new Intl.DateTimeFormat('en-GB', {
      timeZone: BEIJING_TIME_ZONE,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      hourCycle: 'h23',
    });
    const bag = {};
    for (const part of fmt.formatToParts(now)) bag[part.type] = part.value;
    const parts = {
      y: Number(bag.year),
      mo: Number(bag.month),
      d: Number(bag.day),
      h: Number(bag.hour) % 24,
      mi: Number(bag.minute),
    };
    if (Object.values(parts).every(Number.isFinite) && parts.mo >= 1 && parts.mo <= 12
      && parts.d >= 1 && parts.d <= 31 && parts.h >= 0 && parts.h <= 23 && parts.mi >= 0 && parts.mi <= 59) {
      return parts;
    }
  } catch { /* fall back to the local clock when Intl/timeZone is unavailable */ }
  return { y: now.getFullYear(), mo: now.getMonth() + 1, d: now.getDate(), h: now.getHours(), mi: now.getMinutes() };
}

export function daysInMonth(year, month) {
  return new Date(Date.UTC(year, month, 0)).getUTCDate();
}

export function addDays(parts, amount) {
  const dt = new Date(Date.UTC(parts.y, parts.mo - 1, parts.d + amount));
  return { ...parts, y: dt.getUTCFullYear(), mo: dt.getUTCMonth() + 1, d: dt.getUTCDate() };
}

export function addMinutes(parts, minutes) {
  const dt = new Date(Date.UTC(parts.y, parts.mo - 1, parts.d, parts.h, parts.mi) + minutes * 60000);
  return {
    y: dt.getUTCFullYear(),
    mo: dt.getUTCMonth() + 1,
    d: dt.getUTCDate(),
    h: dt.getUTCHours(),
    mi: dt.getUTCMinutes(),
  };
}

/** Round a wall-clock time up to the next `step` minutes, rolling over days if needed. */
export function ceilToStep(parts, step = 5) {
  const rounded = Math.ceil((parts.h * 60 + parts.mi) / step) * step;
  if (rounded < 1440) return { ...parts, h: Math.floor(rounded / 60), mi: rounded % 60 };
  return { ...addDays(parts, 1), h: 0, mi: 0 };
}

/** Monday-first 6×7 calendar grid for the given month, including adjacent month days. */
export function monthGrid(year, month) {
  const first = new Date(Date.UTC(year, month - 1, 1));
  const offset = (first.getUTCDay() + 6) % 7; // Monday = 0
  const cells = [];
  for (let i = 0; i < 42; i++) {
    const dt = new Date(Date.UTC(year, month - 1, 1 - offset + i));
    const y = dt.getUTCFullYear();
    const mo = dt.getUTCMonth() + 1;
    const d = dt.getUTCDate();
    cells.push({ y, mo, d, weekday: (dt.getUTCDay() + 6) % 7, inMonth: y === year && mo === month });
  }
  return cells;
}

export function weekdayOf(parts) {
  return (new Date(Date.UTC(parts.y, parts.mo - 1, parts.d)).getUTCDay() + 6) % 7;
}
