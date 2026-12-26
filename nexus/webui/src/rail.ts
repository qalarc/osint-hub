/**
 * Left rail: cases list (expandable → entity management), connectors health,
 * tasks mini-feed, add-entity form. Entity counts + entity lists come from
 * lazily-fetched, 60s-cached per-case calls (getCase / getGraph).
 */
import { api, type BatchResult } from './api';
import { clear, emptyState, fmtTs, h, guarded, openModal, timeAgo, toast, truncate } from './dom';
import { setHealth } from './caps';
import { etypeColor } from './graph';
import { ETYPES, type Case, type CaseGraph, type Entity, type Health, type Task } from './types';

export interface RailCallbacks {
  selectCase(id: string): void;
  selectEntity(id: string): void;
  caseChanged(): void;
  graphDirty(): void;
  tasksChanged(): void;
  currentCaseId(): string | null;
  currentEntities(): Entity[];
  /** Open the subject intake form (everything known about a person, in order). */
  openIntake(): void;
}

const STATUS_DOT: Record<string, string> = {
  active: 'dot dot-up',
  paused: 'dot dot-warn',
  archived: 'dot dot-off',
  closed: 'dot dot-off',
};

const ENTITY_CAP = 30; // visible rows per expanded case ("+N more" beyond)
const CACHE_TTL = 60_000;

interface CacheEntry<T> { at: number; v: T }

/** What a state means for a service, in a person's words (the row's tooltip). */
const WHAT_A_STATE_MEANS: Record<string, Record<string, string>> = {
  jev: {
    up: 'the key works',
    refused: 'the service answered and refused this instance\u2019s key \u2014 the key on this instance is wrong or expired, not the service',
    down: 'not answering',
  },
  laya: {
    checking: 'still answering \u2014 a local model can take seconds to load',
    down: 'did not answer in time or refused the request',
  },
  hub: { down: 'the scanner backend is not answering' },
};

export class Rail {
  readonly el: HTMLElement;
  private casesList: HTMLElement;
  private healthList: HTMLElement;
  private tasksList: HTMLElement;
  private entityForm: HTMLFormElement;
  private etypeSelect: HTMLSelectElement;
  private labelInput: HTMLInputElement;
  private activeId: string | null = null;
  private cases: Case[] = [];
  private expanded = new Set<string>();
  private caseStats = new Map<string, CacheEntry<number>>();
  private graphCache = new Map<string, CacheEntry<CaseGraph>>();

  constructor(private readonly cb: RailCallbacks) {
    this.el = h('aside', { class: 'rail rail-left', id: 'rail-left' });

    // ---- cases -------------------------------------------------------
    this.casesList = h('div', { class: 'cases-list', role: 'list' });
    const newName = h('input', {
      class: 'input input-sm', type: 'text', placeholder: 'new case name…',
      spellcheck: 'false', 'aria-label': 'new case name',
    }) as HTMLInputElement;
    const newForm = h('form', { class: 'row gap6 new-case-row' },
      newName,
      h('button', { class: 'btn btn-sm btn-primary', type: 'submit', title: 'create case' }, '+'),
    );
    newForm.addEventListener('submit', (e) => {
      e.preventDefault();
      const name = newName.value.trim();
      if (!name) return;
      newName.value = '';
      void guarded(api.createCase({ name }), (c) => {
        void this.refreshCases(c.id);
        return `case created: ${c.name}`;
      });
    });

    this.el.append(
      h('section', { class: 'panel panel-rail' },
        h('header', { class: 'panel-head' }, h('span', { class: 'panel-label' }, 'cases')),
        newForm,
        this.casesList,
      ),
    );

    // ---- connectors ----------------------------------------------------
    this.healthList = h('div', { class: 'health-list' });
    this.el.append(
      h('section', { class: 'panel panel-rail' },
        h('header', { class: 'panel-head' },
          h('span', { class: 'panel-label' }, 'connectors'),
          h('button', {
            class: 'btn btn-ghost btn-sm', type: 'button', title: 'refresh health',
            onclick: () => { this.healthPolls = 0; void this.refreshHealth(true); },
          }, '↻'),
        ),
        this.healthList,
      ),
    );

    // ---- tasks mini-feed -------------------------------------------------
    this.tasksList = h('div', { class: 'minitasks' });
    this.el.append(
      h('section', { class: 'panel panel-rail' },
        h('header', { class: 'panel-head' }, h('span', { class: 'panel-label' }, 'tasks')),
        this.tasksList,
      ),
    );

    // ---- add entity ------------------------------------------------------
    this.etypeSelect = h('select', { class: 'input input-sm', 'aria-label': 'entity type' }) as HTMLSelectElement;
    for (const t of ETYPES) {
      this.etypeSelect.append(h('option', { value: t }, t));
    }
    this.etypeSelect.value = 'username';
    this.labelInput = h('input', {
      class: 'input input-sm', type: 'text', placeholder: 'label…',
      spellcheck: 'false', 'aria-label': 'entity label',
    }) as HTMLInputElement;
    this.entityForm = h('form', { class: 'add-entity-form' },
      this.etypeSelect,
      this.labelInput,
      h('button', { class: 'btn btn-sm btn-primary btn-block', type: 'submit' }, '+ entity'),
    ) as HTMLFormElement;
    this.entityForm.addEventListener('submit', (e) => {
      e.preventDefault();
      this.submitEntity();
    });
    this.el.append(
      h('section', { class: 'panel panel-rail' },
        h('header', { class: 'panel-head' },
          h('span', { class: 'panel-label' }, 'add entity'),
          h('button', {
            class: 'btn btn-ghost btn-sm', type: 'button',
            title: 'batch intake — paste CSV / pick a file, queue entities + sweeps (cap 25/submit)',
            onclick: () => this.openBatchModal(),
          }, '+ batch'),
        ),
        h('button', {
          class: 'btn btn-sm btn-primary btn-block intake-rail-btn', type: 'button',
          title: 'subject intake — name, handles, emails, phones, domains, photos in one form, linked to the person, then the ordered investigation',
          onclick: () => this.cb.openIntake(),
        }, '＋ subject — full intake'),
        this.entityForm,
      ),
    );
  }

