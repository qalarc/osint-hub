/**
 * Right inspector drawer: entity fields, data JSON, relations, evidence,
 * wiki doc editor, connector actions, pivots, merge, delete.
 */
import { api, type MergePreview } from './api';
import {
  clear, emptyState, fmtTs, guarded, h, inputModal, openModal, timeAgo, toast, truncate,
} from './dom';
import { caps, onCapsChange } from './caps';
import { etypeColor } from './graph';
import {
  type Entity, type EntityDetail, type PivotSuggestion, type Relation, type Task,
} from './types';

/** One value of an entity's record, as a line a person can read. */
function said(v: unknown): string {
  if (typeof v === 'string') return v;
  if (typeof v === 'number' || typeof v === 'boolean') return String(v);
  if (Array.isArray(v)) {
    const parts = v.map(said);
    return parts.length > 8 ? `${parts.length}: ${parts.slice(0, 8).join(', ')}…` : parts.join(', ');
  }
  if (v && typeof v === 'object') {
    return Object.entries(v as Record<string, unknown>)
      .filter(([, x]) => x !== null && x !== undefined && x !== '')
      .map(([k, x]) => `${k.replace(/_/g, ' ')} ${said(x)}`)
      .join(' · ');
  }
  return String(v);
}

/** The entity's record as rows: `[key, value]` for what is on file. */
export function factsOf(data: unknown): Array<[string, string]> {
  if (!data || typeof data !== 'object' || Array.isArray(data)) return [];
  const out: Array<[string, string]> = [];
  for (const [key, raw] of Object.entries(data as Record<string, unknown>)) {
    if (raw === null || raw === undefined || raw === '') continue;
    // the open-web search of a phone number, as one sentence
    if (key === 'web' && raw && typeof raw === 'object' && !Array.isArray(raw)) {
      const w = raw as Record<string, unknown>;
      const n = (k: string) => Number(w[k] ?? 0);
      const forms = Array.isArray(w.queries) ? w.queries.length : 0;
      const text = [
        `searched in ${forms} form${forms === 1 ? '' : 's'}`,
        `${n('listed')} page${n('listed') === 1 ? '' : 's'} listed`,
        `${n('read')} read`,
        n('publishes') ? `${n('publishes')} publish it` : 'none read publishes it',
        n('other') ? `${n('other')} about other numbers` : '',
        n('unreadable') ? `${n('unreadable')} could not be read` : '',
        n('failed_searches') ? `${n('failed_searches')} search${n('failed_searches') === 1 ? '' : 'es'} unanswered` : '',
      ].filter(Boolean).join(' · ');
      if (text) out.push(['open web', text]);
      continue;
    }
    const text = said(raw);
    if (text) out.push([key.replace(/_/g, ' '), text]);
  }
  return out;
}

export interface InspectorCallbacks {
  caseId(): string | null;
  labelOf(id: string): string;
  entities(): Entity[];
  navigate(entityId: string): void;
  graphChanged(): void;
  taskStarted(task: Task): void;
}

/** hub_scan kind for an entity's etype */
function scanKindFor(etype: string): string {
  if (etype === 'email') return 'email';
  if (etype === 'phone') return 'phone';
  if (etype === 'image') return 'image';
  return 'username'; // username / alias / person / fallback
}

/** flowsint enrichers suggested by etype */
function enrichersFor(etype: string): string[] {
  switch (etype) {
    case 'domain':
    case 'subdomain':
      return ['subdomain_discovery', 'dns_lookup', 'whois_lookup'];
    case 'ip':
      return ['reverse_dns', 'geoip', 'ports'];
    case 'website':
      return ['http_headers', 'tech_stack'];
    case 'email':
      return ['breach_check', 'gravatar'];
    case 'phone':
      return ['phone_lookup', 'carrier'];
    case 'username':
    case 'person':
      return ['account_search'];
    case 'wallet':
      return ['balance', 'tx_history'];
    default:
      return ['basic'];
  }
}

/** map a pivot action like "flowsint_enrich:subdomain_discovery" to a task */
export function pivotToTask(
  action: string, entity: Entity,
): { kind: string; params: Record<string, unknown> } {
  const i = action.indexOf(':');
  const head = i >= 0 ? action.slice(0, i) : action;
  const rest = i >= 0 ? action.slice(i + 1) : null;
  switch (head) {
    case 'hub_scan':
      return { kind: 'hub_scan', params: { scan: rest ?? 'username', value: entity.label } };
    case 'flowsint_enrich':
      return { kind: 'flowsint_enrich', params: { enrichers: rest ? [rest] : enrichersFor(String(entity.etype)) } };
    case 'openplanter_research':
      return { kind: 'openplanter_research', params: rest ? { question: rest } : {} };
    case 'archon_ground':
      return { kind: 'archon_ground', params: rest ? { question: rest } : {} };
    case 'web_pivots':
      return { kind: 'web_pivots', params: {} };
    case 'investigate':
    case 'agent_investigate':
    case 'link_names':
    case 'email_waterfall':
      // the investigations take no parameters — the target says it all
      return { kind: head, params: {} };
    default:
      return { kind: head, params: rest ? { scan: rest } : {} };
  }
}

export class Inspector {
  readonly el: HTMLElement;
  private entityId: string | null = null;
  private detail: EntityDetail | null = null;
  private subtab: 'inspect' | 'wiki' = 'inspect';

  private headEl: HTMLElement;
  private bodyEl: HTMLElement;
  private closeBtn: HTMLElement;

  constructor(private readonly cb: InspectorCallbacks) {
    this.headEl = h('div', { class: 'inspector-head' });
    this.bodyEl = h('div', { class: 'inspector-body' });
    this.closeBtn = h('button', {
      class: 'btn btn-ghost btn-sm', type: 'button', title: 'close',
      onclick: () => this.close(),
    }, '✕');
    this.el = h('aside', { class: 'rail rail-right', id: 'rail-right', hidden: true },
      h('div', { class: 'panel panel-rail panel-fill' },
        h('header', { class: 'panel-head' },
          h('span', { class: 'panel-label' }, 'inspector'),
          this.closeBtn,
        ),
        this.headEl,
        this.bodyEl,
      ),
    );
  }

  get isOpen(): boolean { return !this.el.hidden; }
  get currentId(): string | null { return this.entityId; }

  open(id: string): void {
    this.entityId = id;
    this.el.hidden = false;
    this.el.classList.add('open');
    void this.load();
  }

  close(): void {
    this.entityId = null;
    this.detail = null;
    this.el.hidden = true;
    this.el.classList.remove('open');
  }

