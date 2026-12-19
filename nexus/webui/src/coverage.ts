/**
 * Coverage matrix tab: per-platform checked/hit matrix for a person/username
 * entity (GET /api/cases/{id}/coverage/{entity_id}). Big coverage ring,
 * category-grouped platform tiles, legend, scan CTAs when coverage is thin.
 */
import { api, type CoverageReport } from './api';
import { clear, emptyState, guarded, h, toast, truncate } from './dom';
import { etypeColor } from './graph';
import type { Entity, Task } from './types';

export interface CoverageCallbacks {
  caseId(): string | null;
  entities(): Entity[];
  taskStarted(task: Task): void;
}

interface TileState { glyph: string; cls: string; tip: string }

/** SVG needs createElementNS — the HTML h() helper can't build circles. */
function svgEl(tag: string, attrs: Record<string, string | number>): SVGElement {
  const el = document.createElementNS('http://www.w3.org/2000/svg', tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, String(v));
  return el;
}

function tileState(p: { checked: boolean; hit: boolean; noisy: boolean }): TileState {
  if (p.noisy) {
    return { glyph: '⚠', cls: 'noisy', tip: 'likely false positive — common candidate' };
  }
  if (p.hit) return { glyph: '✅', cls: 'hit', tip: 'hit — profile found' };
  if (p.checked) return { glyph: '◐', cls: 'checked', tip: 'checked — no hit' };
  return { glyph: '✗', cls: 'unchecked', tip: 'not checked yet' };
}

export class CoveragePane {
  readonly el: HTMLElement;
  private sel: HTMLSelectElement;
  private bodyEl: HTMLElement;
  private report: CoverageReport | null = null;

  constructor(private readonly cb: CoverageCallbacks) {
    this.sel = h('select', { class: 'input input-sm', 'aria-label': 'coverage entity' }) as HTMLSelectElement;
    this.sel.addEventListener('change', () => void this.load());
    this.bodyEl = h('div', { class: 'cov-body' });

    this.el = h('section', { class: 'pane', id: 'pane-coverage', hidden: true },
      h('header', { class: 'pane-head' },
        h('span', { class: 'panel-label' }, 'coverage'),
        h('span', { class: 'muted small' }, 'platforms checked per identity'),
        h('span', { class: 'flex-spacer' }),
        this.sel,
        h('button', {
          class: 'btn btn-sm', type: 'button', title: 'reload coverage',
          onclick: () => void this.load(),
        }, '↻'),
      ),
      h('div', { class: 'pane-body' }, this.bodyEl),
    );
  }

  /** Refill the entity selector (person/username only); keeps selection. */
  refreshEntities(): void {
    const cur = this.sel.value;
    const ents = this.cb.entities()
      .filter((e) => ['person', 'username'].includes(String(e.etype)))
      .sort((a, b) => a.label.localeCompare(b.label));
    clear(this.sel);
    this.sel.append(h('option', { value: '' }, ents.length === 0 ? '— no person/username entities —' : '— pick an identity —'));
    for (const e of ents) {
      this.sel.append(h('option', { value: e.id },
        `${String(e.etype) === 'person' ? '👤' : '@'} ${truncate(e.label, 30)}`));
    }
    if (cur && ents.some((e) => e.id === cur)) this.sel.value = cur;
    else if (ents.length > 0) { this.sel.value = ents[0].id; }
  }

  /** Called when the tab is opened (main.setTab) — refill + reload. */
  onOpen(): void {
    this.refreshEntities();
    if (this.sel.value) void this.load();
    else this.renderIdle();
  }

  private renderIdle(): void {
    clear(this.bodyEl);
    this.bodyEl.append(emptyState(
      'no identity selected',
      'add a person or username entity to see its platform coverage',
    ));
  }

  private async load(): Promise<void> {
    const cid = this.cb.caseId();
    const eid = this.sel.value;
    if (!cid || !eid) { this.renderIdle(); return; }
    clear(this.bodyEl);
    this.bodyEl.append(h('div', { class: 'muted small pad8' }, 'loading coverage…'));
    try {
      const r = await api.coverage(cid, eid);
      if (this.sel.value !== eid) return; // switched meanwhile
      this.report = r;
      this.render();
    } catch (e) {
      if (this.sel.value !== eid) return;
      clear(this.bodyEl);
      this.bodyEl.append(h('div', { class: 'error-text small pad8' },
        `coverage unavailable: ${e instanceof Error ? e.message : String(e)}`));
    }
  }

