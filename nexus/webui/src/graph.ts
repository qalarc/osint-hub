/**
 * Cytoscape graph wrapper: etype color map, path-mode highlighting,
 * filters, layouts. All UI-specific policy lives here; main.ts drives it.
 */
import cytoscape from 'cytoscape';
import fcose from 'cytoscape-fcose';
import type { CaseGraph, Entity } from './types';
import { ETYPES } from './types';

// fcose is a plain-js extension without usable typings → register as any.
// eslint-disable-next-line @typescript-eslint/no-explicit-any
(cytoscape as any).use(fcose);

/** Etype → node color (CONTRACT §6 / UI spec). Unlisted etypes → gray. */
export const ETYPE_COLORS: Record<string, string> = {
  person: '#f472b6',
  org: '#fb923c',
  username: '#a78bfa',
  email: '#60a5fa',
  phone: '#38bdf8',
  domain: '#4ade80',
  subdomain: '#86efac',
  ip: '#facc15',
  website: '#2dd4bf',
  social_profile: '#c084fc',
  wallet: '#f59e0b',
  image: '#f87171',
  document: '#94a3b8',
  article: '#e879f9',
  event: '#fbbf24',
  location: '#34d399',
  topic: '#e2e8f0',
  note: '#64748b',
};

export function etypeColor(etype: string): string {
  return ETYPE_COLORS[etype] ?? '#6b7280';
}

export type LayoutName = 'fcose' | 'grid' | 'circle';

const STYLES = [
  {
    selector: 'node',
    style: {
      label: 'data(label)',
      width: 'data(size)',
      height: 'data(size)',
      'background-color': 'data(color)',
      'background-opacity': 0.92,
      'border-width': 1,
      'border-color': '#0a0e14',
      'border-opacity': 0.9,
      // label under the node
      'text-valign': 'bottom',
      'text-halign': 'center',
      'text-margin-y': 7,
      'font-family': 'ui-monospace, SFMono-Regular, SF Mono, Menlo, Consolas, monospace',
      'font-size': 10,
      color: '#93a4bb',
      'text-background-color': '#0a0e14',
      'text-background-opacity': 0.72,
      'text-background-padding': 2,
      'text-background-shape': 'roundrectangle',
      // wrapped, not cut: "qalarc @ youtube.com" was "qalarc @ youtube…" and
      // still ran into its neighbour's label (seen 2026-12-27)
      'text-wrap': 'wrap',
      'text-max-width': 76,
      'min-zoomed-font-size': 5,
      'transition-property': 'opacity, border-color, border-width',
      'transition-duration': '160ms',
      'active-bg-size': 0,
    },
  },
  {
    selector: 'node.pinned',
    style: { 'border-color': '#fbbf24', 'border-width': 2 },
  },
  {
    // person carries a GLM story blurb (data.story_blurb) — gold border
    selector: 'node.has-story',
    style: { 'border-color': '#fbbf24', 'border-width': 2 },
  },
  {
    selector: 'node.anchor',
    style: {
      'border-color': '#fbbf24',
      'border-width': 2,
      'border-style': 'dashed',
    },
  },
  {
    selector: 'node:selected',
    style: {
      'border-color': '#a78bfa',
      'border-width': 2,
      'border-opacity': 1,
      color: '#e2e8f0',
    },
  },
  {
    selector: 'edge',
    style: {
      label: 'data(rel)',
      width: 1,
      'line-color': 'rgba(51,65,85,0.50)',
      'line-opacity': 0.85,
      'curve-style': 'bezier',
      'target-arrow-shape': 'triangle',
      'target-arrow-color': 'rgba(51,65,85,0.50)',
      'arrow-scale': 0.6,
      'font-family': 'ui-monospace, SFMono-Regular, SF Mono, Menlo, Consolas, monospace',
      'font-size': 9,
      'text-opacity': 0,
      'text-background-color': '#0a0e14',
      'text-background-opacity': 0.85,
      'text-background-padding': 2,
      'text-background-shape': 'roundrectangle',
      color: '#8ea0b5',
      'transition-property': 'line-color, width, text-opacity, opacity',
      'transition-duration': '160ms',
      'active-bg-size': 0,
    },
  },
  {
    selector: 'edge.hover-label',
    style: { 'text-opacity': 1 },
  },
  {
    selector: 'edge.onpath',
    style: {
      'line-color': '#a78bfa',
      'target-arrow-color': '#a78bfa',
      width: 2.2,
      'text-opacity': 1,
      color: '#c4b5fd',
      'line-opacity': 1,
    },
  },
  {
    selector: 'node.onpath',
    style: { 'border-color': '#a78bfa', 'border-width': 2 },
  },
  {
    // agent working on this node — pulsing purple ring (class toggled 800ms)
    selector: 'node.busy',
    style: { 'border-color': '#a78bfa', 'border-width': 2, 'border-opacity': 1 },
  },
  {
    selector: 'node.busy.busy-pulse',
    style: { 'border-color': '#c4b5fd', 'border-width': 5 },
  },
  {
    // noisy suspect (entity.data.noisy) — red ring everywhere it shows
    selector: 'node.noisy',
    style: { 'border-color': '#f87171', 'border-width': 2 },
  },
  {
    // cluster-collapse aggregate ("▾ abrown — 225 hits") — amber box, sized
    // to its label. It was a fixed 30 px square with the label inside: dark
    // text on the dark canvas beyond the box, so only a few middle letters
    // were ever legible (seen 2026-12-27).
    selector: 'node.agg-node',
    style: {
      shape: 'round-rectangle',
      width: 'label',
      height: 'label',
      padding: 6,
      'text-wrap': 'wrap',
      'text-max-width': 140,
      'background-color': '#fbbf24',
      'background-opacity': 0.95,
      'border-color': '#f59e0b',
      'border-width': 1.5,
      color: '#0a0e14',
      'font-weight': 600,
      'font-size': 11,
      'text-valign': 'center',
      'text-background-opacity': 0,
      'text-margin-y': 0,
    },
  },
  {
    selector: '.agg-hidden',
    style: { display: 'none' },
  },
  {
    selector: '.dim',
    style: { opacity: 0.12 },
  },
  {
    selector: '.filtered',
    style: { display: 'none' },
  },
] as unknown as cytoscape.StylesheetJson;

