/**
 * Typed API client for the nexus-server HTTP surface (CONTRACT.md §4).
 * Every fetch is cache: no-store; `{"error": ...}` bodies become ApiError
 * for the UI to toast.
 *
 * Connection settings (browser-local, NOT part of nexus_settings):
 * - API base — resolved once at module load: `?api=<url>` query param
 *   (persisted to localStorage) → localStorage `nexus_api_base` → same-origin.
 *   Lets a statically-hosted UI talk to a remote nexus server.
 * - Bearer token — localStorage `nexus_token`; attached as
 *   `Authorization: Bearer …` to every API + SSE request when set
 *   (server gate: NEXUS_TOKEN env; /api/health stays open).
 */
import type {
  Case, CaseGraph, Entity, EntityDetail, Evidence, Health, LayaRanked,
  PivotSuggestion, Relation, Task, TimelineEvent, NexusSettings,
  IdentityResult,
} from './types';

const LS_API_BASE = 'nexus_api_base';
const LS_TOKEN = 'nexus_token';

/** Case to open on boot — `?case=<id>` (the osint hub's "Open in NEXUS" handoff). */
export const ENTRY_CASE: string | null = handoffParams().get('case');

/**
 * `?api=`, `?token=` and `?case=` are one-shot handoff params: consume them
 * (api + token persist to localStorage) and strip them from the address bar so
 * a token does not sit in history or referrers. Runs once at module load,
 * before any request goes out.
 */
function handoffParams(): URLSearchParams {
  try {
    const q = new URLSearchParams(window.location.search);
    if (!q.has('api') && !q.has('token') && !q.has('case')) return q;
    if (q.has('api')) localStorage.setItem(LS_API_BASE, normalizeBase(q.get('api')));
    const tok = (q.get('token') ?? '').trim();
    if (tok) localStorage.setItem(LS_TOKEN, tok);
    history.replaceState(null, '', window.location.pathname);
    return q;
  } catch {
    return new URLSearchParams();
  }
}

/** Persist browser-connection fields (settings modal Save). Base change needs a reload. */
export function saveConnection(apiBase: string, token: string): void {
  try {
    localStorage.setItem(LS_API_BASE, normalizeBase(apiBase));
    localStorage.setItem(LS_TOKEN, token.trim());
  } catch { /* storage unavailable */ }
}

/** Hosts that serve only the static UI (no /api behind them) get the public
 * sandbox as their default backend — nexus.qalarc.com just works, no setup. */
function defaultBaseForOrigin(): string {
  try {
    const h = window.location.hostname;
    const servedByNexusServer =
      h === 'localhost' || h === '127.0.0.1' || h === '[::1]' ||
      h === 'workbench.qalarc.com' || h === 'nexus-api.qalarc.com';
    if (!servedByNexusServer && /(^|\.)qalarc\.com$/.test(h)) {
      return 'https://nexus-api.qalarc.com';
    }
  } catch { /* no window */ }
  return ''; // same-origin
}

function resolveApiBase(): string {
  try {
    // `?api=` was already consumed (and persisted) by handoffParams()
    const stored = localStorage.getItem(LS_API_BASE);
    if (stored !== null && stored !== '') return normalizeBase(stored);
    const originDefault = defaultBaseForOrigin();
    if (originDefault) return originDefault;
    return normalizeBase(stored);
  } catch {
    return ''; // no storage / no window — same-origin default
  }
}

/** Resolved API base ('' = same-origin). Change requires a reload (settings modal handles it). */
export const API_BASE: string = resolveApiBase();

/** Prefix a root-relative path ('/api/…') with the configured base. */
export function withBase(path: string): string {
  return `${API_BASE}${path}`;
}

/** Same normalization resolveApiBase applies (trim + strip trailing slashes). */
export function normalizeBase(v: string | null | undefined): string {
  return (v ?? '').trim().replace(/\/+$/, '');
}

