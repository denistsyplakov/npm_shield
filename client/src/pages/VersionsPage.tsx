import { useEffect, useState } from "react";

import {
  type Approval,
  approveVersion,
  errorMessage,
  getApprovals,
  getHiddenVersions,
  type HiddenPackage,
  type HiddenPage,
  revokeApproval,
} from "../api";
import { formatAge, formatDate, formatNumber, type NounForms, plural } from "../format";

const PACKAGES_STEP = 50;
/** How many versions of a package are shown before the user asks for the rest. */
const VERSIONS_SHOWN = 10;

const VERSIONS: NounForms = ["версию", "версии", "версий"];

interface Lists {
  hidden: HiddenPage;
  approvals: Approval[];
}

interface VersionId {
  package: string;
  version: string;
}

async function loadLists(limit: number, signal?: AbortSignal): Promise<Lists> {
  const [hidden, approvals] = await Promise.all([
    getHiddenVersions(limit, signal),
    getApprovals(signal),
  ]);
  return { hidden, approvals };
}

export function VersionsPage() {
  const [lists, setLists] = useState<Lists>();
  const [limit, setLimit] = useState(PACKAGES_STEP);
  const [justApproved, setJustApproved] = useState<VersionId>();
  const [error, setError] = useState<string>();
  const [isPending, setIsPending] = useState(false);

  useEffect(() => {
    const controller = new AbortController();
    loadLists(PACKAGES_STEP, controller.signal).then(setLists, (error: unknown) => {
      if (!controller.signal.aborted) {
        setError(`Не удалось загрузить версии: ${errorMessage(error)}`);
      }
    });
    return () => controller.abort();
  }, []);

  async function reload(limit: number) {
    try {
      setLists(await loadLists(limit));
      setLimit(limit);
    } catch (error) {
      // An error of the action that led to reloading is more important.
      setError((previous) => previous ?? `Не удалось обновить списки: ${errorMessage(error)}`);
    }
  }

  async function approve(id: VersionId) {
    setIsPending(true);
    setError(undefined);
    setJustApproved(undefined);
    try {
      await approveVersion(id.package, id.version);
      setJustApproved(id);
    } catch (error) {
      setError(`Не удалось одобрить ${id.package} ${id.version}: ${errorMessage(error)}`);
    }
    // Also after a failure: the version may have been approved in another tab.
    await reload(limit);
    setIsPending(false);
  }

  async function revoke(id: VersionId) {
    setIsPending(true);
    setError(undefined);
    setJustApproved(undefined);
    try {
      await revokeApproval(id.package, id.version);
    } catch (error) {
      setError(`Не удалось отозвать ${id.package} ${id.version}: ${errorMessage(error)}`);
    }
    await reload(limit);
    setIsPending(false);
  }

  async function showMore() {
    setIsPending(true);
    setError(undefined);
    // The list may have shifted since it was loaded, so it is loaded anew and not continued.
    await reload(limit + PACKAGES_STEP);
    setIsPending(false);
  }

  return (
    <>
      <h1>Недавно скрытые версии</h1>
      <p className="subtitle">Эти версии были скрыты из запросов npm.</p>
      {justApproved && (
        <ApprovedMessage id={justApproved} packages={lists?.hidden.packages ?? []} />
      )}
      {error && (
        <p className="message message-error message-sticky" role="alert">
          {error}
        </p>
      )}
      {lists && (
        <>
          <HiddenTable
            packages={lists.hidden.packages}
            isPending={isPending}
            onApprove={(id) => void approve(id)}
          />
          {lists.hidden.hasMore && (
            <button
              type="button"
              className="button"
              disabled={isPending}
              onClick={() => void showMore()}
            >
              Показать ещё
            </button>
          )}
          <h2 className="next-section">Одобренные версии</h2>
          <p className="subtitle">Видны npm. После отзыва к версии снова применяются фильтры.</p>
          <ApprovalsTable
            approvals={lists.approvals}
            isPending={isPending}
            onRevoke={(id) => void revoke(id)}
          />
        </>
      )}
    </>
  );
}

function ApprovedMessage({ id, packages }: { id: VersionId; packages: HiddenPackage[] }) {
  const stillHidden = (packages.find((item) => item.package === id.package)?.versions ?? [])
    .filter(({ version, status }) => status === "hidden" && version !== id.version)
    .map(({ version }) => version);
  return (
    <p className="message message-success message-sticky" role="status">
      {id.package} {id.version} одобрена: npm может её установить. {describeHidden(stillHidden)}
    </p>
  );
}

