// Пульт клапанов: экран рисуется целиком из снимка состояния бэкенда.
// lit-html обновляет только изменившиеся узлы, поэтому поля ввода
// не сбрасываются, когда раз в секунду приходит новый снимок.

import { html, nothing, render, svg, type TemplateResult } from "lit-html";
import { api, type ProjectEdit, type ValveEdit } from "./api";
import {
  LEVEL_TITLE,
  type Card,
  type JournalEntry,
  type JournalFilter,
  type JournalKind,
  type Level,
  type Person,
  type Project,
  type Snapshot,
  type Valve,
} from "./types";
import "./style.css";

// ------------------------------------------------------------- состояние ---

interface ValveDraft {
  tag: string;
  title: string;
  travel_s: string;
  locked: boolean;
}

/** Экран «Журнал событий»: страницы из файла журнала на сервере. */
interface JournalView {
  filter: JournalFilter;
  /** Новые сначала. */
  entries: JournalEntry[];
  more: boolean;
  people: Person[];
  loading: boolean;
  error: string | null;
}

interface Ui {
  snap: Snapshot | null;
  /** performance.now(), когда пришёл снимок — для плавного отсчёта. */
  receivedAt: number;
  serverLost: boolean;
  selectedProject: number | null;
  editingValve: { id: number; draft: ValveDraft } | null;
  newValve: { projectId: number; draft: ValveDraft } | null;
  editingProject: { id: number; draft: ProjectEdit } | null;
  newProject: ProjectEdit | null;
  journal: JournalView | null;
  busy: boolean;
  toast: { text: string; kind: "error" | "info"; until: number } | null;
  simOnReader: string | null;
}

const ui: Ui = {
  snap: null,
  receivedAt: 0,
  serverLost: false,
  selectedProject: null,
  editingValve: null,
  newValve: null,
  editingProject: null,
  newProject: null,
  journal: null,
  busy: false,
  toast: null,
  simOnReader: null,
};

const root = document.getElementById("app")!;

function resetWorkspace() {
  ui.selectedProject = null;
  ui.editingValve = null;
  ui.newValve = null;
  ui.editingProject = null;
  ui.newProject = null;
  // Журнал, открытый одним человеком, следующему не достаётся.
  ui.journal = null;
}

function level(): Level | null {
  return ui.snap?.session.card?.level ?? null;
}

function toast(text: string, kind: "error" | "info" = "error") {
  ui.toast = { text, kind, until: performance.now() + 4500 };
  draw();
}

/** Выполнить запрос; ошибку сервера показать оператору. */
async function run(action: () => Promise<unknown>, done?: () => void) {
  if (ui.busy) return;
  ui.busy = true;
  draw();
  try {
    await action();
    done?.();
  } catch (e) {
    toast(e instanceof Error ? e.message : String(e));
  } finally {
    ui.busy = false;
    draw();
  }
}

// ------------------------------------------------------------ связь (SSE) ---

function connect() {
  const source = new EventSource("/api/events");
  source.onmessage = (ev) => {
    const snap = JSON.parse(ev.data) as Snapshot;
    if (!snap.session) return;
    // Доступ закрылся или за пультом другой пропуск — начатые правки
    // и выбор проекта не наследуются.
    const prev = ui.snap?.session;
    const sameHolder =
      prev !== undefined &&
      prev.state !== "locked" &&
      snap.session.state !== "locked" &&
      prev.card?.id === snap.session.card?.id;
    if (!sameHolder) resetWorkspace();
    ui.snap = snap;
    mergeLiveJournal(snap.journal);
    ui.receivedAt = performance.now();
    ui.serverLost = false;
    draw();
  };
  source.onerror = () => {
    ui.serverLost = true;
    draw();
  };
}

// ------------------------------------------------------------ отрисовка ---

// Не requestAnimationFrame: в фоновой вкладке он замирает, а экран
// должен быть актуальным в тот момент, когда на него посмотрят.
let drawQueued = false;
function draw() {
  if (drawQueued) return;
  drawQueued = true;
  queueMicrotask(() => {
    drawQueued = false;
    render(view(), root);
  });
}

