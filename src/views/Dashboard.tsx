import { useCallback, useEffect, useMemo, useState } from "react";
import { api, toSoliaBusinessError } from "../lib/api";
import { useStore } from "../lib/store";
import { useToast } from "../lib/toast";
import {
  formatCents,
  formatDate,
  formatDateTime,
  formatDuration,
  formatWeekday,
} from "../lib/format";
import { syncSevdesk, syncIsDue } from "../lib/sevdeskSync";
import type { Dashboard } from "../lib/types";
import type { Route } from "../lib/routes";
import { Badge, Button, EmptyState, Notice } from "../components/ui";
import { Bars, CardHead, monthDate } from "../components/Bars";
import { lastMonths, monthTotals, PaymentCards } from "../components/PaymentCards";
import { IconInbox, IconInfo } from "../components/icons";

const METER_TONES = ["green", "", "pink", "orange"] as const;

/** Ganze Prozent, ohne angebrochene Anteile auf 0 % oder 100 % zu runden. */
function formatShare(share: number): string {
  if (share > 0 && share < 1) return "< 1 %";
  if (share > 99 && share < 100) return "> 99 %";
  return `${Math.round(share)} %`;
}

function shortDay(isoDate: string): string {
  const date = new Date(`${isoDate}T12:00:00`);
  return date.toLocaleDateString("de-DE", { day: "2-digit", month: "2-digit" });
}

type ProfitMonth = { month: string; income: number; expenses: number; cents: number };

function ProfitBars({ data }: { data: ProfitMonth[] }) {
  const items = data.map((m) => {
    const date = monthDate(m.month);
    return {
      key: m.month,
      label: date.toLocaleDateString("de-DE", { month: "short" }).replace(/\.$/, ""),
      value: m.cents,
      tip: (
        <>
          <strong>{formatCents(m.cents)}</strong>
          <span className="sep">|</span>
          {date.toLocaleDateString("de-DE", { month: "long", year: "numeric" })}
          {` · ${formatCents(m.income)} ein, ${formatCents(m.expenses)} aus`}
        </>
      ),
    };
  });
  return <Bars items={items} />;
}

/** Punktmatrix: je Tag bis zu fünf Punkte, die stärksten Tage voll eingefärbt. */
function DayDots({ data }: { data: Dashboard["last14Days"] }) {
  const max = Math.max(1, ...data.map((d) => d.minutes));
  return (
    <div className="dots">
      {data.map((d) => {
        const level = d.minutes === 0 ? 1 : Math.max(1, Math.ceil((d.minutes / max) * 5));
        const kind = d.minutes === 0 ? "empty" : d.minutes === max ? "peak" : "";
        return (
          <div
            key={d.date}
            className={`dots-col ${kind}`}
            title={`${formatWeekday(d.date)}, ${shortDay(d.date)}: ${formatDuration(d.minutes)}`}
          >
            {Array.from({ length: level }, (_, i) => (
              <span key={i} />
            ))}
          </div>
        );
      })}
    </div>
  );
}

function Insight({ data }: { data: Dashboard["last14Days"] }) {
  const prev = data.slice(0, 7).reduce((sum, d) => sum + d.minutes, 0);
  const last = data.slice(-7).reduce((sum, d) => sum + d.minutes, 0);

  let big: string;
  let headline: string;
  let body: string;
  if (prev > 0) {
    const pct = Math.round(((last - prev) / prev) * 100);
    big = `${pct > 0 ? "+" : ""}${pct} %`;
    headline =
      pct >= 0
        ? `Mehr gearbeitet als in der Woche davor.`
        : `Weniger erfasst als in der Woche davor.`;
    body = `${formatDuration(last)} in den letzten 7 Tagen, gegenüber ${formatDuration(prev)} in den 7 Tagen davor.`;
  } else {
    big = formatDuration(last);
    headline = "In den letzten 7 Tagen erfasst.";
    body =
      last > 0
        ? "Für die Woche davor liegen keine Zeiten vor — der Vergleich startet nächste Woche."
        : "Noch keine Zeiten in den letzten zwei Wochen. Starte den Timer oben rechts.";
  }

  return (
    <div className="insight">
      <span className="insight-chip">
        <IconInfo /> Wochenvergleich
      </span>
      <div className="big">{big}</div>
      <div className="headline">{headline}</div>
      <div className="body">{body}</div>
    </div>
  );
}