function describeHidden(versions: string[]): string {
  if (versions.length === 0) {
    return "Других скрытых версий у пакета нет.";
  }
  if (versions.length === 1) {
    return `Версия ${versions[0]} по-прежнему скрыта.`;
  }
  const shown = versions.slice(0, VERSIONS_SHOWN).join(", ");
  const rest = versions.length - VERSIONS_SHOWN;
  return `Версии ${shown}${rest > 0 ? ` и ещё ${formatNumber(rest)}` : ""} по-прежнему скрыты.`;
}

interface HiddenTableProps {
  packages: HiddenPackage[];
  isPending: boolean;
  onApprove: (id: VersionId) => void;
}

function HiddenTable({ packages, isPending, onApprove }: HiddenTableProps) {
  if (packages.length === 0) {
    return <p className="panel empty">За последние 7 дней скрытых версий не было.</p>;
  }
  return (
    <div className="panel">
      <table className="table versions-table">
        <thead>
          <tr>
            <th>Пакет</th>
            <th>Версия</th>
            <th>Опубликована</th>
            <th>Возраст</th>
            <th>Статус</th>
            <th aria-label="Действие" />
          </tr>
        </thead>
        <tbody>
          {packages.map((item) => (
            <PackageRows
              key={item.package}
              item={item}
              isPending={isPending}
              onApprove={onApprove}
            />
          ))}
        </tbody>
      </table>
    </div>
  );
}

interface PackageRowsProps {
  item: HiddenPackage;
  isPending: boolean;
  onApprove: (id: VersionId) => void;
}

function PackageRows({ item, isPending, onApprove }: PackageRowsProps) {
  const [isExpanded, setIsExpanded] = useState(false);
  const versions = isExpanded ? item.versions : item.versions.slice(0, VERSIONS_SHOWN);
  const rest = item.versions.length - versions.length;
  return (
    <>
      {versions.map(({ version, publishedAt, status }) => (
        <tr key={version}>
          <VersionCells packageName={item.package} version={version} publishedAt={publishedAt} />
          <td>
            {status === "approved" ? (
              <span className="badge badge-green">Одобрена</span>
            ) : (
              <span className="badge badge-amber">Скрыта</span>
            )}
          </td>
          <td>
            {status === "hidden" && (
              <button
                type="button"
                className="button button-primary"
                aria-label={`Одобрить ${item.package} ${version}`}
                disabled={isPending}
                onClick={() => onApprove({ package: item.package, version })}
              >
                Одобрить
              </button>
            )}
          </td>
        </tr>
      ))}
      {rest > 0 && (
        <tr>
          <td colSpan={6}>
            <button type="button" className="link" onClick={() => setIsExpanded(true)}>
              Показать ещё {formatNumber(rest)} {plural(rest, VERSIONS)} {item.package}
            </button>
          </td>
        </tr>
      )}
    </>
  );
}

interface ApprovalsTableProps {
  approvals: Approval[];
  isPending: boolean;
  onRevoke: (id: VersionId) => void;
}

function ApprovalsTable({ approvals, isPending, onRevoke }: ApprovalsTableProps) {
  if (approvals.length === 0) {
    return <p className="panel empty">Одобренных версий нет.</p>;
  }
  return (
    <div className="panel">
      <table className="table versions-table">
        <thead>
          <tr>
            <th>Пакет</th>
            <th>Версия</th>
            <th>Опубликована</th>
            <th>Возраст</th>
            <th colSpan={2} aria-label="Действие" />
          </tr>
        </thead>
        <tbody>
          {approvals.map(({ package: packageName, version, publishedAt }) => (
            <tr key={`${packageName}@${version}`}>
              <VersionCells
                packageName={packageName}
                version={version}
                publishedAt={publishedAt}
              />
              <td colSpan={2}>
                <button
                  type="button"
                  className="button"
                  aria-label={`Отозвать ${packageName} ${version}`}
                  disabled={isPending}
                  onClick={() => onRevoke({ package: packageName, version })}
                >
                  Отозвать
                </button>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

interface VersionCellsProps {
  packageName: string;
  version: string;
  publishedAt: string | null;
}

function VersionCells({ packageName, version, publishedAt }: VersionCellsProps) {
  return (
    <>
      <td className="strong">{packageName}</td>
      <td className="strong">{version}</td>
      <td>{formatDate(publishedAt)}</td>
      <td>{formatAge(publishedAt)}</td>
    </>
  );
}