// Отсчёт и тосты идут по местному времени между снимками.
setInterval(() => {
  if (ui.toast && performance.now() > ui.toast.until) ui.toast = null;
  if (ui.snap?.session.state === "grace" || ui.toast) draw();
}, 250);

function view(): TemplateResult {
  const snap = ui.snap;
  if (!snap) {
    return html`<div class="boot">Подключение к пульту…</div>`;
  }
  return html`
    ${header(snap)}
    ${snap.session.state === "grace" ? graceBanner(snap) : nothing}
    ${ui.serverLost ? html`<div class="banner banner-error">Нет связи с сервером пульта. Переподключение…</div>` : nothing}
    <main class=${snap.session.state === "locked" ? "main main-locked" : "main"}>
      ${snap.session.state === "locked" || !snap.projects ? lockScreen(snap) : workspace(snap, snap.projects)}
    </main>
    ${snap.sim_cards ? simPanel(snap.sim_cards) : nothing}
    ${ui.toast ? html`<div class="toast toast-${ui.toast.kind}" role="status">${ui.toast.text}</div>` : nothing}
  `;
}

function header(snap: Snapshot) {
  const card = snap.session.card;
  const r = snap.reader;
  const readerTitle = r.connected
    ? `Считыватель на связи: ${r.info}`
    : `${r.service ? "Нет связи со считывателем" : "Нет связи с сервисом считывателя"}${r.error ? `: ${r.error}` : ""}`;
  return html`
    <header class="top">
      <div class="brand">
        ${valveIcon("open", "brand-icon")}
        <span>Пульт клапанов</span>
      </div>
      <div class="reader ${r.connected ? "ok" : "bad"}" title=${readerTitle}>
        <span class="dot"></span>
        ${!r.service
          ? "Нет связи с сервисом"
          : r.kind === "sim"
            ? "Имитатор считывателя"
            : r.connected
              ? "Считыватель на связи"
              : "Нет считывателя"}
      </div>
      <div class="who">
        ${card
          ? html`<span class="who-name">${card.name}</span>
              <span class="level level-${card.level}">уровень ${card.level} · ${LEVEL_TITLE[card.level]}</span>`
          : html`<span class="who-none">Доступ закрыт</span>`}
      </div>
    </header>
  `;
}

function graceLeftMs(snap: Snapshot): number {
  const left = (snap.session.grace_left_ms ?? 0) - (performance.now() - ui.receivedAt);
  return Math.max(0, left);
}

function graceBanner(snap: Snapshot) {
  const left = graceLeftMs(snap);
  const secs = Math.ceil(left / 1000);
  const mm = Math.floor(secs / 60);
  const ss = String(secs % 60).padStart(2, "0");
  const frac = left / snap.session.grace_total_ms;
  return html`
    <div class="banner banner-grace">
      <div class="grace-text">
        <strong>Пропуск убран со считывателя.</strong>
        Верните его, иначе доступ закроется через <span class="grace-time">${mm}:${ss}</span>
      </div>
      <button class="btn btn-ghost" ?disabled=${ui.busy} @click=${() => run(() => api.closeSession())}>
        Закрыть доступ сейчас
      </button>
      <div class="grace-bar"><div style="width:${(frac * 100).toFixed(1)}%"></div></div>
    </div>
  `;
}

function lockScreen(snap: Snapshot) {
  const r = snap.reader;
  return html`
    <section class="lock">
      ${cardIcon()}
      <h1>Приложите пропуск к считывателю</h1>
      <p class="muted">Доступ открыт, пока пропуск лежит на считывателе.</p>
      ${snap.unknown_card
        ? html`<p class="lock-alert">Пропуск <code>${snap.unknown_card}</code> не зарегистрирован</p>`
        : nothing}
      ${!r.connected
        ? html`<p class="lock-alert">
            ${r.service ? "Нет связи со считывателем" : "Нет связи с сервисом считывателя"}${r.error
              ? html`: <span class="muted">${r.error}</span>`
              : nothing}
          </p>`
        : nothing}
    </section>
  `;
}

