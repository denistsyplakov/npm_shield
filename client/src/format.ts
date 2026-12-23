/** Russian formatting of numbers, sizes, dates and ages. Dates are in the browser's time zone. */

const NBSP = "\u00a0";
const DAY_MS = 24 * 60 * 60 * 1000;
const UNKNOWN = "неизвестно";

const numberFormat = new Intl.NumberFormat("ru-RU");
const sizeFormat = new Intl.NumberFormat("ru-RU", { maximumFractionDigits: 1 });
const percentFormat = new Intl.NumberFormat("ru-RU", { style: "percent" });
const pluralRules = new Intl.PluralRules("ru-RU");

/** Forms of a noun after 1, 2 and 5: `["день", "дня", "дней"]`. */
export type NounForms = readonly [one: string, few: string, many: string];

export const DAYS: NounForms = ["день", "дня", "дней"];

/** `12 345`. */
export function formatNumber(value: number): string {
  return numberFormat.format(value);
}

/** `82 %`; a dash if there is no whole to take a share of. */
export function formatShare(part: number, whole: number): string {
  return whole === 0 ? "—" : percentFormat.format(part / whole);
}

/** The form of a noun that agrees with a whole number. */
export function plural(count: number, [one, few, many]: NounForms): string {
  switch (pluralRules.select(count)) {
    case "one":
      return one;
    case "few":
      return few;
    default:
      return many;
  }
}

/** `37,4 ГБ`; 1 ГБ is 10⁹ bytes. */
export function formatBytes(bytes: number): string {
  const units = ["Б", "КБ", "МБ", "ГБ", "ТБ"];
  let value = bytes;
  let unit = 0;
  // The rounded value is compared, so that 999 999 bytes give 1 МБ and not 1 000 КБ.
  while (Math.round(value * 10) / 10 >= 1000 && unit < units.length - 1) {
    value /= 1000;
    unit += 1;
  }
  return `${sizeFormat.format(value)}${NBSP}${units[unit]}`;
}

/** `2026-12-23`. */
export function formatDate(iso: string | null): string {
  if (iso === null) {
    return UNKNOWN;
  }
  const date = new Date(iso);
  return [date.getFullYear(), pad(date.getMonth() + 1), pad(date.getDate())].join("-");
}

/** `2026-12-23 14:32:07`. */
export function formatDateTime(iso: string): string {
  const date = new Date(iso);
  const time = [date.getHours(), date.getMinutes(), date.getSeconds()].map(pad).join(":");
  return `${formatDate(iso)} ${time}`;
}

/** Full days since a moment: `8 дней`. */
export function formatAge(iso: string | null, now: Date = new Date()): string {
  if (iso === null) {
    return UNKNOWN;
  }
  const days = Math.floor((now.getTime() - new Date(iso).getTime()) / DAY_MS);
  return days < 1 ? "меньше дня" : `${formatNumber(days)}${NBSP}${plural(days, DAYS)}`;
}

function pad(value: number): string {
  return String(value).padStart(2, "0");
}