  /** re-fetch if open; tolerate the entity having vanished; never clobber active typing */
  async refresh(): Promise<void> {
    if (!this.entityId) return;
    const ae = document.activeElement as HTMLElement | null;
    if (ae && this.el.contains(ae) && (ae.tagName === 'TEXTAREA' || ae.tagName === 'INPUT')) return;
    try {
      await api.getEntity(this.entityId);
    } catch {
      this.close();
      return;
    }
    await this.load();
  }

  private async load(): Promise<void> {
    if (!this.entityId) return;
    const id = this.entityId;
    let d: EntityDetail;
    try {
      d = await api.getEntity(id);
    } catch (e) {
      toast(e instanceof Error ? e.message : String(e), 'error');
      this.close();
      return;
    }
    if (this.entityId !== id) return; // switched away meanwhile
    this.detail = d;
    this.renderHead(d.entity);
    if (this.subtab === 'wiki') this.renderWiki(d);
    else this.renderInspect(d);
  }

  // ------------------------------------------------------------ header
  private renderHead(e: Entity): void {
    clear(this.headEl);
    const color = etypeColor(String(e.etype));
    this.headEl.append(
      h('div', { class: 'inspector-title' },
        h('span', { class: 'dot', style: `background:${color};box-shadow:0 0 6px ${color}66` }),
        h('span', { class: 'inspector-label', title: e.label }, e.label),
      ),
      h('div', { class: 'muted small mono' }, `${e.id} · ${e.etype}`),
    );
  }

  // ---------------------------------------------------------- inspect tab
  private renderInspect(d: EntityDetail): void {
    const e = d.entity;
    clear(this.bodyEl);
    this.bodyEl.append(this.subtabs());

    // GLM story blurb (set by POST /api/cases/{id}/story) — highlight box
    const blurb = e.data?.story_blurb;
    if (typeof blurb === 'string' && blurb) {
      this.bodyEl.append(h('div', { class: 'blurb-box' },
        h('span', { class: 'panel-label' }, 'story blurb'),
        h('div', { class: 'blurb-text' }, blurb),
      ));
    }

    // fields
    const labelInput = h('input', { class: 'input input-sm', type: 'text', value: e.label, spellcheck: 'false' }) as HTMLInputElement;
    const commitLabel = (): void => {
      const v = labelInput.value.trim();
      if (!v || v === e.label) return;
      void guarded(api.patchEntity(e.id, { label: v }).then(() => { this.cb.graphChanged(); }), 'label updated');
    };
    labelInput.addEventListener('blur', commitLabel);
    labelInput.addEventListener('keydown', (ev) => { if (ev.key === 'Enter') labelInput.blur(); });

    // etype is contract-fixed at creation (PATCH has no etype field) → read-only chip
    const etypeChip = h('span', {
      class: 'chip chip-etype mono',
      title: 'etype is fixed at creation (server dedup key)',
      style: `border-color:${etypeColor(String(e.etype))}55`,
    }, String(e.etype));

    const confRange = h('input', { class: 'range', type: 'range', min: '0', max: '1', step: '0.05', value: String(e.confidence) }) as HTMLInputElement;
    const confVal = h('span', { class: 'mono small' }, e.confidence.toFixed(2));
    confRange.addEventListener('input', () => { confVal.textContent = Number(confRange.value).toFixed(2); });
    confRange.addEventListener('change', () => {
      void guarded(api.patchEntity(e.id, { confidence: Number(confRange.value) }), 'confidence updated');
    });

    const pinnedBtn = h('button', {
      class: `btn btn-sm${e.pinned ? ' btn-primary' : ''}`, type: 'button',
      onclick: () => {
        void guarded(api.patchEntity(e.id, { pinned: !e.pinned }).then(() => {
          void this.load(); this.cb.graphChanged();
        }), e.pinned ? 'unpinned' : 'pinned');
      },
    }, e.pinned ? '★ pinned' : '☆ pinned');

    // data JSON
    const dataTa = h('textarea', {
      class: 'textarea textarea-sm mono', rows: '5', spellcheck: 'false',
    }) as HTMLTextAreaElement;
    dataTa.value = JSON.stringify(e.data ?? {}, null, 2);
    const applyData = h('button', {
      class: 'btn btn-sm', type: 'button',
      onclick: () => {
        try {
          const parsed: unknown = JSON.parse(dataTa.value);
          if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
            throw new Error('data must be a JSON object');
          }
          void guarded(api.patchEntity(e.id, { data: parsed as Record<string, unknown> }), 'data saved');
        } catch (err) {
          toast(err instanceof Error ? err.message : String(err), 'error');
        }
      },
    }, 'apply data');

    // relations
    const relList = h('div', { class: 'rel-list' });
    if (d.relations.length === 0) {
      relList.append(h('div', { class: 'muted small pad6' }, 'no relations'));
    }
    for (const r of d.relations) {
      relList.append(this.relRow(r, e.id));
    }

    // evidence — the findings first; search-engine links to try by hand are
    // folded away below them (a phone scan alone brings forty-odd)
    // one line per finding: its kind, what it says, when — then the detail
    const evidenceRow = (v: EntityDetail['evidence'][number]) =>
      h('div', { class: 'ev-item' },
        h('div', { class: 'ev-line' },
          h('span', { class: 'chip' }, v.kind),
          v.url
            ? h('a', { class: 'ev-title', href: v.url, target: '_blank', rel: 'noopener noreferrer' },
              truncate(v.title ?? v.url, 80))
            : h('span', { class: 'ev-title' }, truncate(v.title ?? v.id, 80)),
          h('span', { class: 'muted small ev-ts', title: fmtTs(v.ts) }, timeAgo(v.ts)),
        ),
        v.snippet ? h('div', { class: 'ev-snippet' }, truncate(v.snippet, 180)) : null,
      );
    const isSearchLink = (v: EntityDetail['evidence'][number]) => (v.raw as { kind?: unknown } | null)?.kind === 'search_link';
    const links = d.evidence.filter(isSearchLink);
    const findings = d.evidence.filter((v) => !isSearchLink(v));
    const evList = h('div', { class: 'ev-list' });
    if (findings.length === 0 && links.length === 0) {
      evList.append(h('div', { class: 'muted small pad6' }, 'no evidence attached'));
    }
    for (const v of findings) evList.append(evidenceRow(v));
    if (links.length > 0) {
      evList.append(
        h('details', { class: 'ev-links' },
          h('summary', null, `search links to try by hand · ${links.length}`),
          h('div', { class: 'muted small ev-links-note' }, 'Search-engine pages, not findings — nothing here was read or checked.'),
          ...links.map(evidenceRow),
        ),
      );
    }
    const evidenceLabel = `evidence · ${findings.length}${links.length > 0 ? ` (+${links.length} search links)` : ''}`;