function workspace(snap: Snapshot, projects: Project[]) {
  const lvl = level() ?? 0;
  // Выбранного проекта может ещё не быть в снимке (только что создан)
  // или уже не быть (удалён) — тогда показываем первый.
  const project = projects.find((p) => p.id === ui.selectedProject) ?? projects[0];
  return html`
    <div class="layout">
      <aside class="side">
        <div class="side-title">Проекты</div>
        <nav>
          ${projects.map((p) => projectLink(p, !ui.journal && p.id === project?.id))}
        </nav>
        ${lvl >= 2 ? newProjectForm() : nothing}
        <div class="side-title side-gap">Журнал</div>
        <button class="proj ${ui.journal ? "active" : ""}" @click=${openJournal}>
          <span class="proj-name">Журнал событий</span>
          <span class="proj-meta">кто что делал на пульте</span>
        </button>
      </aside>
      <section class="content">
        ${ui.journal
          ? journalScreen(ui.journal)
          : project
            ? projectView(project, lvl)
            : html`<p class="muted pad">Проектов нет.</p>`}
      </section>
      <aside class="journal">
        <div class="journal-head">
          <span class="side-title">Последние события</span>
          <button class="btn btn-ghost btn-small" @click=${openJournal}>Весь журнал</button>
        </div>
        ${journalFeed(snap.journal ?? [], snap.journal_error)}
      </aside>
    </div>
  `;
}

function projectLink(p: Project, active: boolean) {
  const open = p.valves.filter((v) => v.cmd_open).length;
  return html`
    <button
      class="proj ${active ? "active" : ""}"
      @click=${() => {
        ui.selectedProject = p.id;
        ui.journal = null;
        ui.editingValve = null;
        ui.newValve = null;
        ui.editingProject = null;
        draw();
      }}
    >
      <span class="proj-name">${p.name}</span>
      <span class="proj-meta">${p.valves.length} кл. · открыто ${open}</span>
    </button>
  `;
}

function newProjectForm() {
  const d = ui.newProject;
  if (!d) {
    return html`<button class="btn btn-ghost btn-wide" @click=${() => { ui.newProject = { name: "", description: "" }; draw(); }}>
      + Новый проект
    </button>`;
  }
  return html`
    <form class="stack" @submit=${(e: Event) => {
      e.preventDefault();
      run(async () => {
        const { id } = await api.addProject(d);
        ui.newProject = null;
        ui.selectedProject = id;
      });
    }}>
      <input placeholder="Название проекта" .value=${d.name} @input=${(e: Event) => (d.name = inputValue(e))} required />
      <div class="row">
        <button class="btn btn-primary" ?disabled=${ui.busy}>Создать</button>
        <button type="button" class="btn btn-ghost" @click=${() => { ui.newProject = null; draw(); }}>Отмена</button>
      </div>
    </form>
  `;
}

function projectView(p: Project, lvl: Level) {
  const editing = ui.editingProject?.id === p.id ? ui.editingProject.draft : null;
  return html`
    <div class="proj-head">
      ${editing
        ? html`
            <form class="stack proj-edit" @submit=${(e: Event) => {
              e.preventDefault();
              run(() => api.editProject(p.id, editing), () => (ui.editingProject = null));
            }}>
              <input class="input-lg" .value=${editing.name} @input=${(e: Event) => (editing.name = inputValue(e))} required />
              <input placeholder="Описание" .value=${editing.description} @input=${(e: Event) => (editing.description = inputValue(e))} />
              <div class="row">
                <button class="btn btn-primary" ?disabled=${ui.busy}>Сохранить</button>
                <button type="button" class="btn btn-ghost" @click=${() => { ui.editingProject = null; draw(); }}>Отмена</button>
              </div>
            </form>`
        : html`
            <div>
              <h2>${p.name}</h2>
              <p class="muted">${p.description || "Без описания"}</p>
            </div>
            ${lvl >= 2
              ? html`<div class="row">
                  <button class="btn btn-ghost" @click=${() => { ui.editingProject = { id: p.id, draft: { name: p.name, description: p.description } }; draw(); }}>Изменить</button>
                  <button class="btn btn-danger-ghost" ?disabled=${ui.busy} @click=${() => {
                    if (confirm(`Удалить проект «${p.name}» вместе с клапанами?`)) run(() => api.deleteProject(p.id));
                  }}>Удалить</button>
                </div>`
              : nothing}`}
    </div>

    <div class="rights muted">${rightsHint(lvl)}</div>

    <div class="valves">
      <div class="vrow vhead">
        <span>Клапан</span><span>Состояние</span><span>Время хода</span><span>Управление</span>
      </div>
      ${p.valves.length === 0 ? html`<p class="muted pad">В проекте нет клапанов.</p>` : nothing}
      ${p.valves.map((v) => valveRow(v, lvl))}
      ${lvl >= 2 ? newValveForm(p) : nothing}
    </div>
  `;
}