  // ---------------------------------------------------------- batch intake

  /** CSV bulk intake modal: paste or file → POST /api/cases/{id}/batch. */
  private openBatchModal(): void {
    const caseId = this.cb.currentCaseId();
    if (!caseId) { toast('select a case first', 'warn'); return; }

    const ta = h('textarea', {
      class: 'textarea textarea-sm mono', rows: '8', spellcheck: 'false',
      placeholder: 'one row per line — a handle, an email, a phone, or CSV "etype,label"\nabrown\nalex@example.com\nperson,Alex Brown',
    }) as HTMLTextAreaElement;
    const fileIn = h('input', {
      class: 'input input-sm', type: 'file', accept: '.csv,.txt,text/csv,text/plain',
      'aria-label': 'batch file',
    }) as HTMLInputElement;
    fileIn.addEventListener('change', () => {
      const f = fileIn.files?.[0];
      if (f) void f.text().then((t) => { ta.value = t; });
    });
    const status = h('div', { class: 'muted small' }, 'max 25 rows per submit — rows queue as hub scans / sweeps (watch the console)');
    const rowsEl = h('div', { class: 'batch-rows' });
    const submitBtn = h('button', { class: 'btn btn-primary', type: 'submit' }, '⇪ queue batch') as HTMLButtonElement;
    const closeBtn = h('button', {
      class: 'btn', type: 'button',
      onclick: () => m.close(),
    }, 'close');

    const form = h('form', { class: 'batch-form' },
      h('label', { class: 'field-label' }, 'paste CSV / lines'), ta,
      h('label', { class: 'field-label' }, '…or load a file (.csv / .txt)'), fileIn,
      status, rowsEl,
      h('div', { class: 'row row-end gap8' }, closeBtn, submitBtn),
    );

    const csvLines = (): string[] => ta.value.split('\n').map((l) => l.trim()).filter((l) => l.length > 0);

    form.addEventListener('submit', (e) => {
      e.preventDefault();
      const lines = csvLines();
      if (lines.length === 0) { toast('nothing to import', 'warn'); return; }
      if (lines.length > 25) {
        toast(`cap 25 rows per submit — got ${lines.length}; split the file`, 'warn');
        return;
      }
      submitBtn.disabled = true;
      submitBtn.textContent = '⠋ queueing…';
      void guarded(api.batchIntake(caseId, { csv: ta.value.trim(), sweep: true }).then((r) => {
        status.textContent = `queued ${r.queued} row${r.queued === 1 ? '' : 's'} — per-row progress below (also in the console)`;
        submitBtn.disabled = false;
        submitBtn.textContent = '⇪ queue more';
        this.invalidateCase(caseId);
        this.cb.graphDirty();
        this.renderBatchRows(r, rowsEl);
        this.pollBatchRows(caseId, rowsEl);
        return r;
      }), undefined).finally(() => {
        if (submitBtn.textContent === '⠋ queueing…') {
          submitBtn.disabled = false;
          submitBtn.textContent = '⇪ queue batch';
        }
      });
    });

    const m = openModal('batch intake', (body) => { body.append(form); }, { wide: true });
    void m;
  }

