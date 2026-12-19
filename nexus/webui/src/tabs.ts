/**
 * Tab panes: Timeline, Analysis, Story (dossier + brief, md-rendered).
 */
import { api } from './api';
import {
  clear, copyText, downloadText, emptyState, fmtTs, guarded, h, toast, truncate,
} from './dom';
import { pivotToTask } from './inspector';
import { etypeColor } from './graph';
import { renderMarkdownInto } from './md';
import type { Case, CaseGraph, Entity, Evidence, Task, TimelineEvent } from './types';

// ------------------------------------------------------------- TIMELINE

const EV_MATCH_WINDOW_MS = 120_000; // evidence ↔ event ts proximity (±2min)

const TL_KIND_FILTERS = ['all', 'sweep', 'scan', 'grounding', 'story', 'new_hits', 'note'];
const TL_CAP = 200; // display cap — "load more" reveals the rest (API returns all)

export class TimelinePane {
  readonly el: HTMLElement;
  private listEl: HTMLElement;
  private caseId: string | null = null;
  private events: TimelineEvent[] = [];
  // client-side filters (combine)
  private filterKind = 'all';
  private filterEntity = '';
  private filterText = '';
  private shown = TL_CAP;
  private kindChipsEl!: HTMLElement; // built by filtersBar() in the constructor
  private entityFilterSel!: HTMLSelectElement;
  private searchIn!: HTMLInputElement;

  constructor(private readonly cb: {
    caseId(): string | null;
    entities(): Entity[];
    navigate(entityId: string): void;
  }) {
    this.listEl = h('div', { class: 'timeline-list' });
    const kindSel = h('select', { class: 'input input-sm', 'aria-label': 'event kind' }) as HTMLSelectElement;
    for (const k of ['scan', 'note', 'sighting', 'enrichment', 'research', 'report', 'manual']) {
      kindSel.append(h('option', { value: k }, k));
    }
    const titleIn = h('input', {
      class: 'input input-sm', type: 'text', placeholder: 'event title…', spellcheck: 'false',
    }) as HTMLInputElement;
    const entitySel = h('select', { class: 'input input-sm', 'aria-label': 'linked entity (optional)' }) as HTMLSelectElement;
    entitySel.append(h('option', { value: '' }, '— entity —'));
    const srcIn = h('input', {
      class: 'input input-sm', type: 'text', placeholder: 'source (optional)', spellcheck: 'false',
    }) as HTMLInputElement;

    const form = h('form', { class: 'row gap6 tl-form' }, kindSel, titleIn, entitySel, srcIn,
      h('button', { class: 'btn btn-sm btn-primary', type: 'submit' }, '+ event'));
    form.addEventListener('submit', (e) => {
      e.preventDefault();
      const cid = this.cb.caseId();
      const title = titleIn.value.trim();
      if (!cid) { toast('select a case first', 'warn'); return; }
      if (!title) { toast('event title required', 'warn'); return; }
      void guarded(api.addTimelineEvent(cid, {
        kind: kindSel.value,
        title,
        entity_id: entitySel.value || null,
        source: srcIn.value.trim() || undefined,
      }).then((ev) => {
        titleIn.value = '';
        void this.refresh(cid);
        return ev;
      }), 'event added');
    });

    this.el = h('section', { class: 'pane', id: 'pane-timeline', hidden: true },
      h('header', { class: 'pane-head' },
        h('span', { class: 'panel-label' }, 'timeline'),
        form,
      ),
      h('div', { class: 'pane-body' }, this.filtersBar(), this.listEl),
    );
  }

  /** Filter chips (kind) + entity dropdown + text search — all combine. */
  private filtersBar(): HTMLElement {
    this.kindChipsEl = h('div', { class: 'chips tl-kind-chips', role: 'group', 'aria-label': 'timeline kind filter' });
    this.renderKindChips();
    this.entityFilterSel = h('select', { class: 'input input-sm', 'aria-label': 'filter by entity' }) as HTMLSelectElement;
    this.entityFilterSel.append(h('option', { value: '' }, '— all entities —'));
    this.entityFilterSel.addEventListener('change', () => {
      this.filterEntity = this.entityFilterSel.value;
      this.shown = TL_CAP;
      this.renderList();
    });
    this.searchIn = h('input', {
      class: 'input input-sm tl-search', type: 'search',
      placeholder: 'filter events…', 'aria-label': 'filter events by text',
    }) as HTMLInputElement;
    this.searchIn.addEventListener('input', () => {
      this.filterText = this.searchIn.value;
      this.shown = TL_CAP;
      this.renderList();
    });
    return h('div', { class: 'row gap6 tl-filters' },
      this.kindChipsEl, this.entityFilterSel, this.searchIn);
  }