function rightsHint(lvl: Level): string {
  switch (lvl) {
    case 0:
      return "Только просмотр: управление и параметры недоступны.";
    case 1:
      return "Можно открывать и закрывать клапаны, кроме заблокированных.";
    case 2:
      return "Полный доступ: управление любыми клапанами, параметры, проекты.";
  }
}

const STATE_TEXT: Record<Valve["state"], string> = {
  open: "Открыт",
  closed: "Закрыт",
  opening: "Открывается…",
  closing: "Закрывается…",
};

function valveRow(v: Valve, lvl: Level) {
  const canOperate = lvl >= 2 || (lvl >= 1 && !v.locked);
  const editing = ui.editingValve?.id === v.id ? ui.editingValve.draft : null;
  return html`
    <div class="vrow ${editing ? "editing" : ""}">
      <span class="vname">
        ${valveIcon(v.state)}
        <span>
          <span class="tag">${v.tag}</span>
          <span class="vtitle">${v.title}</span>
        </span>
      </span>
      <span class="vstate">
        <span class="state state-${v.state}">${STATE_TEXT[v.state]}</span>
        <span class="pos"><span style="width:${(v.position * 100).toFixed(0)}%"></span></span>
      </span>
      <span class="vtravel">${formatSeconds(v.travel_s)}${v.locked ? html`<span class="lock-badge" title="Управление только с уровнем 2">${lockIcon()} блок.</span>` : nothing}</span>
      <span class="vctl">
        ${lvl === 0
          ? html`<span class="muted">—</span>`
          : html`
              <button class="btn btn-open" ?disabled=${!canOperate || v.cmd_open || ui.busy} @click=${() => run(() => api.command(v.id, true))}>Открыть</button>
              <button class="btn btn-close" ?disabled=${!canOperate || !v.cmd_open || ui.busy} @click=${() => run(() => api.command(v.id, false))}>Закрыть</button>`}
        ${lvl >= 2 && !editing
          ? html`<button class="btn btn-icon" title="Параметры" @click=${() => { ui.editingValve = { id: v.id, draft: draftOf(v) }; draw(); }}>${gearIcon()}</button>`
          : nothing}
      </span>
    </div>
    ${editing && lvl >= 2 ? valveEditor(v, editing) : nothing}
  `;
}

function draftOf(v: Valve): ValveDraft {
  return { tag: v.tag, title: v.title, travel_s: String(v.travel_s), locked: v.locked };
}

function parseDraft(d: ValveDraft): ValveEdit | string {
  const travel = Number(d.travel_s.replace(",", "."));
  if (!Number.isFinite(travel)) return "Время хода — число секунд";
  return { tag: d.tag, title: d.title, travel_s: travel, locked: d.locked };
}

function valveFields(d: ValveDraft) {
  return html`
    <label>Обозначение<input .value=${d.tag} @input=${(e: Event) => (d.tag = inputValue(e))} maxlength="16" required /></label>
    <label class="grow">Название<input .value=${d.title} @input=${(e: Event) => (d.title = inputValue(e))} maxlength="64" /></label>
    <label>Время хода, с<input type="number" min="0.5" max="120" step="0.5" .value=${d.travel_s} @input=${(e: Event) => (d.travel_s = inputValue(e))} required /></label>
    <label class="check"><input type="checkbox" .checked=${d.locked} @change=${(e: Event) => (d.locked = (e.target as HTMLInputElement).checked)} />Блокировка управления</label>
  `;
}

