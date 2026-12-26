/**
 * NEXUS — qalarc investigation workbench. Orchestrator: builds the shell,
 * wires rail / graph / inspector / console / tabs / SSE, owns app state.
 * Also owns: tab stoplights, run-status line, cold-case CTAs, instance badge.
 */
import './style.css';
import { API_BASE, api, ApiError, ENTRY_CASE, type IntakeBody } from './api';
import { caps, kindLabel, onCapsChange } from './caps';
import { Console } from './console';
import { clear, debounce, emptyState, guarded, h, inputModal, toast } from './dom';
import { GraphView, SAVED_VIEWS, etypeColor, type LayoutName, type SavedView } from './graph';
import { GuidePane } from './guide';
import { openIntakeModal } from './intake';
import { Inspector } from './inspector';
import { Rail } from './rail';
import { loadSettings, openSettingsModal } from './settings';
import { EventLineStream } from './sse';
import { StatsPane } from './stats';
import { AnalysisPane, StoryPane, TimelinePane } from './tabs';
import { CoveragePane } from './coverage';
import { ExposurePane } from './exposure';
import { maybeShowWalkthrough, openWalkthrough } from './walkthrough';
import type { BusEvent, Case, CaseGraph, NexusSettings, Task } from './types';

type TabName = 'graph' | 'timeline' | 'analysis' | 'coverage' | 'exposure' | 'story' | 'guide' | 'stats';
type TabLight = 'green' | 'yellow' | 'gray' | 'red';
type ColdKind = 'intake' | 'investigate' | 'agent_investigate' | 'person_sweep' | 'hub_scan' | 'openplanter_research' | 'story';

const TAB_LABELS: Record<TabName, string> = {
  graph: 'graph', timeline: 'timeline', analysis: 'analysis', coverage: 'coverage', exposure: 'exposure',
  story: 'story', guide: 'guide', stats: 'Stats',
};

/** "sandbox" when the UI talks to the public sandbox API, else "private". */
function instanceFlavor(): 'sandbox' | 'private' {
  return API_BASE.includes('nexus-api.qalarc.com') ? 'sandbox' : 'private';
}