export function DashboardView({ onNavigate }: { onNavigate: (route: Route) => void }) {
  const { version, refresh } = useStore();
  const toast = useToast();
  const [data, setData] = useState<Dashboard | null>(null);
  const [loading, setLoading] = useState(true);
  const [syncing, setSyncing] = useState(false);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    api
      .dashboard()
      .then((result) => {
        if (!cancelled) setData(result);
      })
      .catch((error) => toast.error(error, "Dashboard konnte nicht geladen werden"))
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [version, toast]);

  const sync = useCallback(
    async (automatic: boolean) => {
      setSyncing(true);
      try {
        const result = await syncSevdesk();
        refresh();
        if (!automatic) {
          toast.success(
            "SevDesk abgeglichen",
            `${result.invoices} Rechnungen, ${result.receipts} Eingänge und ${result.expenses} Ausgänge gelesen.`,
          );
        }
      } catch (error) {
        // Ohne hinterlegten API-Key soll der automatische Abgleich nicht stören.
        if (!automatic || toSoliaBusinessError(error).kind !== "keychain") {
          toast.error(error, "SevDesk-Abgleich fehlgeschlagen");
        }
      } finally {
        setSyncing(false);
      }
    },
    [refresh, toast],
  );

  const loaded = data !== null;
  const lastSync = data?.lastSevdeskSync ?? null;
  useEffect(() => {
    if (loaded && syncIsDue(lastSync)) void sync(true);
  }, [loaded, lastSync, sync]);

  const days = useMemo(() => {
    if (!data) return null;
    const active = data.last14Days.filter((d) => d.minutes > 0);
    const total = active.reduce((sum, d) => sum + d.minutes, 0);
    const peak = active.reduce<(typeof active)[number] | null>(
      (best, d) => (best == null || d.minutes > best.minutes ? d : best),
      null,
    );
    return {
      activeDays: active.length,
      average: active.length > 0 ? Math.round(total / active.length) : 0,
      peak,
    };
  }, [data]);

  const profit = useMemo(() => {
    const income = monthTotals(data?.receipts ?? []);
    const expenses = monthTotals(data?.expenses ?? []);
    const months = lastMonths().map((month): ProfitMonth => {
      const inCents = income.get(month)?.cents ?? 0;
      const outCents = expenses.get(month)?.cents ?? 0;
      return { month, income: inCents, expenses: outCents, cents: inCents - outCents };
    });
    return {
      months,
      thisMonth: months.at(-1)?.cents ?? 0,
      lastMonth: months.at(-2)?.cents ?? 0,
      total: months.reduce((sum, m) => sum + m.cents, 0),
    };
  }, [data]);

  const today = new Date().toLocaleDateString("de-DE", {
    weekday: "long",
    day: "numeric",
    month: "long",
  });

  return (
    <>
      <header className="content-header" data-tauri-drag-region>
        <div>
          <h1>Übersicht</h1>
          <div className="sub">
            {today}
            {lastSync ? ` · SevDesk-Stand ${formatDateTime(lastSync)}` : ""}
          </div>
        </div>
        <div className="header-actions">
          <Button disabled={syncing} onClick={() => void sync(false)}>
            {syncing ? "Gleicht ab …" : "SevDesk abgleichen"}
          </Button>
          <Button onClick={() => onNavigate({ name: "time" })}>Zeiten ansehen</Button>
          <Button variant="primary" onClick={() => onNavigate({ name: "customers" })}>
            Zu den Kunden
          </Button>
        </div>
      </header>

      <div className="scroll-area">
        {loading && !data ? (
          <div className="center-fill">
            <span className="spin" />
          </div>
        ) : !data || !days ? (
          <EmptyState icon={<IconInbox />} title="Keine Daten verfügbar" />
        ) : (
          <div className="stack" style={{ gap: 18 }}>
            {data.unbilledMinutesWithoutRate > 0 ? (
              <Notice tone="warn">
                {formatDuration(data.unbilledMinutesWithoutRate)} unabgerechnete Zeit entfallen auf
                Kunden ohne hinterlegten Stundensatz und fehlen deshalb im Betrag unten.
              </Notice>
            ) : null}

            <div className="dash-grid">
              {/* Profit je Monat: Eingänge minus Ausgänge, netto */}
              <div className="card span-2">
                <CardHead title="Profit" />
                <div className="kpi-cols">
                  <div className="kpi strong">
                    <div className="label">Dieser Monat</div>
                    <div className="value">{formatCents(profit.thisMonth)}</div>
                  </div>
                  <div className="kpi">
                    <div className="label">Vormonat</div>
                    <div className="value">{formatCents(profit.lastMonth)}</div>
                  </div>
                  <div className="kpi">
                    <div className="label">Letzte 12 Monate</div>
                    <div className="value">{formatCents(profit.total)}</div>
                  </div>
                </div>
                <ProfitBars data={profit.months} />
              </div>

              {/* Unabgerechnet */}
              <div className="card">
                <CardHead
                  title="Unabgerechnet"
                  action="Zu den Rechnungen"
                  onAction={() => onNavigate({ name: "invoices" })}
                />
                <div className="row" style={{ gap: 14, alignItems: "center", flexWrap: "wrap" }}>
                  <span className="big-number">{formatCents(data.unbilledCents)}</span>
                  <span className="delta">{formatDuration(data.unbilledMinutes)}</span>
                </div>
                <div className="divider" />
                {data.customers.length === 0 ? (
                  <div className="muted-text">Keine offenen Schätzungen oder Zeiten.</div>
                ) : (
                  <div className="stack" style={{ gap: 18 }}>
                    {data.customers.slice(0, 4).map((bucket, index) => {
                      // Ganzer Balken = geschätzte Zeit laufender Aufgaben, Füllung = erfasst.
                      const estimated = bucket.estimatedMinutes > 0;
                      const share = estimated
                        ? (bucket.trackedMinutes / bucket.estimatedMinutes) * 100
                        : 0;
                      const tone =
                        share > 100 ? "danger" : METER_TONES[index % METER_TONES.length];
                      return (
                        <button
                          key={bucket.customerId}
                          style={{
                            background: "transparent",
                            border: 0,
                            padding: 0,
                            textAlign: "left",
                          }}
                          onClick={() =>
                            onNavigate({ name: "customers", customerId: bucket.customerId })
                          }
                        >
                          <div className="legend-row">
                            <span className="name truncate">{bucket.customerName}</span>
                            <span className="amount" title="Verdienst in diesem Monat">
                              {bucket.monthCents != null
                                ? formatCents(bucket.monthCents)
                                : formatDuration(bucket.monthMinutes)}
                            </span>
                          </div>
                          <div className={`meter exact ${tone}`}>
                            <span style={{ width: `${Math.min(100, share)}%` }} />
                          </div>
                          <div className="meter-caption">
                            {estimated ? (
                              <>
                                <span>{formatShare(share)} der Schätzung</span>
                                <span>
                                  {formatDuration(bucket.trackedMinutes)} von{" "}
                                  {formatDuration(bucket.estimatedMinutes)}
                                </span>
                              </>
                            ) : (
                              <span>Keine laufende Schätzung</span>
                            )}
                          </div>
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>

              <PaymentCards kind="in" payments={data.receipts} synced={lastSync !== null} />
              <PaymentCards kind="out" payments={data.expenses} synced={lastSync !== null} />

              {/* Überfällig */}
              <div className="card">
                <CardHead
                  title="Überfällig"
                  action="Zu den Kunden"
                  onAction={() => onNavigate({ name: "customers" })}
                />
                {data.overdue.length === 0 ? (
                  <div className="muted-text">Nichts überfällig — sauber.</div>
                ) : (
                  <div style={{ margin: "0 -12px" }}>
                    {data.overdue.slice(0, 6).map((task) => (
                      <button
                        key={task.id}
                        className="list-row"
                        onClick={() =>
                          onNavigate({ name: "customers", customerId: task.customerId })
                        }
                      >
                        <div className="grow">
                          <div className="primary truncate">{task.title}</div>
                          <div className="secondary truncate">
                            {task.customerName} · fällig {formatDate(task.deadline)}
                          </div>
                        </div>
                        <Badge tone="danger">
                          {task.daysOverdue} {task.daysOverdue === 1 ? "Tag" : "Tage"}
                        </Badge>
                      </button>
                    ))}
                  </div>
                )}
              </div>

              {/* Arbeitszeit + Bestand */}
              <div className="dash-stack">
                <div className="card mini-card">
                  <CardHead
                    title="Arbeitszeit"
                    action="Zeiten ansehen"
                    onAction={() => onNavigate({ name: "time" })}
                  >
                    {days.peak ? (
                      <span className="badge badge-neutral">
                        Spitze: {formatWeekday(days.peak.date)}
                      </span>
                    ) : null}
                  </CardHead>
                  <div className="kpi-cols compact">
                    <div className="kpi strong">
                      <div className="label">Heute</div>
                      <div className="value">{formatDuration(data.todayMinutes)}</div>
                    </div>
                    <div className="kpi">
                      <div className="label">Woche</div>
                      <div className="value">{formatDuration(data.weekMinutes)}</div>
                    </div>
                    <div className="kpi">
                      <div className="label">Monat</div>
                      <div className="value">{formatDuration(data.monthMinutes)}</div>
                    </div>
                  </div>
                  <div className="mini-body">
                    <span className="mini-number">{days.activeDays}</span>
                    <DayDots data={data.last14Days} />
                  </div>
                  <div className="muted-text" style={{ marginTop: 10 }}>
                    aktive von 14 Tagen · Ø {formatDuration(days.average)} pro Arbeitstag
                  </div>
                </div>
                <div className="card mini-card">
                  <CardHead title="Offene Aufgaben" />
                  <div className="mini-body">
                    <span className="mini-number">{data.openTasks}</span>
                    <div className="mini-side">
                      <div className="k">bei aktiven Kunden</div>
                      <div className="v">{data.activeCustomers}</div>
                    </div>
                  </div>
                </div>
              </div>

              <Insight data={data.last14Days} />
            </div>
          </div>
        )}
      </div>
    </>
  );
}