function valveEditor(v: Valve, d: ValveDraft) {
  return html`
    <form class="veditor" @submit=${(e: Event) => {
      e.preventDefault();
      const edit = parseDraft(d);
      if (typeof edit === "string") return toast(edit);
      run(() => api.editValve(v.id, edit), () => {
        ui.editingValve = null;
        toast(`${edit.tag.toUpperCase()}: параметры записаны в контроллер`, "info");
      });
    }}>
      <div class="fields">${valveFields(d)}</div>
      <div class="row">
        <button class="btn btn-primary" ?disabled=${ui.busy}>Записать в контроллер</button>
        <button type="button" class="btn btn-ghost" @click=${() => { ui.editingValve = null; draw(); }}>Отмена</button>
        <span class="spacer"></span>
        <button type="button" class="btn btn-danger-ghost" ?disabled=${ui.busy} @click=${() => {
          if (confirm(`Удалить клапан ${v.tag}?`)) run(() => api.deleteValve(v.id), () => (ui.editingValve = null));
        }}>Удалить клапан</button>
      </div>
    </form>
  `;
}

function newValveForm(p: Project) {
  const nv = ui.newValve?.projectId === p.id ? ui.newValve.draft : null;
  if (!nv) {
    return html`<button class="btn btn-ghost add-valve" @click=${() => {
      ui.newValve = { projectId: p.id, draft: { tag: "", title: "", travel_s: "3", locked: false } };
      draw();
    }}>+ Добавить клапан</button>`;
  }
  return html`
    <form class="veditor" @submit=${(e: Event) => {
      e.preventDefault();
      const edit = parseDraft(nv);
      if (typeof edit === "string") return toast(edit);
      run(() => api.addValve(p.id, edit), () => (ui.newValve = null));
    }}>
      <div class="fields">${valveFields(nv)}</div>
      <div class="row">
        <button class="btn btn-primary" ?disabled=${ui.busy}>Добавить</button>
        <button type="button" class="btn btn-ghost" @click=${() => { ui.newValve = null; draw(); }}>Отмена</button>
      </div>
    </form>
  `;
}

// --------------------------------------------------------------- журнал ---

/** Подпись, когда у записи нет владельца пропуска. */
const NO_WHO: Record<JournalKind, string> = {
  system: "система",
  access: "чужой пропуск",
  denied: "без пропуска",
  action: "—",
};

const KIND_FILTER: [JournalKind | "", string][] = [
  ["", "Всё"],
  ["action", "Действия"],
  ["denied", "Отказы"],
  ["access", "Вход и уход"],
  ["system", "Система"],
];

function whoLabel(e: JournalEntry): string {
  return e.who ?? NO_WHO[e.kind];
}

/** "2026-12-01 10:15:03" → ["2026", "12", "01", "10:15:03"]. */
function timeParts(e: JournalEntry): [string, string, string, string] | null {
  const m = /^(\d{4})-(\d{2})-(\d{2}) (\d{2}:\d{2}:\d{2})$/.exec(e.time);
  return m ? [m[1], m[2], m[3], m[4]] : null;
}

function localDate(d: Date): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}

function fullTime(e: JournalEntry): string {
  const t = timeParts(e);
  return t ? `${t[2]}.${t[1]}.${t[0]} ${t[3]}` : new Date(e.at_ms).toLocaleString("ru-RU");
}

/** Сегодня — только время, иначе ещё и день. */
function shortTime(e: JournalEntry): string {
  const t = timeParts(e);
  if (!t) return new Date(e.at_ms).toLocaleTimeString("ru-RU");
  return `${t[0]}-${t[1]}-${t[2]}` === localDate(new Date()) ? t[3] : `${t[2]}.${t[1]} ${t[3].slice(0, 5)}`;
}

function matchesFilter(e: JournalEntry, f: JournalFilter): boolean {
  const who = f.who === "" || (f.who === "-" ? e.who === undefined : e.who === f.who);
  return who && (f.kind === "" || e.kind === f.kind);
}