  /** Server reply → one row per accepted line, live status when a task was queued.
   *  The reply is the truth (input order, labels as parsed): handles become
   *  hub scans, emails an email waterfall, bare lines get typed by content. */
  private renderBatchRows(r: BatchResult, rowsEl: HTMLElement): void {
    clear(rowsEl);
    const rows = r.rows ?? [];
    if (rows.length === 0) {
      rowsEl.append(h('div', { class: 'muted small pad6' },
        r.queued > 0 ? `…${r.queued} row${r.queued === 1 ? '' : 's'} queued — follow them in the console`
          : 'nothing queued — every line was skipped (empty or unrecognised)'));
      return;
    }
    for (const row of rows) {
      rowsEl.append(h('div', {
        class: `batch-row ${row.task_id ? 'st-queued' : 'st-skipped'}`,
        ...(row.task_id ? { dataset: { taskId: row.task_id } } : {}),
        title: `${row.etype ?? ''} ${row.label}`.trim(),
      },
        h('span', { class: 'dot' }),
        h('span', { class: 'batch-row-label', title: row.label }, truncate(row.label, 40)),
        h('span', { class: 'batch-row-kind mono muted' }, row.task_kind ?? 'recorded'),
        h('span', { class: 'batch-row-status mono' }, row.task_id ? 'queued' : '—'),
      ));
    }
    if (r.skipped > 0) {
      rowsEl.append(h('div', { class: 'muted small pad6' },
        `${r.skipped} line${r.skipped === 1 ? '' : 's'} skipped — empty or unrecognised`));
    }
  }

  /** Poll task status into the batch rows until the modal goes away. */
  private pollBatchRows(caseId: string, rowsEl: HTMLElement): void {
    const timer = window.setInterval(() => {
      if (!document.body.contains(rowsEl)) {
        window.clearInterval(timer);
        return;
      }
      void api.listTasks(caseId).then((tasks) => {
        if (!document.body.contains(rowsEl)) { window.clearInterval(timer); return; }
        const byId = new Map(tasks.map((t) => [t.id, t]));
        for (const row of Array.from(rowsEl.querySelectorAll<HTMLElement>('.batch-row[data-task-id]'))) {
          const t = byId.get(row.dataset.taskId ?? '');
          if (!t) continue;
          row.classList.remove('st-queued', 'st-running', 'st-done', 'st-error');
          row.classList.add(`st-${t.status}`);
          const st = row.querySelector<HTMLElement>('.batch-row-status');
          if (st) st.textContent = t.status;
        }
      }).catch(() => { /* transient — retry on next tick */ });
    }, 3000);
  }

  get isOpen(): boolean { return true; }

  get activeCaseId(): string | null { return this.activeId; }

  private submitEntity(): void {
    const caseId = this.cb.currentCaseId();
    const label = this.labelInput.value.trim();
    if (!caseId) { toast('still connecting — pick a case in the list above first', 'warn'); return; }
    if (!label) { toast('label required', 'warn'); return; }
    const etype = this.etypeSelect.value;
    this.labelInput.value = '';
    void guarded(api.addEntity(caseId, { etype, label }), (r) => {
      this.invalidateCase(caseId); // entity count + expanded list changed
      const msg = r.deduplicated
        ? `"${label}" merged with existing entity`
        : `entity added: ${label}`;
      return msg;
    });
  }

  // ------------------------------------------------------ lazy per-case data

  private invalidateCase(caseId: string): void {
    this.caseStats.delete(caseId);
    this.graphCache.delete(caseId);
    if (this.expanded.has(caseId)) this.renderCases(); // re-fetch expanded list
  }

  /** GET /api/cases/{id} → stats.entities, cached 60s. */
  private async entityCount(caseId: string): Promise<number | null> {
    const c = this.caseStats.get(caseId);
    if (c && Date.now() - c.at < CACHE_TTL) return c.v;
    try {
      const { stats } = await api.getCase(caseId);
      const n = typeof stats.entities === 'number' ? stats.entities : 0;
      this.caseStats.set(caseId, { at: Date.now(), v: n });
      return n;
    } catch {
      return null;
    }
  }