    // what is on file, as rows a person can read; the JSON stays, below, for editing
    const facts = factsOf(e.data);
    const factsBlock = facts.length > 0
      ? h('div', { class: 'field' },
        h('span', { class: 'panel-label' }, 'on file'),
        h('dl', { class: 'facts' }, ...facts.flatMap(([k, v]) => [h('dt', null, k), h('dd', null, v)])),
      )
      : null;

    this.bodyEl.append(
      h('div', { class: 'grid2 gap6' }, labelInput, etypeChip),
      h('div', { class: 'row gap8 conf-row' },
        h('span', { class: 'field-label' }, 'conf'), confRange, confVal, pinnedBtn,
      ),
      ...(factsBlock ? [factsBlock] : []),
      h('div', { class: 'field' },
        h('span', { class: 'panel-label' }, `relations · ${d.relations.length}`),
        relList,
      ),
      h('div', { class: 'field' },
        h('span', { class: 'panel-label' }, evidenceLabel),
        evList,
      ),
      h('div', { class: 'field' },
        h('span', { class: 'field-label' }, 'data (json)'),
        dataTa, applyData,
      ),
      ...(String(e.etype) === 'person' ? [this.sweepResultsSection(e), this.identitySection(e)] : []),
      ...(String(e.etype) === 'username' ? [this.handleIdentitySection(e)] : []),
      ...(String(e.etype) === 'social_profile' ? [this.profileSection(e)] : []),
      ...(['person', 'username'].includes(String(e.etype)) ? [this.suggestionsSection(e)] : []),
      ...(['person', 'username'].includes(String(e.etype)) ? [this.monitorSection(e)] : []),
      ...(String(e.etype) === 'email' ? [this.breachSection(e)] : []),
      ...(String(e.etype) === 'username' ? [this.breachHintSection(e)] : []),
      this.actionsSection(e),
    );
  }

  /**
   * Diff-watch toggle (private instance): POST /api/cases/{id}/monitors
   * {entity_id, kind, interval_hours:24}; when one exists show its state +
   * a stop button (DELETE /api/monitors/{id}).
   */
  private monitorSection(e: Entity): HTMLElement {
    const wrap = h('div', { class: 'field monitor-field' },
      h('span', { class: 'panel-label' }, 'monitor'),
      h('div', { class: 'muted small' }, 'checking…'),
    );
    const caseId = this.cb.caseId();
    if (!caseId) {
      const body = wrap.querySelector<HTMLElement>('.muted');
      if (body) body.textContent = 'no case selected';
      return wrap;
    }
    const rerender = (): void => {
      if (this.entityId !== e.id) return; // switched entity meanwhile
      wrap.replaceWith(this.monitorSection(e));
    };
    void api.listMonitors(caseId).then(({ monitors }) => {
      const body = wrap.querySelector<HTMLElement>('.muted');
      if (!body) return; // section torn down
      const mine = monitors.find((m) => m.entity_id === e.id);
      if (mine) {
        body.remove();
        wrap.append(
          h('div', { class: 'row gap6 monitor-state' },
            h('span', { class: 'dot dot-warn', title: 'monitor active' }),
            h('span', { class: 'small' },
              `watching — every ${mine.interval_hours}h · new hits last run: ${mine.last_new_hits ?? 0}`),
          ),
          h('button', {
            class: 'btn btn-sm btn-danger', type: 'button', title: 'DELETE /api/monitors/{id}',
            onclick: () => {
              void guarded(api.deleteMonitor(mine.id).then((r) => {
                rerender();
                return r;
              }), 'monitor stopped');
            },
          }, '⏹ stop watching'),
        );
        return;
      }
      body.remove();
      wrap.append(h('button', {
        class: 'btn btn-sm', type: 'button',
        title: 'POST /api/cases/{id}/monitors — re-run every 24h and diff new hits into the timeline',
        onclick: () => {
          const kind = String(e.etype) === 'person' ? 'person_sweep' : 'hub_scan';
          void guarded(api.createMonitor(caseId, {
            entity_id: e.id, kind, interval_hours: 24,
          }).then((r) => {
            rerender();
            return r;
          }), 'watching — re-runs every 24h, 🆕 hits land in the timeline');
        },
      }, '⏱ watch for changes'));
    }).catch((err) => {
      const body = wrap.querySelector<HTMLElement>('.muted');
      if (body) body.textContent = `monitors unavailable: ${err instanceof Error ? err.message : String(err)}`;
    });
    return wrap;
  }

  /** Email entities: GET /api/entities/{id}/breaches → breach cards or hint. */
  private breachSection(e: Entity): HTMLElement {
    const wrap = h('div', { class: 'field breach-field' },
      h('span', { class: 'panel-label' }, 'breach check'),
      h('div', { class: 'muted small' }, 'checking…'),
    );
    void api.breaches(e.id).then((r) => {
      const body = wrap.querySelector<HTMLElement>('.muted');
      if (!body) return;
      if (r.hint) {
        body.textContent = r.hint;
        return;
      }
      const breaches = r.breaches ?? [];
      body.remove();
      if (breaches.length === 0) {
        wrap.append(h('div', { class: 'muted small' }, 'no known breaches for this address ✓'));
        return;
      }
      const list = h('div', { class: 'breach-list' });
      for (const b of breaches) {
        list.append(h('div', { class: 'breach-row' },
          h('div', { class: 'row gap6' },
            h('span', { class: 'breach-title' }, b.title),
            h('span', { class: 'muted small mono' }, b.date ? String(b.date).slice(0, 10) : '—'),
          ),
          h('div', { class: 'row gap6 wrap breach-meta' },
            b.domain ? h('span', { class: 'mono muted small' }, b.domain) : null,
            h('span', { class: 'chip chip-rel mono', title: 'accounts exposed' }, `${b.pwn_count} pwned`),
            ...(b.data_classes ?? []).map((dc) => h('span', { class: 'chip dc-chip' }, dc)),
          ),
        ));
      }
      wrap.append(list);
    }).catch((err) => {
      const body = wrap.querySelector<HTMLElement>('.muted');
      if (body) body.textContent = `breach check unavailable: ${err instanceof Error ? err.message : String(err)}`;
    });
    return wrap;
  }

  /** Username entities: flowsint breach-pivot hint + one-click enrich. */
  private breachHintSection(e: Entity): HTMLElement {
    return h('div', { class: 'field breach-field' },
      h('span', { class: 'panel-label' }, 'breach check'),
      h('div', { class: 'muted small' },
        'breach lookups key on an email — pivot this handle through its known addresses with flowsint:'),
      h('button', {
        class: 'btn btn-sm', type: 'button',
        title: 'flowsint_enrich · email_to_breaches, username_to_dehashed',
        onclick: () => {
          const caseId = this.cb.caseId();
          if (!caseId) { toast('no case selected', 'warn'); return; }
          void guarded(api.createTask(caseId, {
            kind: 'flowsint_enrich', target: e.id,
            params: { enrichers: ['email_to_breaches', 'username_to_dehashed'] },
          }).then((t) => {
            this.cb.taskStarted(t);
            return t;
          }), 'flowsint_enrich queued (breach pivots)');
        },
      }, '▶ flowsint enrich (email_to_breaches / username_to_dehashed)'),
    );
  }

  /**
   * Pseudonym + overlap leads (GET /api/cases/{id}/suggestions/{entity_id}).
   * Feature may be absent (404 on some instances) → hide the block silently.
   */
  private suggestionsSection(e: Entity): HTMLElement {
    const wrap = h('div', { class: 'field' },
      h('span', { class: 'panel-label' }, 'suggestions'),
      h('div', { class: 'muted small' }, 'checking…'),
    );
    const caseId = this.cb.caseId();
    if (!caseId) {
      const body = wrap.querySelector<HTMLElement>('.muted');
      if (body) body.textContent = 'no case selected';
      return wrap;
    }
    void api.getSuggestions(caseId, e.id).then((s) => {
      const body = wrap.querySelector<HTMLElement>('.muted');
      if (!body) return; // section was torn down (switched entity)
      const pseu = s.pseudonyms ?? [];
      const over = s.overlaps ?? [];
      if (pseu.length === 0 && over.length === 0) {
        body.textContent = 'no pseudonym / overlap leads';
        return;
      }
      body.remove();
      if (pseu.length > 0) {
        wrap.append(h('div', { class: 'muted small sugg-sub' }, `pseudonym candidates · ${pseu.length}`));
      }
      for (const p of pseu) {
        const pct = Math.max(0, Math.min(100, Math.round(p.similarity * 100)));
        const target = this.cb.entities().find((x) => x.id === p.entity_id);
        wrap.append(h('div', { class: 'sugg-row' },
          h('span', { class: 'sugg-label', title: `${p.label} (${p.entity_id})` }, p.label),
          h('span', { class: 'sugg-sim mono', title: `similarity ${p.similarity.toFixed(3)}` }, `${pct}%`),
          h('button', {
            class: 'btn btn-xs', type: 'button', title: 'merge into one entity (preview first)',
            onclick: () => this.openMergeModal(e, target ?? { ...e, id: p.entity_id, label: p.label }),
          }, '⇉ merge'),
          h('button', { class: 'btn btn-xs', type: 'button', onclick: () => this.cb.navigate(p.entity_id) }, 'view'),
        ));
      }
      if (over.length > 0) {
        wrap.append(h('div', { class: 'muted small sugg-sub' }, `overlaps · ${over.length}`));
      }
      for (const o of over) {
        wrap.append(h('div', { class: 'sugg-row' },
          h('span', { class: 'sugg-label', title: `${o.label} (${o.entity_id})` }, o.label),
          h('span', { class: 'sugg-sim mono', title: (o.via ?? []).join(' · ') }, `shared ${o.shared}`),
          h('span', { class: 'sugg-via', title: (o.via ?? []).join(' · ') }, truncate((o.via ?? []).join(', '), 44)),
          h('button', { class: 'btn btn-xs', type: 'button', onclick: () => this.cb.navigate(o.entity_id) }, 'view'),
        ));
      }
    }).catch(() => {
      // 404/400 → feature absent on this instance: hide the block silently
      wrap.remove();
    });
    return wrap;
  }

  /** Person sweeps: derived handles + hit counts, one click to jump. */
  private sweepResultsSection(e: Entity): HTMLElement {
    const wrap = h('div', { class: 'field' },
      h('span', { class: 'panel-label' }, 'sweep results'),
      h('div', { class: 'muted', style: 'font-size:11px' }, 'checking…'),
    );
    const caseId = this.cb.caseId();
    if (!caseId) {
      const body = wrap.querySelector('div.muted');
      if (body) body.textContent = 'no case selected';
      return wrap;
    }
    void api.getGraph(caseId).then((g) => {
      const body = wrap.querySelector('div.muted');
      if (!body) return;
      const cands = g.nodes.filter((n) => n.data?.method === 'person_sweep');
      if (cands.length === 0) {
        body.textContent = 'no person sweep run yet — ◆ investigate (below) derives handles from the name and sweeps them';
        return;
      }
      body.remove();
      const list = h('div', { class: 'sweep-list' });
      let total = 0;
      for (const c of cands) {
        const hitIds = new Set<string>();
        for (const edge of g.edges) {
          const other = edge.src === c.id ? edge.dst : edge.dst === c.id ? edge.src : null;
          if (other === null || other === e.id) continue;
          const n = g.nodes.find((x) => x.id === other);
          if (n && n.data?.url) hitIds.add(other);
        }
        total += hitIds.size;
        const row = h('div', {
          class: 'rel-item', tabindex: '0',
          title: `${hitIds.size} profile hits — click to inspect`,
          onclick: () => this.cb.navigate(c.id),
          onkeydown: (ev: KeyboardEvent) => { if (ev.key === 'Enter') this.cb.navigate(c.id); },
        },
          h('span', { class: 'chip chip-rel' }, String(hitIds.size)),
          h('span', { class: 'rel-other' }, truncate(c.label, 30)),
        );
        list.append(row);
      }
      wrap.querySelector('.panel-label')?.replaceWith(
        h('span', { class: 'panel-label' }, `sweep results · ${total} hits`),
      );
      wrap.append(list);
    }).catch(() => { /* graph unavailable — leave the checking note */ });
    return wrap;
  }

  private relRow(r: Relation, selfId: string): HTMLElement {
    const other = r.src === selfId ? r.dst : r.src;
    const dir = r.src === selfId ? '→' : '←';
    return h('div', {
      class: 'rel-item', tabindex: '0', title: `rel ${dir} ${this.cb.labelOf(other)}`,
      onclick: () => this.cb.navigate(other),
      onkeydown: (e: KeyboardEvent) => { if (e.key === 'Enter') this.cb.navigate(other); },
    },
      h('span', { class: 'rel-dir' }, dir),
      h('span', { class: 'chip chip-rel' }, r.rel),
      h('span', { class: 'rel-other' }, truncate(this.cb.labelOf(other), 34)),
    );
  }


  /** Identity-confidence ranking for person candidates. */
  private identitySection(e: Entity): HTMLElement {
    const wrap = h('div', { class: 'field' },
      h('span', { class: 'panel-label' }, 'identity confidence'),
      h('div', { class: 'muted', style: 'font-size:11px' }, 'checking…'),
    );
    const caseId = this.cb.caseId();
    if (!caseId) return wrap;
    void api.getIdentity(caseId, e.id).then((d) => {
      const body = wrap.querySelector('div.muted');
      if (!body) return;
      const ranked = d.ranked ?? [];
      if (ranked.length === 0) {
        body.textContent = 'no handles to score yet — ◆ investigate (below) derives handles from the name, sweeps them and scores each';
        return;
      }
      body.remove();
      const list = h('div', { class: 'sweep-list' });
      for (const r of ranked.slice(0, 8)) {
        const cls = r.verdict === 'likely-match' ? 'chip-ok' : r.verdict === 'possible-match' ? 'chip-warn' : 'chip-rel';
        const row = h('div', {
          class: 'rel-item', tabindex: '0',
          title: (r.signals ?? []).map((s: {signal: string}) => s.signal).join('\n'),
          onclick: () => this.cb.navigate(r.entity_id),
          onkeydown: (ev: KeyboardEvent) => { if (ev.key === 'Enter') this.cb.navigate(r.entity_id); },
        },
          h('span', { class: `chip ${cls}` }, `${r.score}`),
          h('span', { class: 'rel-other' }, truncate(r.label, 26)),
          h('span', { class: 'muted', style: 'font-size:10px' }, r.verdict),
        );
        list.append(row);
      }
      wrap.append(list);
      wrap.append(h('div', { class: 'muted', style: 'font-size:10px;margin-top:4px' },
        'hover a row for the identity signals (email match, gravatar links, registration clusters)'));
    }).catch(() => {
      const body = wrap.querySelector('div.muted');
      if (body) body.textContent = 'identity scoring unavailable on this instance';
    });
    return wrap;
  }

  /** Handle node: is this account really the subject's? (connectors/identity.rs) */
  private handleIdentitySection(e: Entity): HTMLElement {
    const d = e.data ?? {};
    const wrap = h('div', { class: 'field identity-field' },
      h('span', { class: 'panel-label' }, 'identity — is this the subject?'),
    );
    const score = typeof d.identity_score === 'number' ? d.identity_score : null;
    if (score === null) {
      wrap.append(h('div', { class: 'muted small' },
        'not scored yet — ◆ investigate on the person (or ◈ find the name from this handle) scores every handle'));
      return wrap;
    }
    const verdict = typeof d.identity_verdict === 'string' ? d.identity_verdict : '';
    const cls = verdict === 'likely-match' ? 'chip-ok' : verdict === 'possible-match' ? 'chip-warn' : 'chip-rel';
    const signals = Array.isArray(d.identity_signals) ? d.identity_signals as Array<{ signal?: string; weight?: number }> : [];
    wrap.append(
      h('div', { class: 'row gap6' },
        h('span', { class: `chip ${cls}`, title: 'identity score 0-100 — how sure NEXUS is this account belongs to the person' }, `${score} · ${verdict}`),
        typeof d.origin === 'string'
          ? h('span', { class: 'chip chip-rel', title: 'how this handle entered the case' }, String(d.origin))
          : null,
      ),
      ...(signals.length ? [h('div', { class: 'identity-signals' }, ...signals.map((s) => {
        const w = Number(s.weight);
        const pos = w >= 0;
        return h('div', { class: 'identity-signal' },
          h('span', { class: `mono identity-w ${pos ? 'pos' : 'neg'}` }, pos ? `+${w}` : String(w)),
          h('span', { class: 'small' }, String(s.signal ?? '')),
        );
      }))] : []),
    );
    return wrap;
  }

  /** Account node (social_profile): who it says it is, where it lives, how sure we are it exists. */
  private profileSection(e: Entity): HTMLElement {
    const d = e.data ?? {};
    const str = (k: string): string => (typeof d[k] === 'string' ? String(d[k]) : '');
    const tier = str('tier');
    const tools = Array.isArray(d.tools) ? d.tools.map(String) : [];
    const linked = Array.isArray(d.linked) ? d.linked as Array<{ platform?: string; handle?: string }> : [];
    const url = str('url');
    const avatar = str('avatar');
    const kv = (k: string, v: string): HTMLElement =>
      h('div', { class: 'profile-kv' }, h('span', { class: 'profile-k' }, k), h('span', { class: 'profile-v' }, v));

    return h('div', { class: 'field profile-field' },
      h('span', { class: 'panel-label' }, 'profile'),
      h('div', { class: 'profile-head' },
        /^https?:\/\//i.test(avatar)
          ? h('img', { class: 'profile-avatar', src: avatar, alt: '', referrerpolicy: 'no-referrer', loading: 'lazy' })
          : null,
        h('div', { class: 'profile-id' },
          h('div', { class: 'profile-name' }, str('display_name') || `@${str('username') || e.label}`),
          h('div', { class: 'muted small mono' },
            [str('platform') || String(e.etype), str('location') ? `· ${str('location')}` : ''].filter(Boolean).join(' ')),
        ),
        tier
          ? h('span', {
            class: `chip ${tier === 'verified' ? 'chip-ok' : tier === 'weak' || tier === 'filtered' ? 'chip-warn' : 'chip-rel'}`,
            title: 'existence confidence — how many tools found it, and how reliable the host is',
          }, `exists: ${tier}`)
          : null,
        str('page_check') === 'confirmed'
          ? h('span', {
            class: 'chip chip-ok',
            title: 'the hub fetched this page itself and found the handle on it',
          }, 'page confirmed')
          : null,
      ),
      str('bio') ? h('div', { class: 'profile-bio' }, str('bio')) : null,
      tools.length || linked.length
        ? h('div', { class: 'profile-meta' },
          tools.length ? kv('found by', tools.join(' + ')) : null,
          linked.length ? kv('links to', linked.map((l) => `${l.handle ?? ''} @ ${l.platform ?? ''}`).join(', ')) : null,
        )
        : null,
      url
        ? h('a', { class: 'btn btn-sm profile-open', href: url, target: '_blank', rel: 'noopener noreferrer' }, 'open profile ↗')
        : null,
    );
  }

  /** The analyst vouches for an identifier a website listed: it becomes the subject's own. */
  private async confirm(e: Entity): Promise<void> {
    if (!this.cb.caseId()) { toast('no case selected', 'warn'); return; }
    try {
      const out = await api.confirm(e.id);
      if (out.already) {
        toast(`${e.label} was already the subject's`);
      } else {
        toast(`${e.label} confirmed as the subject's — checking it now`);
        // eligible is not checked: queue what covers it
        const caseId = this.cb.caseId();
        const kind = String(e.etype);
        if (caseId && (kind === 'email' || kind === 'phone')) {
          const params = kind === 'phone' ? { scan: 'phone', value: e.label } : {};
          void guarded(api.createTask(caseId, { kind: kind === 'phone' ? 'hub_scan' : 'email_waterfall', target: e.id, params }).then((t) => {
            this.cb.taskStarted(t);
            return t;
          }));
        }
      }
      this.cb.graphChanged();
    } catch (err) {
      toast(`could not confirm: ${err instanceof Error ? err.message : String(err)}`, 'error');
    }
  }

  // ------------------------------------------------------------- actions
  private actionsSection(e: Entity): HTMLElement {
    const caseId = this.cb.caseId();
    const post = (kind: string, params: Record<string, unknown>, okMsg: string): void => {
      if (!caseId) { toast('no case selected', 'warn'); return; }
      void guarded(api.createTask(caseId, { kind, target: e.id, params }).then((t) => {
        this.cb.taskStarted(t);
        return t;
      }), okMsg);
    };

    const askQuestion = (title: string, kind: string): void => {
      void inputModal(title, 'question', 'what should the agent dig into?').then((q) => {
        if (q === null) return;
        if (!q) { toast('question required', 'warn'); return; }
        post(kind, { question: q }, `${kind} task queued`);
      });
    };

    const pivotsWrap = h('div', { class: 'pivots-wrap', hidden: true });
    const togglePivots = async (): Promise<void> => {
      if (!caseId) return;
      if (!pivotsWrap.hidden) { pivotsWrap.hidden = true; return; }
      pivotsWrap.hidden = false;
      clear(pivotsWrap);
      pivotsWrap.append(h('div', { class: 'muted small pad6' }, 'loading pivots…'));
      try {
        const { pivots } = await api.getPivots(caseId, e.id);
        clear(pivotsWrap);
        if (pivots.length === 0) {
          pivotsWrap.append(h('div', { class: 'muted small pad6' }, 'no pivot suggestions'));
        }
        for (const p of pivots) pivotsWrap.append(this.pivotCard(p, e));
      } catch (err) {
        clear(pivotsWrap);
        pivotsWrap.append(h('div', { class: 'small pad6 error-text' }, String(err instanceof Error ? err.message : err)));
      }
    };

    // merge modal (side-by-side comparison + preview verdict)
    const mergeInto = (): void => this.openMergeModal(e);

    // hub scans only fit identifier entities — names/orgs go to research+pivots
    const scannable = ['username', 'alias', 'email', 'phone', 'image'].includes(String(e.etype));
    const actionButtons: HTMLElement[] = [];
    if (scannable) {
      actionButtons.push(h('button', {
        class: 'btn btn-sm', type: 'button',
        title: `hub multi-scan (${scanKindFor(String(e.etype))})`,
        onclick: () => post('hub_scan', { scan: scanKindFor(String(e.etype)), value: e.label }, 'hub_scan queued'),
      }, '▶ hub scan'));
    }
    if (String(e.etype) === 'username') {
      actionButtons.push(h('button', {
        class: 'btn btn-sm', type: 'button',
        title: 'find the name — read the profile behind this handle, confirm the person it belongs to (or pull them in), then investigate that person',
        onclick: () => post('link_names', {}, 'link_names queued — pulling the name behind the handle'),
      }, '◈ find the name'));
    }
    if (String(e.etype) === 'email') {
      actionButtons.push(h('button', {
        class: 'btn btn-sm', type: 'button',
        title: 'email waterfall — registrations → profiles → handles, each scored for identity',
        onclick: () => post('email_waterfall', {}, 'email_waterfall queued'),
      }, '◈ email waterfall'));
    }
    // listed on a website or guessed by a name search: the analyst can vouch for it
    if (['username', 'alias', 'email', 'phone', 'image', 'domain'].includes(String(e.etype)) && e.data?.origin === 'derived') {
      actionButtons.push(h('button', {
        class: 'btn btn-sm', type: 'button',
        title: 'say this is the subject\'s own — a website listed it or a name search guessed it; confirmed, it counts in the exposure read and the next investigation checks it',
        onclick: () => void this.confirm(e),
      }, '✓ the subject\'s'));
    }
    if (String(e.etype) === 'person') {
      actionButtons.push(h('button', {
        class: 'btn btn-sm btn-primary', type: 'button',
        title: 'investigate — the ordered pathway: anchors → name search → handle sweep → profile enrichment → identity scoring → pivots',
        onclick: () => post('investigate', {}, 'investigate queued — anchors → names → handles → sweep → enrich → correlate → pivots'),
      }, '◆ investigate'));
      // LLM-led: offered only where a model key is configured — the server refuses it elsewhere
      const llmBtn = h('button', {
        class: 'btn btn-sm', type: 'button',
        title: 'LLM-led investigation — a model reads what the case knows and chooses each next lookup (web search, pages, handle sweeps) until it is done or its budget runs out. Takes minutes; the subject\'s name, identifiers and what is found go to the model provider',
        onclick: () => post('agent_investigate', {}, 'LLM-led investigation queued — the model chooses each step; follow it in the console'),
      }, '✦ investigate (LLM)') as HTMLButtonElement;
      const offerLlm = (): void => { llmBtn.style.display = caps.llm ? '' : 'none'; };
      offerLlm();
      const stopCaps = onCapsChange(() => { if (!llmBtn.isConnected) stopCaps(); else offerLlm(); });
      actionButtons.push(llmBtn);
      actionButtons.push(h('button', {
        class: 'btn btn-sm', type: 'button',
        title: 'person sweep only — derive handle candidates from the name and sweep each (sherlock+maigret)',
        onclick: () => post('person_sweep', {}, 'person sweep queued — deriving candidates'),
      }, '◆ person sweep'));
      actionButtons.push(h('button', {
        class: 'btn btn-sm', type: 'button',
        title: 'GLM writes an investigation story — blurb lands above, the full piece becomes an article entity (1-3 min, thinking high)',
        onclick: (ev: Event) => {
          if (!caseId) { toast('no case selected', 'warn'); return; }
          const btn = ev.currentTarget as HTMLButtonElement;
          const original = btn.textContent ?? '✎ generate story';
          btn.disabled = true;
          btn.textContent = '⠋ story generating…';
          const spin = window.setInterval(() => {
            const frames = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
            const i = (frames.indexOf(btn.textContent?.slice(0, 1) ?? '') + 1) % frames.length;
            btn.textContent = `${frames[i]} story generating… (GLM 5.3 thinking)`;
          }, 140);
          window.dispatchEvent(new CustomEvent('nexus-story-busy', { detail: { name: e.label } }));
          void guarded(api.generateStory(caseId, e.id).then((r) => {
            void this.load(); // blurb box appears at the top
            this.cb.graphChanged(); // article entity + gold has-story border
            return r;
          }), () => 'story generated — article added to the graph').finally(() => {
            window.clearInterval(spin);
            window.dispatchEvent(new CustomEvent('nexus-story-done', { detail: { name: e.label } }));
            btn.disabled = false;
            btn.textContent = original;
          });
        },
      }, '✎ generate story'));
    }

    return h('div', { class: 'field actions-field' },
      h('span', { class: 'panel-label' }, 'actions'),
      h('div', { class: 'actions-grid' },
        ...actionButtons,
        h('button', {
          class: 'btn btn-sm', type: 'button',
          title: `flowsint enrichers: ${enrichersFor(String(e.etype)).join(', ')}`,
          onclick: () => post('flowsint_enrich', { enrichers: enrichersFor(String(e.etype)) }, 'flowsint_enrich queued'),
        }, '▶ flowsint enrich'),
        h('button', { class: 'btn btn-sm', type: 'button', onclick: () => askQuestion('openplanter research', 'openplanter_research') }, '▶ openplanter research'),
        h('button', { class: 'btn btn-sm', type: 'button', onclick: () => askQuestion('archon ground', 'archon_ground') }, '▶ archon ground'),
        h('button', {
          class: 'btn btn-sm', type: 'button', onclick: () => void togglePivots(),
        }, '◇ pivots'),
        h('button', { class: 'btn btn-sm', type: 'button', onclick: () => post('web_pivots', {}, 'web_pivots queued') }, '▶ web pivots'),
        h('button', { class: 'btn btn-sm', type: 'button', onclick: () => mergeInto() }, '⇉ merge…'),
        h('button', {
          class: 'btn btn-sm btn-danger', type: 'button',
          onclick: () => {
            if (!window.confirm(`Delete entity "${e.label}"? Its relations detach; evidence stays on the case.`)) return;
            void guarded(api.deleteEntity(e.id), () => {
              this.close();
              this.cb.graphChanged();
              return 'entity deleted';
            });
          },
        }, '✕ delete'),
      ),
      pivotsWrap,
    );
  }

  // ---------------------------------------------------------- merge modal
  /**
   * Side-by-side merge UI: both entities as cards, live same-entity preview
   * (similarity meter + colored verdict + plain-language sentence), a
   * direction selector (who survives), and a guarded Merge button — disabled
   * for `distinct` unless "merge anyway" is ticked. Enter submits.
   * `preselect` (suggestions block) picks the initial candidate.
   */
  private openMergeModal(e: Entity, preselect?: Entity): void {
    let others = this.cb.entities().filter((x) => x.id !== e.id);
    if (preselect && preselect.id !== e.id && !others.some((o) => o.id === preselect.id)) {
      others = [preselect, ...others];
    }
    if (others.length === 0) { toast('no other entities to merge with', 'warn'); return; }

    const COPY: Record<string, { badge: string; cls: string; line: string }> = {
      same: {
        badge: 'SAME', cls: 'v-same',
        line: 'These look like the same real-world entity. Merging re-points all relations and evidence to the survivor and records an audit trail — the duplicate is removed.',
      },
      related: {
        badge: 'RELATED', cls: 'v-related',
        line: 'Possible overlap. Review the cards before merging.',
      },
      distinct: {
        badge: 'DISTINCT', cls: 'v-distinct',
        line: 'These look like different entities. Merging is not recommended.',
      },
    };

    let direction: 'a' | 'b' = 'a'; // a = inspected entity survives
    let candidate: Entity = preselect && others.some((o) => o.id === preselect.id)
      ? preselect
      : others[0];
    let seq = 0; // stale-response guard
    let lastVerdict: string | null = null;

    const survivor = (): Entity => (direction === 'a' ? e : candidate);
    const absorbed = (): Entity => (direction === 'a' ? candidate : e);

    // ---- candidate picker -------------------------------------------
    const sel = h('select', { class: 'input input-sm', 'aria-label': 'merge candidate' }) as HTMLSelectElement;
    for (const o of others) {
      sel.append(h('option', { value: o.id }, `${o.etype}: ${truncate(o.label, 36)}`));
    }
    sel.value = candidate.id;
    sel.addEventListener('change', () => {
      const hit = others.find((o) => o.id === sel.value);
      if (hit && hit.id !== candidate.id) { candidate = hit; void refresh(); }
    });

    // ---- direction selector (merge into A / merge into B) ------------
    const dirA = h('button', { class: 'btn btn-sm merge-dir-btn', type: 'button', title: 'the inspector entity survives' });
    const dirB = h('button', { class: 'btn btn-sm merge-dir-btn', type: 'button', title: 'the picked candidate survives' });
    dirA.addEventListener('click', () => { if (direction !== 'a') { direction = 'a'; void refresh(); } });
    dirB.addEventListener('click', () => { if (direction !== 'b') { direction = 'b'; void refresh(); } });

    // ---- preview panel + footer controls ------------------------------
    const cardsEl = h('div', { class: 'merge-cards' });
    const verdictEl = h('div', { class: 'merge-verdict-panel' },
      h('div', { class: 'muted small' }, 'checking similarity…'));

    const mergeAnyway = h('input', { type: 'checkbox' }) as HTMLInputElement;
    const anywayLabel = h('label', { class: 'merge-anyway small', hidden: true },
      mergeAnyway, 'merge anyway — I reviewed the cards');
    mergeAnyway.addEventListener('change', () => {
      if (lastVerdict === 'distinct') mergeBtn.disabled = !mergeAnyway.checked;
    });

    const cancelBtn = h('button', { class: 'btn', type: 'button' }, 'Cancel') as HTMLButtonElement;
    const mergeBtn = h('button', { class: 'btn btn-primary', type: 'submit' }, '⇉ merge') as HTMLButtonElement;
    mergeBtn.disabled = true;

    const entityCard = (d: EntityDetail, tag: 'A' | 'B'): HTMLElement => {
      const en = d.entity;
      const color = etypeColor(String(en.etype));
      const fields = Object.entries(en.data ?? {}).slice(0, 4);
      return h('div', { class: 'merge-card' },
        h('div', { class: 'row gap6' },
          h('span', { class: 'dot', style: `background:${color};box-shadow:0 0 6px ${color}66`, title: String(en.etype) }),
          h('span', { class: 'chip chip-etype mono' }, String(en.etype)),
          h('span', { class: 'merge-tag mono', title: tag === 'A' ? 'inspector entity' : 'candidate' }, tag),
        ),
        h('div', { class: 'merge-card-label', title: en.label }, en.label),
        fields.length > 0
          ? h('div', { class: 'merge-card-fields mono small' },
            fields.map(([k, v]) => h('div', { class: 'merge-kv' },
              h('span', { class: 'merge-k' }, `${k}:`),
              h('span', { class: 'merge-v' }, truncate(JSON.stringify(v) ?? '', 42)))))
          : h('div', { class: 'muted small' }, 'no data fields'),
        h('div', { class: 'row gap8 muted small mono merge-counts' },
          h('span', null, `rels · ${d.relations.length}`),
          h('span', null, `evidence · ${d.evidence.length}`),
        ),
      );
    };

    const renderVerdict = (pv: MergePreview): void => {
      lastVerdict = String(pv.verdict);
      const v = COPY[pv.verdict] ?? COPY.related;
      const pct = Math.max(0, Math.min(100, Math.round(Number(pv.similarity) * 100)));
      const confPct = Math.max(0, Math.min(100, Math.round(Number(pv.confidence) * 100)));
      clear(verdictEl);
      verdictEl.append(
        h('div', { class: 'row merge-sim-row' },
          h('span', { class: 'field-label' }, 'similarity'),
          h('div', {
            class: 'merge-simbar', role: 'meter', 'aria-valuemin': '0',
            'aria-valuemax': '100', 'aria-valuenow': String(pct),
          }, h('div', { class: 'merge-simbar-fill', style: `width:${pct}%` })),
          h('span', { class: 'mono small' }, `${pct}%`),
        ),
        h('div', { class: 'row gap8' },
          h('span', { class: `merge-badge ${v.cls}` }, v.badge),
          h('span', { class: 'muted small mono' }, `confidence ${confPct}% · ${String(pv.engine)}`),
        ),
        h('div', { class: 'merge-sentence' }, v.line),
      );
      const distinct = lastVerdict === 'distinct';
      mergeBtn.disabled = distinct && !mergeAnyway.checked;
      anywayLabel.hidden = !distinct;
    };

    const refresh = async (): Promise<void> => {
      const my = ++seq;
      dirA.classList.toggle('active-dir', direction === 'a');
      dirB.classList.toggle('active-dir', direction === 'b');
      dirA.textContent = `into A · ${truncate(e.label, 18)}`;
      dirB.textContent = `into B · ${truncate(candidate.label, 18)}`;

      lastVerdict = null;
      mergeBtn.disabled = true;
      anywayLabel.hidden = true;
      mergeAnyway.checked = false;
      clear(verdictEl);
      verdictEl.append(h('div', { class: 'muted small' }, 'checking similarity…'));

      try {
        const [da, db] = await Promise.all([api.getEntity(e.id), api.getEntity(candidate.id)]);
        if (my !== seq) return; // candidate/direction changed meanwhile
        clear(cardsEl);
        cardsEl.append(entityCard(da, 'A'), entityCard(db, 'B'));
      } catch (err) {
        if (my !== seq) return;
        clear(cardsEl);
        cardsEl.append(h('div', { class: 'error-text small pad8' },
          String(err instanceof Error ? err.message : err)));
        return;
      }

      try {
        const pv = await api.mergePreview(survivor().id, absorbed().id);
        if (my !== seq) return;
        renderVerdict(pv);
      } catch (err) {
        if (my !== seq) return;
        clear(verdictEl);
        verdictEl.append(h('div', { class: 'error-text small' },
          `preview failed: ${err instanceof Error ? err.message : err}`));
      }
    };

    const doMerge = (): void => {
      if (mergeBtn.disabled) return;
      const sv = survivor();
      const ab = absorbed();
      void guarded(api.mergeEntity(sv.id, ab.id).then((merged) => {
        this.cb.graphChanged(); // refresh graph
        this.open(merged.id); // refresh inspector on the survivor
        m.close();
        return merged;
      }), `merged "${ab.label}" into "${sv.label}" — audit trail kept`);
    };

    const form = h('form', { class: 'merge-form' },
      h('div', { class: 'field' },
        h('span', { class: 'field-label' }, 'duplicate candidate'),
        h('div', { class: 'merge-controls' }, sel, dirA, dirB),
      ),
      cardsEl,
      verdictEl,
      anywayLabel,
      h('div', { class: 'row row-end gap8' }, cancelBtn, mergeBtn),
    );
    form.addEventListener('submit', (ev) => { ev.preventDefault(); doMerge(); });
    cancelBtn.addEventListener('click', () => m.close());

    const m = openModal('merge entity', (body) => { body.append(form); }, { wide: true });
    void refresh();
  }

  private pivotCard(p: PivotSuggestion, e: Entity): HTMLElement {
    const caseId = this.cb.caseId();
    return h('div', { class: 'pivot-card' },
      h('div', { class: 'row gap6' },
        h('span', { class: 'chip chip-action mono' }, p.action),
        h('span', {
          class: 'pivot-priority mono', title: `priority ${p.priority.toFixed(2)}`,
        }, p.priority.toFixed(2)),
      ),
      h('div', { class: 'pivot-reason muted small' }, p.reason),
      h('button', {
        class: 'btn btn-sm btn-primary', type: 'button',
        onclick: () => {
          if (!caseId) return;
          const { kind, params } = pivotToTask(p.action, e);
          void guarded(api.createTask(caseId, { kind, target: e.id, params }).then((t) => {
            this.cb.taskStarted(t);
            return t;
          }), `${kind} queued from pivot`);
        },
      }, 'run'),
    );
  }

  // -------------------------------------------------------------- wiki tab
  private renderWiki(d: EntityDetail): void {
    const e = d.entity;
    clear(this.bodyEl);
    this.bodyEl.append(this.subtabs());

    const ta = h('textarea', {
      class: 'textarea wiki-ta mono', spellcheck: 'false',
      placeholder: '# wiki doc\n\nrender generates the skeleton; prose under Summary / Open questions is preserved.',
    }) as HTMLTextAreaElement;
    ta.value = d.doc ?? '';

    const meta = h('div', { class: 'muted small' }, d.doc ? 'doc loaded' : 'no doc yet — hit render');

    this.bodyEl.append(
      h('div', { class: 'row gap6' },
        h('button', {
          class: 'btn btn-sm', type: 'button',
          onclick: () => {
            void guarded(api.renderDoc(e.id).then((doc) => {
              ta.value = doc;
              meta.textContent = 'rendered from graph facts';
              return doc;
            }), 'doc rendered');
          },
        }, '⟐ render'),
        h('button', {
          class: 'btn btn-sm btn-primary', type: 'button',
          onclick: () => {
            void guarded(api.patchDoc(e.id, ta.value).then((doc) => {
              meta.textContent = `saved ${fmtTs(new Date().toISOString())}`;
              return doc;
            }), 'doc saved');
          },
        }, '⌸ save'),
      ),
      meta,
      ta,
    );
  }

  private subtabs(): HTMLElement {
    const mk = (key: 'inspect' | 'wiki', label: string): HTMLElement =>
      h('button', {
        class: `subtab${this.subtab === key ? ' active' : ''}`, type: 'button',
        onclick: () => {
          if (this.subtab === key || !this.detail) return;
          this.subtab = key;
          if (key === 'wiki') this.renderWiki(this.detail);
          else this.renderInspect(this.detail);
        },
      }, label);
    return h('div', { class: 'subtabs' }, mk('inspect', 'INSPECT'), mk('wiki', 'WIKI DOC'));
  }
}

export function inspectorEmptyState(): HTMLElement {
  return emptyState('no selection', 'click a node to inspect · shift-click two nodes for path mode');
}
