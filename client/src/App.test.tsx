import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter } from "react-router";
import { beforeEach, describe, expect, it, vi } from "vitest";

import type { Approval, AuditEntry, HiddenPackage, Settings, Stats } from "./api";
import { App } from "./App";

/** A stand-in for the proxy API. */
class FakeProxy {
  isSignedIn = true;
  settings: Settings = {
    minAgeDays: 14,
    cacheLimitGb: 200,
    downloadsFilterEnabled: false,
    minDownloads: 100,
  };
  /** Newest first. */
  audit: AuditEntry[] = [];
  /** The status of each version is taken from `approvals`. */
  hidden: HiddenPackage[] = [];
  approvals: Approval[] = [];

  fetch = (input: string, init: RequestInit = {}): Promise<Response> => {
    const url = new URL(input, "http://localhost");
    const body: unknown = init.body ? JSON.parse(init.body as string) : undefined;
    return Promise.resolve(this.answer(`${init.method} ${url.pathname}`, url.searchParams, body));
  };

  private answer(route: string, query: URLSearchParams, body: unknown): Response {
    if (route === "POST /-/api/session") {
      const { username, password } = body as { username: string; password: string };
      this.isSignedIn = username === "admin" && password === "secret";
      return this.isSignedIn
        ? new Response(null, { status: 204 })
        : Response.json({ error: "Неверное имя пользователя или пароль" }, { status: 401 });
    }
    if (!this.isSignedIn) {
      return Response.json({ error: "Требуется вход" }, { status: 401 });
    }
    switch (route) {
      case "GET /-/api/session":
        return Response.json({ username: "admin" });
      case "DELETE /-/api/session":
        this.isSignedIn = false;
        return new Response(null, { status: 204 });
      case "PUT /-/api/settings":
        this.settings = body as Settings;
        return Response.json(this.settings);
      case "GET /-/api/settings":
        return Response.json(this.settings);
      case "GET /-/api/audit-log": {
        const before = Number(query.get("before") ?? Infinity);
        const entries = this.audit.filter(
          (entry) =>
            entry.id < before &&
            entry.package.includes(query.get("package") ?? "") &&
            entry.action === (query.get("action") ?? entry.action),
        );
        return Response.json({ entries: entries.slice(0, 2), hasMore: entries.length > 2 });
      }
      case "GET /-/api/hidden-versions": {
        const limit = Number(query.get("limit"));
        const packages = this.hidden.slice(0, limit).map((item) => ({
          ...item,
          versions: item.versions.map((version) => ({
            ...version,
            status: this.isApproved(item.package, version.version) ? "approved" : "hidden",
          })),
        }));
        return Response.json({ packages, hasMore: this.hidden.length > limit });
      }
      case "GET /-/api/approvals":
        return Response.json({ approvals: this.approvals });
      case "POST /-/api/approvals": {
        const id = body as { package: string; version: string };
        if (this.isApproved(id.package, id.version)) {
          return Response.json({ error: "Версия уже одобрена" }, { status: 409 });
        }
        this.approvals.unshift({ ...id, ...DATES });
        return new Response(null, { status: 201 });
      }
      case "DELETE /-/api/approvals":
        this.approvals = this.approvals.filter(
          (item) =>
            item.package !== query.get("package") || item.version !== query.get("version"),
        );
        return new Response(null, { status: 204 });
      case "GET /-/api/stats":
        return Response.json(statsFor(query.get("period")));
      default:
        return Response.json({ error: "Адрес не поддерживается прокси" }, { status: 404 });
    }
  }

  isApproved(packageName: string, version: string): boolean {
    return this.approvals.some(
      (item) => item.package === packageName && item.version === version,
    );
  }
}

const DATES = { publishedAt: "2026-12-15T10:00:00Z", approvedAt: "2026-12-23T10:00:00Z" };

