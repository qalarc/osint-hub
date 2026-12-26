/**
 * Stats pane — instance-wide usage analytics.
 *
 * Two endpoints (server-side contract):
 * - GET /api/stats/summary — public, no token: totals, 14-day series,
 *   top entity types + task kinds.
 * - GET /api/stats/recent — token-gated (401 without): recent activity feed.
 *
 * Aggregates are always shown; the feed degrades to a locked note when the
 * operator token is missing. Auto-refreshes every 60s while the tab is shown.
 */
import { api, ApiError } from './api';
import type {
  StatsDay, StatsEvent, StatsSummary, StatsTopEntry, StatsTotals,
} from './api';
import { clear, emptyState, fmtTs, h, timeAgo, truncate } from './dom';

const REFRESH_MS = 60_000;
const DOW = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];

/** feed kind → chip color class (see .k-* in style.css) */
const KIND_CLASS: Record<string, string> = {
  case_create: 'k-case',
  entity_add: 'k-entity',
  task_run: 'k-task',
  triage: 'k-triage',
  merge_preview: 'k-merge',
  relation_add: 'k-rel',
};

/** 10-slot proportion glyph, same style as the analysis tables. */
function barGlyph(frac: number): string {
  const filled = Math.max(0, Math.min(10, Math.round(frac * 10)));
  return '▰'.repeat(filled) + '▱'.repeat(10 - filled);
}

export type StatsStatus = 'ok' | 'locked' | 'off';

/** What a refused stats call means. 401: a token is wanted — locked. 400: the
 * instance has no operator token configured and keeps no statistics — off, not
 * broken (until 2026-12-26 both read as "set the token", a dead end there). */
function statusOf(reason: unknown): StatsStatus {
  if (!(reason instanceof ApiError)) return 'off';
  if (reason.status === 401) return 'locked';
  return 'off';
}

export class StatsPane {
  readonly el: HTMLElement;
  private bodyEl: HTMLElement;
  private timer: number | null = null;
  private gen = 0; // stale-response guard

  constructor(private readonly onStatus?: (s: StatsStatus) => void) {
    const refreshBtn = h('button', {
      class: 'btn btn-sm', type: 'button', title: 're-fetch stats now',
      onclick: () => void this.refresh(),
    }, '↻ refresh');

    this.bodyEl = h('div', { class: 'pane-body stats-body' });
    this.el = h('section', { class: 'pane', id: 'pane-stats', hidden: true },
      h('header', { class: 'pane-head' },
        h('span', { class: 'panel-label' }, 'stats'),
        h('span', { class: 'muted small' }, 'instance usage · shown to whoever holds the operator token'),
        h('span', { class: 'flex-spacer' }),
        refreshBtn,
      ),
      this.bodyEl,
    );
  }

  private report(s: StatsStatus): void {
    this.onStatus?.(s);
  }

  /** Light-only token check (no render) — tab stoplights probe at boot. */
  async probe(): Promise<void> {
    const recRes = await Promise.allSettled([api.statsRecent()]);
    if (recRes[0].status === 'fulfilled') this.report('ok');
    else {
      this.report(statusOf(recRes[0].reason));
    }
  }

  /** Called by setTab — starts/stops the 60s auto-refresh cycle. */
  setActive(active: boolean): void {
    if (active) {
      void this.refresh();
      if (this.timer === null) {
        this.timer = window.setInterval(() => void this.refresh(), REFRESH_MS);
      }
    } else if (this.timer !== null) {
      window.clearInterval(this.timer);
      this.timer = null;
    }
  }

  async refresh(): Promise<void> {
    const gen = ++this.gen;
    this.renderLoading();

    const [sumRes, recRes] = await Promise.allSettled([
      api.statsSummary(),
      api.statsRecent(),
    ]);
    if (gen !== this.gen) return; // a newer refresh superseded us

    // tab stoplight truth: green = token works, red = token missing or wrong,
    // gray = this instance keeps no statistics (no operator token configured)
    if (recRes.status === 'fulfilled') this.report('ok');
    else this.report(statusOf(recRes.reason));

    if (sumRes.status === 'rejected') {
      const e = sumRes.reason;
      const status = statusOf(e);
      clear(this.bodyEl);
      this.bodyEl.append(status === 'locked'
        ? emptyState(
            'operator statistics',
            'usage stats are private to the operator. Set this instance API token in Settings to view them.',
          )
        : status === 'off'
        ? emptyState(
            'statistics are off on this instance',
            'it has no operator token configured, so it keeps no usage statistics. An instance with one shows them to whoever holds it.',
          )
        : emptyState('stats unavailable', e instanceof Error ? e.message : String(e)));
      return;
    }

    // feed is optional: 401 (no operator token) → locked note; other errors → muted note
    let events: StatsEvent[] | null = null;
    let locked = false;
    let feedErr: string | null = null;
    if (recRes.status === 'fulfilled') {
      events = recRes.value.events;
    } else {
      const e = recRes.reason;
      if (e instanceof ApiError && e.status === 401) locked = true;
      else feedErr = e instanceof Error ? e.message : String(e);
    }
    this.render(sumRes.value, events, locked, feedErr);
  }

  // ------------------------------------------------------------- render

