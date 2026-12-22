/**
 * Exposure tab: what a stranger can learn about a person — an assessment
 * read off the case (GET /api/cases/{id}/exposure). Score, the chain from the
 * bare name to the most private fact on file, findings with their fix, and
 * every exposure class marked examined / clear / not examined — a class that
 * was never looked at is never shown as clean.
 */
import { api, type ExposureReport } from './api';
import { clear, downloadText, emptyState, fmtTs, h, toast, truncate } from './dom';
import type { Entity, Task } from './types';

export interface ExposureCallbacks {
  caseId(): string | null;
  entities(): Entity[];
  taskStarted(task: Task): void;
}

const KIND: Record<string, string> = { name: '👤', account: '@', website: '⌂', email: '✉', phone: '☎' };

/** SVG needs createElementNS — the HTML h() helper can't build circles. */
function svgEl(tag: string, attrs: Record<string, string | number>): SVGElement {
  const el = document.createElementNS('http://www.w3.org/2000/svg', tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, String(v));
  return el;
}

const link = (url: string, text: string, title?: string) =>
  h('a', { class: 'expo-link', href: url, target: '_blank', rel: 'noopener noreferrer', title: title ?? url }, text);

export class ExposurePane {
  readonly el: HTMLElement;
  private sel: HTMLSelectElement;
  private bodyEl: HTMLElement;
  private report: ExposureReport | null = null;

  constructor(private readonly cb: ExposureCallbacks) {
    this.sel = h('select', { class: 'input input-sm', 'aria-label': 'exposure person' }) as HTMLSelectElement;
    this.sel.addEventListener('change', () => void this.load());
    this.bodyEl = h('div', { class: 'expo-body' });

    this.el = h('section', { class: 'pane', id: 'pane-exposure', hidden: true },
      h('header', { class: 'pane-head' },
        h('span', { class: 'panel-label' }, 'exposure'),
        h('span', { class: 'muted small' }, 'what a stranger can learn'),
        h('span', { class: 'flex-spacer' }),
        this.sel,
        h('button', {
          class: 'btn btn-sm', type: 'button', title: 'reload the assessment',
          onclick: () => void this.load(),
        }, '↻'),
        h('button', {
          class: 'btn btn-sm', type: 'button', title: 'download the report as Markdown',
          onclick: () => void this.download(),
        }, '⇩ report'),
      ),
      h('div', { class: 'pane-body' }, this.bodyEl),
    );
  }

  /** Refill the person selector; keeps the selection. */
  refreshEntities(): void {
    const cur = this.sel.value;
    const ents = this.cb.entities()
      .filter((e) => String(e.etype) === 'person')
      .sort((a, b) => a.label.localeCompare(b.label));
    clear(this.sel);
    this.sel.append(h('option', { value: '' }, ents.length === 0 ? '— no person entities —' : '— pick a person —'));
    for (const e of ents) this.sel.append(h('option', { value: e.id }, `👤 ${truncate(e.label, 30)}`));
    if (cur && ents.some((e) => e.id === cur)) this.sel.value = cur;
    else if (ents.length > 0) this.sel.value = ents[0].id;
  }

  /** Called when the tab is opened (main.setTab) — refill + reload. */
  onOpen(): void {
    this.refreshEntities();
    if (this.sel.value) void this.load();
    else this.renderIdle();
  }

  private renderIdle(): void {
    clear(this.bodyEl);
    this.bodyEl.append(emptyState('no person selected', 'add a person (◆ intake) and run ◆ investigate — the exposure read is taken from the case'));
  }

  private async load(): Promise<void> {
    const cid = this.cb.caseId();
    const pid = this.sel.value;
    if (!cid || !pid) { this.renderIdle(); return; }
    clear(this.bodyEl);
    this.bodyEl.append(h('div', { class: 'muted small pad8' }, 'reading the case…'));
    try {
      const r = await api.exposure(cid, pid);
      if (this.sel.value !== pid) return; // switched meanwhile
      this.report = r;
      this.render();
    } catch (e) {
      if (this.sel.value !== pid) return;
      clear(this.bodyEl);
      this.bodyEl.append(h('div', { class: 'error-text small pad8' },
        `assessment unavailable: ${e instanceof Error ? e.message : String(e)}`));
    }
  }

  /** The analyst says an address on file is the subject's own. Confirming it
   *  makes it eligible, not checked: the check that covers it is queued too. */
  private async confirm(u: { id: string; label: string; etype: string }): Promise<void> {
    const cid = this.cb.caseId();
    const pid = this.sel.value;
    if (!cid || !pid) return;
    try {
      const out = await api.confirm(u.id, pid);
      if (out.already) {
        toast(`${u.label} was already the subject's`);
      } else {
        toast(`${u.label} confirmed as the subject's — checking it now; ↻ reads the case again once it has run`);
        const body = u.etype === 'phone'
          ? { kind: 'hub_scan', target: u.id, params: { scan: 'phone', value: u.label } }
          : { kind: 'email_waterfall', target: u.id, params: {} };
        void api.createTask(cid, body)
          .then((t) => this.cb.taskStarted(t))
          .catch((e) => toast(`confirmed, but its check could not be queued: ${e instanceof Error ? e.message : String(e)}`, 'error'));
      }
      void this.load();
    } catch (e) {
      toast(`could not confirm ${u.label}: ${e instanceof Error ? e.message : String(e)}`, 'error');
    }
  }

