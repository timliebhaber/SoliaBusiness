import { useEffect, useState } from "react";
import { api } from "../lib/api";
import { useStore } from "../lib/store";
import { useToast } from "../lib/toast";
import { formatCents } from "../lib/format";
import type { MonthBucket } from "../lib/types";

const PLOT_HEIGHT = 110;
const LABEL_HEIGHT = 30;
const CHART_HEIGHT = PLOT_HEIGHT + LABEL_HEIGHT + 44;

function monthDate(month: string): Date {
  return new Date(`${month}-15T12:00:00`);
}

function shortMonth(month: string): string {
  return monthDate(month).toLocaleDateString("de-DE", { month: "short" }).replace(".", "");
}

function longMonth(month: string): string {
  return monthDate(month).toLocaleDateString("de-DE", { month: "long", year: "numeric" });
}

function barHeight(cents: number, max: number): number {
  return cents === 0 ? 3 : Math.max(8, (cents / max) * PLOT_HEIGHT);
}

/** Netto-Rechnungssummen eines Kunden über die letzten zwölf Monate. */
export function RevenueChart({ customerId }: { customerId: number }) {
  const { version } = useStore();
  const toast = useToast();
  const [data, setData] = useState<MonthBucket[] | null>(null);
  const [hover, setHover] = useState<number | null>(null);

  useEffect(() => {
    let cancelled = false;
    api
      .customerRevenue(customerId)
      .then((result) => {
        if (!cancelled) setData(result);
      })
      .catch((error) => toast.error(error, "Umsatz konnte nicht geladen werden"));
    return () => {
      cancelled = true;
    };
  }, [customerId, version, toast]);

  if (!data) {
    return (
      <div className="card revenue-card">
        <div className="center-fill" style={{ height: CHART_HEIGHT }}>
          <span className="spin" />
        </div>
      </div>
    );
  }

  const total = data.reduce((sum, m) => sum + m.cents, 0);
  const invoiceCount = data.reduce((sum, m) => sum + m.invoices, 0);
  const max = Math.max(1, ...data.map((m) => m.cents));
  const active = hover ?? data.length - 1;
  const month = data[active];

  return (
    <div className="card revenue-card">
      <div className="card-head" style={{ marginBottom: 12 }}>
        <div className="card-title">Umsatz pro Monat</div>
        <span className="spacer" />
        <span style={{ fontSize: 13, color: "var(--text-muted)" }}>
          Letzte 12 Monate{" "}
          <strong style={{ color: "var(--text)" }}>{formatCents(total)}</strong> netto ·{" "}
          {invoiceCount} {invoiceCount === 1 ? "Rechnung" : "Rechnungen"}
        </span>
      </div>

      {total === 0 ? (
        <div className="muted-text">
          In den letzten zwölf Monaten wurde für diesen Kunden noch nichts abgerechnet.
        </div>
      ) : (
        <div
          className="bars"
          style={{ height: CHART_HEIGHT }}
          onMouseLeave={() => setHover(null)}
        >
          {data.map((m, index) => (
            <div
              key={m.month}
              className={`bar-col ${index === active ? "active" : ""}`}
              onMouseEnter={() => setHover(index)}
            >
              <div
                className={`bar ${m.cents === 0 ? "zero" : ""}`}
                style={{ height: barHeight(m.cents, max) }}
              />
              <span className="bar-label">{shortMonth(m.month)}</span>
            </div>
          ))}
          {month ? (
            <div
              className="chart-tip"
              style={{
                // Der Tooltip wandert anteilig mit, damit er an den Rändern
                // nicht aus der schmalen Karte ragt.
                left: `${((active + 0.5) / data.length) * 100}%`,
                transform: `translate(-${((active + 0.5) / data.length) * 100}%, -100%)`,
                top: Math.max(
                  30,
                  CHART_HEIGHT - LABEL_HEIGHT - barHeight(month.cents, max) - 22,
                ),
              }}
            >
              <strong>{formatCents(month.cents)}</strong> netto
              {month.invoices > 0 ? (
                <>
                  <span className="sep">|</span>
                  {month.invoices} {month.invoices === 1 ? "Rechnung" : "Rechnungen"}
                </>
              ) : null}
              <span className="sep">|</span>
              {longMonth(month.month)}
            </div>
          ) : null}
        </div>
      )}
    </div>
  );
}