/** Лента справа: последние записи из снимка. */
function journalFeed(entries: JournalEntry[], error: string | null) {
  return html`
    ${error ? html`<p class="log-error">Журнал не записывается в файл: ${error}</p>` : nothing}
    ${entries.length === 0
      ? html`<p class="muted pad">Записей нет.</p>`
      : html`<ol class="log">
          ${entries.map(
            (e) => html`<li class="k-${e.kind}">
              <time title=${fullTime(e)}>${shortTime(e)}</time>
              <span class="log-who">${whoLabel(e)}</span>
              <span class="log-text">${e.kind === "denied" ? html`<span class="jbadge">отказ</span>` : nothing}${e.text}</span>
            </li>`,
          )}
        </ol>`}
  `;
}

function openJournal() {
  ui.editingValve = null;
  ui.newValve = null;
  ui.editingProject = null;
  if (!ui.journal) {
    ui.journal = {
      filter: { who: "", kind: "" },
      entries: [],
      more: false,
      people: [],
      loading: false,
      error: null,
    };
  }
  loadJournal(false);
}

let journalRequest = 0;

/** Первая страница по отбору или (`older`) следующая за последней показанной. */
async function loadJournal(older: boolean) {
  const j = ui.journal;
  if (!j) return;
  const request = ++journalRequest;
  j.loading = true;
  draw();
  try {
    const before = older ? j.entries[j.entries.length - 1]?.seq : undefined;
    const page = await api.journal(j.filter, before);
    if (request !== journalRequest || ui.journal !== j) return;
    j.entries = older ? [...j.entries, ...page.entries] : page.entries;
    j.more = page.more;
    j.people = page.people;
    j.error = null;
  } catch (e) {
    if (request === journalRequest) j.error = e instanceof Error ? e.message : String(e);
  } finally {
    if (request === journalRequest) {
      j.loading = false;
      draw();
    }
  }
}

/** Новые записи из снимка дописываем наверх открытого журнала. */
function mergeLiveJournal(live: JournalEntry[] | null) {
  const j = ui.journal;
  if (!j || !live || j.loading) return;
  const top = j.entries[0]?.seq ?? 0;
  const fresh = live.filter((e) => e.seq > top && matchesFilter(e, j.filter));
  if (fresh.length > 0) j.entries = [...fresh, ...j.entries];
}

function journalScreen(j: JournalView) {
  const setFilter = (patch: Partial<JournalFilter>) => {
    j.filter = { ...j.filter, ...patch };
    loadJournal(false);
  };
  const select = (e: Event) => (e.target as HTMLSelectElement).value;
  return html`
    <div class="proj-head">
      <div>
        <h2>Журнал событий</h2>
        <p class="muted">Кто что нажимал на пульте. Записи только добавляются: удалить их с пульта нельзя.</p>
      </div>
      <div class="row">
        <a class="btn btn-ghost" href=${api.journalCsvUrl(j.filter)} download>Скачать для Excel</a>
        <button class="btn btn-ghost" @click=${() => { ui.journal = null; draw(); }}>Закрыть</button>
      </div>
    </div>

    <div class="jfilter">
      <label>Кто
        <select @change=${(e: Event) => setFilter({ who: select(e) })}>
          <option value="" ?selected=${j.filter.who === ""}>Все</option>
          ${j.people.map(
            (p) => html`<option value=${p.name} ?selected=${j.filter.who === p.name}>${p.name}, уровень ${p.level}</option>`,
          )}
          <option value="-" ?selected=${j.filter.who === "-"}>Система и чужие пропуска</option>
        </select>
      </label>
      <label>Что
        <select @change=${(e: Event) => setFilter({ kind: select(e) as JournalKind | "" })}>
          ${KIND_FILTER.map(([k, title]) => html`<option value=${k} ?selected=${j.filter.kind === k}>${title}</option>`)}
        </select>
      </label>
      ${j.loading ? html`<span class="muted">Загрузка…</span>` : nothing}
    </div>

    ${j.error ? html`<p class="lock-alert">${j.error}</p>` : nothing}

    <div class="jtable">
      <div class="jrow jhead"><span>Время</span><span>Кто</span><span>Событие</span></div>
      ${j.entries.length === 0 && !j.loading ? html`<p class="muted pad">Записей нет.</p>` : nothing}
      ${j.entries.map(
        (e) => html`<div class="jrow k-${e.kind}">
          <time>${fullTime(e)}</time>
          <span class="jwho">
            ${whoLabel(e)}
            ${e.level !== undefined ? html`<span class="jlevel level-${e.level}" title=${LEVEL_TITLE[e.level]}>ур. ${e.level}</span>` : nothing}
          </span>
          <span class="jtext">${e.kind === "denied" ? html`<span class="jbadge">отказ</span>` : nothing}${e.text}</span>
        </div>`,
      )}
    </div>
    ${j.more
      ? html`<button class="btn btn-ghost add-valve" ?disabled=${j.loading} @click=${() => loadJournal(true)}>Показать ещё</button>`
      : nothing}
  `;
}