  private renderKindChips(): void {
    clear(this.kindChipsEl);
    for (const k of TL_KIND_FILTERS) {
      const on = this.filterKind === k;
      this.kindChipsEl.append(h('button', {
        class: `chip chip-filter${on ? '' : ' off'}`, type: 'button',
        title: `${on ? 'showing' : 'show'} ${k === 'all' ? 'all kinds' : k} events`,
        onclick: () => {
          this.filterKind = k;
          this.shown = TL_CAP;
          this.renderKindChips();
          this.renderList();
        },
      }, k));
    }
  }

  /** Apply kind + entity + text filters to the loaded events and render. */
  private renderList(): void {
    clear(this.listEl);
    if (this.events.length === 0) {
      this.listEl.append(emptyState('no events yet', 'connector runs land here; add one manually above'));
      return;
    }
    const q = this.filterText.trim().toLowerCase();
    const filtered = this.events.filter((ev) =>
      (this.filterKind === 'all' || ev.kind === this.filterKind) &&
      (!this.filterEntity || ev.entity_id === this.filterEntity) &&
      (q.length === 0 ||
        ev.title.toLowerCase().includes(q) ||
        (ev.source ?? '').toLowerCase().includes(q)));
    if (filtered.length === 0) {
      this.listEl.append(emptyState('no events match the filters', 'clear the chips / search above'));
      return;
    }
    for (const ev of filtered.slice(0, this.shown)) this.listEl.append(this.eventRow(ev));
    if (filtered.length > this.shown) {
      this.listEl.append(h('button', {
        class: 'btn btn-sm tl-more', type: 'button',
        onclick: () => { this.shown += TL_CAP; this.renderList(); },
      }, `⭳ load more — ${filtered.length - this.shown} older hidden`));
    }
  }

  async refresh(caseId?: string | null): Promise<void> {
    const cid = caseId ?? this.cb.caseId();
    if (!cid) {
      clear(this.listEl);
      this.listEl.append(emptyState('no case selected', 'pick or create a case in the left rail'));
      return;
    }
    this.caseId = cid;
    let events: TimelineEvent[];
    try {
      events = await api.getTimeline(cid);
    } catch (e) {
      clear(this.listEl);
      this.listEl.append(h('div', { class: 'error-text small pad8' }, String(e instanceof Error ? e.message : e)));
      return;
    }
    // entity select options (add-event form + entity filter)
    const sel = this.el.querySelector<HTMLSelectElement>('select[aria-label="linked entity (optional)"]');
    if (sel) {
      const cur = sel.value;
      clear(sel);
      sel.append(h('option', { value: '' }, '— entity —'));
      for (const en of this.cb.entities()) {
        sel.append(h('option', { value: en.id }, `${en.etype}:${truncate(en.label, 30)}`));
      }
      sel.value = cur;
    }
    const fsel = this.entityFilterSel;
    if (fsel) {
      const cur = fsel.value;
      clear(fsel);
      fsel.append(h('option', { value: '' }, '— all entities —'));
      for (const en of this.cb.entities()) {
        fsel.append(h('option', { value: en.id }, `${en.etype}:${truncate(en.label, 26)}`));
      }
      if (cur && this.cb.entities().some((x) => x.id === cur)) fsel.value = cur;
      this.filterEntity = fsel.value;
    }

    this.events = events;
    this.renderList();
  }

  private eventRow(ev: TimelineEvent): HTMLElement {
    const entity = ev.entity_id ? this.cb.entities().find((x) => x.id === ev.entity_id) : undefined;
    // monitor "new hits" events get an amber 🆕 highlight
    const isNewHits = ev.kind === 'new_hits';
    const chev = h('button', {
      class: 'tl-chev', type: 'button', title: 'expand event detail', 'aria-expanded': 'false',
    }, '▸');
    const detail = h('div', { class: 'tl-detail', hidden: true });
    let loaded = false;

    const body = h('div', { class: 'tl-body' });
    const setOpen = (open: boolean): void => {
      detail.hidden = !open;
      chev.textContent = open ? '▾' : '▸';
      chev.setAttribute('aria-expanded', String(open));
      body.classList.toggle('open', open);
      if (open && !loaded) {
        loaded = true;
        void this.fillDetail(ev, entity, detail);
      }
    };
    const toggle = (): void => setOpen(detail.hidden);

    const head = h('div', {
      class: 'row gap6 tl-head', role: 'button', tabindex: '0', title: 'expand / collapse',
      onclick: toggle,
      onkeydown: (e: KeyboardEvent) => { if (e.key === 'Enter') toggle(); },
    },
      chev,
      h('span', { class: 'chip' }, ev.kind),
      h('span', { class: 'mono small muted' }, fmtTs(ev.ts)),
      ev.source ? h('span', { class: 'muted small' }, `· ${ev.source}`) : null,
    );

    body.append(
      head,
      h('div', { class: 'tl-title' }, isNewHits ? `🆕 ${ev.title}` : ev.title),
      ...(entity
        ? [h('a', {
          class: 'tl-entity', href: '#', role: 'button',
          onclick: (e: Event) => { e.preventDefault(); this.cb.navigate(entity.id); },
        },
          h('span', { class: 'dot dot-inline', style: `background:${etypeColor(String(entity.etype))}` }),
          entity.label)]
        : []),
      detail,
    );
    return h('div', { class: `tl-item${isNewHits ? ' tl-newhits' : ''}` }, h('div', { class: 'tl-dot' }), body);
  }

