import { useState } from "react";

import { formatNumber } from "./format";

/** Sizes in the units of the view box; one unit is a pixel at the full width of the page. */
const WIDTH = 438;
const HEIGHT = 196;
const PLOT = { left: 59, right: 419, top: 29, bottom: 159 };
const PLOT_WIDTH = PLOT.right - PLOT.left;
const PLOT_HEIGHT = PLOT.bottom - PLOT.top;
const MAX_BAR_WIDTH = 24;
const BAR_RADIUS = 4;
const INTERVALS = 3;

const compactFormat = new Intl.NumberFormat("ru-RU", { notation: "compact" });

export interface BarChartPoint {
  /** `YYYY-MM-DD` or `YYYY-MM`. */
  bucket: string;
  value: number;
}

interface BarChartProps {
  title: string;
  /** Shown instead of the bars when all values are zero. */
  emptyText: string;
  points: BarChartPoint[];
}

/** Values by day or by month. */
export function BarChart({ title, emptyText, points }: BarChartProps) {
  const [hovered, setHovered] = useState<number>();

  const max = Math.max(0, ...points.map(({ value }) => value));
  const step = axisStep(max);
  const slot = PLOT_WIDTH / points.length;
  const barWidth = Math.min(MAX_BAR_WIDTH, Math.max(slot - 2, slot * 0.6));
  const isMonthly = points[0]?.bucket.length === 7;
  const labelEvery = Math.ceil((isMonthly ? 56 : 40) / slot);
  const maxIndex = points.findIndex(({ value }) => value === max);

  const centerOf = (index: number) => PLOT.left + slot * (index + 0.5);
  const topOf = (value: number) =>
    PLOT.bottom - (value === 0 ? 0 : Math.max(1, (value / (step * INTERVALS)) * PLOT_HEIGHT));

  const hoveredPoint = hovered === undefined ? undefined : points[hovered];
  return (
    <section className="panel chart">
      <h2>{title}</h2>
      {max === 0 ? (
        <p className="chart-empty">{emptyText}</p>
      ) : (
        <div className="chart-plot" onPointerLeave={() => setHovered(undefined)}>
          <svg viewBox={`0 0 ${WIDTH} ${HEIGHT}`} aria-hidden="true">
            {Array.from({ length: INTERVALS + 1 }, (_, index) => {
              const y = PLOT.bottom - (PLOT_HEIGHT / INTERVALS) * index;
              return (
                <g key={index}>
                  <line className="chart-grid" x1={PLOT.left} x2={PLOT.right} y1={y} y2={y} />
                  <text x={PLOT.left - 8} y={y + 4} textAnchor="end">
                    {formatTick(step * index, step)}
                  </text>
                </g>
              );
            })}
            {points.map(({ bucket, value }, index) => (
              <g key={bucket}>
                {value > 0 && (
                  <path
                    className="chart-bar"
                    d={barPath(centerOf(index) - barWidth / 2, topOf(value), barWidth)}
                  />
                )}
                {/* Counted from the end, so that the current day or month always has a label. */}
                {(points.length - 1 - index) % labelEvery === 0 && (
                  <text x={centerOf(index)} y={PLOT.bottom + 20} textAnchor="middle">
                    {formatBucket(bucket)}
                  </text>
                )}
                <rect
                  className="chart-target"
                  x={PLOT.left + slot * index}
                  y={PLOT.top}
                  width={slot}
                  height={PLOT_HEIGHT}
                  onPointerEnter={() => setHovered(index)}
                />
              </g>
            ))}
            <text
              className="chart-max"
              x={centerOf(maxIndex)}
              y={topOf(max) - 11}
              textAnchor="middle"
            >
              {formatNumber(max)}
            </text>
          </svg>
          {hovered !== undefined && hoveredPoint && (
            <div
              className="chart-tooltip"
              style={{
                left: `clamp(56px, ${(centerOf(hovered) / WIDTH) * 100}%, 100% - 56px)`,
                top: `${(topOf(hoveredPoint.value) / HEIGHT) * 100}%`,
              }}
            >
              <span className="strong">{formatNumber(hoveredPoint.value)}</span>
              <span>{hoveredPoint.bucket.split("-").reverse().join(".")}</span>
            </div>
          )}
          <div className="visually-hidden">
            <table aria-label={title}>
              <tbody>
                {points.map(({ bucket, value }) => (
                  <tr key={bucket}>
                    <th scope="row">{bucket}</th>
                    <td>{formatNumber(value)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      )}
    </section>
  );
}

/** The smallest round whole step with which the axis covers `max`. */
function axisStep(max: number): number {
  const least = Math.max(1, max / INTERVALS);
  const power = 10 ** Math.floor(Math.log10(least));
  return ([1, 2, 4, 5].find((factor) => factor * power >= least) ?? 10) * power;
}

function formatTick(value: number, step: number): string {
  // Longer numbers do not fit to the left of the axis.
  return step >= 100_000 ? compactFormat.format(value) : formatNumber(value);
}

/** `17.12` for a day, `12.2026` for a month. */
function formatBucket(bucket: string): string {
  const [year, month, day] = bucket.split("-");
  return day === undefined ? `${month}.${year}` : `${day}.${month}`;
}

/** A bar with a rounded top that stands on the axis. */
function barPath(x: number, y: number, width: number): string {
  const radius = Math.min(BAR_RADIUS, width / 2, PLOT.bottom - y);
  return [
    `M${x} ${PLOT.bottom}V${y + radius}`,
    `q0 ${-radius} ${radius} ${-radius}`,
    `h${width - 2 * radius}`,
    `q${radius} 0 ${radius} ${radius}`,
    `V${PLOT.bottom}z`,
  ].join("");
}