function hiddenPackage(name: string, versions: string[]): HiddenPackage {
  return {
    package: name,
    versions: versions.map((version) => ({
      version,
      publishedAt: DATES.publishedAt,
      status: "hidden",
    })),
  };
}

function statsFor(period: string | null): Stats {
  const isAll = period === "all";
  return {
    served: { count: isAll ? 5000 : 40, bytes: 1_900_000_000 },
    servedFromCache: { count: isAll ? 4000 : 10 },
    fetched: { count: 30, bytes: 400_000_000 },
    hidden: { versions: 46, packages: 21 },
    blocked: { count: isAll ? 28 : 0 },
    cache: { usedBytes: 37_400_000_000, limitBytes: 200_000_000_000 },
    series: isAll
      ? [
          { bucket: "2026-11", served: 2000, blocked: 20 },
          { bucket: "2026-12", served: 3000, blocked: 8 },
        ]
      : [
          { bucket: "2026-12-22", served: 0, blocked: 0 },
          { bucket: "2026-12-23", served: 40, blocked: 0 },
        ],
    topBlocked: isAll ? [{ package: "alpha", hiddenVersions: 2, blockedDownloads: 28 }] : [],
  };
}

let proxy: FakeProxy;

beforeEach(() => {
  proxy = new FakeProxy();
  vi.stubGlobal("fetch", proxy.fetch);
});

function open(path: string) {
  render(
    <MemoryRouter initialEntries={[path]}>
      <App />
    </MemoryRouter>,
  );
  return userEvent.setup();
}