  /** Expand content: pretty event JSON, linked entity, evidence matched by ts+entity. */
  private async fillDetail(ev: TimelineEvent, entity: Entity | undefined, detail: HTMLElement): Promise<void> {
    detail.append(
      h('span', { class: 'panel-label' }, 'event detail'),
      h('pre', { class: 'mono' }, JSON.stringify({
        id: ev.id,
        ts: ev.ts,
        kind: ev.kind,
        title: ev.title,
        source: ev.source ?? null,
        entity_id: ev.entity_id ?? null,
        detail: ev.detail ?? {},
      }, null, 2)),
    );
    if (!entity) {
      detail.append(h('div', { class: 'muted small' }, 'no linked entity — evidence matching skipped'));
      return;
    }
    detail.append(h('div', {},
      'linked entity: ',
      h('a', {
        class: 'tl-entity', href: '#', role: 'button',
        onclick: (e: Event) => { e.preventDefault(); this.cb.navigate(entity.id); },
      },
        h('span', { class: 'dot dot-inline', style: `background:${etypeColor(String(entity.etype))}` }),
        entity.label),
    ));
    const box = h('div', { class: 'tl-ev' },
      h('span', { class: 'panel-label' }, 'evidence from this task'),
      h('div', { class: 'muted small' }, 'matching evidence…'),
    );
    detail.append(box);
    try {
      const all = await api.listEvidence(entity.id);
      const t0 = new Date(ev.ts).getTime();
      const matched = all.filter((v) =>
        v.subject === entity.id &&
        Math.abs(new Date(v.ts).getTime() - t0) <= EV_MATCH_WINDOW_MS);
      const note = box.querySelector<HTMLElement>('.muted');
      if (note) note.remove();
      if (matched.length === 0) {
        box.append(h('div', { class: 'muted small' }, 'no evidence within ±2min of this event'));
        return;
      }
      for (const v of matched) {
        box.append(h('div', { class: 'ev-item' },
          h('div', { class: 'row gap6' },
            h('span', { class: 'chip' }, v.kind),
            h('span', { class: 'muted small' }, fmtTs(v.ts)),
          ),
          v.url
            ? h('a', { class: 'ev-title', href: v.url, target: '_blank', rel: 'noopener noreferrer' },
              truncate(v.title ?? v.url, 80))
            : h('span', { class: 'ev-title' }, truncate(v.title ?? v.id, 80)),
          v.snippet ? h('div', { class: 'ev-snippet' }, truncate(v.snippet, 180)) : null,
        ));
      }
    } catch (e) {
      const note = box.querySelector<HTMLElement>('.muted');
      if (note) note.textContent = `evidence unavailable: ${e instanceof Error ? e.message : String(e)}`;
    }
  }

  currentCase(): string | null { return this.caseId; }
}

// ------------------------------------------------------------- ANALYSIS

export class AnalysisPane {
  readonly el: HTMLElement;
  private bodyEl: HTMLElement;
  private coldSlot: HTMLElement;
  private graph: CaseGraph | null = null;
  /** evidence cache (entity id → list) so re-renders don't refetch (N+1 guard) */
  private evCache = new Map<string, { at: number; ev: Evidence[] }>();
  private static EV_TTL = 120_000;

  constructor(private readonly cb: {
    caseId(): string | null;
    entities(): Entity[];
    labelOf(id: string): string;
    navigate(entityId: string): void;
    taskStarted(task: Task): void;
  }) {
    this.coldSlot = h('div', { class: 'cold-slot', hidden: true });
    this.bodyEl = h('div', { class: 'pane-body analysis-body' });
    this.el = h('section', { class: 'pane', id: 'pane-analysis', hidden: true },
      h('header', { class: 'pane-head' },
        h('span', { class: 'panel-label' }, 'analysis'),
        h('span', { class: 'muted small' }, 'pagerank · degree · communities · pivots'),
      ),
      this.bodyEl,
    );
  }

