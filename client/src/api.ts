/** Client of the proxy API. */

const ROOT = "/-/api";

export interface Settings {
  minAgeDays: number;
  cacheLimitGb: number;
  downloadsFilterEnabled: boolean;
  minDownloads: number;
}

export type AuditAction = "approve" | "revoke";

export interface AuditEntry {
  id: number;
  /** ISO 8601, UTC. */
  at: string;
  action: AuditAction;
  package: string;
  version: string;
  username: string;
}

export interface AuditFilter {
  /** Part of a package name; empty for all packages. */
  package: string;
  /** Empty for all actions. */
  action: AuditAction | "";
}

export interface AuditPage {
  entries: AuditEntry[];
  hasMore: boolean;
}

export interface HiddenVersion {
  version: string;
  publishedAt: string | null;
  status: "hidden" | "approved";
}

export interface HiddenPackage {
  package: string;
  /** Newest first. */
  versions: HiddenVersion[];
}

export interface HiddenPage {
  /** The most recently requested first. */
  packages: HiddenPackage[];
  hasMore: boolean;
}

export interface Approval {
  package: string;
  version: string;
  publishedAt: string | null;
  approvedAt: string;
}

export type Period = "7d" | "30d" | "all";

export interface SeriesPoint {
  /** `YYYY-MM-DD`, or `YYYY-MM` for all time. */
  bucket: string;
  served: number;
  blocked: number;
}

export interface TopBlocked {
  package: string;
  hiddenVersions: number;
  blockedDownloads: number;
}

export interface Stats {
  served: { count: number; bytes: number };
  servedFromCache: { count: number };
  fetched: { count: number; bytes: number };
  hidden: { versions: number; packages: number };
  blocked: { count: number };
  cache: { usedBytes: number; limitBytes: number };
  series: SeriesPoint[];
  topBlocked: TopBlocked[];
}

/** A failed request. The message is meant for the user. */
export class ApiError extends Error {
  /** `null` if the proxy did not answer. */
  readonly status: number | null;

  constructor(status: number | null, message: string) {
    super(message);
    this.status = status;
  }
}

export function errorMessage(error: unknown): string {
  return error instanceof ApiError ? error.message : "Непредвиденная ошибка";
}

const sessionEndListeners = new Set<() => void>();

/** Calls `listener` when the proxy answers that there is no session. Returns the unsubscriber. */
export function onSessionEnd(listener: () => void): () => void {
  sessionEndListeners.add(listener);
  return () => {
    sessionEndListeners.delete(listener);
  };
}

interface RequestOptions {
  query?: Record<string, string | number | undefined>;
  body?: unknown;
  signal?: AbortSignal;
}

async function send(
  method: string,
  path: string,
  { query = {}, body, signal }: RequestOptions = {},
): Promise<Response> {
  const params = new URLSearchParams();
  for (const [name, value] of Object.entries(query)) {
    if (value !== undefined && value !== "") {
      params.set(name, String(value));
    }
  }
  const url = `${ROOT}${path}${params.size > 0 ? `?${params}` : ""}`;

  let response: Response;
  try {
    response = await fetch(url, {
      method,
      signal,
      ...(body !== undefined && {
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      }),
    });
  } catch (error) {
    if (signal?.aborted) {
      throw error;
    }
    throw new ApiError(null, "Не удалось связаться с прокси");
  }
  if (!response.ok) {
    throw new ApiError(response.status, await readError(response));
  }
  return response;
}

async function readError(response: Response): Promise<string> {
  const body = (await response.json().catch(() => null)) as { error?: string } | null;
  return body?.error ?? `Прокси ответил ошибкой ${response.status}`;
}

/** A request that needs a session. */
async function request(
  method: string,
  path: string,
  options?: RequestOptions,
): Promise<Response> {
  try {
    return await send(method, path, options);
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) {
      sessionEndListeners.forEach((listener) => listener());
    }
    throw error;
  }
}

async function requestJson<T>(
  method: string,
  path: string,
  options?: RequestOptions,
): Promise<T> {
  const response = await request(method, path, options);
  return (await response.json()) as T;
}

export async function signIn(username: string, password: string): Promise<void> {
  // Here 401 means wrong credentials, not the end of a session.
  await send("POST", "/session", { body: { username, password } });
}

/** Fails with status 401 if there is no session. */
export async function checkSession(signal?: AbortSignal): Promise<void> {
  await request("GET", "/session", { signal });
}

export async function signOut(): Promise<void> {
  await request("DELETE", "/session");
}

/** The first `limit` packages. */
export function getHiddenVersions(limit: number, signal?: AbortSignal): Promise<HiddenPage> {
  return requestJson("GET", "/hidden-versions", { query: { limit }, signal });
}

export async function getApprovals(signal?: AbortSignal): Promise<Approval[]> {
  const { approvals } = await requestJson<{ approvals: Approval[] }>("GET", "/approvals", {
    signal,
  });
  return approvals;
}

export async function approveVersion(packageName: string, version: string): Promise<void> {
  await request("POST", "/approvals", { body: { package: packageName, version } });
}

export async function revokeApproval(packageName: string, version: string): Promise<void> {
  await request("DELETE", "/approvals", { query: { package: packageName, version } });
}

export function getStats(period: Period, signal?: AbortSignal): Promise<Stats> {
  return requestJson("GET", "/stats", { query: { period }, signal });
}

export function getSettings(signal?: AbortSignal): Promise<Settings> {
  return requestJson("GET", "/settings", { signal });
}

/** Returns the saved values. */
export function saveSettings(settings: Settings): Promise<Settings> {
  return requestJson("PUT", "/settings", { body: settings });
}

/** The newest entries, or those older than the entry `before`. */
export function getAuditLog(
  filter: AuditFilter,
  before?: number,
  signal?: AbortSignal,
): Promise<AuditPage> {
  return requestJson("GET", "/audit-log", { query: { ...filter, before }, signal });
}