function main(): void {
  let settings: NexusSettings = loadSettings();

  // ------------------------------------------------------------- state
  const state = {
    caseId: null as string | null,
    case: null as Case | null,
    graph: null as CaseGraph | null,
    tab: 'graph' as TabName,
    pathAnchor: null as string | null,
    hiddenEtypes: new Set<string>(),
    lastMiniTaskId: null as string | null,
    graphError: false, // last graph fetch failed → stoplight red
    caseTaskCount: 0, // tasks recorded against the active case (cold-state)
    statsStatus: 'off' as 'ok' | 'locked' | 'off',
    pendingEntityId: null as string | null, // rail navigation before graph loads
  };
  let activeTasks: Task[] = []; // latest server task truth (any case)
  const seenTaskStatus = new Map<string, string>(); // task id → status (completion toasts)
  let walkthroughFired = false; // first-run gate: once per session
  const foldedCases = new Set<string>(); // cases whose sweep candidates were auto-folded on load

  // -------------------------------------------------------------- shell
  const appRoot = document.getElementById('app') as HTMLElement;

  const caseNameEl = h('span', { class: 'case-name-top mono', title: 'active case' }, 'CASE ▸ —');
  const flavor = instanceFlavor();
  const instBadge = h('span', {
    class: `inst-badge ${flavor}`, title: `backend instance: ${flavor} (${API_BASE === '' ? 'same-origin' : API_BASE})`,
  }, flavor);
  const runStatus = h('span', { class: 'run-status', hidden: true });

  const tabsEl = new Map<TabName, HTMLElement>();
  const tabBar = h('nav', { class: 'tabs', role: 'tablist' });
  for (const t of ['graph', 'timeline', 'analysis', 'coverage', 'exposure', 'story', 'guide', 'stats'] as const) {
    const b = h('button', {
      class: 'tab', role: 'tab', type: 'button', dataset: { tab: t },
      onclick: () => setTab(t),
    }, TAB_LABELS[t], h('span', { class: 'tab-dot lt-gray', 'aria-hidden': 'true' }));
    tabsEl.set(t, b);
    tabBar.append(b);
  }

  // ------------------------------------------------------ tab stoplights
  const tabLights = new Map<TabName, TabLight>();
  const tlCounts = new Map<string, { at: number; n: number }>(); // case → event count (30s cache)
  let lightsSeq = 0;

  function setTabLight(t: TabName, c: TabLight): void {
    if (tabLights.get(t) === c) return;
    tabLights.set(t, c);
    const dot = tabsEl.get(t)?.querySelector('.tab-dot');
    if (dot) dot.className = `tab-dot lt-${c}`;
  }

  function runningForActiveCase(): Task[] {
    return activeTasks.filter((t) => t.status === 'running' && t.case_id === state.caseId);
  }

  async function refreshStoplights(): Promise<void> {
    const my = ++lightsSeq; // newer calls supersede older ones (await races)
    const cid = state.caseId;
    const g = state.graph;
    // sync lights are written BEFORE any await — the latest call always wins
    if (!cid) {
      setTabLight('graph', 'gray');
      setTabLight('timeline', 'gray');
      setTabLight('analysis', 'gray');
      setTabLight('coverage', 'gray');
      setTabLight('story', 'gray');
      setTabLight('guide', 'green');
    } else {
      const running = runningForActiveCase().length > 0;
      setTabLight('graph', state.graphError ? 'red' : running ? 'yellow' : (g && g.nodes.length > 0 ? 'green' : 'yellow'));
      setTabLight('analysis', state.graphError ? 'red' : (g && g.edges.length > 0 ? 'green' : 'yellow'));
      setTabLight('coverage', state.graphError ? 'red'
        : (g && g.nodes.some((n) => ['person', 'username'].includes(String(n.etype))) ? 'green' : 'yellow'));
      setTabLight('story', g && g.nodes.some((n) => String(n.etype) === 'article') ? 'green' : 'yellow');
      setTabLight('guide', 'green');
      // timeline: green when the case has events (cached 30s per case)
      let n = tlCounts.get(cid);
      if (!n || Date.now() - n.at > 30_000) {
        try {
          const events = await api.getTimeline(cid);
          if (my !== lightsSeq) return;
          n = { at: Date.now(), n: events.length };
        } catch {
          if (my !== lightsSeq) return;
          n = { at: Date.now(), n: -1 }; // fetch failed → gray
        }
        tlCounts.set(cid, n);
      }
      setTabLight('timeline', n.n > 0 ? 'green' : n.n === 0 ? 'yellow' : 'gray');
    }
    setTabLight('stats', state.statsStatus === 'ok' ? 'green' : state.statsStatus === 'locked' ? 'red' : 'gray');
  }

  const sseDot = h('span', { class: 'dot dot-off', id: 'sse-dot', title: 'event bus offline' });

  // live "agents working" pill — appears while ≥1 task is running
  const busyCount = h('span', { class: 'mono' }, '0');
  const agentsBusy = h('span', {
    class: 'agents-busy', id: 'agents-busy', hidden: true,
    title: 'agent tasks currently running',
  }, '◈ agents working · ', busyCount);

  // the front door: one form for everything known about a subject
  const intakeBtn = h('button', {
    class: 'btn btn-sm btn-primary intake-btn', type: 'button',
    title: 'Subject intake — record everything known about a person (name, handles, emails, phones, domains, photos), then run the ordered investigation',
    onclick: () => openIntake(),
  }, '＋ subject');

  const gear = h('button', {
    class: 'btn btn-ghost', type: 'button', title: 'settings', 'aria-label': 'settings',
    onclick: () => {
      openSettingsModal(settings, (s) => {
        settings = s;
        void rail.refreshHealth();
      });
    },
  }, '⚙');

  const helpBtn = h('button', {
    class: 'btn btn-ghost', type: 'button', title: 'help — walkthrough', 'aria-label': 'help',
    onclick: () => openWalkthrough(),
  }, '?');

  const toggleLeft = h('button', {
    class: 'btn btn-ghost only-narrow', type: 'button', title: 'toggle cases rail',
    onclick: () => document.body.classList.toggle('show-left'),
  }, '▤');
  const toggleRight = h('button', {
    class: 'btn btn-ghost only-narrow', type: 'button', title: 'toggle inspector',
    onclick: () => document.body.classList.toggle('show-right'),
  }, '▨');

  const topbar = h('header', { id: 'topbar' },
    h('div', { class: 'brand' },
      h('span', { class: 'brand-mark mono' }, 'NEXUS ▚'),
      h('span', { class: 'brand-sub' }, 'qalarc investigation workbench'),
    ),
    h('div', { class: 'topbar-case' }, caseNameEl, instBadge, runStatus),
    tabBar,
    agentsBusy, intakeBtn,
    h('span', { class: 'flex-spacer' }),
    toggleLeft, toggleRight, sseDot, helpBtn, gear,
  );
  window.addEventListener('nexus-story-busy', (ev) => {
    const name = (ev as CustomEvent).detail?.name ?? '';
    runStatus.hidden = false;
    runStatus.textContent = `◈ GLM 5.3 thinking — writing story for ${name}…`;
    runStatus.style.color = '#a78bfa';
  });
  window.addEventListener('nexus-story-done', () => {
    runStatus.hidden = true;
    runStatus.textContent = '';
  });

  // graph toolbar
  const searchIn = h('input', {
    class: 'input input-sm toolbar-search', type: 'search',
    placeholder: 'filter by label…', 'aria-label': 'filter nodes by label',
  }) as HTMLInputElement;
  const chipsEl = h('div', { class: 'chips', role: 'group', 'aria-label': 'etype filters' });
  const pathBadge = h('span', { class: 'path-badge mono', hidden: true },
    '⇢ path',
    h('button', {
      class: 'btn btn-ghost btn-xs', type: 'button', title: 'clear path',
      onclick: () => clearPath(),
    }, '✕'),
  );
  const layoutGroup = h('div', { class: 'layout-group', role: 'group' });
  const layoutDefs: Array<[LayoutName, string, string]> = [
    ['fcose', 'force', 'fcose force layout'],
    ['grid', 'grid', 'grid layout'],
    ['circle', 'circle', 'circle layout'],
  ];
  for (const [name, label, title] of layoutDefs) {
    layoutGroup.append(h('button', {
      class: 'btn btn-sm layout-btn', type: 'button', dataset: { layout: name }, title,
      onclick: () => graph.runLayout(name),
    }, label));
  }
  layoutGroup.append(h('button', {
    class: 'btn btn-sm', type: 'button', title: 'fit view',
    onclick: () => graph.fit(),
  }, '⤢'));

  // saved views — client-side node filters over the loaded graph
  const viewSel = h('select', {
    class: 'input input-sm view-sel', 'aria-label': 'saved view',
    title: 'saved views — filter the graph',
  }) as HTMLSelectElement;
  for (const [v, label] of SAVED_VIEWS) {
    viewSel.append(h('option', { value: v }, `views: ${label}`));
  }
  viewSel.addEventListener('change', () => {
    graph.setSavedView(viewSel.value as SavedView);
    updateViewCounter();
  });
  const viewCounter = h('span', { class: 'view-counter mono muted small', title: 'nodes shown / total' }, '');
  function updateViewCounter(): void {
    const c = graph.viewCounts();
    viewCounter.textContent = `${c.shown} of ${c.total} shown`;
  }

  // cluster-collapse toggle — folds big sweep candidates into ▾ aggregate boxes
  const collapseBtn = h('button', {
    class: 'btn btn-sm collapse-btn', type: 'button',
    title: 'cluster-collapse: fold person_sweep candidates with >8 hits into one ▾ aggregate node (click it to expand)',
    onclick: () => {
      if (graph.collapseActive) {
        graph.expandAllCandidates();
        collapseBtn.classList.remove('on');
        toast('candidates expanded', 'info', 2000);
        return;
      }
      const cands = graph.collapseCandidates();
      if (cands.length === 0) {
        toast('no sweep candidates with >8 hits to fold', 'warn');
        return;
      }
      for (const id of cands) graph.collapseCandidate(id);
      collapseBtn.classList.add('on');
      toast(`collapsed ${cands.length} candidate${cands.length === 1 ? '' : 's'} — click the ▾ box to expand`, 'ok', 2600);
    },
  }, '▾ collapse candidates');

  // graph → PNG export (cytoscape built-in rasterizer)
  const pngBtn = h('button', {
    class: 'btn btn-sm', type: 'button', title: 'export graph as PNG (whole graph)',
    onclick: () => {
      if (graph.cy.nodes().length === 0) { toast('nothing to export', 'warn'); return; }
      const dataurl = graph.cy.png({ full: true, bg: '#0a0e14' });
      const a = h('a', { href: dataurl, download: `${state.case?.slug ?? 'graph'}.png` }) as HTMLAnchorElement;
      document.body.append(a);
      a.click();
      a.remove();
      toast('graph.png downloaded', 'ok', 2000);
    },
  }, '⬇ PNG');

  const cyContainer = h('div', { id: 'cy' });
  const graphEmpty = h('div', { class: 'graph-empty', hidden: true });
  // story-blurb status bar: shown when a person-with-story node is selected
  const graphStatus = h('div', { class: 'graph-status', hidden: true });
  const graphToolbar = h('div', { class: 'graph-toolbar' },
    searchIn, chipsEl, pathBadge, viewSel, viewCounter,
    h('span', { class: 'flex-spacer' }), collapseBtn, pngBtn, layoutGroup,
  );
  const paneGraph = h('section', { class: 'pane', id: 'pane-graph' },
    graphToolbar,
    h('div', { class: 'graph-wrap' }, cyContainer, graphEmpty, graphStatus),
  );
  const center = h('main', { id: 'center' }, paneGraph);
  const frame = h('div', { id: 'frame' });

  appRoot.append(topbar, frame);

  // ----------------------------------------------- components (closures are
  // lazy, so construction order below is safe; the cy container must be IN
  // THE DOM before GraphView exists — cytoscape's init runs a probe layout
  // that needs a non-zero container size)
  const rail = new Rail({
    selectCase: (id) => void selectCase(id),
    selectEntity: (id) => navigate(id),
    caseChanged: () => {
      const next = rail.activeCaseId;
      if (next) void selectCase(next);
      else {
        state.caseId = null;
        state.case = null;
        caseNameEl.textContent = 'CASE ▸ —';
        renderNoCase();
      }
    },
    graphDirty: () => scheduleGraphRefresh(),
    tasksChanged: () => consolePane.expand(state.lastMiniTaskId ?? ''),
    currentCaseId: () => state.caseId,
    currentEntities: () => graph.entities(),
    openIntake: () => openIntake(),
  });

  const inspector = new Inspector({
    caseId: () => state.caseId,
    labelOf: (id) => graph.label(id),
    entities: () => graph.entities(),
    navigate: (id) => navigate(id),
    graphChanged: () => scheduleGraphRefresh(),
    taskStarted: (t) => consolePane.noteCreated(t),
  });

  const consolePane = new Console({
    caseId: () => state.caseId,
    entityLabel: (id) => (id ? graph.label(id) : null),
    onTasks: (tasks) => {
      state.lastMiniTaskId = tasks[0]?.id ?? null;
      rail.refreshTasks(tasks);
      updateAgentsBusy(tasks);
    },
  });

  const timeline = new TimelinePane({
    caseId: () => state.caseId,
    entities: () => graph.entities(),
    navigate: (id) => navigate(id),
  });

  const analysis = new AnalysisPane({
    caseId: () => state.caseId,
    entities: () => graph.entities(),
    labelOf: (id) => graph.label(id),
    navigate: (id) => navigate(id),
    taskStarted: (t) => consolePane.noteCreated(t),
  });

  const story = new StoryPane({
    caseId: () => state.caseId,
    case: () => state.case,
    entities: () => graph.entities(),
    graphChanged: () => scheduleGraphRefresh(),
  });

  const guide = new GuidePane();

  const stats = new StatsPane((s) => {
    state.statsStatus = s;
    void refreshStoplights();
  });

  const coverage = new CoveragePane({
    caseId: () => state.caseId,
    entities: () => graph.entities(),
    taskStarted: (t) => consolePane.noteCreated(t),
  });

  const exposure = new ExposurePane({
    caseId: () => state.caseId, entities: () => graph.entities(), taskStarted: (t) => consolePane.noteCreated(t),
  });

  center.append(timeline.el, analysis.el, coverage.el, exposure.el, story.el, guide.el, stats.el);
  frame.append(rail.el, center, inspector.el);
  appRoot.append(consolePane.el);

  // container is attached now — safe to boot cytoscape
  const graph = new GraphView(cyContainer);
  graph.onFiltersApplied = () => updateViewCounter();

  // debug/automation handle (used by smoke tests + console poking)
  (window as unknown as Record<string, unknown>).__nexus = {
    graph, state, navigate, selectCase, refreshStoplights, coverage, exposure, openWalkthrough, openIntake,
  };

  // the privacy gate refused a write: say why (in the server's words), then
  // take the analyst to the token field. The toast's own rate-limit keeps
  // repeated refusals sane.
  window.addEventListener('nexus-search-locked', (ev) => {
    const msg = (ev as CustomEvent).detail?.message;
    toast(typeof msg === 'string' && msg ? msg : 'search is private on this instance — add the access token in ⚙ settings', 'error', 8000);
    openSettingsModal(settings, (s) => { settings = s; void rail.refreshHealth(); });
  });

  // ------------------------------------------------------------ app logic
  async function selectCase(id: string): Promise<void> {
    state.caseId = id;
    rail.setActive(id);
    clearPath();
    inspector.close();
    document.body.classList.remove('show-left');
    state.hiddenEtypes.clear();
    searchIn.value = '';
    tlCounts.delete(id); // fresh event count for the stoplight
    await Promise.allSettled([
      fetchGraph(false),
      consolePane.refresh(id),
    ]);
    void timeline.refresh(id);
    try {
      const { case: c } = await api.getCase(id);
      state.case = c;
      caseNameEl.textContent = `CASE ▸ ${c.name}`;
    } catch { /* graph fetch surfaced errors already */ }
    void refreshStoplights();
    updateColdState();
    // Arriving mid-task from the osint hub ("Open in NEXUS" → ?case=): a tour
    // over the case they just opened is in the way, so it waits for a plain
    // visit (the flag stays unset).
    if (!walkthroughFired && !ENTRY_CASE) {
      walkthroughFired = true;
      maybeShowWalkthrough();
    }
  }

  async function fetchGraph(relayout: boolean): Promise<void> {
    if (!state.caseId) return;
    try {
      const g = await api.getGraph(state.caseId);
      state.graphError = false;
      state.graph = g;
      graph.setGraph(g, { relayout });
      renderChips();
      analysis.refreshFromGraph(g);
      // first look at a case this session: open on the subject's accounts, not
      // on every account that merely shares a handle string
      if (state.caseId && !foldedCases.has(state.caseId)) {
        foldedCases.add(state.caseId);
        foldCandidates(false);
      }
    } catch (e) {
      state.graphError = true;
      toast(e instanceof Error ? e.message : String(e), 'warn');
    }
    renderGraphOverlay();
    updateGraphStatus();
    runPendingNavigation();
    void refreshStoplights();
  }

  /**
   * A sweep brings back every account that shares a derived handle — dozens
   * each, mostly other people. Fold the candidates identity has not vouched
   * for (score < 70) into ▾ aggregate boxes; click one to expand it.
   */
  function foldCandidates(announce: boolean): void {
    const fold = graph.collapseCandidates().filter((id) => {
      const e = graph.entity(id);
      return (typeof e?.data?.identity_score === 'number' ? e.data.identity_score : 0) < 70;
    });
    if (fold.length === 0) return;
    for (const id of fold) graph.collapseCandidate(id);
    collapseBtn.classList.add('on');
    if (announce) {
      toast(`folded ${fold.length} candidate${fold.length === 1 ? '' : 's'} with many hits — the subject's own accounts stay in view; click a ▾ box to expand one`, 'info', 6000);
    }
  }

  const scheduleGraphRefresh = debounce(() => {
    void fetchGraph(false);
  }, 700);

  // a model key arriving (health, Settings) changes what the cold card offers
  onCapsChange(() => updateColdState());

  // ------------------------------------------------------ cold-case CTAs
  function isCold(): boolean {
    return !!state.caseId && state.caseTaskCount === 0 && (state.graph?.nodes.length ?? 0) < 3;
  }

  function updateColdState(): void {
    const cold = isCold();
    const card = cold ? makeColdCard() : null;
    analysis.setColdCard(card);
    story.setColdCard(cold ? makeColdCard() : null);
    renderGraphOverlay();
  }

  function makeColdCard(): HTMLElement {
    const mk = (label: string, kind: ColdKind, title: string, primary = false): HTMLElement =>
      h('button', {
        class: `btn${primary ? ' btn-primary' : ''}`, type: 'button', title,
        onclick: () => void runColdAction(kind),
      }, label);
    return h('div', { class: 'cold-card' },
      h('div', { class: 'cold-title' }, 'This case is cold.'),
      h('div', { class: 'cold-sub' }, 'start with the subject — everything you know, in one form:'),
      h('div', { class: 'cold-actions' },
        mk('＋ subject intake', 'intake',
          'record name + handles + emails + phones + domains + photos, then run the ordered investigation', true),
        mk('◆ investigate', 'investigate',
          'ordered pathway on a person: anchors → name search → handle sweep → profile enrichment → identity scoring → pivots'),
        // offered where a model key is configured — the server refuses it elsewhere
        ...(caps.llm ? [mk('✦ investigate (LLM)', 'agent_investigate',
          'LLM-led pathway on a person: a model reads what is known and chooses each next lookup — searches, pages, handle sweeps — until it is done or its budget runs out')] : []),
        mk('▶ hub scan', 'hub_scan', 'multi-site username / email / phone scan via the osint hub'),
        mk('▶ openplanter research', 'openplanter_research', 'recursive agent research on a question'),
        mk('✎ generate story', 'story', 'GLM writes an investigation story for a person'),
      ),
    );
  }

  /** Subject intake form (src/intake.ts) — into the active case, or a new one. */
  function openIntake(prefill?: Partial<IntakeBody>): void {
    openIntakeModal({
      caseId: state.caseId,
      prefill,
      onDone: (r) => {
        const done = async (): Promise<void> => {
          const cid = r.case?.id ?? state.caseId;
          if (!cid) return;
          if (r.case) await rail.refreshCases(r.case.id); // new case → listed, selected, loaded
          if (state.caseId === cid) {
            void fetchGraph(false);
            void consolePane.refresh();
          }
          toast(`subject recorded — ${r.note}${r.task_id ? ' · investigation queued (follow it in the console)' : ''}`, 'ok', 8000);
          updateColdState();
        };
        void done().catch((e) => toast(e instanceof Error ? e.message : String(e), 'error'));
      },
    });
  }

  async function runColdAction(kind: ColdKind): Promise<void> {
    const cid = state.caseId;
    if (!cid) { toast('select a case first', 'warn'); return; }
    if (kind === 'intake') { openIntake(); return; }
    if (kind === 'openplanter_research') {
      const q = await inputModal('openplanter research', 'question', 'what should the agent dig into?');
      if (q === null) return;
      if (!q) { toast('question required', 'warn'); return; }
      void guarded(api.createTask(cid, { kind, params: { question: q } }).then((t) => {
        consolePane.noteCreated(t);
        return t;
      }), 'openplanter_research queued');
      return;
    }
    if (kind === 'story') {
      const name = await inputModal('generate story', 'person name', 'who is this story about?');
      if (name === null) return;
      if (!name) { toast('person name required', 'warn'); return; }
      void guarded((async () => {
        const { entity } = await api.addEntity(cid, { etype: 'person', label: name });
        const r = await api.generateStory(cid, entity.id);
        scheduleGraphRefresh();
        return r;
      })(), 'story generated — article added to the graph');
      return;
    }
    // investigate / agent_investigate / person_sweep / hub_scan — create the entity, then post the task
    const isPerson = kind === 'person_sweep' || kind === 'investigate' || kind === 'agent_investigate';
    const what = await inputModal(kindLabel(kind), isPerson ? 'person name' : 'username / alias', isPerson ? 'full name…' : 'handle…');
    if (what === null) return;
    if (!what) { toast('label required', 'warn'); return; }
    void guarded((async () => {
      const { entity } = await api.addEntity(cid, {
        etype: isPerson ? 'person' : 'username', label: what,
      });
      const task = await api.createTask(cid, isPerson
        ? { kind, target: entity.id, params: {} }
        : { kind: 'hub_scan', target: entity.id, params: { scan: 'username', value: what } });
      consolePane.noteCreated(task);
      scheduleGraphRefresh();
      return task;
    })(), isPerson ? `${kindLabel(kind)} queued` : 'hub_scan queued');
  }

  // ------------------------------------------------------ overlays/status
  function renderGraphOverlay(): void {
    clear(graphEmpty);
    const cold = isCold();
    const empty = (state.graph?.nodes.length ?? 0) === 0;
    if (!state.caseId) { graphEmpty.hidden = true; return; }
    if (!cold && !empty) { graphEmpty.hidden = true; return; }
    graphEmpty.hidden = false;
    if (cold) {
      graphEmpty.append(makeColdCard());
    } else {
      graphEmpty.append(emptyState(
        'empty graph',
        'add entities from the left rail, or run a hub scan from an entity inspector',
      ));
    }
  }

  function renderNoCase(): void {
    caseNameEl.textContent = 'CASE ▸ —';
    state.graph = null;
    graph.setGraph(
      { nodes: [], edges: [], analysis: { degree: {}, pagerank: {}, communities: {}, components: [] } },
      { relayout: true },
    );
    renderChips();
    graphEmpty.hidden = false;
    clear(graphEmpty);
    graphEmpty.append(emptyState('no case selected', 'create a case in the left rail to begin'));
    analysis.refreshFromGraph({ nodes: [], edges: [], analysis: { degree: {}, pagerank: {}, communities: {}, components: [] } });
    analysis.setColdCard(null);
    story.setColdCard(null);
    void refreshStoplights();
  }

  /** Blurb of a selected person-with-story → graph tab status bar. */
  function updateGraphStatus(): void {
    const id = graph.selectedId();
    const e = id ? graph.entity(id) : undefined;
    const blurb = e?.data?.story_blurb;
    if (typeof blurb === 'string' && blurb) {
      clear(graphStatus);
      graphStatus.append(
        h('div', { class: 'panel-label' }, `story blurb · ${e.label}`),
        h('div', { class: 'graph-status-blurb' }, blurb),
      );
      graphStatus.hidden = false;
    } else {
      graphStatus.hidden = true;
    }
  }

  function navigate(entityId: string): void {
    if (!graph.entity(entityId)) {
      if (state.caseId) {
        state.pendingEntityId = entityId; // graph may still be loading
        return;
      }
      toast('entity not on this graph', 'warn');
      return;
    }
    inspector.open(entityId);
    graph.focus(entityId);
    if (!document.body.classList.contains('show-right') && window.innerWidth <= 1100) {
      document.body.classList.add('show-right');
    }
    updateGraphStatus();
  }

  /** Consume a pending navigation once the graph data arrived. */
  function runPendingNavigation(): void {
    const id = state.pendingEntityId;
    if (!id) return;
    state.pendingEntityId = null;
    if (graph.entity(id)) navigate(id);
  }

  function clearPath(): void {
    state.pathAnchor = null;
    graph.setAnchor(null);
    graph.highlightPath(null);
    pathBadge.hidden = true;
  }

  async function shiftPathTo(id: string): Promise<void> {
    if (!state.pathAnchor) {
      state.pathAnchor = id;
      graph.setAnchor(id);
      toast('path anchor set — shift-click a second node', 'info', 2500);
      return;
    }
    const a = state.pathAnchor;
    state.pathAnchor = null;
    graph.setAnchor(null);
    if (a === id) return;
    if (!state.caseId) return;
    try {
      const { path } = await api.getPath(state.caseId, a, id);
      if (path && path.length > 0) {
        graph.highlightPath(path);
        pathBadge.hidden = false;
        toast(`path found: ${path.length} node${path.length === 1 ? '' : 's'}`, 'ok', 2500);
      } else {
        graph.highlightPath(null);
        pathBadge.hidden = true;
        toast('no path between those nodes', 'warn');
      }
    } catch (e) {
      toast(e instanceof Error ? e.message : String(e), 'error');
    }
  }

  function renderChips(): void {
    clear(chipsEl);
    for (const t of graph.etypes()) {
      const on = !state.hiddenEtypes.has(t);
      chipsEl.append(h('button', {
        class: `chip chip-filter${on ? '' : ' off'}`, type: 'button',
        title: `${on ? 'hide' : 'show'} ${t}`,
        onclick: () => {
          if (state.hiddenEtypes.has(t)) state.hiddenEtypes.delete(t);
          else state.hiddenEtypes.add(t);
          renderChips();
          applyFilters();
        },
      },
        h('span', { class: 'dot dot-inline', style: `background:${etypeColor(t)}` }),
        t,
      ));
    }
  }

  function applyFilters(): void {
    graph.setFilters(searchIn.value, state.hiddenEtypes);
  }

  /**
   * Server task truth → topbar pill + amber run-status line + completion
   * toasts (status transitions only) + node rings + stoplights + cold state.
   */
  function updateAgentsBusy(tasks: Task[]): void {
    activeTasks = tasks;
    const running = tasks.filter((t) => t.status === 'running');
    agentsBusy.hidden = running.length === 0;
    busyCount.textContent = String(running.length);
    graph.setBusy(new Set(
      running.map((t) => t.target).filter((x): x is string =>
        typeof x === 'string' && x.length > 0),
    ));

    // amber "● running: <kind> on <label>" for the ACTIVE case
    const rc = running.filter((t) => t.case_id === state.caseId);
    if (rc.length > 0) {
      const t = rc[0];
      const lbl = t.target ? graph.label(t.target) : 'case';
      runStatus.textContent = `● running: ${t.kind} on ${lbl}${rc.length > 1 ? ` (+${rc.length - 1} more)` : ''}`;
      runStatus.title = rc.map((x) => `${x.kind} — ${x.target ? graph.label(x.target) : 'case'}`).join('\n');
      runStatus.hidden = false;
    } else {
      runStatus.hidden = true;
    }

    // completion detection — toast only on transitions seen in-session
    for (const t of tasks) {
      const prev = seenTaskStatus.get(t.id);
      if ((prev === 'running' || prev === 'queued') && (t.status === 'done' || t.status === 'error')) {
        if (t.case_id === state.caseId) {
          const lbl = t.target ? graph.label(t.target) : '';
          if (t.status === 'done') {
            toast(`✓ ${kindLabel(t.kind)} complete — ${t.summary || lbl || 'done'}`, 'ok');
          } else {
            toast(`✗ ${kindLabel(t.kind)} failed${t.summary ? ` — ${t.summary}` : ''}`, 'error');
          }
          // a sweep just landed: reload and fold what identity did not vouch for,
          // then bring the whole result into view (the fold hides most of it)
          if (t.status === 'done' && ['investigate', 'agent_investigate', 'person_sweep', 'link_names'].includes(t.kind)) {
            void fetchGraph(false).then(() => {
              foldCandidates(true);
              window.setTimeout(() => graph.fit(), 700);
            });
          }
        }
      }
      seenTaskStatus.set(t.id, t.status);
    }

    state.caseTaskCount = tasks.filter((t) => t.case_id === state.caseId).length;
    void refreshStoplights();
    updateColdState();
  }

  function onBusEvent(ev: BusEvent): void {
    switch (ev.type) {
      case 'entity_added':
      case 'case_updated':
        if (ev.case_id && state.caseId && ev.case_id === state.caseId) scheduleGraphRefresh();
        if (ev.type === 'case_updated') {
          void rail.refreshCases();
          void refreshStoplights();
        }
        break;
      case 'task_update':
        void consolePane.refresh();
        void refreshStoplights();
        break;
      default:
        break;
    }
  }

  // --------------------------------------------------------------- wiring
  searchIn.addEventListener('input', applyFilters);

  graph.cy.on('tap', 'node', (evt) => {
    // aggregate "▾ candidate — N hits" box: expand instead of inspecting
    if (evt.target.hasClass('agg-node')) {
      graph.expandCandidate(String(evt.target.id()).slice('agg:'.length));
      if (graph.collapseCandidates().length === 0) collapseBtn.classList.remove('on');
      return;
    }
    const id = evt.target.id();
    const orig = evt.originalEvent as MouseEvent | undefined;
    if (orig?.shiftKey) { void shiftPathTo(id); return; }
    clearPath();
    navigate(id);
  });

  graph.cy.on('tap', (evt) => {
    if (evt.target === graph.cy) {
      clearPath();
      inspector.close();
      updateGraphStatus();
    }
  });

  window.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape') return;
    if (document.querySelector('.modal-backdrop')) return; // modal handles itself
    if (state.pathAnchor || !pathBadge.hidden) { clearPath(); return; }
    if (inspector.isOpen) inspector.close();
  });

  const bus = new EventLineStream('/api/events', (ev) => onBusEvent(ev), (connected) => {
    sseDot.classList.toggle('dot-up', connected);
    sseDot.classList.toggle('dot-off', !connected);
    sseDot.title = connected ? 'event bus connected' : 'event bus offline (retrying)';
  });
  bus.start();

  function setTab(tab: TabName): void {
    state.tab = tab;
    for (const [name, btn] of tabsEl) {
      btn.classList.toggle('active', name === tab);
      btn.setAttribute('aria-selected', String(name === tab));
    }
    const paneIds: Record<TabName, string> = {
      graph: 'pane-graph', timeline: 'pane-timeline',
      analysis: 'pane-analysis', coverage: 'pane-coverage', exposure: 'pane-exposure',
      story: 'pane-story', guide: 'pane-guide', stats: 'pane-stats',
    };
    for (const pid of Object.values(paneIds)) {
      const el = document.getElementById(pid);
      if (el) el.hidden = pid !== paneIds[tab];
    }
    if (tab === 'timeline') void timeline.refresh();
    if (tab === 'story') void story.refresh();
    if (tab === 'coverage') coverage.onOpen();
    if (tab === 'exposure') exposure.onOpen();
    if (tab === 'analysis' && state.graph) analysis.refreshFromGraph(state.graph);
    if (tab === 'graph') { graph.fit(); updateGraphStatus(); }
    stats.setActive(tab === 'stats');
  }

  // ----------------------------------------------------------------- boot
  async function boot(): Promise<void> {
    window.setInterval(() => void consolePane.refresh(), 15000);
    // The connector lights must not hold the case back. Until 2026-12-27 the
    // boot waited on /api/health, and after a quiet period that waited on the
    // slowest connector — 8 s on the public workbench: an empty screen for a
    // visitor holding a case link. The lights are asked for first and arrive
    // when they arrive (what they allow is re-read on arrival).
    void rail.refreshHealth();
    void stats.probe(); // tab stoplight truth without opening the tab
    try {
      await rail.refreshCases();
      // `?case=<id>` (the osint hub's "Open in NEXUS") wins over the first case
      const first = ENTRY_CASE ?? rail.activeCaseId;
      if (first) await selectCase(first);
      else renderNoCase();
    } catch (e) {
      renderNoCase();
      toast(e instanceof ApiError ? e.message : String(e), 'warn');
    }
    void consolePane.refresh();
    // a connector that was cold at boot reads "checking" or "down" on the first
    // ask (a local model loading after a restart). The server keeps a state for
    // ten seconds, so one more look lets a warmed-up one correct its light.
    window.setTimeout(() => void rail.refreshHealth(), 15_000);
  }

  void boot();
  setTab('graph');
}

main();