/** `Authorization: Bearer …` headers for the nexus server when a token is set. */
export function authHeaders(): Record<string, string> {
  try {
    const token = (localStorage.getItem(LS_TOKEN) ?? '').trim();
    if (token) return { authorization: `Bearer ${token}` };
  } catch { /* storage unavailable */ }
  return {};
}

/** Currently stored bearer token ('' = none) — for the settings modal display. */
export function storedToken(): string {
  try { return localStorage.getItem(LS_TOKEN) ?? ''; } catch { return ''; }
}

export class ApiError extends Error {
  readonly status: number;
  /** Server reason code when it sent one (`search_private`, `read_only`). */
  readonly code?: string;
  constructor(status: number, message: string, code?: string) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.code = code;
  }
}

const STATUS_TEXT: Record<number, string> = {
  400: 'bad request', 401: 'unauthorized', 403: 'forbidden', 404: 'not found',
  409: 'conflict', 422: 'unprocessable', 500: 'internal error', 502: 'bad gateway',
  503: 'unavailable',
};

function errFromBody(status: number, body: unknown): ApiError {
  if (body && typeof body === 'object' && 'error' in body) {
    const e = (body as { error: unknown }).error;
    if (typeof e === 'string' && e) {
      const code = (body as { code?: unknown }).code;
      return new ApiError(status, e, typeof code === 'string' ? code : undefined);
    }
  }
  return new ApiError(status, `${status} ${STATUS_TEXT[status] ?? ''}`.trim());
}

/** A write the privacy gate refused: search is private on this instance. */
export function isLocked(err: unknown): boolean {
  return err instanceof ApiError && err.status === 401
    && (err.code === 'search_private' || err.code === 'read_only');
}

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const headers: Record<string, string> = { ...authHeaders() };
  if (init?.headers) {
    for (const [k, v] of new Headers(init.headers)) headers[k.toLowerCase()] = v;
  }
  let res: Response;
  try {
    res = await fetch(withBase(`/api${path}`), { cache: 'no-store', ...init, headers });
  } catch (e) {
    throw new ApiError(0, `network error — is the nexus server up? (${String(e)})`);
  }
  const text = await res.text();
  let body: unknown = null;
  if (text.length > 0) {
    try { body = JSON.parse(text); } catch { body = null; }
  }
  if (!res.ok) {
    const err = errFromBody(res.status, body);
    if (isLocked(err)) {
      window.dispatchEvent(new CustomEvent('nexus-search-locked', { detail: { code: err.code, message: err.message } }));
    }
    throw err;
  }
  return body as T;
}

async function requestText(path: string): Promise<string> {
  let res: Response;
  try {
    res = await fetch(withBase(`/api${path}`), { cache: 'no-store', headers: authHeaders() });
  } catch (e) {
    throw new ApiError(0, `network error — is the nexus server up? (${String(e)})`);
  }
  const text = await res.text();
  if (!res.ok) {
    let body: unknown = null;
    try { body = JSON.parse(text); } catch { body = null; }
    throw errFromBody(res.status, body);
  }
  return text;
}

function json(method: string, payload?: unknown): RequestInit {
  return {
    method,
    headers: { 'content-type': 'application/json' },
    body: payload === undefined ? undefined : JSON.stringify(payload),
  };
}

const enc = encodeURIComponent;

export interface NewEntityBody {
  etype: string;
  label: string;
  data?: Record<string, unknown>;
  confidence?: number;
}

export interface NewTaskBody {
  kind: string;
  target?: string | null;
  params?: Record<string, unknown>;
}

/** POST /api/entities/{id}/merge/preview reply (CONTRACT.md §4). */
export interface MergePreview {
  similarity: number;
  verdict: 'same' | 'related' | 'distinct' | string;
  confidence: number;
  engine: string;
}

