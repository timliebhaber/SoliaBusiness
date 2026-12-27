import { api } from "./api";
import type { SyncResult } from "./types";

const MAX_AGE_MS = 12 * 60 * 60 * 1000;

let running: Promise<SyncResult> | null = null;
let attempted = false;

/** Höchstens ein Abgleich gleichzeitig; weitere Aufrufer warten auf denselben. */
export function syncSevdesk(): Promise<SyncResult> {
  attempted = true;
  running ??= api.syncSevdeskHistory().finally(() => {
    running = null;
  });
  return running;
}

/**
 * Automatisch wird abgeglichen, wenn der Stand älter als zwölf Stunden ist —
 * nach einem Fehlschlag aber erst wieder beim nächsten Programmstart.
 */
export function syncIsDue(lastSync: string | null): boolean {
  if (running) return false;
  if (!lastSync) return !attempted;
  const stale = Date.now() - new Date(lastSync).getTime() > MAX_AGE_MS;
  return stale && !attempted;
}
