import { type ReactNode, useEffect, useState } from "react";

import { errorMessage, getStats, type Period, type Stats, type TopBlocked } from "../api";
import { BarChart } from "../BarChart";
import { formatBytes, formatNumber, formatShare, type NounForms, plural } from "../format";

const PERIODS: readonly [Period, string][] = [
  ["7d", "7 дней"],
  ["30d", "30 дней"],
  ["all", "Всё время"],
];

/** After the preposition «в». */
const IN_PACKAGES: NounForms = ["пакете", "пакетах", "пакетах"];

export function StatsPage() {
  const [period, setPeriod] = useState<Period>("7d");
  /** Loaded numbers together with the period they describe. */
  const [loaded, setLoaded] = useState<{ stats: Stats; period: Period }>();
  const [error, setError] = useState<string>();

  useEffect(() => {
    const controller = new AbortController();
    getStats(period, controller.signal).then(
      (stats) => {
        setLoaded({ stats, period });
        setError(undefined);
      },
      (error: unknown) => {
        if (!controller.signal.aborted) {
          // Numbers of the previous period must not look like those of the new one.
          setLoaded(undefined);
          setError(errorMessage(error));
        }
      },
    );
    return () => controller.abort();
  }, [period]);

  return (
    <>
      <div className="stats-header">
        <h1>Статистика</h1>
        <div className="periods" role="group" aria-label="Период">
          {PERIODS.map(([value, label]) => (
            <button
              key={value}
              type="button"
              aria-pressed={value === period}
              onClick={() => setPeriod(value)}
            >
              {label}
            </button>
          ))}
        </div>
      </div>
      {error && (
        <p className="message message-error" role="alert">
          Не удалось загрузить статистику: {error}
        </p>
      )}
      {loaded && (
        <div className="stats" aria-busy={loaded.period !== period}>
          <Cards stats={loaded.stats} />
          <Charts stats={loaded.stats} period={loaded.period} />
          <h2>Чаще всего блокировались</h2>
          <TopBlockedTable packages={loaded.stats.topBlocked} />
        </div>
      )}
    </>
  );
}

function Cards({ stats }: { stats: Stats }) {
  const { served, servedFromCache, fetched, hidden, blocked, cache } = stats;
  const usedPercent = Math.min(100, (cache.usedBytes / cache.limitBytes) * 100);
  return (
    <div className="cards">
      <Card title="Отдано пакетов" value={formatNumber(served.count)}>
        {formatBytes(served.bytes)}
      </Card>
      <Card title="Отдано из кэша" value={formatShare(servedFromCache.count, served.count)}>
        {formatNumber(servedFromCache.count)} из {formatNumber(served.count)}
      </Card>
      <Card title="Скачано из npm" value={formatNumber(fetched.count)}>
        {formatBytes(fetched.bytes)}
      </Card>
      <Card title="Скрыто версий" value={formatNumber(hidden.versions)}>
        в {formatNumber(hidden.packages)} {plural(hidden.packages, IN_PACKAGES)}
      </Card>
      <Card title="Заблокировано скачиваний" value={formatNumber(blocked.count)}>
        прямые запросы скрытых версий
      </Card>
      <Card title="Кэш занят сейчас" value={formatBytes(cache.usedBytes)}>
        из {formatBytes(cache.limitBytes)}
        <span className="meter" aria-hidden="true">
          <span style={{ width: `${usedPercent}%` }} />
        </span>
      </Card>
    </div>
  );
}

interface CardProps {
  title: string;
  value: string;
  children: ReactNode;
}

function Card({ title, value, children }: CardProps) {
  return (
    <section className="panel card" aria-label={title}>
      <p>{title}</p>
      <p className="card-value">{value}</p>
      <p className="card-details">{children}</p>
    </section>
  );
}

function Charts({ stats: { series }, period }: { stats: Stats; period: Period }) {
  const unit = period === "all" ? "по месяцам" : "по дням";
  return (
    <div className="charts">
      <BarChart
        title={`Отдано пакетов ${unit}`}
        emptyText="За этот период пакеты не отдавались."
        points={series.map(({ bucket, served }) => ({ bucket, value: served }))}
      />
      <BarChart
        title={`Заблокировано скачиваний ${unit}`}
        emptyText="За этот период заблокированных скачиваний нет."
        points={series.map(({ bucket, blocked }) => ({ bucket, value: blocked }))}
      />
    </div>
  );
}

function TopBlockedTable({ packages }: { packages: TopBlocked[] }) {
  if (packages.length === 0) {
    return <p className="panel empty">За этот период ничего не блокировалось.</p>;
  }
  return (
    <div className="panel">
      <table className="table top-blocked-table">
        <thead>
          <tr>
            <th>Пакет</th>
            <th>Скрыто версий</th>
            <th>Заблокировано скачиваний</th>
          </tr>
        </thead>
        <tbody>
          {packages.map((item) => (
            <tr key={item.package}>
              <td className="strong">{item.package}</td>
              <td>{formatNumber(item.hiddenVersions)}</td>
              <td>{formatNumber(item.blockedDownloads)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