  /** Cold-case CTA card (rendered/managed by main). */
  setColdCard(el: HTMLElement | null): void {
    clear(this.coldSlot);
    if (el) {
      this.coldSlot.append(el);
      this.coldSlot.hidden = false;
    } else {
      this.coldSlot.hidden = true;
    }
  }

  refreshFromGraph(g: CaseGraph): void {
    this.graph = g;
    this.render();
  }

  private barGlyph(frac: number): string {
    const filled = Math.max(0, Math.min(10, Math.round(frac * 10)));
    return '▰'.repeat(filled) + '▱'.repeat(10 - filled);
  }

  /** Static info note: local triage decisions feed the fine-tuning dataset. */
  private layaNote(): HTMLElement {
    return h('div', { class: 'panel panel-sub laya-note' },
      h('div', { class: 'muted small laya-note-text' },
        'ℹ triage decisions are logged to your local dataset — run ',
        h('code', { class: 'mono' }, 'nexus/scripts/laya_export_dataset.py'),
        ' then finetune to improve the local triage model over time.'),
    );
  }

  private render(): void {
    const g = this.graph;
    clear(this.bodyEl);
    this.bodyEl.append(this.coldSlot);
    if (!g || g.nodes.length === 0) {
      this.bodyEl.append(emptyState('nothing to analyze yet', 'add entities and relations to the case'));
      this.bodyEl.append(this.layaNote());
      return;
    }
    const ents = this.cb.entities();
    const labelOf = (id: string): string => ents.find((x) => x.id === id)?.label ?? this.cb.labelOf(id);
    const etypeOf = (id: string): string => String(ents.find((x) => x.id === id)?.etype ?? '');

    // ---- centrality ---------------------------------------------------
    const pr = g.analysis.pagerank ?? {};
    const deg = g.analysis.degree ?? {};
    const ranked = Object.entries(pr).sort((a, b) => b[1] - a[1]).slice(0, 15);
    const prMax = ranked[0]?.[1] ?? 1;
    const table = h('table', { class: 'data-table' },
      h('thead', {}, h('tr', {},
        h('th', {}, '#'), h('th', {}, 'entity'), h('th', {}, 'etype'),
        h('th', { class: 'num' }, 'deg'), h('th', { class: 'num' }, 'pagerank'), h('th', {}, '')),
      ),
    );
    const tbody = h('tbody');
    ranked.forEach(([id, score], i) => {
      const ent = ents.find((x) => x.id === id);
      const detailTr = this.rowDetail(ent, deg[id] ?? 0);
      const tr = h('tr', {
        class: 'xl-row', title: 'click for source / confidence',
        onclick: () => {
          const open = detailTr.hidden;
          detailTr.hidden = !open;
          tr.classList.toggle('open', open);
        },
      },
        h('td', { class: 'mono muted' }, String(i + 1)),
        h('td', { class: 'mono' }, truncate(labelOf(id), 34)),
        h('td', {}, h('span', { class: 'chip', style: `border-color:${etypeColor(etypeOf(id))}55` }, etypeOf(id))),
        h('td', { class: 'num mono' }, String(deg[id] ?? 0)),
        h('td', { class: 'num mono' }, score.toFixed(4)),
        h('td', { class: 'bar-glyph mono' }, this.barGlyph(prMax > 0 ? score / prMax : 0)),
      );
      tbody.append(tr, detailTr);
    });
    table.append(tbody);

    // ---- communities --------------------------------------------------
    const comm = g.analysis.communities ?? {};
    const groups = new Map<string, string[]>();
    for (const [id, cidv] of Object.entries(comm)) {
      const key = String(cidv);
      const arr = groups.get(key) ?? [];
      arr.push(id);
      groups.set(key, arr);
    }
    const comps = g.analysis.components ?? [];
    const commEl = h('div', { class: 'comm-wrap' },
      h('div', { class: 'muted small' },
        `${comps.length} connected component${comps.length === 1 ? '' : 's'} (${comps.map((c) => c.length).join(', ')})`),
      ...(groups.size === 0
        ? [h('div', { class: 'muted small pad6' }, 'no communities computed')]
        : [...groups.entries()]
          .sort((a, b) => b[1].length - a[1].length)
          .map(([cid, ids]) => h('div', { class: 'comm-group' },
            h('div', { class: 'panel-label' }, `community ${cid} · ${ids.length}`),
            h('div', { class: 'comm-members' },
              ...ids.map((id) => h('span', {
                class: 'chip chip-node', title: id,
                onclick: () => this.cb.navigate(id),
              },
              h('span', { class: 'dot dot-inline', style: `background:${etypeColor(etypeOf(id))}` }),
              truncate(labelOf(id), 26)))),
          ))),
    );

    // ---- pivots ---------------------------------------------------------
    const pivotsBox = h('div', { class: 'pivots-box' });
    const sel = h('select', { class: 'input input-sm', 'aria-label': 'pivot entity' }) as HTMLSelectElement;
    const pivotEntities = [...ents].sort((a, b) => (pr[b.id] ?? 0) - (pr[a.id] ?? 0)).slice(0, 15);
    for (const e of pivotEntities) sel.append(h('option', { value: e.id }, `${e.etype}:${truncate(e.label, 26)}`));
    const pivotList = h('div', { class: 'pivots-wrap open' });
    const loadPivots = (): void => {
      const cid = this.cb.caseId();
      const eid = sel.value;
      if (!cid || !eid) return;
      clear(pivotList);
      pivotList.append(h('div', { class: 'muted small pad6' }, 'loading…'));
      void guarded(api.getPivots(cid, eid).then(({ pivots }) => {
        clear(pivotList);
        const ent = ents.find((x) => x.id === eid);
        if (!ent) return;
        if (pivots.length === 0) pivotList.append(h('div', { class: 'muted small pad6' }, 'no pivot suggestions for this entity'));
        for (const p of pivots) pivotList.append(this.pivotCard(p, ent, cid));
        return pivots;
      }));
    };
    sel.addEventListener('change', loadPivots);
    pivotsBox.append(
      h('div', { class: 'row gap6' }, sel,
        h('button', { class: 'btn btn-sm', type: 'button', onclick: loadPivots }, '↻')),
      pivotList,
    );

    this.bodyEl.append(
      h('div', { class: 'analysis-grid' },
        h('div', { class: 'panel panel-sub' },
          h('header', { class: 'panel-head' }, h('span', { class: 'panel-label' }, 'centrality · top 15 pagerank')),
          h('div', { class: 'table-scroll' }, table),
        ),
        h('div', { class: 'stack' },
          h('div', { class: 'panel panel-sub' },
            h('header', { class: 'panel-head' }, h('span', { class: 'panel-label' }, 'communities')),
            commEl,
          ),
          h('div', { class: 'panel panel-sub' },
            h('header', { class: 'panel-head' }, h('span', { class: 'panel-label' }, 'pivot suggestions')),
            pivotsBox,
          ),
        ),
      ),
      this.sourcesPanel(ents, pr),
      this.layaNote(),
    );
    loadPivots();
  }