// ---- stats (usage analytics; see src/stats.ts) ---------------------------
/** GET /api/stats/summary → totals (public, no token). */
export interface StatsTotals {
  cases: number;
  entities: number;
  lookups: number;
  tasks: number;
  triages: number;
  sessions_today: number;
}
/** One day of the 14-day activity series (zero-filled, oldest→newest). */
export interface StatsDay {
  date: string;
  lookups: number;
  tasks: number;
  cases: number;
  sessions: number;
}
export interface StatsTopEntry { key: string; n: number; }
export interface StatsSummary {
  totals: StatsTotals;
  days: StatsDay[];
  top_etypes: StatsTopEntry[];
  top_task_kinds: StatsTopEntry[];
}
/** GET /api/stats/recent feed row (token-gated; 401 without). */
export interface StatsEvent { ts: string; kind: string; detail: string; }
export interface StatsRecent { events: StatsEvent[]; }

// ---- GLM story + suggestions (private-instance features) ------------------
/** POST /api/cases/{id}/story reply — GLM-generated investigation story. */
export interface StoryResult {
  blurb: string;
  story_md: string;
  article_id: string;
}
/** GET /api/cases/{id}/suggestions/{entity_id} — pseudonym + overlap leads. */
export interface PseudonymSuggestion { entity_id: string; label: string; similarity: number; }
export interface OverlapSuggestion { entity_id: string; label: string; shared: number; via: string[]; }
export interface Suggestions { pseudonyms: PseudonymSuggestion[]; overlaps: OverlapSuggestion[]; }

// ---- coverage matrix (private-instance feature) ----------------------------
/** One platform row of GET /api/cases/{id}/coverage/{entity_id}. */
export interface CoveragePlatform {
  platform: string;
  category: string;
  checked: boolean;
  hit: boolean;
  url: string | null;
  confidence: number;
  noisy: boolean;
}
export interface CoverageReport {
  platforms: CoveragePlatform[];
  tools_run: string[];
  coverage_pct: number;
  hits: number;
  total: number;
}

// ---- monitors (diff watch) --------------------------------------------------
export interface ExposureClass {
  id: string;
  name: string;
  question: string;
  weight: number;
  outcome: 'exposed' | 'clear' | 'not_checked';
  score: number | null;
  summary: string;
  needs: string | null;
}

export interface ExposureFinding {
  id: string;
  class: string;
  severity: 'critical' | 'high' | 'medium' | 'low';
  title: string;
  detail: string;
  remediation: string;
  evidence: { title: string | null; url: string }[];
  confidence: number;
  provenance: string;
}

export interface ExposureChainStep {
  kind: 'name' | 'account' | 'website' | 'email' | 'phone';
  label: string;
  url?: string;
  how?: string;
}

/** GET /api/cases/{id}/exposure — what a stranger can learn about a person. */
export interface ExposureReport {
  person: { id: string; name: string };
  generated_at: string;
  score: number | null;
  label: string | null;
  examined: number;
  classes: ExposureClass[];
  findings: ExposureFinding[];
  chain: ExposureChainStep[];
  gaps: { class: string; name: string; needs: string | null }[];
  /** Addresses and numbers on file only a website vouched for — confirm one to have it examined. */
  unconfirmed: { id: string; label: string; etype: string }[];
  note: string;
}

export interface Monitor {
  id: string;
  case_id: string;
  entity_id: string;
  kind: string;
  interval_hours: number;
  created_at: string;
  last_run_at: string | null;
  next_run_at: string | null;
  last_new_hits?: number;
}

// ---- breach check ------------------------------------------------------------
export interface Breach {
  title: string;
  date: string | null;
  domain: string | null;
  data_classes: string[];
  pwn_count: number;
}
/** GET /api/entities/{id}/breaches — breaches, or a hint when unconfigured. */
export interface BreachReport { breaches?: Breach[]; hint?: string; }