  private async download(): Promise<void> {
    const cid = this.cb.caseId();
    const pid = this.sel.value;
    if (!cid || !pid) return;
    try {
      const md = await api.exposureMd(cid, pid);
      const name = (this.report?.person.name ?? 'subject').replace(/\s+/g, '-').replace(/[^A-Za-z0-9._-]/g, '') || 'subject';
      downloadText(`exposure-${name}.md`, md);
    } catch (e) {
      toast(`report unavailable: ${e instanceof Error ? e.message : String(e)}`, 'error');
    }
  }

  private render(): void {
    const r = this.report;
    if (!r) { this.renderIdle(); return; }
    clear(this.bodyEl);

    // ---- score ------------------------------------------------------------
    const score = r.score;
    const R = 26;
    const C = 2 * Math.PI * R;
    const ring = svgEl('svg', {
      class: 'cov-ring', viewBox: '0 0 64 64', width: 72, height: 72, role: 'img',
      'aria-label': score === null ? 'exposure not scored' : `exposure ${score} of 100`,
    });
    ring.append(svgEl('circle', { class: 'cov-ring-bg', cx: 32, cy: 32, r: R }));
    if (score !== null) {
      ring.append(svgEl('circle', {
        class: `expo-ring-fill expo-${r.label ?? 'none'}`, cx: 32, cy: 32, r: R,
        'stroke-dasharray': `${((score / 100) * C).toFixed(1)} ${C.toFixed(1)}`,
      }));
    }
    this.bodyEl.append(h('div', { class: 'expo-top' },
      ring,
      h('div', {},
        h('div', { class: 'expo-score' }, score === null ? '—' : String(score),
          h('span', { class: 'muted' }, score === null ? '' : ' / 100')),
        h('div', { class: `expo-label expo-${r.label ?? 'none'}` },
          score === null ? 'nothing examined yet' : r.label),
        h('div', { class: 'muted small' },
          `${r.examined} of ${r.classes.length} exposure classes examined · ${r.findings.length} finding${r.findings.length === 1 ? '' : 's'} · read ${fmtTs(r.generated_at)}`),
      ),
    ));

    // ---- the chain --------------------------------------------------------
    if (r.chain.length > 1) {
      const steps: Array<HTMLElement | null> = [];
      r.chain.forEach((s, i) => {
        if (i > 0) steps.push(h('span', { class: 'expo-arrow', 'aria-hidden': 'true' }, '→'));
        const text = `${KIND[s.kind] ?? ''} ${truncate(s.label, 36)}`;
        steps.push(s.url
          ? h('a', { class: 'expo-step', href: s.url, target: '_blank', rel: 'noopener noreferrer', title: s.how ?? s.label }, text)
          : h('span', { class: 'expo-step', title: s.how ?? s.label }, text));
      });
      this.bodyEl.append(h('div', { class: 'expo-block' },
        h('div', { class: 'muted small' }, 'the chain — from the name alone, as far as the case shows'),
        h('div', { class: 'expo-chain' }, steps),
      ));
    }

    // ---- findings ---------------------------------------------------------
    this.bodyEl.append(h('h3', { class: 'expo-h' }, 'Findings'));
    if (r.findings.length === 0) this.bodyEl.append(h('div', { class: 'muted small' }, 'nothing exposed on file'));
    for (const f of r.findings) {
      const by = r.classes.find((c) => c.id === f.class);
      this.bodyEl.append(h('article', { class: `expo-finding expo-sev-${f.severity}` },
        h('div', { class: 'expo-finding-head' },
          h('span', { class: `chip expo-sev expo-sev-${f.severity}` }, f.severity),
          h('strong', {}, f.title),
          by ? h('span', { class: 'muted small' }, by.name) : null,
        ),
        f.detail ? h('div', { class: 'expo-detail' }, f.detail) : null,
        h('div', { class: 'expo-fix' }, h('span', { class: 'muted small' }, 'Fix: '), f.remediation),
        f.evidence.length
          ? h('div', { class: 'expo-links' }, f.evidence.map((e) => link(e.url, truncate(e.title ?? e.url, 48))))
          : null,
      ));
    }

    // ---- by class ---------------------------------------------------------
    this.bodyEl.append(h('h3', { class: 'expo-h' }, 'Exposure by class'));
    // a class left unexamined for want of a confirmed address: the addresses on file, each with its ✓
    const onFile = r.unconfirmed ?? [];
    this.bodyEl.append(h('div', { class: 'expo-classes' }, r.classes.map((c) => {
      const pct = c.score === null ? 0 : Math.max(0, Math.min(100, c.score));
      const state = c.outcome === 'exposed' ? String(c.score) : c.outcome === 'clear' ? 'clear' : 'not examined';
      const offers = c.outcome === 'not_checked' && (c.needs ?? '').startsWith('only unconfirmed') ? onFile : [];
      return h('div', { class: 'expo-class', title: c.question },
        h('div', { class: 'expo-class-name' }, c.name),
        h('div', { class: 'expo-class-mid' },
          h('div', { class: `expo-bar expo-${c.outcome}` }, h('i', { style: `width:${pct}%` })),
          h('div', { class: 'muted small' }, c.outcome === 'not_checked' && c.needs ? `not examined — ${c.needs}` : c.summary),
          offers.length
            ? h('div', { class: 'expo-confirm' }, ...offers.map((u) => h('button', {
                class: 'btn btn-sm', type: 'button',
                title: `say ${u.label} is the subject's own — it is then counted as theirs and examined`,
                onclick: () => void this.confirm(u),
              }, `✓ ${truncate(u.label, 36)}`)))
            : null,
        ),
        h('div', { class: `expo-class-state expo-${c.outcome}` }, state),
      );
    })));
    this.bodyEl.append(h('p', { class: 'muted small expo-note' }, r.note));
  }
}
