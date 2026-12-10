// Снимок состояния, который бэкенд присылает через /api/events.

export type Level = 0 | 1 | 2;

export interface Card {
  id: string;
  name: string;
  level: Level;
}

export type ValveState = "open" | "closed" | "opening" | "closing";

export interface Valve {
  id: number;
  tag: string;
  title: string;
  travel_s: number;
  locked: boolean;
  cmd_open: boolean;
  position: number;
  state: ValveState;
}

export interface Project {
  id: number;
  name: string;
  description: string;
  valves: Valve[];
}

export type JournalKind = "access" | "action" | "denied" | "system";

export interface JournalEntry {
  seq: number;
  at_ms: number;
  /** Местное время пульта: "2026-12-01 10:15:03". */
  time: string;
  kind: JournalKind;
  /** Владелец пропуска; нет — система, чужой пропуск или попытка без пропуска. */
  who?: string;
  card?: string;
  level?: Level;
  text: string;
}

export interface Person {
  name: string;
  level: Level;
}

export interface JournalFilter {
  /** Имя владельца пропуска; "-" — записи без владельца; "" — все. */
  who: string;
  kind: JournalKind | "";
}

export interface JournalPage {
  /** Новые сначала. */
  entries: JournalEntry[];
  more: boolean;
  people: Person[];
}

export interface Snapshot {
  server_ms: number;
  session: {
    state: "locked" | "active" | "grace";
    card: Card | null;
    grace_left_ms: number | null;
    grace_total_ms: number;
  };
  reader: {
    kind: "odrfid" | "sim" | "";
    /** Есть связь с сервисом считывателя. */
    service: boolean;
    connected: boolean;
    info: string;
    error: string | null;
  };
  unknown_card: string | null;
  projects: Project[] | null;
  journal: JournalEntry[] | null;
  /** Журнал не записывается в файл. */
  journal_error: string | null;
  sim_cards: Card[] | null;
}

export const LEVEL_TITLE: Record<Level, string> = {
  0: "просмотр",
  1: "управление",
  2: "полный доступ",
};