  /** Expandable row detail: source url, confidence, relations count. */
  private rowDetail(ent: Entity | undefined, relCount: number): HTMLElement {
    const td = h('td', { colSpan: 6 });
    const tr = h('tr', { class: 'xl-detail', hidden: true }, td);
    if (!ent) {
      td.append(h('span', { class: 'muted small' }, 'entity not on this graph'));
      return tr;
    }
    const kv = (k: string, v: string): HTMLElement => h('div', { class: 'xl-kv' },
      h('span', { class: 'xl-k' }, k), h('span', { class: 'xl-v mono' }, v));
    td.append(kv('entity id', ent.id), kv('confidence', ent.confidence.toFixed(2)), kv('relations', String(relCount)));
    const url = typeof ent.data?.url === 'string' ? ent.data.url : '';
    if (url) {
      let host = url;
      try { host = new URL(url).hostname; } catch { /* keep raw */ }
      td.append(h('div', { class: 'xl-kv xl-source' },
        h('span', { class: 'xl-k' }, 'source'),
        h('a', { class: 'src-link', href: url, target: '_blank', rel: 'noopener noreferrer' }, 'open source ↗'),
        h('span', { class: 'src-host mono', title: url }, host),
      ));
    } else {
      td.append(kv('source', '—'));
    }
    return tr;
  }

