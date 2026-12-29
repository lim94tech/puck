import test from 'node:test';
import assert from 'node:assert/strict';
import {
  addDays, addMinutes, beijingNowParts, ceilToStep, dateKey, dateTimeKey, daysInMonth,
  formatDateTime, isDateTimeBefore, monthGrid, parseDateTime, weekdayOf,
} from './datetime.js';

test('parseDateTime accepts the form wire format', () => {
  assert.deepEqual(parseDateTime('2026-12-28 15:00'), { y: 2026, mo: 12, d: 28, h: 15, mi: 0 });
  assert.deepEqual(parseDateTime('2026-12-28T09:05'), { y: 2026, mo: 12, d: 28, h: 9, mi: 5 });
  assert.deepEqual(parseDateTime('2026-12-28'), { y: 2026, mo: 12, d: 28, h: 0, mi: 0 });
  assert.deepEqual(parseDateTime('  2026-12-28 15:00  '), { y: 2026, mo: 12, d: 28, h: 15, mi: 0 });
});

test('parseDateTime rejects malformed values and impossible dates', () => {
  for (const bad of ['', '待填写', '2026/12/28 15:00', '2026-2-8 15:00', '2026-02-30 10:00', '2026-13-01 10:00',
    '2026-12-28 24:00', '2026-12-28 12:60', '2026-12-28 12:00:00']) {
    assert.equal(parseDateTime(bad), null, bad);
  }
});

test('formatDateTime round-trips the wire format', () => {
  const value = '2026-12-28 09:05';
  assert.equal(formatDateTime(parseDateTime(value)), value);
  assert.equal(formatDateTime(parseDateTime('2026-12-28')), '2026-12-28 00:00');
  assert.equal(formatDateTime(null), '');
});

test('weekdayOf and monthGrid are Monday-first', () => {
  assert.equal(weekdayOf({ y: 2026, mo: 12, d: 28 }), 0); // Monday
  const cells = monthGrid(2026, 12);
  assert.equal(cells.length, 42);
  assert.deepEqual([cells[0].y, cells[0].mo, cells[0].d, cells[0].inMonth], [2026, 11, 30, false]);
  assert.deepEqual([cells[1].y, cells[1].mo, cells[1].d, cells[1].inMonth], [2026, 12, 1, true]);
  assert.deepEqual([cells[41].y, cells[41].mo, cells[41].d, cells[41].inMonth], [2027, 1, 10, false]);
  assert.equal(cells.filter((c) => c.inMonth).length, 31);
  // Leap-year February: 29 days, preceded by Jan 31 (Monday-first offset 1).
  const feb = monthGrid(2028, 2);
  assert.deepEqual([feb[0].y, feb[0].mo, feb[0].d, feb[0].inMonth], [2028, 1, 31, false]);
  assert.deepEqual([feb[1].y, feb[1].mo, feb[1].d, feb[1].inMonth], [2028, 2, 1, true]);
  assert.equal(feb.filter((c) => c.inMonth).length, 29);
  // A month that starts on Monday has no leading adjacent-month cells.
  const may = monthGrid(2028, 5);
  assert.equal(may[0].inMonth, true);
  assert.equal(daysInMonth(2028, 2), 29);
  assert.equal(daysInMonth(2026, 2), 28);
});

test('Beijing wall clock is timezone-independent', () => {
  // 05:54 UTC = 13:54 Beijing; 16:05 UTC = 00:05 next day Beijing.
  assert.deepEqual(beijingNowParts(new Date('2026-12-28T05:54:00Z')), { y: 2026, mo: 12, d: 28, h: 13, mi: 54 });
  assert.deepEqual(beijingNowParts(new Date('2026-12-28T16:05:00Z')), { y: 2026, mo: 12, d: 29, h: 0, mi: 5 });
});

test('ceiling to 5 minutes rolls hours and days over', () => {
  assert.deepEqual(ceilToStep({ y: 2026, mo: 12, d: 28, h: 13, mi: 54 }), { y: 2026, mo: 12, d: 28, h: 13, mi: 55 });
  assert.deepEqual(ceilToStep({ y: 2026, mo: 12, d: 28, h: 13, mi: 55 }), { y: 2026, mo: 12, d: 28, h: 13, mi: 55 });
  assert.deepEqual(ceilToStep({ y: 2026, mo: 12, d: 28, h: 23, mi: 58 }), { y: 2026, mo: 12, d: 29, h: 0, mi: 0 });
});

test('addDays / addMinutes handle month, year and leap-day rollovers', () => {
  assert.deepEqual(addDays({ y: 2026, mo: 12, d: 31, h: 8, mi: 0 }, 1), { y: 2027, mo: 1, d: 1, h: 8, mi: 0 });
  assert.deepEqual(addDays({ y: 2028, mo: 2, d: 28, h: 8, mi: 0 }, 1), { y: 2028, mo: 2, d: 29, h: 8, mi: 0 });
  assert.deepEqual(addMinutes({ y: 2026, mo: 12, d: 28, h: 23, mi: 50 }, 30), { y: 2026, mo: 12, d: 29, h: 0, mi: 20 });
  assert.deepEqual(addMinutes({ y: 2026, mo: 12, d: 28, h: 12, mi: 30 }, 90), { y: 2026, mo: 12, d: 28, h: 14, mi: 0 });
});

test('ordering helpers compare date and time', () => {
  const a = parseDateTime('2026-12-28 15:00');
  const b = parseDateTime('2026-12-28 15:01');
  const c = parseDateTime('2026-12-29 00:00');
  assert.ok(dateTimeKey(a) < dateTimeKey(b));
  assert.ok(dateTimeKey(b) < dateTimeKey(c));
  assert.equal(dateKey(a), dateKey(b));
  assert.ok(isDateTimeBefore('2026-12-28 15:00', '2026-12-28 15:01'));
  assert.equal(isDateTimeBefore('2026-12-28 15:01', '2026-12-28 15:01'), false);
  assert.equal(isDateTimeBefore('2026-12-29 00:00', '2026-12-28 23:59'), false);
  assert.equal(isDateTimeBefore('bad', '2026-12-28 23:59'), false);
});