  /** GET /api/cases/{id}/graph, cached 60s — powers the expandable list. */
  private async caseGraph(caseId: string): Promise<CaseGraph | null> {
    const c = this.graphCache.get(caseId);
    if (c && Date.now() - c.at < CACHE_TTL) return c.v;
    try {
      const g = await api.getGraph(caseId);
      this.graphCache.set(caseId, { at: Date.now(), v: g });
      return g;
    } catch {
      return null;
    }
  }

  async refreshCases(selectId?: string): Promise<void> {
    const cases = await api.listCases();
    this.cases = cases;
    if (selectId) this.activeId = selectId;
    else if (!cases.some((c) => c.id === this.activeId)) {
      this.activeId = cases[0]?.id ?? null;
    }
    this.renderCases();
    const target = this.activeId;
    if (selectId && target === selectId) this.cb.selectCase(target);
  }

  setActive(id: string | null): void {
    this.activeId = id;
    this.renderCases();
  }

  private renderCases(): void {
    // add-entity form is only usable with an active case
    const hasCase = this.activeId !== null;
    for (const el of [this.etypeSelect, this.labelInput, this.entityForm.querySelector('button')]) {
      if (el) (el as HTMLInputElement | HTMLButtonElement).disabled = !hasCase;
    }
    this.entityForm.style.opacity = hasCase ? '1' : '0.45';
    this.entityForm.title = hasCase ? '' : 'waiting for a case — loads in a moment';
    clear(this.casesList);
    if (this.cases.length === 0) {
      this.casesList.append(emptyState('no cases', 'create one above to begin'));
      return;
    }
    for (const c of this.cases) {
      const isOpen = this.expanded.has(c.id);
      const chev = h('button', {
        class: 'btn btn-ghost btn-xs case-chev', type: 'button',
        title: isOpen ? 'collapse entity list' : 'expand entity list',
        'aria-expanded': String(isOpen),
        onclick: (e: Event) => {
          e.stopPropagation();
          if (this.expanded.has(c.id)) this.expanded.delete(c.id);
          else this.expanded.add(c.id);
          this.renderCases();
        },
      }, isOpen ? '▾' : '▸');
      const countEl = h('span', { class: 'case-count mono', title: 'entity count' }, '');
      const row = h('div', {
        class: `case-row${c.id === this.activeId ? ' active' : ''}`,
        role: 'listitem', tabindex: '0',
        onclick: () => this.cb.selectCase(c.id),
        onkeydown: (e: KeyboardEvent) => { if (e.key === 'Enter') this.cb.selectCase(c.id); },
      },
        chev,
        h('span', { class: STATUS_DOT[c.status] ?? 'dot dot-off', title: c.status }),
        h('span', { class: 'case-name', title: c.name }, c.name),
        countEl,
        h('span', { class: 'case-updated', title: fmtTs(c.updated_at) }, timeAgo(c.updated_at)),
        h('button', {
          class: 'btn btn-ghost btn-xs case-del', type: 'button', title: 'delete case',
          onclick: (e: Event) => {
            e.stopPropagation();
            if (!window.confirm(`Delete case "${c.name}" and all its data?`)) return;
            void guarded(api.deleteCase(c.id), () => {
              void this.refreshCases();
              this.cb.caseChanged();
              return 'case deleted';
            });
          },
        }, '✕'),
      );
      this.casesList.append(row);
      // lazy entity count for the visible row — 60s cache
      void this.entityCount(c.id).then((n) => {
        if (n !== null) countEl.textContent = `· ${n}`;
      });
      if (isOpen) {
        const sub = h('div', { class: 'case-entities' },
          h('div', { class: 'muted small pad6' }, 'loading entities…'));
        this.casesList.append(sub);
        void this.renderCaseEntities(c.id, sub);
      }
    }
  }

  /** Entity list under an expanded case row: etype dot + label + ✕ delete. */
  private async renderCaseEntities(caseId: string, container: HTMLElement): Promise<void> {
    const g = await this.caseGraph(caseId);
    if (!this.expanded.has(caseId)) return; // collapsed meanwhile
    clear(container);
    if (!g) {
      container.append(h('div', { class: 'muted small pad6' }, 'entities unavailable'));
      return;
    }
    if (g.nodes.length === 0) {
      container.append(h('div', { class: 'muted small pad6' }, 'no entities yet'));
      return;
    }
    for (const en of g.nodes.slice(0, ENTITY_CAP)) {
      container.append(this.entityRow(caseId, en, container));
    }
    if (g.nodes.length > ENTITY_CAP) {
      container.append(h('div', { class: 'ce-more' },
        `+${g.nodes.length - ENTITY_CAP} more — full list on the graph`));
    }
  }