function simPanel(cards: Card[]) {
  const put = (id: string | null) =>
    run(() => api.simCard(id), () => (ui.simOnReader = id));
  return html`
    <div class="sim">
      <div class="sim-title">Имитатор считывателя</div>
      ${cards.map(
        (c) => html`<button class="btn ${ui.simOnReader === c.id ? "btn-primary" : "btn-ghost"}" @click=${() => put(c.id)}>
          ${c.name} · ${c.level}
        </button>`,
      )}
      <button class="btn ${ui.simOnReader === "0000000001" ? "btn-primary" : "btn-ghost"}" @click=${() => put("0000000001")}>Чужая карта</button>
      <button class="btn btn-danger-ghost" @click=${() => put(null)}>Убрать карту</button>
    </div>
  `;
}

// --------------------------------------------------------------- мелочи ---

function inputValue(e: Event): string {
  return (e.target as HTMLInputElement).value;
}

function formatSeconds(s: number): string {
  return `${s.toLocaleString("ru-RU", { maximumFractionDigits: 1 })} с`;
}

/** Условное обозначение клапана — два треугольника, как на мнемосхеме. */
function valveIcon(state: Valve["state"], cls = "vicon") {
  return html`<svg class="${cls} vi-${state}" viewBox="0 0 32 20" aria-hidden="true">
    ${svg`<path d="M2 2 L16 10 L2 18 Z M30 2 L16 10 L30 18 Z" />`}
  </svg>`;
}

function cardIcon() {
  return html`<svg class="card-icon" viewBox="0 0 120 80" aria-hidden="true">
    ${svg`
      <rect x="6" y="10" width="78" height="54" rx="8" class="ci-card" />
      <rect x="16" y="22" width="22" height="16" rx="3" class="ci-chip" />
      <rect x="16" y="46" width="44" height="5" rx="2.5" class="ci-line" />
      <path d="M94 26 q8 14 0 28 M102 20 q12 20 0 40 M110 14 q16 26 0 52" class="ci-wave" />
    `}
  </svg>`;
}

function lockIcon() {
  return html`<svg class="ico" viewBox="0 0 16 16" aria-hidden="true">
    ${svg`<path d="M4 7V5a4 4 0 0 1 8 0v2h1v8H3V7zm2 0h4V5a2 2 0 0 0-4 0z" />`}
  </svg>`;
}

function gearIcon() {
  return html`<svg class="ico" viewBox="0 0 16 16" aria-hidden="true">
    ${svg`<path d="M6.9 1h2.2l.4 2 1.3.6 1.7-1.1 1.5 1.5-1.1 1.7.6 1.3 2 .4v2.2l-2 .4-.6 1.3 1.1 1.7-1.5 1.5-1.7-1.1-1.3.6-.4 2H6.9l-.4-2-1.3-.6-1.7 1.1-1.5-1.5 1.1-1.7-.6-1.3-2-.4V6.9l2-.4.6-1.3-1.1-1.7 1.5-1.5 1.7 1.1 1.3-.6zM8 5.5a2.5 2.5 0 1 0 0 5 2.5 2.5 0 0 0 0-5z" />`}
  </svg>`;
}

connect();
draw();
