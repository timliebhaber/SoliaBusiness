import { useMemo, useState } from "react";
import { api } from "../lib/api";
import { useStore } from "../lib/store";
import { useToast } from "../lib/toast";
import { formatCents, formatDate } from "../lib/format";
import type { Payment } from "../lib/types";
import { Bars, CardHead, monthDate } from "./Bars";

function monthKey(year: number, month0: number): string {
  const date = new Date(year, month0, 1, 12);
  return `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, "0")}`;
}

function longMonth(month: string): string {
  return monthDate(month).toLocaleDateString("de-DE", { month: "long", year: "numeric" });
}

/** Netto-Summe der gezählten Zahlungen und ihre Anzahl je Monat („YYYY-MM“). */
export function monthTotals(payments: Payment[]): Map<string, { cents: number; count: number }> {
  const map = new Map<string, { cents: number; count: number }>();
  for (const payment of payments) {
    if (!payment.counted) continue;
    const key = payment.date.slice(0, 7);
    const entry = map.get(key) ?? { cents: 0, count: 0 };
    map.set(key, { cents: entry.cents + payment.netCents, count: entry.count + 1 });
  }
  return map;
}

/** Die letzten zwölf Monate, ältester zuerst. */
export function lastMonths(): string[] {
  const now = new Date();
  return Array.from({ length: 12 }, (_, i) =>
    monthKey(now.getFullYear(), now.getMonth() - 11 + i),
  );
}

const KINDS = {
  in: {
    title: "Eingänge",
    one: "Eingang",
    many: "Eingänge",
    counts: "Einnahme",
    tone: undefined,
    hint: "Einzelbeträge brutto wie auf dem Kontoauszug, Summen netto ohne 19 % USt.",
  },
  out: {
    title: "Ausgänge",
    one: "Ausgang",
    many: "Ausgänge",
    counts: "Betriebsausgabe",
    tone: "red",
    hint: "Einzelbeträge brutto wie auf dem Kontoauszug, Summen netto, soweit ein Beleg die USt. ausweist.",
  },
} as const;

/** Zahlungen einer Richtung je Monat und einzeln für den gewählten Monat. */
export function PaymentCards({
  kind,
  payments,
  synced,
}: {
  kind: keyof typeof KINDS;
  payments: Payment[];
  synced: boolean;
}) {
  const text = KINDS[kind];
  const { refresh } = useStore();
  const toast = useToast();
  // null = die letzten zwölf Monate, sonst ein Kalenderjahr
  const [year, setYear] = useState<number | null>(null);
  const [picked, setPicked] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);

  const years = useMemo(
    () => [...new Set(payments.map((r) => Number(r.date.slice(0, 4))))].sort((a, b) => a - b),
    [payments],
  );

  const totals = useMemo(() => monthTotals(payments), [payments]);

  const now = new Date();
  const thisMonth = monthKey(now.getFullYear(), now.getMonth());
  const lastMonth = monthKey(now.getFullYear(), now.getMonth() - 1);
  const months =
    year === null ? lastMonths() : Array.from({ length: 12 }, (_, i) => monthKey(year, i));
  const amount = (month: string) => totals.get(month)?.cents ?? 0;

  // Ohne eigene Auswahl steht der jüngste Monat mit Zahlungen im Fokus.
  const month =
    picked && months.includes(picked)
      ? picked
      : ([...months].reverse().find((m) => amount(m) > 0) ?? months[months.length - 1] ?? thisMonth);
  const inMonth = payments.filter((r) => r.date.startsWith(month));

  const toggle = async (payment: Payment) => {
    setBusy(payment.id);
    try {
      await api.setPaymentCounted(payment.id, !payment.counted);
      refresh();
    } catch (error) {
      toast.error(error, `${text.one} konnte nicht geändert werden`);
    } finally {
      setBusy(null);
    }
  };

  return (
    <>
      <div className="card span-2">
        <CardHead title={text.title}>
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
        {payments.length === 0 ? (
          <div className="muted-text">
            {synced
              ? `In SevDesk sind keine ${text.many} vorhanden.`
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
              tone={text.tone}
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
                      {count > 0 ? ` · ${count} ${count === 1 ? text.one : text.many}` : ""}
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
          <div className="muted-text">Keine {text.many} in diesem Monat.</div>
        ) : (
          <div className="receipt-scroll">
            {inMonth.map((payment) => (
              <label
                key={payment.id}
                className={`list-row ${payment.counted ? "" : "ignored"}`}
                title={`Zählt ${payment.counted ? "" : "nicht "}als ${text.counts}`}
              >
                <input
                  type="checkbox"
                  checked={payment.counted}
                  disabled={busy === payment.id}
                  onChange={() => void toggle(payment)}
                />
                <div className="grow">
                  <div className="primary truncate">{payment.party ?? "Unbekannt"}</div>
                  <div className="secondary truncate">
                    {formatDate(payment.date)}
                    {payment.purpose ? ` · ${payment.purpose}` : ""}
                  </div>
                </div>
                <span className="numeric amount">{formatCents(payment.cents)}</span>
              </label>
            ))}
          </div>
        )}
        <div className="muted-text receipt-hint">
          {text.hint} Nur {text.many} mit Häkchen zählen als {text.counts}.
        </div>
      </div>
    </>
  );
}
