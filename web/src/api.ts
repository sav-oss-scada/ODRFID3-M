// Запросы к бэкенду. Права проверяет сервер; при отказе он присылает
// {"error": "..."} — этот текст и показываем.

import type { JournalFilter, JournalPage } from "./types";

async function call<T = unknown>(method: string, url: string, body?: unknown): Promise<T> {
  const res = await fetch(url, {
    method,
    headers: body === undefined ? {} : { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!res.ok) {
    let message = `Ошибка ${res.status}`;
    try {
      const data = await res.json();
      if (typeof data?.error === "string") message = data.error;
    } catch {
      // ответ без JSON — остаётся код ошибки
    }
    throw new Error(message);
  }
  return (res.status === 204 ? null : await res.json()) as T;
}

export interface ValveEdit {
  tag: string;
  title: string;
  travel_s: number;
  locked: boolean;
}

export interface ProjectEdit {
  name: string;
  description: string;
}

function journalQuery(f: JournalFilter, before?: number): string {
  const q = new URLSearchParams();
  if (f.who) q.set("who", f.who);
  if (f.kind) q.set("kind", f.kind);
  if (before !== undefined) q.set("before", String(before));
  return q.toString();
}

export const api = {
  command: (valveId: number, open: boolean) =>
    call("POST", `/api/valves/${valveId}/command`, { open }),
  editValve: (valveId: number, edit: ValveEdit) => call("PUT", `/api/valves/${valveId}`, edit),
  deleteValve: (valveId: number) => call("DELETE", `/api/valves/${valveId}`),
  addValve: (projectId: number, edit: ValveEdit) =>
    call<{ id: number }>("POST", `/api/projects/${projectId}/valves`, edit),
  addProject: (edit: ProjectEdit) => call<{ id: number }>("POST", "/api/projects", edit),
  editProject: (projectId: number, edit: ProjectEdit) =>
    call("PUT", `/api/projects/${projectId}`, edit),
  deleteProject: (projectId: number) => call("DELETE", `/api/projects/${projectId}`),
  closeSession: () => call("POST", "/api/session/close"),
  simCard: (card: string | null) => call("POST", "/api/sim/card", { card }),
  journal: (f: JournalFilter, before?: number) =>
    call<JournalPage>("GET", `/api/journal?${journalQuery(f, before)}`),
  journalCsvUrl: (f: JournalFilter) => `/api/journal.csv?${journalQuery(f)}`,
};