  /**
   * Sources panel: every case source URL as a clickable link — entity
   * data.url fields immediately, plus evidence lists for the top entities
   * (capped at 25 fetches to avoid N+1). Evidence cached 120s per entity.
   */
  private sourcesPanel(ents: Entity[], pr: Record<string, number>): HTMLElement {
    const panel = h('div', { class: 'panel panel-sub sources-panel' },
      h('header', { class: 'panel-head' }, h('span', { class: 'panel-label' }, 'sources · case evidence links')),
    );
    const rows = h('div', { class: 'sources-rows' });
    panel.append(rows);
    const seen = new Set<string>();
    const addRow = (label: string, etype: string, url: string, navigateId?: string): void => {
      if (seen.has(url)) return;
      seen.add(url);
      let host = url;
      try { host = new URL(url).hostname; } catch { /* keep raw */ }
      rows.append(h('div', { class: 'src-row' },
        h('span', { class: 'dot dot-inline', style: `background:${etypeColor(etype)}`, title: etype }),
        navigateId
          ? h('a', {
            class: 'src-label', href: '#', role: 'button', title: navigateId,
            onclick: (e: Event) => { e.preventDefault(); this.cb.navigate(navigateId); },
          }, truncate(label, 44))
          : h('span', { class: 'src-label', title: label }, truncate(label, 44)),
        h('span', { class: 'src-host mono', title: url }, host),
        h('a', { class: 'src-link', href: url, target: '_blank', rel: 'noopener noreferrer' }, 'open source ↗'),
      ));
    };
    for (const e of ents) {
      const url = typeof e.data?.url === 'string' ? e.data.url : '';
      if (url) addRow(e.label, String(e.etype), url, e.id);
    }
    const note = h('div', { class: 'muted small pad6' }, 'loading evidence…');
    rows.append(note);

    const topIds = Object.entries(pr).sort((a, b) => b[1] - a[1]).slice(0, 25).map(([id]) => id);
    const fetchOne = async (id: string): Promise<Evidence[]> => {
      const c = this.evCache.get(id);
      if (c && Date.now() - c.at < AnalysisPane.EV_TTL) return c.ev;
      try {
        const ev = await api.listEvidence(id);
        this.evCache.set(id, { at: Date.now(), ev });
        return ev;
      } catch {
        return [];
      }
    };
    void Promise.all(topIds.map((id) => fetchOne(id))).then((batches) => {
      note.remove();
      batches.forEach((ev, i) => {
        const id = topIds[i];
        const ent = ents.find((x) => x.id === id);
        for (const v of ev) {
          if (!v.url) continue;
          addRow(v.title ?? v.url, String(ent?.etype ?? 'note'), v.url, ent?.id);
        }
      });
      if (rows.children.length === 0) {
        rows.append(h('div', { class: 'muted small pad6' }, 'no source links on this case yet'));
      }
    });
    return panel;
  }

  private pivotCard(p: { entity_id: string; action: string; reason: string; priority: number }, ent: Entity, caseId: string): HTMLElement {
    return h('div', { class: 'pivot-card' },
      h('div', { class: 'row gap6' },
        h('span', { class: 'chip chip-action mono' }, p.action),
        h('span', { class: 'pivot-priority mono', title: `priority ${p.priority.toFixed(2)}` }, p.priority.toFixed(2)),
      ),
      h('div', { class: 'pivot-reason muted small' }, p.reason),
      h('button', {
        class: 'btn btn-sm btn-primary', type: 'button',
        onclick: () => {
          const { kind, params } = pivotToTask(p.action, ent);
          void guarded(api.createTask(caseId, { kind, target: ent.id, params }).then((t) => {
            this.cb.taskStarted(t);
            return t;
          }), `${kind} queued from pivot`);
        },
      }, 'run'),
    );
  }
}

// ---------------------------------------------------------------- STORY

export class StoryPane {
  readonly el: HTMLElement;
  private dossierEl: HTMLElement;
  private briefEl: HTMLElement;
  private dossierSrc = '';
  private briefSrc = '';
  private coldSlot: HTMLElement;
  private cardsEl: HTMLElement;
  private genSel: HTMLSelectElement;
  private genBtn: HTMLButtonElement;
  private docHeadEl: HTMLElement;
  private docEl: HTMLElement;
  private docSrc = '';