  private render(): void {
    const r = this.report;
    if (!r) { this.renderIdle(); return; }
    clear(this.bodyEl);

    const ents = this.cb.entities();
    const ent = ents.find((x) => x.id === this.sel.value);
    const checked = r.platforms.filter((p) => p.checked).length;
    const unchecked = r.total - checked;
    const uncheckedPct = r.total > 0 ? unchecked / r.total : 0;

    // ---- summary: coverage ring + counts -------------------------------
    const R = 26;
    const C = 2 * Math.PI * R;
    const frac = Math.max(0, Math.min(1, r.coverage_pct > 1 ? r.coverage_pct / 100 : r.coverage_pct));
    const ring = svgEl('svg', {
      class: 'cov-ring', viewBox: '0 0 64 64', width: 72, height: 72, role: 'img',
      'aria-label': `coverage ${Math.round(frac * 100)}%`,
    });
    ring.append(
      svgEl('circle', { class: 'cov-ring-bg', cx: 32, cy: 32, r: R }),
      svgEl('circle', {
        class: 'cov-ring-fill', cx: 32, cy: 32, r: R,
        'stroke-dasharray': `${(frac * C).toFixed(1)} ${C.toFixed(1)}`,
      }),
    );
    const ringNum = svgEl('text', { class: 'cov-ring-num', x: 32, y: 36, 'text-anchor': 'middle' });
    ringNum.textContent = `${Math.round(frac * 100)}%`;
    ring.append(ringNum);
    const summary = h('div', { class: 'cov-summary' },
      ring,
      h('div', { class: 'cov-counts mono' },
        h('div', { class: 'cov-big' }, `${checked}/${r.total} checked`),
        h('div', {}, `${r.hits} hits`),
        ent
          ? h('div', { class: 'row gap6' },
            h('span', { class: 'dot dot-inline', style: `background:${etypeColor(String(ent.etype))}` }),
            truncate(ent.label, 30))
          : null,
        r.tools_run.length > 0
          ? h('div', { class: 'cov-tools' },
            r.tools_run.map((t) => h('span', { class: 'chip' }, t)))
          : null,
      ),
    );

    // ---- CTA when mostly unchecked -------------------------------------
    const cta = uncheckedPct > 0.6 && ent
      ? h('div', { class: 'cov-cta' },
        h('span', { class: 'muted small' }, `${unchecked} platforms unchecked — run more scans:`),
        h('button', {
          class: 'btn btn-sm', type: 'button',
          onclick: () => this.runScan(ent, 'hub_scan'),
        }, '▶ hub scan'),
        ...(String(ent.etype) === 'person'
          ? [h('button', {
            class: 'btn btn-sm', type: 'button',
            onclick: () => this.runScan(ent, 'person_sweep'),
          }, '◆ person sweep')]
          : []),
      )
      : null;

    // ---- category-grouped tiles ----------------------------------------
    const byCat = new Map<string, typeof r.platforms>();
    for (const p of r.platforms) {
      const cat = p.category || 'other';
      const arr = byCat.get(cat) ?? [];
      arr.push(p);
      byCat.set(cat, arr);
    }
    const grid = h('div', { class: 'cov-grid' });
    for (const [cat, plats] of [...byCat.entries()].sort((a, b) => a[0].localeCompare(b[0]))) {
      grid.append(h('div', { class: 'cov-cat' },
        h('div', { class: 'panel-label' }, `${cat} · ${plats.length}`),
        h('div', { class: 'cov-tiles' },
          ...plats.map((p) => {
            const st = tileState(p);
            const inner: Array<HTMLElement | string | null> = [
              h('span', { class: 'cov-glyph', 'aria-hidden': 'true' }, st.glyph),
              h('span', { class: 'cov-platform', title: p.platform }, truncate(p.platform, 22)),
            ];
            if (p.hit && p.url) {
              inner.push(h('a', {
                class: 'cov-url', href: p.url, target: '_blank', rel: 'noopener noreferrer',
                title: p.url, onclick: (e: Event) => e.stopPropagation(),
              }, '↗'));
            }
            return h('div', {
              class: `cov-tile st-${st.cls}`,
              title: `${p.platform} — ${st.tip}${p.confidence ? ` · conf ${p.confidence.toFixed(2)}` : ''}`,
              ...(p.hit && p.url ? { role: 'link' } : {}),
            }, inner);
          })),
      ));
    }

    this.bodyEl.append(
      summary,
      ...(cta ? [cta] : []),
      h('div', { class: 'cov-legend mono small muted' },
        h('span', {}, '✅ hit'), h('span', {}, '◐ checked · no hit'),
        h('span', {}, '✗ unchecked'), h('span', { title: 'likely false positive — common candidate' }, '⚠ noisy'),
      ),
      grid,
    );
  }

  private runScan(ent: Entity, kind: 'hub_scan' | 'person_sweep'): void {
    const cid = this.cb.caseId();
    if (!cid) { toast('no case selected', 'warn'); return; }
    const body = kind === 'person_sweep'
      ? { kind, target: ent.id, params: {} }
      : { kind, target: ent.id, params: { scan: 'username', value: ent.label } };
    void guarded(api.createTask(cid, body).then((t) => {
      this.cb.taskStarted(t);
      return t;
    }), `${kind} queued — coverage updates when it lands`);
  }
}