// ---- batch intake -------------------------------------------------------------
/** POST /api/cases/{id}/batch reply: one row per accepted line (in input order). */
export interface BatchRow { entity_id: string; label: string; etype?: string; task_id?: string; task_kind?: string }
export interface BatchResult { queued: number; rows: BatchRow[]; skipped: number }

// ---- subject intake --------------------------------------------------------------
/** Everything known about a subject — POST /api/cases/{id}/intake and /api/intake. */
export interface IntakeBody {
  name?: string;
  aliases?: string[];
  usernames?: string[];
  emails?: string[];
  phones?: string[];
  domains?: string[];
  images?: string[];
  location?: string;
  notes?: string;
  /** A finished osint-hub job: its id on the hub, or the snapshot in hand. */
  hub_job?: string;
  hub_snapshot?: unknown;
  run?: boolean;
  /** Who drives `run`. "agent": a model chooses each next lookup (needs a model
   *  key on the instance). "pipeline": the ordered steps. "auto", the default:
   *  the model where there is a key, the ordered steps where there is not. */
  driver?: IntakeDriver;
  /** For an LLM-led run: budgets and the tool list. A budget can only lower the
   *  server's default (14 turns, 30 actions, 10 searches, 12 minutes). */
  agent?: IntakeAgent;
}
export type IntakeDriver = 'agent' | 'pipeline' | 'auto';
export interface IntakeAgent {
  max_turns?: number;
  max_actions?: number;
  max_searches?: number;
  max_minutes?: number;
  /** Narrow the toolset, e.g. ['web_search', 'read_page']. */
  tools?: string[];
  /** False → the seed skips its name search (default true). */
  seed_names?: boolean;
  /** False → the seed does not sweep what the name search found (default true). */
  seed_sweep?: boolean;
}
export interface IntakeEntity { id: string; etype?: string; label: string; created?: boolean }
export interface IntakeResult {
  case?: Case;
  person: { id: string; label: string } | null;
  entities: IntakeEntity[];
  task_id: string | null;
  note: string;
}

