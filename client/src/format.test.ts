import { describe, expect, it } from "vitest";

import {
  DAYS,
  formatAge,
  formatBytes,
  formatDate,
  formatDateTime,
  formatNumber,
  formatShare,
  plural,
} from "./format";

/** Non-breaking spaces look like ordinary ones in expected values. */
function plain(text: string): string {
  return text.replaceAll(/[\u00a0\u202f]/g, " ");
}

describe("formatNumber", () => {
  it("separates thousands", () => {
    expect(plain(formatNumber(0))).toBe("0");
    expect(plain(formatNumber(11750))).toBe("11 750");
    expect(plain(formatNumber(1234567))).toBe("1 234 567");
  });
});

describe("formatShare", () => {
  it("rounds to whole percent", () => {
    expect(plain(formatShare(9635, 11750))).toBe("82 %");
    expect(plain(formatShare(0, 5))).toBe("0 %");
  });

  it("has no value without a whole", () => {
    expect(formatShare(0, 0)).toBe("—");
  });
});

describe("plural", () => {
  it.each([
    [0, "дней"],
    [1, "день"],
    [2, "дня"],
    [5, "дней"],
    [11, "дней"],
    [12, "дней"],
    [21, "день"],
    [22, "дня"],
    [111, "дней"],
  ])("agrees with %i", (count, form) => {
    expect(plural(count, DAYS)).toBe(form);
  });
});

describe("formatBytes", () => {
  it.each([
    [0, "0 Б"],
    [999, "999 Б"],
    [1500, "1,5 КБ"],
    [999_999, "1 МБ"],
    [1_000_000_000, "1 ГБ"],
    [37_400_000_000, "37,4 ГБ"],
    [200_000_000_000, "200 ГБ"],
    [100_000_000_000_000, "100 ТБ"],
    [2_000_000_000_000_000, "2 000 ТБ"],
  ])("formats %i", (bytes, text) => {
    expect(plain(formatBytes(bytes))).toBe(text);
  });
});

describe("dates", () => {
  const iso = new Date(2026, 0, 5, 4, 3, 7).toISOString();

  it("are in the local time zone", () => {
    expect(formatDate(iso)).toBe("2026-01-05");
    expect(formatDateTime(iso)).toBe("2026-01-05 04:03:07");
  });

  it("may be unknown", () => {
    expect(formatDate(null)).toBe("неизвестно");
  });
});

describe("formatAge", () => {
  const now = new Date("2026-12-23T12:00:00Z");

  it.each([
    ["2026-12-23T11:00:00Z", "меньше дня"],
    ["2026-12-22T12:00:01Z", "меньше дня"],
    ["2026-12-22T12:00:00Z", "1 день"],
    ["2026-12-21T09:00:00Z", "2 дня"],
    ["2026-12-15T09:00:00Z", "8 дней"],
    ["2022-12-23T12:00:00Z", "1 461 день"],
    // The clock of the browser may be behind.
    ["2026-12-23T12:05:00Z", "меньше дня"],
    [null, "неизвестно"],
  ])("formats %s", (published, text) => {
    expect(plain(formatAge(published, now))).toBe(text);
  });
});
