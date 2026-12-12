import type { Task } from "./types";

/**
 * Die zuletzt angelegte Aufgabe — Vorauswahl beim Erfassen neuer Zeit.
 * Offene Aufgaben haben Vorrang vor erledigten.
 */
export function newestTask(tasks: Task[]): Task | null {
  const byNewest = (a: Task, b: Task) =>
    b.createdAt.localeCompare(a.createdAt) || b.id - a.id;
  const candidates = tasks.filter((t) => !t.archived);
  const open = candidates.filter((t) => t.status !== "done");
  return [...(open.length > 0 ? open : candidates)].sort(byNewest)[0] ?? null;
}