export const api = {
  // ---- health / admin -------------------------------------------------
  /** `fresh` asks every connector again instead of giving the kept states. */
  health(fresh = false): Promise<Health> {
    return request<Health>(fresh ? '/health?fresh=1' : '/health');
  },
  adminConfig(patch: Partial<NexusSettings>): Promise<Record<string, unknown>> {
    return request<Record<string, unknown>>('/admin/config', json('POST', patch));
  },

  // ---- cases -----------------------------------------------------------
  listCases(): Promise<Case[]> {
    return request<{ cases: Case[] }>('/cases').then((r) => r.cases);
  },
  createCase(body: { name: string; notes?: string; tags?: string[] }): Promise<Case> {
    return request<{ case: Case }>('/cases', json('POST', body)).then((r) => r.case);
  },
  getCase(id: string): Promise<{ case: Case; stats: Record<string, number> }> {
    return request<{ case: Case; stats: Record<string, number> }>(`/cases/${enc(id)}`);
  },
  patchCase(id: string, body: { status?: string; notes?: string }): Promise<Case> {
    return request<{ case: Case }>(`/cases/${enc(id)}`, json('PATCH', body)).then((r) => r.case);
  },
  deleteCase(id: string): Promise<{ ok: boolean }> {
    return request<{ ok: boolean }>(`/cases/${enc(id)}`, json('DELETE'));
  },
  getGraph(caseId: string): Promise<CaseGraph> {
    return request<CaseGraph>(`/cases/${enc(caseId)}/graph`);
  },
  getIdentity(caseId: string, entityId: string): Promise<IdentityResult> {
    return request<IdentityResult>(`/cases/${enc(caseId)}/identity/${enc(entityId)}`);
  },
  getPath(caseId: string, a: string, b: string): Promise<{ path: string[] | null }> {
    return request<{ path: string[] | null }>(
      `/cases/${enc(caseId)}/path?a=${enc(a)}&b=${enc(b)}`,
    );
  },
  getPivots(caseId: string, entityId: string): Promise<{ pivots: PivotSuggestion[] }> {
    return request<{ pivots: PivotSuggestion[] }>(
      `/cases/${enc(caseId)}/pivots?entity=${enc(entityId)}`,
    );
  },

  // ---- entities --------------------------------------------------------
  addEntity(caseId: string, body: NewEntityBody): Promise<{ entity: Entity; deduplicated: boolean }> {
    return request<{ entity: Entity; deduplicated: boolean }>(
      `/cases/${enc(caseId)}/entities`, json('POST', body),
    );
  },
  getEntity(id: string): Promise<EntityDetail> {
    return request<EntityDetail>(`/entities/${enc(id)}`);
  },
  patchEntity(id: string, patch: {
    label?: string; data?: Record<string, unknown>; pinned?: boolean; confidence?: number;
  }): Promise<Entity> {
    return request<{ entity: Entity }>(`/entities/${enc(id)}`, json('PATCH', patch)).then((r) => r.entity);
  },
  deleteEntity(id: string): Promise<{ ok: boolean }> {
    return request<{ ok: boolean }>(`/entities/${enc(id)}`, json('DELETE'));
  },
  mergeEntity(id: string, other: string): Promise<Entity> {
    return request<{ entity: Entity }>(`/entities/${enc(id)}/merge`, json('POST', { other }))
      .then((r) => r.entity);
  },
  /** Same-entity verdict WITHOUT merging — powers the merge modal preview. */
  mergePreview(id: string, other: string): Promise<MergePreview> {
    return request<MergePreview>(`/entities/${enc(id)}/merge/preview`, json('POST', { other }));
  },
  /** Say an identifier on file is the subject's own — a website listed it, or a name search guessed it. */
  confirm(entityId: string, personId?: string): Promise<{ entity: Entity; person: { id: string; label: string }; already: boolean }> {
    return request(`/entities/${enc(entityId)}/confirm`, json('POST', personId ? { person_id: personId } : {}));
  },

  // ---- relations / evidence / timeline / docs ---------------------------
  addRelation(body: {
    case_id: string; src: string; dst: string; rel: string;
    weight?: number; confidence?: number; source?: string;
    evidence?: { title?: string; url?: string };
  }): Promise<Relation> {
    return request<{ relation: Relation }>('/relations', json('POST', body)).then((r) => r.relation);
  },
  deleteRelation(id: string): Promise<{ ok: boolean }> {
    return request<{ ok: boolean }>(`/relations/${enc(id)}`, json('DELETE'));
  },
  addEvidence(body: {
    case_id: string; subject: string; kind: string;
    title?: string; url?: string; snippet?: string;
    raw?: Record<string, unknown>; confidence?: number;
  }): Promise<Evidence> {
    return request<{ evidence: Evidence }>('/evidence', json('POST', body)).then((r) => r.evidence);
  },
  listEvidence(entityId: string): Promise<Evidence[]> {
    return request<{ evidence: Evidence[] }>(`/entities/${enc(entityId)}/evidence`).then((r) => r.evidence);
  },
  getTimeline(caseId: string): Promise<TimelineEvent[]> {
    return request<{ events: TimelineEvent[] }>(`/cases/${enc(caseId)}/timeline`).then((r) => r.events);
  },
  addTimelineEvent(caseId: string, body: {
    ts?: string; entity_id?: string | null; kind: string; title: string;
    detail?: Record<string, unknown>; source?: string;
  }): Promise<TimelineEvent> {
    return request<{ event: TimelineEvent }>(`/cases/${enc(caseId)}/timeline`, json('POST', body))
      .then((r) => r.event);
  },
  getDoc(entityId: string): Promise<string> {
    return request<{ doc: string }>(`/entities/${enc(entityId)}/doc`).then((r) => r.doc);
  },
  patchDoc(entityId: string, markdown: string): Promise<string> {
    return request<{ doc: string }>(`/entities/${enc(entityId)}/doc`, json('PATCH', { markdown }))
      .then((r) => r.doc);
  },
  renderDoc(entityId: string): Promise<string> {
    return request<{ doc: string }>(`/entities/${enc(entityId)}/doc/render`, json('POST'))
      .then((r) => r.doc);
  },

  // ---- tasks -----------------------------------------------------------
  createTask(caseId: string, body: NewTaskBody): Promise<Task> {
    return request<{ task: Task }>(`/cases/${enc(caseId)}/tasks`, json('POST', body), )
      .then((r) => r.task);
  },
  listTasks(caseId?: string): Promise<Task[]> {
    const q = caseId ? `?case_id=${enc(caseId)}` : '';
    return request<{ tasks: Task[] }>(`/tasks${q}`).then((r) => r.tasks);
  },
  getTask(id: string): Promise<Task> {
    return request<{ task: Task }>(`/tasks/${enc(id)}`).then((r) => r.task);
  },

  // ---- reports / interchange / laya / archon ----------------------------
  dossierMd(caseId: string): Promise<string> {
    return requestText(`/cases/${enc(caseId)}/dossier.md`);
  },
  privacyMd(): Promise<string> {
    return requestText('/privacy.md');
  },
  briefMd(caseId: string): Promise<string> {
    return requestText(`/cases/${enc(caseId)}/brief.md`);
  },
  exportCase(caseId: string): Promise<unknown> {
    return request<unknown>(`/cases/${enc(caseId)}/export.json`);
  },
  importCase(exportShape: unknown): Promise<Case> {
    return request<{ case: Case }>('/cases/import', json('POST', exportShape)).then((r) => r.case);
  },
  layaTriage(caseId: string): Promise<{ ranked: LayaRanked[]; engine: string }> {
    return request<{ ranked: LayaRanked[]; engine: string }>('/laya/triage', json('POST', { case_id: caseId }));
  },
  archonStatus(): Promise<{ up: boolean; sandboxes: Array<Record<string, unknown>> }> {
    return request<{ up: boolean; sandboxes: Array<Record<string, unknown>> }>('/archon/status');
  },
  archonAsk(body: {
    question: string; case_id?: string; sandbox?: string; top_k?: number;
  }): Promise<{ ok: boolean; answer: string; citations: unknown[]; evidence: Evidence | null }> {
    return request<{ ok: boolean; answer: string; citations: unknown[]; evidence: Evidence | null }>(
      '/archon/ask', json('POST', body),
    );
  },
  archonPushCase(body: { case_id: string; sandbox?: string }): Promise<{ ok: boolean; sandbox: Record<string, unknown> | null }> {
    return request<{ ok: boolean; sandbox: Record<string, unknown> | null }>(
      '/archon/push_case', json('POST', body),
    );
  },

  // ---- stats -------------------------------------------------------------
  /** Instance usage aggregates — public, no token needed. */
  statsSummary(): Promise<StatsSummary> {
    return request<StatsSummary>('/stats/summary');
  },
  /** Recent activity feed — token-gated (ApiError 401 without). */
  statsRecent(): Promise<StatsRecent> {
    return request<StatsRecent>('/stats/recent');
  },

  // ---- GLM story / suggestions --------------------------------------------
  /**
   * POST /api/cases/{id}/story {entity_id} — GLM writes an investigation
   * story for a person entity: blurb onto the entity + article entity with
   * the full markdown piece. Errors when GLM is unconfigured (public sandbox).
   */
  generateStory(caseId: string, entityId: string): Promise<StoryResult> {
    return request<StoryResult>(`/cases/${enc(caseId)}/story`, json('POST', { entity_id: entityId }));
  },
  /** GET /api/cases/{id}/suggestions/{entity_id} — may 404 on instances without the feature. */
  getSuggestions(caseId: string, entityId: string): Promise<Suggestions> {
    return request<Suggestions>(`/cases/${enc(caseId)}/suggestions/${enc(entityId)}`);
  },

  // ---- coverage matrix ---------------------------------------------------
  /** GET /api/cases/{id}/coverage/{entity_id} — per-platform checked/hit matrix. */
  coverage(caseId: string, entityId: string): Promise<CoverageReport> {
    return request<CoverageReport>(`/cases/${enc(caseId)}/coverage/${enc(entityId)}`);
  },

  // ---- exposure assessment ------------------------------------------------
  /** GET /api/cases/{id}/exposure?person= — findings, class ledger, the chain. */
  exposure(caseId: string, personId?: string): Promise<ExposureReport> {
    const q = personId ? `?person=${enc(personId)}` : '';
    return request<ExposureReport>(`/cases/${enc(caseId)}/exposure${q}`);
  },
  exposureMd(caseId: string, personId?: string): Promise<string> {
    const q = personId ? `?person=${enc(personId)}` : '';
    return requestText(`/cases/${enc(caseId)}/exposure.md${q}`);
  },

  // ---- monitors (diff watch) ----------------------------------------------
  /** GET /api/cases/{id}/monitors — all diff-watch monitors on the case. */
  listMonitors(caseId: string): Promise<{ monitors: Monitor[] }> {
    return request<{ monitors: Monitor[] }>(`/cases/${enc(caseId)}/monitors`);
  },
  /** POST /api/cases/{id}/monitors {entity_id, kind, interval_hours}. */
  createMonitor(caseId: string, body: {
    entity_id: string; kind: string; interval_hours: number;
  }): Promise<{ monitor: Monitor }> {
    return request<{ monitor: Monitor }>(`/cases/${enc(caseId)}/monitors`, json('POST', body));
  },
  /** DELETE /api/monitors/{id}. */
  deleteMonitor(id: string): Promise<{ ok: boolean }> {
    return request<{ ok: boolean }>(`/monitors/${enc(id)}`, json('DELETE'));
  },

  // ---- breach check ---------------------------------------------------------
  /** GET /api/entities/{id}/breaches — HIBP-style breach list or config hint. */
  breaches(entityId: string): Promise<BreachReport> {
    return request<BreachReport>(`/entities/${enc(entityId)}/breaches`);
  },

  // ---- batch intake -----------------------------------------------------------
  /** POST /api/cases/{id}/batch {csv, sweep} — CSV bulk entity intake (+optional sweeps). */
  batchIntake(caseId: string, body: { csv: string; sweep?: boolean }): Promise<BatchResult> {
    return request<BatchResult>(`/cases/${enc(caseId)}/batch`, json('POST', body));
  },

  // ---- subject intake ---------------------------------------------------------
  /** POST /api/cases/{id}/intake — record a subject's identifiers, linked to the person. */
  intake(caseId: string, body: IntakeBody): Promise<IntakeResult> {
    return request<IntakeResult>(`/cases/${enc(caseId)}/intake`, json('POST', body));
  },
  /** POST /api/intake — new case + subject in one call (no case open yet). */
  intakeNewCase(caseName: string, subject: IntakeBody): Promise<IntakeResult> {
    return request<IntakeResult>('/intake', json('POST', { case_name: caseName, subject }));
  },
  /** POST /api/cases/{id}/hub_import {job_id} | {snapshot} — pull a finished hub scan in. */
  hubImport(caseId: string, body: { job_id?: string; snapshot?: unknown }): Promise<{ ok: boolean; summary: string }> {
    return request<{ ok: boolean; summary: string }>(`/cases/${enc(caseId)}/hub_import`, json('POST', body));
  },

  // ---- exports ------------------------------------------------------------------
  /** GET /api/cases/{id}/dossier.csv — CSV export (raw text download). */
  dossierCsv(caseId: string): Promise<string> {
    return requestText(`/cases/${enc(caseId)}/dossier.csv`);
  },
};