  constructor(private readonly cb: {
    caseId(): string | null;
    case(): Case | null;
    entities(): Entity[];
    graphChanged(): void;
  }) {
    this.dossierEl = h('div', { class: 'md' });
    this.briefEl = h('div', { class: 'md' });
    this.coldSlot = h('div', { class: 'cold-slot', hidden: true });
    this.cardsEl = h('div', { class: 'story-cards' });
    this.docHeadEl = h('span', { class: 'panel-label' }, 'select a story card');
    this.docEl = h('div', { class: 'md story-doc-md' });

    const pushBtn = h('button', {
      class: 'btn btn-sm', type: 'button', title: 'POST /api/archon/push_case',
      onclick: () => {
        const cid = this.cb.caseId();
        if (!cid) return;
        void guarded(api.archonPushCase({ case_id: cid }).then((r) => {
          const name = r.sandbox && typeof r.sandbox === 'object' && 'name' in r.sandbox
            ? String((r.sandbox as Record<string, unknown>).name) : 'sandbox';
          return `pushed to archon: ${name}`;
        }), undefined);
      },
    }, '⇪ push case to archon');

    // generate bar: GLM story for a person via POST /api/cases/{id}/story
    this.genSel = h('select', { class: 'input input-sm', 'aria-label': 'story person' }) as HTMLSelectElement;
    this.genBtn = h('button', {
      class: 'btn btn-sm btn-primary', type: 'button', title: 'POST /api/cases/{id}/story — GLM writes the piece',
      onclick: () => void this.generate(),
    }, '✎ generate story') as HTMLButtonElement;

    const docPanel = h('div', { class: 'story-doc' },
      h('div', { class: 'row gap8 story-doc-head' },
        this.docHeadEl,
        h('span', { class: 'flex-spacer' }),
        h('button', {
          class: 'btn btn-ghost btn-sm', type: 'button', title: 'copy markdown',
          onclick: () => {
            void copyText(this.docSrc).then((ok) => toast(ok ? 'story copied' : 'copy failed', ok ? 'ok' : 'error'));
          },
        }, '⧉ copy'),
        h('button', {
          class: 'btn btn-ghost btn-sm', type: 'button', title: 'download .md',
          onclick: () => {
            const c = this.cb.case();
            downloadText(`${c?.slug ?? 'case'}-story.md`, this.docSrc);
          },
        }, '⭳ .md'),
      ),
      this.docEl,
    );

    const storiesPanel = h('div', { class: 'panel panel-sub story-panel stories-panel' },
      h('header', { class: 'panel-head' },
        h('span', { class: 'panel-label' }, 'stories · article entities in this case'),
      ),
      h('div', { class: 'story-gen' },
        h('span', { class: 'muted small' }, 'generate for:'),
        this.genSel,
        this.genBtn,
      ),
      this.cardsEl,
      docPanel,
    );

    // exports: dossier CSV + print/PDF (print stylesheet shows story only)
    const csvBtn = h('button', {
      class: 'btn btn-sm', type: 'button', title: 'GET /api/cases/{id}/dossier.csv — download case CSV',
      onclick: () => {
        const cid = this.cb.caseId();
        if (!cid) { toast('select a case first', 'warn'); return; }
        void guarded(api.dossierCsv(cid).then((csv) => {
          downloadText(`${this.cb.case()?.slug ?? 'case'}-dossier.csv`, csv, 'text/csv');
          return csv;
        }), 'dossier.csv downloaded');
      },
    }, '⬇ CSV');
    const printBtn = h('button', {
      class: 'btn btn-sm', type: 'button', title: 'print / save as PDF — story + dossier only',
      onclick: () => {
        document.body.classList.add('print-story');
        const cleanup = (): void => {
          document.body.classList.remove('print-story');
          window.removeEventListener('afterprint', cleanup);
        };
        window.addEventListener('afterprint', cleanup);
        window.print();
      },
    }, '🖨 PDF');

    this.el = h('section', { class: 'pane', id: 'pane-story', hidden: true },
      h('header', { class: 'pane-head' },
        h('span', { class: 'panel-label' }, 'story'),
        h('span', { class: 'flex-spacer' }),
        csvBtn, printBtn, pushBtn,
      ),
      h('div', { class: 'pane-body story-body' },
        this.coldSlot,
        storiesPanel,
        h('div', { class: 'story-grid' },
          this.docPanel('dossier', this.dossierEl, () => this.dossierSrc, 'dossier'),
          this.docPanel('article brief', this.briefEl, () => this.briefSrc, 'brief'),
        ),
      ),
    );
  }

  /** Cold-case CTA card (rendered/managed by main). */
  setColdCard(el: HTMLElement | null): void {
    clear(this.coldSlot);
    if (el) {
      this.coldSlot.append(el);
      this.coldSlot.hidden = false;
    } else {
      this.coldSlot.hidden = true;
    }
  }

  private async generate(): Promise<void> {
    const cid = this.cb.caseId();
    const pid = this.genSel.value;
    if (!cid) { toast('select a case first', 'warn'); return; }
    if (!pid) { toast('no person selected — add a person entity first', 'warn'); return; }
    this.genBtn.disabled = true;
    void guarded(
      api.generateStory(cid, pid).then((r) => {
        this.cb.graphChanged(); // article entity + gold has-story border on the person
        void this.refresh(cid);
        void this.loadDocById(r.article_id, r.story_md);
        return r;
      }),
      () => 'story generated — article added to the graph',
    ).finally(() => { this.genBtn.disabled = false; });
  }