export interface GraphFilterState {
  search: string;
  hiddenEtypes: Set<string>;
}

/** Saved graph views — client-side node filters over existing data. */
export type SavedView = 'chain' | 'all' | 'verified' | 'sweep' | 'people' | 'noisy';

export const SAVED_VIEWS: Array<[SavedView, string]> = [
  ['chain', "the subject's chain"],
  ['all', 'all'],
  ['verified', 'verified hits'],
  ['sweep', 'sweep candidates'],
  ['people', 'people only'],
  ['noisy', 'noisy suspects'],
];

function layoutOpts(name: LayoutName, nodes = 0): cytoscape.LayoutOptions {
  if (name === 'grid') {
    return { name: 'grid', fit: true, padding: 48, animate: true, animationDuration: 300 } as cytoscape.LayoutOptions;
  }
  if (name === 'circle') {
    return { name: 'circle', fit: true, padding: 48, animate: true, animationDuration: 300 } as cytoscape.LayoutOptions;
  }
  return {
    name: 'fcose',
    quality: 'default',
    randomize: true,
    animate: true,
    animationDuration: 450,
    padding: 48,
    nodeRepulsion: 7000,
    // a small graph is read up close — the fit zooms in on it, and there the
    // labels are wider than the space between the nodes: "qalarc @ youtube.com"
    // ran over "qalarc @ t.me" in a four-node case (seen 2026-12-27). Longer
    // edges give the labels their room.
    idealEdgeLength: () => (nodes > 0 && nodes <= 16 ? 150 : 90),
  } as unknown as cytoscape.LayoutOptions;
}

// ── profile imagery ────────────────────────────────────────────────────────