  private entityRow(caseId: string, en: Entity, container: HTMLElement): HTMLElement {
    const del = h('button', {
      class: 'btn btn-ghost btn-xs ce-del', type: 'button', title: 'delete entity',
      onclick: (e: Event) => {
        e.stopPropagation();
        if (!window.confirm(`Delete entity "${en.label}"? Its relations detach; evidence stays on the case.`)) return;
        void guarded(api.deleteEntity(en.id).then(() => {
          this.caseStats.delete(caseId);
          this.graphCache.delete(caseId);
          void this.renderCaseEntities(caseId, container);
          this.cb.graphDirty(); // refresh graph + stoplights
          return true;
        }), `entity deleted: ${en.label}`);
      },
    }, '✕');
    const go = (): void => { this.cb.selectCase(caseId); this.cb.selectEntity(en.id); };
    return h('div', {
      class: 'case-ent', role: 'listitem', tabindex: '0',
      title: `${en.etype} — click to inspect`,
      onclick: go,
      onkeydown: (e: KeyboardEvent) => { if (e.key === 'Enter') go(); },
    },
      h('span', { class: 'dot dot-inline', style: `background:${etypeColor(String(en.etype))}` }),
      h('span', { class: 'ce-label' }, en.label),
      del,
    );
  }

  private healthPolls = 0;
  private healthTimer: number | null = null;

  /** `fresh` asks every connector again (the ↻ button); otherwise the server
   * gives the states it keeps and asks again only when they are stale. */
  async refreshHealth(fresh = false): Promise<void> {
    let health: Health;
    try {
      health = await api.health(fresh);
    } catch {
      this.renderHealth(null);
      return;
    }
    this.renderHealth(health);
  }

  private renderHealth(health: Health | null): void {
    setHealth(health); // what the rest of the workbench may offer
    clear(this.healthList);
    const connectors: Array<[string, string]> = health
      ? Object.entries(health.connectors)
      : ['hub', 'flowsint', 'openplanter', 'archon', 'laya'].map((k) => [k, 'down']);
    for (const [name, state] of connectors) {
      const cls = state === 'up' ? 'dot-up' : (state === 'down' || state === 'refused') ? 'dot-down' : 'dot-off';
      const said = WHAT_A_STATE_MEANS[name]?.[state];
      this.healthList.append(
        h('div', {
          class: 'health-row', title: said ? `${name}: ${said}` : `${name}: ${state}`,
        },
          h('span', { class: `dot ${cls}` }),
          h('span', { class: 'health-name' }, name),
          h('span', { class: `health-state state-${state}` }, state),
        ),
      );
    }
    // a connector is still being asked (one that was cold takes seconds): look
    // again shortly, a bounded number of times
    if (health?.probing && this.healthPolls < 8) {
      if (this.healthTimer !== null) window.clearTimeout(this.healthTimer);
      this.healthTimer = window.setTimeout(() => {
        this.healthTimer = null;
        this.healthPolls += 1;
        void this.refreshHealth();
      }, 1500);
    } else if (!health?.probing) {
      this.healthPolls = 0;
    }
  }

  refreshTasks(tasks: Task[]): void {
    clear(this.tasksList);
    const last = tasks.slice(0, 5);
    if (last.length === 0) {
      this.tasksList.append(h('div', { class: 'muted small pad6' }, 'no tasks yet — run one from the inspector'));
      return;
    }
    for (const t of last) {
      const row = h('div', {
        class: `minitask st-${t.status}`, tabindex: '0',
        title: `${t.kind} — ${t.status}${t.summary ? ` (${t.summary})` : ''}`,
        onclick: () => this.cb.tasksChanged(),
        onkeydown: (e: KeyboardEvent) => { if (e.key === 'Enter') this.cb.tasksChanged(); },
      },
        h('span', { class: 'dot' }, ),
        h('span', { class: 'minitask-kind' }, t.kind),
        h('span', { class: 'minitarget' }, t.target ? this.shortTarget(t.target) : ''),
      );
      this.tasksList.append(row);
    }
  }

  private shortTarget(id: string): string {
    const e = this.cb.currentEntities().find((x) => x.id === id);
    return e ? e.label : id;
  }

  focusEntityForm(): void {
    this.labelInput.focus();
  }

  prefillEntity(etype: string, label: string): void {
    if ((ETYPES as readonly string[]).includes(etype)) this.etypeSelect.value = etype;
    this.labelInput.value = label;
  }
}
