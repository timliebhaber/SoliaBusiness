import { useState, type KeyboardEvent, type ReactNode } from "react";
import { IconChevron } from "./icons";

export function CardHead({
  title,
  action,
  onAction,
  children,
}: {
  title: string;
  action?: string;
  onAction?: () => void;
  children?: ReactNode;
}) {
  return (
    <div className="card-head">
      <div className="card-title">{title}</div>
      {children}
      {onAction ? (
        <>
          <span className="spacer" />
          <button className="icon-round" title={action} aria-label={action} onClick={onAction}>
            <IconChevron />
          </button>
        </>
      ) : null}
    </div>
  );
}

export type BarItem = { key: string; label: string; value: number; tip: ReactNode };

/**
 * Schraffierte Säulen; hervorgehoben ist die überfahrene, sonst die gewählte
 * bzw. die letzte Säule. Mit `onSelect` sind die Säulen anklickbar. Negative
 * Werte hängen rot unter der Nulllinie.
 */
export function Bars({
  items,
  minMax = 1,
  selected,
  onSelect,
  tone,
}: {
  items: BarItem[];
  minMax?: number;
  selected?: number;
  onSelect?: (index: number) => void;
  tone?: "red";
}) {
  const [hover, setHover] = useState<number | null>(null);
  const top = Math.max(0, ...items.map((d) => d.value));
  const bottom = Math.max(0, ...items.map((d) => -d.value));
  const range = Math.max(minMax, top + bottom);
  const active = hover ?? selected ?? items.length - 1;
  const item = items[active];
  const plotHeight = 180;
  const barHeight = (value: number) =>
    value === 0 ? 3 : Math.max(8, (Math.abs(value) / range) * plotHeight);
  // Platz unter der Nulllinie; ohne negative Werte steht sie ganz unten.
  const below = bottom > 0 ? barHeight(bottom) : 0;

  return (
    <div className={`bars ${tone ?? ""}`} onMouseLeave={() => setHover(null)}>
      {items.map((d, index) => (
        <div
          key={d.key}
          className={`bar-col ${index === active ? "active" : ""}`}
          onMouseEnter={() => setHover(index)}
          {...(onSelect
            ? {
                role: "button",
                tabIndex: 0,
                "aria-label": d.label,
                "aria-pressed": index === selected,
                onClick: () => onSelect(index),
                onKeyDown: (event: KeyboardEvent) => {
                  if (event.key === "Enter" || event.key === " ") {
                    event.preventDefault();
                    onSelect(index);
                  }
                },
              }
            : {})}
        >
          {d.value >= 0 ? (
            <div
              className={`bar ${d.value === 0 ? "zero" : ""}`}
              style={{ height: barHeight(d.value) }}
            />
          ) : null}
          {below > 0 ? (
            <div className="bar-below" style={{ height: below }}>
              {d.value < 0 ? (
                <div className="bar negative" style={{ height: barHeight(d.value) }} />
              ) : null}
            </div>
          ) : null}
          <span className="bar-label">{d.label}</span>
        </div>
      ))}
      {item ? (
        <div
          className="chart-tip"
          style={{
            // Wandert anteilig mit, damit er an den Rändern in der Karte bleibt.
            left: `${((active + 0.5) / items.length) * 100}%`,
            transform: `translate(-${((active + 0.5) / items.length) * 100}%, -100%)`,
            top: Math.max(26, 220 - 30 - below - (item.value < 0 ? 0 : barHeight(item.value)) - 22),
          }}
        >
          {item.tip}
        </div>
      ) : null}
    </div>
  );
}

export function monthDate(month: string): Date {
  const [year = 1970, mon = 1] = month.split("-").map(Number);
  return new Date(year, mon - 1, 1, 12);
}
