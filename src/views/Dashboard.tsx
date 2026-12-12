import { useEffect, useMemo, useState, type ReactNode } from "react";
import { api } from "../lib/api";
import { useStore } from "../lib/store";
import { useToast } from "../lib/toast";
import { formatCents, formatDuration, formatWeekday, formatDate } from "../lib/format";
import type { Dashboard } from "../lib/types";
import type { Route } from "../lib/routes";
import { Badge, Button, EmptyState, Notice } from "../components/ui";
import { IconChevron, IconInbox, IconInfo } from "../components/icons";

const METER_TONES = ["green", "", "pink", "orange"] as const;

function shortDay(isoDate: string): string {
  const date = new Date(`${isoDate}T12:00:00`);
  return date.toLocaleDateString("de-DE", { day: "2-digit", month: "2-digit" });
}

function CardHead({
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
      <span className="spacer" />
      {onAction ? (
        <button className="icon-round" title={action} aria-label={action} onClick={onAction}>
          <IconChevron />
        </button>
      ) : null}
    </div>
  );
}

type BarItem = { key: string; label: string; value: number; tip: ReactNode };

/** Schraffierte Säulen; die letzte bzw. die überfahrene Säule ist hervorgehoben. */
function Bars({ items, minMax = 1 }: { items: BarItem[]; minMax?: number }) {
  const [hover, setHover] = useState<number | null>(null);
  const max = Math.max(minMax, ...items.map((d) => d.value));
  const active = hover ?? items.length - 1;
  const item = items[active];
  const plotHeight = 180;
  const barHeight = (value: number) =>
    value <= 0 ? 3 : Math.max(8, (value / max) * plotHeight);

  return (
    <div className="bars" onMouseLeave={() => setHover(null)}>
      {items.map((d, index) => (
        <div
          key={d.key}
          className={`bar-col ${index === active ? "active" : ""}`}
          onMouseEnter={() => setHover(index)}
        >
          <div className={`bar ${d.value <= 0 ? "zero" : ""}`} style={{ height: barHeight(d.value) }} />
          <span className="bar-label">{d.label}</span>
        </div>
      ))}
      {item ? (
        <div
          className="chart-tip"
          style={{
            left: `${Math.min(84, Math.max(16, ((active + 0.5) / items.length) * 100))}%`,
            top: Math.max(26, 220 - 30 - barHeight(item.value) - 22),
          }}
        >
          {item.tip}
        </div>
      ) : null}
    </div>
  );
}

function monthDate(month: string): Date {
  const [year = 1970, mon = 1] = month.split("-").map(Number);
  return new Date(year, mon - 1, 1, 12);
}

function MonthBars({ data }: { data: Dashboard["last12Months"] }) {
  const items = data.map((m) => {
    const date = monthDate(m.month);
    return {
      key: m.month,
      label: date.toLocaleDateString("de-DE", { month: "short" }).replace(/\.$/, ""),
      value: m.cents,
      tip: (
        <>
          <strong>{formatCents(m.cents)}</strong> netto
          <span className="sep">|</span>
          {date.toLocaleDateString("de-DE", { month: "long", year: "numeric" })}
          {m.invoices > 0 ? ` · ${m.invoices} ${m.invoices === 1 ? "Rechnung" : "Rechnungen"}` : ""}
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
  const { version } = useStore();
  const toast = useToast();
  const [data, setData] = useState<Dashboard | null>(null);
  const [loading, setLoading] = useState(true);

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

  const revenue = useMemo(() => {
    const months = data?.last12Months ?? [];
    const year = String(new Date().getFullYear());
    return {
      thisMonth: months.at(-1)?.cents ?? 0,
      lastMonth: months.at(-2)?.cents ?? 0,
      thisYear: months
        .filter((m) => m.month.startsWith(`${year}-`))
        .reduce((sum, m) => sum + m.cents, 0),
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
          <div className="sub">{today}</div>
        </div>
        <div className="header-actions">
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
              {/* Umsatz je Monat */}
              <div className="card span-2">
                <CardHead
                  title="Umsatz"
                  action="Zu den Rechnungen"
                  onAction={() => onNavigate({ name: "invoices" })}
                />
                <div className="kpi-cols">
                  <div className="kpi strong">
                    <div className="label">Dieser Monat</div>
                    <div className="value">{formatCents(revenue.thisMonth)}</div>
                  </div>
                  <div className="kpi">
                    <div className="label">Vormonat</div>
                    <div className="value">{formatCents(revenue.lastMonth)}</div>
                  </div>
                  <div className="kpi">
                    <div className="label">Dieses Jahr</div>
                    <div className="value">{formatCents(revenue.thisYear)}</div>
                  </div>
                </div>
                <MonthBars data={data.last12Months} />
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
                {data.byCustomerUnbilled.length === 0 ? (
                  <div className="muted-text">Alles abgerechnet.</div>
                ) : (
                  <div className="stack" style={{ gap: 18 }}>
                    {data.byCustomerUnbilled.slice(0, 4).map((bucket, index) => {
                      const share =
                        data.unbilledMinutes > 0
                          ? (bucket.minutes / data.unbilledMinutes) * 100
                          : 0;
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
                            <span className="amount">
                              {bucket.cents > 0
                                ? formatCents(bucket.cents)
                                : formatDuration(bucket.minutes)}
                            </span>
                          </div>
                          <div className={`meter ${METER_TONES[index % METER_TONES.length]}`}>
                            <span style={{ width: `${share}%` }} />
                          </div>
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>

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