  private async loadDocById(articleId: string, fallbackMd: string): Promise<void> {
    try {
      const doc = await api.getDoc(articleId);
      this.docSrc = doc || fallbackMd;
    } catch {
      this.docSrc = fallbackMd; // endpoint or doc missing — story_md came from the POST
    }
    this.docHeadEl.textContent = this.cb.entities().find((x) => x.id === articleId)?.label ?? 'generated story';
    renderMarkdownInto(this.docEl, this.docSrc || '> empty doc');
    for (const c of Array.from(this.cardsEl.children)) c.classList.toggle('active', c.id === `story-card-${articleId}`);
  }

  private docPanel(title: string, into: HTMLElement, src: () => string, fileTag: string): HTMLElement {
    return h('div', { class: 'panel panel-sub story-panel' },
      h('header', { class: 'panel-head' },
        h('span', { class: 'panel-label' }, title),
        h('span', { class: 'flex-spacer' }),
        h('button', {
          class: 'btn btn-ghost btn-sm', type: 'button', title: 'copy markdown',
          onclick: () => {
            void copyText(src()).then((ok) => toast(ok ? `${title} copied` : 'copy failed', ok ? 'ok' : 'error'));
          },
        }, '⧉ copy'),
        h('button', {
          class: 'btn btn-ghost btn-sm', type: 'button', title: 'download .md',
          onclick: () => {
            const c = this.cb.case();
            downloadText(`${c?.slug ?? 'case'}-${fileTag}.md`, src());
          },
        }, '⭳ .md'),
      ),
      h('div', { class: 'story-scroll' }, into),
    );
  }

  private renderStories(): void {
    // generate bar options
    const persons = this.cb.entities().filter((e) => String(e.etype) === 'person');
    const cur = this.genSel.value;
    clear(this.genSel);
    this.genSel.append(h('option', { value: '' }, persons.length === 0 ? '— no person entities —' : '— pick a person —'));
    for (const p of persons) this.genSel.append(h('option', { value: p.id }, truncate(p.label, 32)));
    if (cur && persons.some((p) => p.id === cur)) this.genSel.value = cur;
    this.genBtn.disabled = persons.length === 0;
    this.genBtn.title = persons.length === 0
      ? 'add a person entity first (left rail or inspector)'
      : 'POST /api/cases/{id}/story — GLM writes the piece';

    // story cards: one per article entity
    const articles = this.cb.entities().filter((e) => String(e.etype) === 'article');
    clear(this.cardsEl);
    if (articles.length === 0) {
      this.cardsEl.append(h('div', { class: 'muted small pad6' },
        'no story articles yet — generate one above or from a person in the inspector'));
      return;
    }
    for (const art of articles) {
      this.cardsEl.append(h('button', {
        class: 'story-card', type: 'button', id: `story-card-${art.id}`,
        title: `${art.label} — click to read`,
        onclick: () => void this.loadDoc(art),
      },
        h('span', { class: 'dot dot-inline', style: `background:${etypeColor('article')}` }),
        truncate(art.label, 40),
      ));
    }
  }

  private async loadDoc(art: Entity): Promise<void> {
    this.docHeadEl.textContent = art.label;
    renderMarkdownInto(this.docEl, '*loading…*');
    try {
      const doc = await api.getDoc(art.id);
      this.docSrc = doc ?? '';
      renderMarkdownInto(this.docEl, this.docSrc || '> empty doc');
    } catch (e) {
      this.docSrc = '';
      renderMarkdownInto(this.docEl, `> story unavailable: ${e instanceof Error ? e.message : String(e)}`);
    }
    for (const c of Array.from(this.cardsEl.children)) c.classList.toggle('active', c.id === `story-card-${art.id}`);
  }

  async refresh(caseId?: string | null): Promise<void> {
    const cid = caseId ?? this.cb.caseId();
    this.renderStories();
    if (!cid) {
      this.dossierEl.innerHTML = '';
      this.briefEl.innerHTML = '';
      this.dossierEl.append(emptyState('no case selected'));
      this.briefEl.append(emptyState('no case selected'));
      return;
    }
    const [dossier, brief] = await Promise.allSettled([
      api.dossierMd(cid), api.briefMd(cid),
    ]);
    if (dossier.status === 'fulfilled') {
      this.dossierSrc = dossier.value;
      renderMarkdownInto(this.dossierEl, dossier.value);
    } else {
      this.dossierSrc = '';
      renderMarkdownInto(this.dossierEl, `> dossier unavailable: ${dossier.reason}`);
    }
    if (brief.status === 'fulfilled') {
      this.briefSrc = brief.value;
      renderMarkdownInto(this.briefEl, brief.value);
    } else {
      this.briefSrc = '';
      renderMarkdownInto(this.briefEl, `> brief unavailable: ${brief.reason}`);
    }
  }
}