  private renderLoading(): void {
    clear(this.bodyEl);
    this.bodyEl.append(h('div', { class: 'muted small pad8' }, 'loading stats…'));
  }

  private render(
    sum: StatsSummary,
    events: StatsEvent[] | null,
    locked: boolean,
    feedErr: string | null,
  ): void {
    clear(this.bodyEl);
    this.bodyEl.append(
      this.totalsEl(sum.totals),
      this.chartEl(sum.days),
      this.topsEl(sum.top_etypes, sum.top_task_kinds),
      this.recentEl(events, locked, feedErr),
    );
  }

  private sectionLabel(text: string): HTMLElement {
    return h('div', { class: 'panel-label stats-label' }, text);
  }

  private totalsEl(t: StatsTotals): HTMLElement {
    const cards: Array<[string, number, string]> = [
      ['cases', t.cases, 'investigation cases'],
      ['entities', t.entities, 'entities across all cases'],
      ['lookups', t.lookups, 'entity additions'],
      ['tasks', t.tasks, 'connector tasks run'],
      ['triages', t.triages, 'triage rankings'],
      ['sessions today', t.sessions_today, 'ui sessions today'],
    ];
    return h('div', { class: 'stats-totals' },
      cards.map(([label, n, title]) => h('div', { class: 'stat-card', title },
        h('div', { class: 'stat-num mono' }, String(n)),
        h('div', { class: 'stat-label' }, label),
      )),
    );
  }

  private chartEl(days: StatsDay[]): HTMLElement {
    const wrap = h('div', { class: 'stats-chart', role: 'img', 'aria-label': '14-day activity chart' });
    const max = Math.max(1, ...days.map((d) => d.lookups + d.tasks + d.cases + d.sessions));
    for (const d of days) {
      const total = d.lookups + d.tasks + d.cases + d.sessions;
      const pct = total === 0 ? 0 : Math.max(4, Math.round((total / max) * 100));
      const dow = new Date(`${d.date}T00:00:00`);
      const label = Number.isNaN(dow.getTime()) ? '·' : DOW[dow.getDay()];
      wrap.append(h('div', { class: 'chart-col' },
        h('div', {
          class: `chart-bar${total === 0 ? ' zero' : ''}`,
          style: `height:${pct}%`,
          title: `${d.date} — lookups ${d.lookups} · tasks ${d.tasks} · cases ${d.cases} · sessions ${d.sessions}`,
        }),
        h('div', { class: 'chart-dow' }, label),
      ));
    }
    if (days.length === 0) {
      wrap.append(h('div', { class: 'muted small pad8' }, 'no daily data'));
    }
    return wrap;
  }

  private topCardEl(title: string, rows: StatsTopEntry[]): HTMLElement {
    const card = h('div', { class: 'top-card' }, this.sectionLabel(title));
    if (rows.length === 0) {
      card.append(h('div', { class: 'muted small pad6' }, 'none yet'));
      return card;
    }
    const max = Math.max(1, ...rows.map((r) => r.n));
    for (const r of rows) {
      card.append(h('div', { class: 'top-row' },
        h('span', { class: 'top-key mono', title: r.key }, truncate(r.key, 18)),
        h('span', { class: 'bar-glyph mono' }, barGlyph(r.n / max)),
        h('span', { class: 'top-n mono' }, String(r.n)),
      ));
    }
    return card;
  }

  private topsEl(etypes: StatsTopEntry[], kinds: StatsTopEntry[]): HTMLElement {
    return h('div', { class: 'stats-tops' },
      this.topCardEl('top entity types', etypes),
      this.topCardEl('top task kinds', kinds),
    );
  }

  private recentEl(
    events: StatsEvent[] | null,
    locked: boolean,
    feedErr: string | null,
  ): HTMLElement {
    const sec = h('div', { class: 'stats-recent' }, this.sectionLabel('recent activity'));
    if (locked) {
      sec.append(h('div', { class: 'stats-locked' },
        h('span', { class: 'lock', 'aria-hidden': 'true' }, '🔒'),
        h('span', {},
          'operator token required for the activity feed (set it in Settings) — aggregates above are public'),
      ));
      return sec;
    }
    if (feedErr !== null) {
      sec.append(h('div', { class: 'muted small pad6' }, `activity feed error — ${feedErr}`));
      return sec;
    }
    const list = events ?? [];
    if (list.length === 0) {
      sec.append(emptyState('no recent activity', 'case and task events will stream in here'));
      return sec;
    }
    const sorted = [...list].sort((a, b) => {
      const ta = new Date(a.ts).getTime() || 0;
      const tb = new Date(b.ts).getTime() || 0;
      return tb - ta;
    });
    const feed = h('div', { class: 'stats-feed' });
    for (const ev of sorted) {
      feed.append(h('div', { class: 'feed-row' },
        h('span', { class: 'feed-ts mono', title: fmtTs(ev.ts) }, timeAgo(ev.ts)),
        h('span', { class: `chip feed-kind ${KIND_CLASS[ev.kind] ?? 'k-other'}` }, ev.kind),
        h('span', { class: 'feed-detail', title: ev.detail }, ev.detail),
      ));
    }
    sec.append(feed);
    return sec;
  }
}