/** md5 (hex) — enough for gravatar hashes; sync, no deps. */
function md5(str: string): string {
  const rl = (n: number, c: number) => (n << c) | (n >>> (32 - c));
  const ad = (x: number, y: number) => (x + y) & 0xffffffff;
  const cm = (q: number, a: number, b: number, x: number, s: number, t: number) =>
    ad(rl(ad(ad(a, q), ad(x, t)), s), b);
  const ff = (a: number, b: number, c: number, d: number, x: number, s: number, t: number) =>
    cm((b & c) | (~b & d), a, b, x, s, t);
  const gg = (a: number, b: number, c: number, d: number, x: number, s: number, t: number) =>
    cm((b & d) | (c & ~d), a, b, x, s, t);
  const hh = (a: number, b: number, c: number, d: number, x: number, s: number, t: number) =>
    cm(b ^ c ^ d, a, b, x, s, t);
  const ii = (a: number, b: number, c: number, d: number, x: number, s: number, t: number) =>
    cm(c ^ (b | ~d), a, b, x, s, t);
  const utf8 = unescape(encodeURIComponent(str));
  const n = utf8.length;
  const words: number[] = [];
  for (let i = 0; i < n; i++) words[i >> 2] = (words[i >> 2] || 0) | (utf8.charCodeAt(i) << ((i % 4) << 3));
  words[n >> 2] = (words[n >> 2] || 0) | (0x80 << ((n % 4) << 3));
  const len = (((n + 8) >> 6) + 1) << 4;
  for (let i = 0; i < len; i++) words[i] = words[i] || 0;
  words[len - 2] = n * 8;
  let a = 1732584193, b = -271733879, c = -1732584194, d = 271733878;
  for (let i = 0; i < len; i += 16) {
    const [oa, ob, oc, od] = [a, b, c, d];
    const x = (k: number): number => words[i + k] || 0;
    a = ff(a, b, c, d, x(0), 7, -680876936); d = ff(d, a, b, c, x(1), 12, -389564586);
    c = ff(c, d, a, b, x(2), 17, 606105819); b = ff(b, c, d, a, x(3), 22, -1044525330);
    a = ff(a, b, c, d, x(4), 7, -176418897); d = ff(d, a, b, c, x(5), 12, 1200080426);
    c = ff(c, d, a, b, x(6), 17, -1473231341); b = ff(b, c, d, a, x(7), 22, -45705983);
    a = ff(a, b, c, d, x(8), 7, 1770035416); d = ff(d, a, b, c, x(9), 12, -1958414417);
    c = ff(c, d, a, b, x(10), 17, -42063); b = ff(b, c, d, a, x(11), 22, -1990404162);
    a = ff(a, b, c, d, x(12), 7, 1804603682); d = ff(d, a, b, c, x(13), 12, -40341101);
    c = ff(c, d, a, b, x(14), 17, -1502002290); b = ff(b, c, d, a, x(15), 22, 1236535329);
    a = gg(a, b, c, d, x(1), 5, -165796510); d = gg(d, a, b, c, x(6), 9, -1069501632);
    c = gg(c, d, a, b, x(11), 14, 643717713); b = gg(b, c, d, a, x(0), 20, -373897302);
    a = gg(a, b, c, d, x(5), 5, -701558691); d = gg(d, a, b, c, x(10), 9, 38016083);
    c = gg(c, d, a, b, x(15), 14, -660478335); b = gg(b, c, d, a, x(4), 20, -405537848);
    a = gg(a, b, c, d, x(9), 5, 568446438); d = gg(d, a, b, c, x(14), 9, -1019803690);
    c = gg(c, d, a, b, x(3), 14, -187363961); b = gg(b, c, d, a, x(8), 20, 1163531501);
    a = gg(a, b, c, d, x(13), 5, -1444681467); d = gg(d, a, b, c, x(2), 9, -51403784);
    c = gg(c, d, a, b, x(7), 14, 1735328473); b = gg(b, c, d, a, x(12), 20, -1926607734);
    a = hh(a, b, c, d, x(5), 4, -378558); d = hh(d, a, b, c, x(8), 11, -2022574463);
    c = hh(c, d, a, b, x(11), 16, 1839030562); b = hh(b, c, d, a, x(14), 23, -35309556);
    a = hh(a, b, c, d, x(1), 4, -1530992060); d = hh(d, a, b, c, x(4), 11, 1272893353);
    c = hh(c, d, a, b, x(7), 16, -155497632); b = hh(b, c, d, a, x(10), 23, -1094730640);
    a = hh(a, b, c, d, x(13), 4, 681279174); d = hh(d, a, b, c, x(0), 11, -358537222);
    c = hh(c, d, a, b, x(3), 16, -722521979); b = hh(b, c, d, a, x(6), 23, 76029189);
    a = hh(a, b, c, d, x(9), 4, -640364487); d = hh(d, a, b, c, x(12), 11, -421815835);
    c = hh(c, d, a, b, x(15), 16, 530742520); b = hh(b, c, d, a, x(2), 23, -995338651);
    a = ii(a, b, c, d, x(0), 6, -198630844); d = ii(d, a, b, c, x(7), 10, 1126891415);
    c = ii(c, d, a, b, x(14), 15, -1416354905); b = ii(b, c, d, a, x(5), 21, -57434055);
    a = ii(a, b, c, d, x(12), 6, 1700485571); d = ii(d, a, b, c, x(3), 10, -1894986606);
    c = ii(c, d, a, b, x(10), 15, -1051523); b = ii(b, c, d, a, x(1), 21, -2054922799);
    a = ii(a, b, c, d, x(8), 6, 1873313359); d = ii(d, a, b, c, x(15), 10, -30611744);
    c = ii(c, d, a, b, x(6), 15, -1560198380); b = ii(b, c, d, a, x(13), 21, 1309151649);
    a = ii(a, b, c, d, x(4), 6, -145523070); d = ii(d, a, b, c, x(11), 10, -1120210379);
    c = ii(c, d, a, b, x(2), 15, 718787259); b = ii(b, c, d, a, x(9), 21, -343485551);
    a = ad(a, oa); b = ad(b, ob); c = ad(c, oc); d = ad(d, od);
  }
  const hex = (num: number): string => {
    let s = '';
    for (let j = 0; j < 4; j++) s += ((num >> (j * 8 + 4)) & 0xf).toString(16) + ((num >> (j * 8)) & 0xf).toString(16);
    return s;
  };
  return hex(a) + hex(b) + hex(c) + hex(d);
}

