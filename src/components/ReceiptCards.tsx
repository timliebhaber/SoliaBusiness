import { useMemo, useState } from "react";
import { api } from "../lib/api";
import { useStore } from "../lib/store";
import { useToast } from "../lib/toast";
import { formatCents, formatDate } from "../lib/format";
import type { Receipt } from "../lib/types";
import { Bars, CardHead, monthDate } from "./Bars";

function monthKey(year: number, month0: number): string {
  const date = new Date(year, month0, 1, 12);
  return `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, "0")}`;
}

function longMonth(month: string): string {
  return monthDate(month).toLocaleDateString("de-DE", { month: "long", year: "numeric" });
}

/** Zahlungseingänge je Monat (netto, vergleichbar mit dem Umsatz) und die einzelnen Eingänge des gewählten Monats. */
export function ReceiptCards({ receipts, synced }: { receipts: Receipt[]; synced: boolean }) {
  const { refresh } = useStore();
  const toast = useToast();
  // null = die letzten zwölf Monate, sonst ein Kalenderjahr
  const [year, setYear] = useState<number | null>(null);
  const [picked, setPicked] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);

  const years = useMemo(
    () => [...new Set(receipts.map((r) => Number(r.date.slice(0, 4))))].sort((a, b) => a - b),
    [receipts],
  );

  const totals = useMemo(() => {
    const map = new Map<string, { cents: number; count: number }>();
    for (const receipt of receipts) {
      if (!receipt.counted) continue;
      const key = receipt.date.slice(0, 7);
      const entry = map.get(key) ?? { cents: 0, count: 0 };
      map.set(key, { cents: entry.cents + receipt.netCents, count: entry.count + 1 });
    }
    return map;
  }, [receipts]);

  const now = new Date();
  const thisMonth = monthKey(now.getFullYear(), now.getMonth());
  const lastMonth = monthKey(now.getFullYear(), now.getMonth() - 1);
  const months = Array.from({ length: 12 }, (_, i) =>
    year === null ? monthKey(now.getFullYear(), now.getMonth() - 11 + i) : monthKey(year, i),
  );
  const amount = (month: string) => totals.get(month)?.cents ?? 0;

  // Ohne eigene Auswahl steht der jüngste Monat mit Eingängen im Fokus.
  const month =
    picked && months.includes(picked)
      ? picked
      : ([...months].reverse().find((m) => amount(m) > 0) ?? months[months.length - 1] ?? thisMonth);
  const inMonth = receipts.filter((r) => r.date.startsWith(month));

  const toggle = async (receipt: Receipt) => {
    setBusy(receipt.id);
    try {
      await api.setReceiptCounted(receipt.id, !receipt.counted);
      refresh();
    } catch (error) {
      toast.error(error, "Eingang konnte nicht geändert werden");
    } finally {
      setBusy(null);
    }
  };

  return (
    <>
      <div className="card span-2">
        <CardHead title="Eingänge">
          <span className="spacer" />
          {years.length > 0 ? (
            <div className="segmented">
              <button aria-pressed={year === null} onClick={() => setYear(null)}>
                12 Monate
              </button>
              {years.map((y) => (
                <button key={y} aria-pressed={year === y} onClick={() => setYear(y)}>
                  {y}
                </button>
              ))}
            </div>
          ) : null}
        </CardHead>
        {receipts.length === 0 ? (
          <div className="muted-text">
            {synced
              ? "In SevDesk sind keine Zahlungseingänge vorhanden."
              : "Noch nicht mit SevDesk abgeglichen."}
          </div>
        ) : (
          <>
            <div className="kpi-cols">
              <div className="kpi strong">
                <div className="label">Dieser Monat</div>
                <div className="value">{formatCents(amount(thisMonth))}</div>
              </div>
              <div className="kpi">
                <div className="label">Vormonat</div>
                <div className="value">{formatCents(amount(lastMonth))}</div>
              </div>
              <div className="kpi">
                <div className="label">{year === null ? "Letzte 12 Monate" : `Jahr ${year}`}</div>
                <div className="value">
                  {formatCents(months.reduce((sum, m) => sum + amount(m), 0))}
                </div>
              </div>
            </div>
            <Bars
              selected={months.indexOf(month)}
              onSelect={(index) => setPicked(months[index] ?? null)}
              items={months.map((m) => {
                const count = totals.get(m)?.count ?? 0;
                return {
                  key: m,
                  label: monthDate(m)
                    .toLocaleDateString("de-DE", { month: "short" })
                    .replace(/\.$/, ""),
                  value: amount(m),
                  tip: (
                    <>
                      <strong>{formatCents(amount(m))}</strong> netto
                      <span className="sep">|</span>
                      {longMonth(m)}
                      {count > 0 ? ` · ${count} ${count === 1 ? "Eingang" : "Eingänge"}` : ""}
                    </>
                  ),
                };
              })}
            />
          </>
        )}
      </div>

      <div className="card receipt-list">
        <CardHead title={longMonth(month)}>
          <span className="spacer" />
          <span className="delta">{formatCents(amount(month))} netto</span>
        </CardHead>
        {inMonth.length === 0 ? (
          <div className="muted-text">Keine Eingänge in diesem Monat.</div>
        ) : (
          <div className="receipt-scroll">
            {inMonth.map((receipt) => (
              <label
                key={receipt.id}
                className={`list-row ${receipt.counted ? "" : "ignored"}`}
                title={receipt.counted ? "Zählt als Einnahme" : "Zählt nicht als Einnahme"}
              >
                <input
                  type="checkbox"
                  checked={receipt.counted}
                  disabled={busy === receipt.id}
                  onChange={() => void toggle(receipt)}
                />
                <div className="grow">
                  <div className="primary truncate">{receipt.payer ?? "Unbekannt"}</div>
                  <div className="secondary truncate">
                    {formatDate(receipt.date)}
                    {receipt.purpose ? ` · ${receipt.purpose}` : ""}
                  </div>
                </div>
                <span className="numeric amount">{formatCents(receipt.cents)}</span>
              </label>
            ))}
          </div>
        )}
        <div className="muted-text receipt-hint">
          Einzelbeträge brutto wie auf dem Kontoauszug, Summen netto ohne 19 % USt. Nur Eingänge
          mit Häkchen zählen als Einnahme.
        </div>
      </div>
    </>
  );
}
