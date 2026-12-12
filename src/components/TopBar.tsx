import { useMemo } from "react";
import { useStore } from "../lib/store";
import { TimerPanel } from "./TimerPanel";
import { IconClock, IconSettings } from "./icons";
import type { Route } from "../lib/routes";

const ITEMS = [
  { key: "dashboard", label: "Übersicht" },
  { key: "customers", label: "Kunden" },
  { key: "time", label: "Zeiten" },
  { key: "invoices", label: "Rechnungen" },
] as const;

/** Obere Leiste: Marke, Pill-Navigation, Timer und Einstellungen. */
export function TopBar({
  route,
  onNavigate,
  onStopTimer,
}: {
  route: Route;
  onNavigate: (route: Route) => void;
  onStopTimer: () => void;
}) {
  const { customers } = useStore();
  const activeCount = useMemo(() => customers.filter((c) => !c.archived).length, [customers]);

  return (
    <header className="topbar" data-tauri-drag-region>
      <div className="brand" data-tauri-drag-region>
        <span className="brand-mark">
          <IconClock />
        </span>
        SoliaBusiness
      </div>

      <nav className="nav" aria-label="Hauptnavigation">
        {ITEMS.map(({ key, label }) => (
          <button
            key={key}
            className="nav-item"
            aria-current={route.name === key}
            onClick={() => onNavigate({ name: key } as Route)}
          >
            {label}
            {key === "customers" && activeCount > 0 ? (
              <span className="nav-count">{activeCount}</span>
            ) : null}
          </button>
        ))}
      </nav>

      <div className="topbar-actions" data-tauri-drag-region>
        <TimerPanel onStop={onStopTimer} />
        <button
          className="icon-round"
          title="Einstellungen"
          aria-label="Einstellungen"
          aria-current={route.name === "settings"}
          onClick={() => onNavigate({ name: "settings" })}
        >
          <IconSettings />
        </button>
      </div>
    </header>
  );
}