describe("session", () => {
  it("requires signing in and then opens the requested page", async () => {
    proxy.isSignedIn = false;
    const user = open("/settings");
    await user.type(await screen.findByLabelText("Имя пользователя"), "admin");
    await user.type(screen.getByLabelText("Пароль"), "wrong");
    expect(screen.queryByRole("navigation")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Войти" }));
    expect((await screen.findByRole("alert")).textContent).toBe(
      "Неверное имя пользователя или пароль",
    );

    await user.clear(screen.getByLabelText("Пароль"));
    await user.type(screen.getByLabelText("Пароль"), "secret{Enter}");
    await screen.findByRole("heading", { name: "Настройки" });
  });

  it("ends on signing out", async () => {
    const user = open("/settings");
    await user.click(await screen.findByRole("button", { name: "Выйти" }));
    await screen.findByRole("heading", { name: "Вход" });
    expect(proxy.isSignedIn).toBe(false);
  });

  it("leads to signing in when the proxy has forgotten it", async () => {
    const user = open("/settings");
    await screen.findByLabelText("Лимит размера кэша");
    proxy.isSignedIn = false;
    await user.click(screen.getByRole("link", { name: "Журнал" }));
    await screen.findByRole("heading", { name: "Вход" });
  });

  it("reports an unavailable proxy", async () => {
    vi.stubGlobal("fetch", () => Promise.reject(new TypeError("Failed to fetch")));
    open("/");
    expect((await screen.findByRole("alert")).textContent).toContain(
      "Не удалось связаться с прокси",
    );
  });
});

describe("settings", () => {
  const save = () => screen.getByRole<HTMLButtonElement>("button", { name: "Сохранить" });
  const minDownloads = () => screen.getByLabelText<HTMLInputElement>(/^Минимум скачиваний/);

  it("are loaded, checked and saved", async () => {
    const user = open("/settings");
    const age = await screen.findByLabelText<HTMLInputElement>(/^Минимальный возраст/);
    expect(age.value).toBe("14");

    for (const invalid of ["3651", "1.5", "-1", " "]) {
      await user.clear(age);
      await user.type(age, invalid);
      expect(save().disabled, invalid).toBe(true);
    }
    screen.getByText(/Введите целое число от 0 до/);

    await user.clear(age);
    await user.type(age, "21");
    await user.click(screen.getByRole("checkbox"));
    await user.clear(minDownloads());
    await user.type(minDownloads(), "500");
    await user.click(save());
    await screen.findByText("Настройки сохранены");
    expect(proxy.settings).toEqual({
      minAgeDays: 21,
      cacheLimitGb: 200,
      downloadsFilterEnabled: true,
      minDownloads: 500,
    });
  });

  it("keep the saved M when the filter is switched off with an invalid one", async () => {
    proxy.settings.downloadsFilterEnabled = true;
    const user = open("/settings");
    await screen.findByRole("checkbox");
    await user.clear(minDownloads());
    expect(save().disabled).toBe(true);

    await user.click(screen.getByRole("checkbox"));
    expect(minDownloads().disabled).toBe(true);
    await user.click(save());
    await screen.findByText("Настройки сохранены");
    expect(proxy.settings).toMatchObject({ downloadsFilterEnabled: false, minDownloads: 100 });
    expect(minDownloads().value).toBe("100");
  });
});

describe("audit log", () => {
  const packages = () =>
    screen.getAllByRole("row").slice(1).map((row) => row.querySelector(".strong")?.textContent);

  it("loads older entries and filters", async () => {
    const entry = { at: "2026-12-23T10:00:00Z", version: "1.0.0", username: "admin" };
    proxy.audit = [
      { ...entry, id: 4, action: "revoke", package: "alpha" },
      { ...entry, id: 3, action: "approve", package: "beta" },
      { ...entry, id: 2, action: "approve", package: "alpha" },
      { ...entry, id: 1, action: "approve", package: "gamma" },
    ];
    const user = open("/audit-log");
    await user.click(await screen.findByRole("button", { name: "Показать ещё" }));
    await waitFor(() => expect(packages()).toEqual(["alpha", "beta", "alpha", "gamma"]));
    expect(screen.queryByRole("button", { name: "Показать ещё" })).toBeNull();

    await user.type(screen.getByLabelText("Название пакета"), "alp");
    await waitFor(() => expect(packages()).toEqual(["alpha", "alpha"]));
    await user.selectOptions(screen.getByLabelText("Действие"), "Отзыв");
    await waitFor(() => expect(packages()).toEqual(["alpha"]));
    await user.type(screen.getByLabelText("Название пакета"), "x");
    await screen.findByText("По этому фильтру записей нет.");
  });
});

describe("versions", () => {
  /** Package, version and status of the rows of a table; no status in the list of approvals. */
  const rows = (table: "hidden" | "approved") => {
    const element = screen.getAllByRole("table")[table === "hidden" ? 0 : 1];
    return within(element!)
      .getAllByRole("row")
      .slice(1)
      .map((row) =>
        [...row.querySelectorAll(".strong, .badge")].map((cell) => cell.textContent).join(" "),
      );
  };

  it("are approved and revoked", async () => {
    proxy.hidden = [hiddenPackage("alpha", ["2.0.0", "1.1.0", "1.0.0"]), hiddenPackage("beta", ["3.0.0"])];
    const user = open("/");
    await user.click(await screen.findByRole("button", { name: "Одобрить alpha 1.1.0" }));
    expect((await screen.findByRole("status")).textContent).toBe(
      "alpha 1.1.0 одобрена: npm может её установить. Версии 2.0.0, 1.0.0 по-прежнему скрыты.",
    );
    await waitFor(() =>
      expect(rows("hidden")).toEqual([
        "alpha 2.0.0 Скрыта",
        "alpha 1.1.0 Одобрена",
        "alpha 1.0.0 Скрыта",
        "beta 3.0.0 Скрыта",
      ]),
    );
    expect(rows("approved")).toEqual(["alpha 1.1.0"]);
    expect(screen.queryByRole("button", { name: "Одобрить alpha 1.1.0" })).toBeNull();

    await user.click(screen.getByRole("button", { name: "Отозвать alpha 1.1.0" }));
    await screen.findByText("Одобренных версий нет.");
    expect(rows("hidden")[1]).toBe("alpha 1.1.0 Скрыта");
    expect(screen.queryByRole("status")).toBeNull();
    expect(proxy.approvals).toEqual([]);
  });

  it("report the last and the only remaining hidden version", async () => {
    proxy.hidden = [hiddenPackage("alpha", ["2.0.0", "1.0.0"])];
    const user = open("/");
    await user.click(await screen.findByRole("button", { name: "Одобрить alpha 1.0.0" }));
    await screen.findByText(/Версия 2\.0\.0 по-прежнему скрыта\.$/);
    await waitFor(() => expect(rows("approved")).toEqual(["alpha 1.0.0"]));
    await user.click(screen.getByRole("button", { name: "Одобрить alpha 2.0.0" }));
    await screen.findByText(/Других скрытых версий у пакета нет\.$/);
  });

  it("show an error and the current lists when already approved elsewhere", async () => {
    proxy.hidden = [hiddenPackage("alpha", ["1.0.0"])];
    const user = open("/");
    const approve = await screen.findByRole("button", { name: "Одобрить alpha 1.0.0" });
    proxy.approvals = [{ package: "alpha", version: "1.0.0", ...DATES }];
    await user.click(approve);
    expect((await screen.findByRole("alert")).textContent).toContain("Версия уже одобрена");
    await waitFor(() => expect(rows("hidden")).toEqual(["alpha 1.0.0 Одобрена"]));
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("are shown in parts", async () => {
    const versions = Array.from({ length: 13 }, (_, index) => `1.0.${12 - index}`);
    proxy.hidden = [
      hiddenPackage("alpha", versions),
      ...Array.from({ length: 50 }, (_, index) => hiddenPackage(`other-${index}`, ["1.0.0"])),
    ];
    const user = open("/");
    await user.click(await screen.findByRole("button", { name: /ещё 3 версии alpha$/ }));
    expect(rows("hidden")).toHaveLength(13 + 49);
    await user.click(screen.getByRole("button", { name: "Показать ещё" }));
    await waitFor(() => expect(rows("hidden")).toHaveLength(13 + 50));
    expect(screen.queryByRole("button", { name: "Показать ещё" })).toBeNull();
  });

  it("may be absent", async () => {
    open("/");
    await screen.findByText("За последние 7 дней скрытых версий не было.");
    screen.getByText("Одобренных версий нет.");
  });

  it("may have no publication date", async () => {
    proxy.approvals = [{ package: "alpha", version: "1.0.0", ...DATES, publishedAt: null }];
    open("/");
    expect(await screen.findAllByText("неизвестно")).toHaveLength(2);
  });
});

describe("statistics", () => {
  const card = (title: string) =>
    screen.getByRole("region", { name: title }).textContent.replaceAll(/[\u00a0\u202f]/g, " ");

  it("follow the chosen period", async () => {
    const user = open("/stats");
    await screen.findByRole("table", { name: "Отдано пакетов по дням" });
    expect(card("Отдано из кэша")).toBe("Отдано из кэша25 %10 из 40");
    expect(card("Скрыто версий")).toBe("Скрыто версий46в 21 пакете");
    expect(card("Кэш занят сейчас")).toBe("Кэш занят сейчас37,4 ГБиз 200 ГБ");
    screen.getByText("За этот период заблокированных скачиваний нет.");
    screen.getByText("За этот период ничего не блокировалось.");

    await user.click(screen.getByRole("button", { name: "Всё время" }));
    const chart = await screen.findByRole("table", { name: "Заблокировано скачиваний по месяцам" });
    expect(within(chart).getAllByRole("row").map((row) => row.textContent)).toEqual([
      "2026-1120",
      "2026-128",
    ]);
    expect(card("Отдано из кэша")).toBe("Отдано из кэша80 %4 000 из 5 000");
    screen.getByRole("cell", { name: "alpha" });
  });
});
