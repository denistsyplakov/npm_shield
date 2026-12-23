import { useEffect, useState } from "react";

import { type AuditFilter, type AuditPage, errorMessage, getAuditLog } from "../api";
import { formatDateTime } from "../format";

const TYPING_DELAY_MS = 300;

/** Loaded entries together with the filter they match. */
interface Log extends AuditPage {
  filter: AuditFilter;
}

export function AuditLogPage() {
  const [packageText, setPackageText] = useState("");
  const [filter, setFilter] = useState<AuditFilter>({ package: "", action: "" });
  const [log, setLog] = useState<Log>();
  const [error, setError] = useState<string>();
  const [isLoadingMore, setIsLoadingMore] = useState(false);

  useEffect(() => {
    const name = packageText.trim();
    const timer = setTimeout(
      () => setFilter((filter) => (filter.package === name ? filter : { ...filter, package: name })),
      TYPING_DELAY_MS,
    );
    return () => clearTimeout(timer);
  }, [packageText]);

  useEffect(() => {
    const controller = new AbortController();
    getAuditLog(filter, undefined, controller.signal).then(
      (page) => {
        setLog({ ...page, filter });
        setError(undefined);
      },
      (error: unknown) => {
        if (!controller.signal.aborted) {
          // Entries of the previous filter must not look like the result of the new one.
          setLog(undefined);
          setError(errorMessage(error));
        }
      },
    );
    return () => controller.abort();
  }, [filter]);

  async function loadMore({ filter, entries }: Log) {
    setIsLoadingMore(true);
    setError(undefined);
    try {
      const page = await getAuditLog(filter, entries.at(-1)?.id);
      // The filter may have changed while the entries were loading.
      setLog((log) =>
        log?.filter === filter
          ? { ...page, filter, entries: [...log.entries, ...page.entries] }
          : log,
      );
    } catch (error) {
      setError(errorMessage(error));
    } finally {
      setIsLoadingMore(false);
    }
  }

  return (
    <>
      <h1>Журнал действий</h1>
      <p className="subtitle">Все одобрения и отзывы версий. Записи нельзя изменить или удалить.</p>
      <div className="filters">
        <input
          className="input audit-package"
          type="search"
          placeholder="Название пакета"
          aria-label="Название пакета"
          value={packageText}
          onChange={(event) => setPackageText(event.target.value)}
        />
        <select
          className="input audit-action"
          aria-label="Действие"
          value={filter.action}
          onChange={(event) =>
            setFilter({ ...filter, action: event.target.value as AuditFilter["action"] })
          }
        >
          <option value="">Все действия</option>
          <option value="approve">Одобрение</option>
          <option value="revoke">Отзыв</option>
        </select>
      </div>
      {log && <AuditTable log={log} />}
      {error && (
        <p className="message message-error" role="alert">
          Не удалось загрузить журнал: {error}
        </p>
      )}
      {log?.hasMore && (
        <button
          type="button"
          className="button"
          disabled={isLoadingMore}
          onClick={() => void loadMore(log)}
        >
          Показать ещё
        </button>
      )}
    </>
  );
}

function AuditTable({ log: { entries, filter } }: { log: Log }) {
  if (entries.length === 0) {
    const isFiltered = filter.package !== "" || filter.action !== "";
    return (
      <p className="panel empty">
        {isFiltered ? "По этому фильтру записей нет." : "Одобрений и отзывов ещё не было."}
      </p>
    );
  }
  return (
    <div className="panel">
      <table className="table audit-table">
        <thead>
          <tr>
            <th>Время</th>
            <th>Действие</th>
            <th>Пакет</th>
            <th>Версия</th>
            <th>Пользователь</th>
          </tr>
        </thead>
        <tbody>
          {entries.map((entry) => (
            <tr key={entry.id}>
              <td>{formatDateTime(entry.at)}</td>
              <td>
                {entry.action === "approve" ? (
                  <span className="badge badge-green">Одобрение</span>
                ) : (
                  <span className="badge badge-amber">Отзыв</span>
                )}
              </td>
              <td className="strong">{entry.package}</td>
              <td className="strong">{entry.version}</td>
              <td>{entry.username}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