/** Node imagery: real profile pic (gravatar for emails, the account's own
 * avatar when enrichment read one) or the platform favicon for anything
 * carrying a URL. undefined = plain colored node (offline-safe). */
function imageFor(etype: string, label: string, data: Record<string, unknown>): string | undefined {
  try {
    if (etype === 'email') {
      return `https://www.gravatar.com/avatar/${md5(label.trim().toLowerCase())}?d=404&s=80`;
    }
    const avatar = typeof data?.avatar === 'string' ? data.avatar : '';
    if (/^https?:\/\//i.test(avatar)) return avatar;
    const url = typeof data?.url === 'string' ? data.url : '';
    if (url) {
      const host = new URL(url).hostname;
      return `https://www.google.com/s2/favicons?sz=64&domain=${encodeURIComponent(host)}`;
    }
  } catch { /* bad url / no window — plain node */ }
  return undefined;
}


export class GraphView {
  readonly cy: cytoscape.Core;
  private layoutName: LayoutName = 'fcose';
  private filters: GraphFilterState = { search: '', hiddenEtypes: new Set() };
  private savedView: SavedView = 'chain';
  private entityById = new Map<string, Entity>();
  private ro: ResizeObserver | null = null;
  private busyIds = new Set<string>();
  private busyTimer: number | null = null;
  /** cluster-collapse state: person_sweep candidate entity ids currently folded */
  private collapsed = new Set<string>();
  /** fired after every visibility pass — main keeps the "N of M shown" counter honest */
  onFiltersApplied: (() => void) | null = null;

  constructor(container: HTMLElement) {
    this.cy = cytoscape({
      container,
      elements: [],
      style: STYLES,
      wheelSensitivity: 0.22,
      maxZoom: 3,
      minZoom: 0.08,
      boxSelectionEnabled: true,
    });
    // keep canvas sized with its flex container
    if (typeof ResizeObserver !== 'undefined') {
      this.ro = new ResizeObserver(() => this.cy.resize());
      this.ro.observe(container);
    }
    // edge labels on hover
    this.cy.on('mouseover', 'edge', (e) => e.target.addClass('hover-label'));
    this.cy.on('mouseout', 'edge', (e) => e.target.removeClass('hover-label'));
  }

  destroy(): void {
    if (this.busyTimer !== null) window.clearInterval(this.busyTimer);
    this.busyTimer = null;
    this.ro?.disconnect();
    this.cy.destroy();
  }

  get currentLayout(): LayoutName {
    return this.layoutName;
  }

  entities(): Entity[] {
    return [...this.entityById.values()];
  }

  entity(id: string): Entity | undefined {
    return this.entityById.get(id);
  }

  /** Currently selected node id (graph tab status bar / blurb display). */
  selectedId(): string | null {
    const sel = this.cy.$(':selected');
    return sel.length > 0 ? sel[0].id() : null;
  }

  label(id: string): string {
    return this.entityById.get(id)?.label ?? id;
  }

  etypes(): string[] {
    const present = new Set<string>();
    this.entityById.forEach((e) => { present.add(String(e.etype)); });
    const known = (ETYPES as readonly string[]).filter((t) => present.has(t));
    const extra = [...present].filter((t) => !known.includes(t)).sort();
    return [...known, ...extra];
  }

  /**
   * Replace graph data. Preserves positions of surviving nodes (fresh SSE
   * data doesn't nuke the analyst's arrangement) unless `relayout`.
   */

  setGraph(g: CaseGraph, opts?: { relayout?: boolean }): void {
    const prevPos = new Map<string, cytoscape.Position>();
    const prevSelected = new Set<string>();
    this.cy.nodes().forEach((n) => { prevPos.set(n.id(), { ...n.position() }); });
    this.cy.$(':selected').forEach((n) => { prevSelected.add(n.id()); });

    this.entityById = new Map(g.nodes.map((n) => [n.id, n]));

    // node size from pagerank (fallback degree) — 18..40px
    const pr = g.analysis?.pagerank ?? {};
    const deg = g.analysis?.degree ?? {};
    let prMax = 0;
    for (const v of Object.values(pr)) prMax = Math.max(prMax, v);
    const sizeOf = (id: string): number => {
      const v = pr[id] ?? 0;
      if (prMax > 0 && v > 0) return 18 + 22 * (v / prMax);
      const d = deg[id] ?? 0;
      return Math.min(38, 18 + d * 2);
    };

    const els: cytoscape.ElementDefinition[] = g.nodes.map((n) => ({
      group: 'nodes',
      data: {
        id: n.id,
        label: n.label,
        etype: String(n.etype),
        color: etypeColor(String(n.etype)),
        size: sizeOf(n.id),
        img: imageFor(String(n.etype), n.label, (n.data ?? {}) as Record<string, unknown>) ?? '',
      },
      classes: [n.pinned ? 'pinned' : '', n.data?.story_blurb ? 'has-story' : '',
        n.data?.noisy === true ? 'noisy' : '']
        .filter(Boolean).join(' '),
    }));
    const seenEdge = new Set<string>();
    for (const e of g.edges) {
      if (!this.entityById.has(e.src) || !this.entityById.has(e.dst)) continue;
      const key = `${e.src}|${e.dst}|${e.rel}`;
      if (seenEdge.has(key)) continue;
      seenEdge.add(key);
      els.push({
        group: 'edges',
        data: { id: e.id, source: e.src, target: e.dst, rel: e.rel },
      });
    }

    this.cy.batch(() => {
      this.cy.elements().remove();
      this.cy.add(els);
      // imagery: apply only to nodes that have one (empty string would be an
      // invalid style value and can blank the whole graph)
      for (const el of els) {
        if (el.group === 'nodes' && el.data.img) {
          try {
            this.cy.getElementById(el.data.id as string).style({
              'background-image': el.data.img as string,
              'background-fit': 'cover',
              'background-clip': 'node',
            });
          } catch { /* image load failure → colored node */ }
        }
      }
      if (!opts?.relayout) {
        this.cy.nodes().forEach((n) => {
          const p = prevPos.get(n.id());
          if (p) { n.position(p); return; }
          // park new nodes near a connected survivor (or the origin)
          let base: { x: number; y: number } = { x: 0, y: 0 };
          const firstEdge = n.connectedEdges().first();
          if (firstEdge.inside()) {
            const other = firstEdge.connectedNodes().not(n).first();
            if (other.inside() && other.isNode()) {
              base = (other as unknown as cytoscape.NodeSingular).position();
            }
          }
          const seed = (n.id().length * 37) % 60;
          n.position({ x: base.x + seed - 30, y: base.y + ((seed * 7) % 60) - 30 });
        });
      }
    });

    // A sweep lands dozens of nodes at once — parked beside their parent they
    // would just pile up there, so a burst gets a fresh layout. A few hand
    // additions keep the analyst's arrangement.
    const added = g.nodes.reduce((n, node) => n + (prevPos.has(node.id) ? 0 : 1), 0);
    const burst = added > Math.max(5, Math.floor(prevPos.size * 0.2));
    if (opts?.relayout || prevPos.size === 0 || burst) this.runLayout();
    else this.applyFilters();

    // restore selection where node survived
    this.cy.batch(() => {
      for (const id of prevSelected) {
        const n = this.cy.getElementById(id);
        if (n.inside() && n.isNode()) { n.select(); }
      }
    });

    // elements were rebuilt — re-arm the pulsing ring on busy targets
    if (this.busyIds.size > 0) this.setBusy(this.busyIds);

    // cluster-collapse survives re-renders: rebuild aggregates + re-hide hits
    if (this.collapsed.size > 0) this.applyCollapse();
  }

  /**
   * Nodes with an agent task in flight get a pulsing ring. Cytoscape draws to
   * canvas (no CSS animation), so the pulse is a class swap on an 800ms
   * timer: .busy ↔ .busy.busy-pulse (thin ↔ thick purple border).
   */
  setBusy(ids: Iterable<string>): void {
    this.busyIds = new Set(ids);
    this.busyIds.delete('');
    this.cy.nodes().removeClass('busy');
    this.cy.nodes().removeClass('busy-pulse');
    for (const id of this.busyIds) {
      const n = this.cy.getElementById(id);
      if (n.inside() && n.isNode()) n.addClass('busy');
    }
    if (this.busyIds.size > 0 && this.busyTimer === null) {
      this.busyTimer = window.setInterval(() => {
        this.cy.nodes('.busy').toggleClass('busy-pulse');
      }, 800);
    } else if (this.busyIds.size === 0 && this.busyTimer !== null) {
      window.clearInterval(this.busyTimer);
      this.busyTimer = null;
    }
  }

  runLayout(name?: LayoutName): void {
    if (name) this.layoutName = name;
    if (this.cy.nodes().length === 0) return;
    this.applyFilters();
    const l = this.cy.layout(layoutOpts(this.layoutName, this.cy.nodes().length));
    l.one('layoutstop', () => {
      this.cy.fit(undefined, 48);
    });
    l.run();
  }

  fit(): void {
    window.setTimeout(() => {
      if (this.cy.nodes().length > 0) this.cy.fit(undefined, 48);
    }, 30);
  }

  setFilters(search: string, hiddenEtypes: Set<string>): void {
    this.filters = { search, hiddenEtypes };
    this.applyFilters();
  }

  // ---------------------------------------------------------- saved views
  setSavedView(v: SavedView): void {
    this.savedView = v;
    this.applyFilters();
  }

  get currentView(): SavedView {
    return this.savedView;
  }

  /** "N of M shown" — visible nodes / total nodes. */
  viewCounts(): { shown: number; total: number } {
    const nodes = this.cy.nodes();
    return {
      shown: nodes.filter((n) => !n.hasClass('filtered') && !n.hasClass('agg-hidden')).length,
      total: nodes.length,
    };
  }

  /** Saved-view predicate over entity fields (data.url / noisy / method / etype). */
  private matchesView(id: string): boolean {
    if (this.savedView === 'all') return true;
    if (id.startsWith('agg:')) return true; // aggregate stand-ins always visible
    const e = this.entityById.get(id);
    if (!e) return false;
    const d = (e.data ?? {}) as Record<string, unknown>;
    const hasUrl = typeof d.url === 'string' && d.url.length > 0;
    const noisy = d.noisy === true;
    switch (this.savedView) {
      case 'chain': return this.inSubjectChain(id, e, d);
      case 'verified': return hasUrl && !noisy && e.confidence >= 0.8;
      case 'sweep': return d.method === 'person_sweep';
      case 'people': return String(e.etype) === 'person';
      case 'noisy': return noisy;
      default: return true;
    }
  }

  /**
   * A handle the case can call the subject's, for the chain view: identity
   * scores it 40 or better (possible or likely), a profile behind it publishes
   * the subject's name, or somebody vouched for it — the analyst at intake, or
   * a profile or site of the subject's.
   */
  private isSubjectHandle(d: Record<string, unknown>): boolean {
    const score = typeof d.identity_score === 'number' ? d.identity_score : 0;
    return score >= 40 || d.name_match === true || d.origin === 'provided' || d.origin === 'linked';
  }

  /**
   * The subject's chain, and nothing else: the person, their identifiers,
   * organisations, sites, photos and articles; a handle only once the case can
   * call it theirs; a profile only behind such a handle. What a name search or
   * a guess turned up and nobody vouched for — other people, mostly — is one
   * dropdown away ("all").
   */
  private inSubjectChain(id: string, e: Entity, d: Record<string, unknown>): boolean {
    const etype = String(e.etype);
    if (etype !== 'username' && etype !== 'social_profile') return true;
    if (etype === 'username') return this.isSubjectHandle(d);
    let keep = false;
    this.cy.getElementById(id).connectedEdges().connectedNodes().forEach((m) => {
      const me = this.entityById.get(m.id());
      if (!me) return;
      const mt = String(me.etype);
      if (mt === 'username') {
        if (this.isSubjectHandle((me.data ?? {}) as Record<string, unknown>)) keep = true;
      } else if (mt !== 'social_profile') {
        keep = true;
      }
    });
    return keep;
  }

  applyFilters(): void {
    const s = this.filters.search.trim().toLowerCase();
    const hidden = this.filters.hiddenEtypes;
    this.cy.batch(() => {
      this.cy.nodes().forEach((n) => {
        const label = String(n.data('label') ?? '').toLowerCase();
        const etype = String(n.data('etype') ?? '');
        const off = hidden.has(etype) || (s.length > 0 && !label.includes(s)) ||
          !this.matchesView(n.id());
        n.removeClass('filtered');
        if (off) n.addClass('filtered');
      });
      this.cy.edges().forEach((e) => {
        e.removeClass('filtered');
        if (e.source().hasClass('filtered') || e.target().hasClass('filtered') ||
          e.source().hasClass('agg-hidden') || e.target().hasClass('agg-hidden')) {
          e.addClass('filtered');
        }
      });
    });
    if (this.onFiltersApplied) this.onFiltersApplied();
  }

  // ------------------------------------------------------ cluster collapse
  /** person_sweep candidates with >8 hit (url-bearing) neighbors — foldable. */
  collapseCandidates(): string[] {
    const out: string[] = [];
    this.entityById.forEach((e, id) => {
      if (e.data?.method === 'person_sweep' && this.hitNeighbors(id).length > 8) out.push(id);
    });
    return out;
  }

  get collapseActive(): boolean {
    return this.collapsed.size > 0;
  }

  get collapsedCandidateIds(): string[] {
    return [...this.collapsed];
  }

  /** Fold a candidate's hit nodes behind one aggregate box. false = not foldable. */
  collapseCandidate(id: string): boolean {
    const e = this.entityById.get(id);
    if (!e || e.data?.method !== 'person_sweep') return false;
    if (this.hitNeighbors(id).length <= 8) return false;
    this.collapsed.add(id);
    this.applyCollapse();
    return true;
  }

  expandCandidate(id: string): void {
    if (!this.collapsed.delete(id)) return;
    this.applyCollapse();
  }

  expandAllCandidates(): void {
    if (this.collapsed.size === 0) return;
    this.collapsed.clear();
    this.applyCollapse();
  }

  /** hit neighbors = connected nodes whose entity carries a url */
  private hitNeighbors(id: string): string[] {
    const out: string[] = [];
    const n = this.cy.getElementById(id);
    if (!n.inside()) return out;
    n.connectedEdges().connectedNodes().forEach((m) => {
      if (m.id() === id) return;
      const e = this.entityById.get(m.id());
      const url = e?.data?.url;
      if (typeof url === 'string' && url.length > 0) out.push(m.id());
    });
    return out;
  }

  /**
   * Reconcile the DOM with `collapsed`: build one amber aggregate node per
   * folded candidate ("▾ label — N hits"), hide its hit nodes (.agg-hidden).
   * Positions survive: the aggregate parks on the candidate's spot.
   */
  private applyCollapse(): void {
    // reset pass — expansion = removing the aggregate + unhiding its hits
    this.cy.nodes('.agg-hidden').removeClass('agg-hidden');
    // drop aggregates that are no longer collapsed
    this.cy.nodes('.agg-node').forEach((a) => {
      const cid = String(a.id()).slice('agg:'.length);
      if (!this.collapsed.has(cid)) a.remove();
    });
    for (const cid of [...this.collapsed]) {
      const aggId = `agg:${cid}`;
      if (this.cy.getElementById(aggId).inside()) continue; // already standing
      const c = this.cy.getElementById(cid);
      if (!c.inside() || !c.isNode()) { this.collapsed.delete(cid); continue; }
      const ent = this.entityById.get(cid);
      const hits = this.hitNeighbors(cid);
      if (!ent || hits.length <= 8) { this.collapsed.delete(cid); continue; }
      const pos = (c as unknown as cytoscape.NodeSingular).position();
      this.cy.add({
        group: 'nodes',
        data: {
          id: aggId,
          label: `▾ ${ent.label} — ${hits.length} hits`,
          etype: 'aggregate',
          color: '#fbbf24',
          size: 30,
        },
        classes: 'agg-node',
      });
      const agg = this.cy.getElementById(aggId);
      if (agg.inside() && agg.isNode()) (agg as unknown as cytoscape.NodeSingular).position(pos);
      for (const hid of hits) {
        const hn = this.cy.getElementById(hid);
        if (hn.inside()) hn.addClass('agg-hidden');
      }
    }
    this.applyFilters();
  }

  /** Path mode. ids=null clears. Others get `dim`. */
  highlightPath(ids: string[] | null): void {
    const all = this.cy.elements();
    all.removeClass(['onpath', 'dim', 'anchor']);
    if (!ids || ids.length === 0) return;
    const set = new Set(ids);
    const nodes = this.cy.nodes().filter((n) => set.has(n.id()));
    const edges = this.cy.edges().filter((e) =>
      set.has(e.source().id()) && set.has(e.target().id()));
    const onpath = nodes.union(edges);
    all.not(onpath).addClass('dim');
    onpath.addClass('onpath');
    if (nodes.length > 0) {
      this.cy.animate({ fit: { eles: nodes, padding: 70 } }, { duration: 250 });
    }
  }

  setAnchor(id: string | null): void {
    this.cy.nodes().removeClass('anchor');
    if (id) this.cy.getElementById(id).addClass('anchor');
  }

  /** Select + pan to a node (does not fire app navigation). */
  focus(id: string): void {
    const n = this.cy.getElementById(id);
    if (!n.inside()) return;
    n.select();
    this.cy.animate({ center: { eles: n } }, { duration: 220 });
  }

  clearSelection(): void {
    this.cy.$(':selected').unselect();
  }
}
