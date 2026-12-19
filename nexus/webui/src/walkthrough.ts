/**
 * First-run walkthrough overlay (5 steps, prev/next) + Help-button replay.
 * Gated by localStorage `nexus_walkthrough_done`; "Don't show again" sets it.
 * Privacy/authorized-use step points at the Guide tab (CONTRACT §7 notice).
 */
import { h, openModal } from './dom';
import { ETYPE_COLORS } from './graph';

const LS_KEY = 'nexus_walkthrough_done';

export function walkthroughDone(): boolean {
  try { return localStorage.getItem(LS_KEY) === '1'; } catch { return true; }
}

export function markWalkthroughDone(): void {
  try { localStorage.setItem(LS_KEY, '1'); } catch { /* storage unavailable */ }
}

interface Step {
  title: string;
  build(): HTMLElement[];
}

const etypeLegend = (): HTMLElement =>
  h('div', { class: 'wk-legend' },
    Object.entries(ETYPE_COLORS).map(([name, color]) =>
      h('span', { class: 'wk-legend-item', title: `${name} entity` },
        h('span', { class: 'dot dot-inline', style: `background:${color}` }), name)))

const STEPS: Step[] = [
  {
    title: '① entities & etypes',
    build: () => [
      h('p', { class: 'wk-p' },
        'Everything NEXUS knows lives on the graph as an ', h('b', {}, 'entity'),
        ' — a person, a username, an email, a domain… The ', h('b', {}, 'etype'),
        ' decides its color on the graph and which tools apply to it.'),
      etypeLegend(),
      h('p', { class: 'wk-p muted' },
        'Click any node to open the inspector: fields, relations, evidence, actions.'),
    ],
  },
  {
    title: '② relations',
    build: () => [
      h('p', { class: 'wk-p' },
        'Entities connect through typed ', h('b', {}, 'relations'), ' — the arrow labels on edges:'),
      h('div', { class: 'wk-rels mono' },
        h('div', {}, h('span', { class: 'chip chip-rel' }, 'uses'),
          ' person → username  (“abrown uses handle abrown”)'),
        h('div', {}, h('span', { class: 'chip chip-rel' }, 'mentions'),
          ' article → person  (“the story mentions Alex Brown”)'),
        h('div', {}, h('span', { class: 'chip chip-rel' }, 'derived_from'),
          ' username → person  (“the handle was derived from the name”)'),
      ),
      h('p', { class: 'wk-p muted' },
        'Shift-click two nodes to trace the shortest path between them.'),
    ],
  },
  {
    title: '③ actions',
    build: () => [
      h('p', { class: 'wk-p' }, 'Select an entity → the inspector offers connector actions:'),
      h('div', { class: 'wk-actions mono' },
        h('div', {}, h('span', { class: 'chip chip-action' }, '◆ person sweep'),
          ' derive handle candidates from a name, sweep each across platforms'),
        h('div', {}, h('span', { class: 'chip chip-action' }, '▶ hub scan'),
          ' multi-site username / email / phone scan'),
        h('div', {}, h('span', { class: 'chip chip-action' }, '▶ research'),
          ' openplanter recursive agent dig'),
        h('div', {}, h('span', { class: 'chip chip-action' }, '▶ ground'),
          ' ask the archon canon, answers attach as case evidence'),
      ),
      h('p', { class: 'wk-p muted' }, 'Tasks stream live in the bottom console; results land as graph entities + timeline events.'),
    ],
  },
  {
    title: '④ stoplights & console',
    build: () => [
      h('p', { class: 'wk-p' }, 'Tab dots are stoplights:'),
      h('div', { class: 'wk-lights mono' },
        h('div', {}, h('span', { class: 'tab-dot lt-green' }), ' green — data present / healthy'),
        h('div', {}, h('span', { class: 'tab-dot lt-yellow' }), ' yellow — empty or work in flight'),
        h('div', {}, h('span', { class: 'tab-dot lt-red' }), ' red — last fetch failed'),
        h('div', {}, h('span', { class: 'tab-dot lt-gray' }), ' gray — not applicable'),
      ),
      h('p', { class: 'wk-p muted' },
        'The bottom console shows every task with logs, ingested counts and errors.'),
    ],
  },
  {
    title: '⑤ privacy & authorized use',
    build: () => [
      h('p', { class: 'wk-p' },
        'NEXUS is for ', h('b', {}, 'authorized investigations only'),
        ' — your own accounts, consented subjects, or lawful mandates.'),
      h('p', { class: 'wk-p' },
        'Read the ', h('b', {}, 'guide'), ' tab for the full privacy notice, data handling',
        ' and acceptable-use rules before you sweep anyone.'),
      h('p', { class: 'wk-p muted' },
        'Case data stays on your nexus instance; exports are your responsibility.'),
    ],
  },
];

/** Open the walkthrough modal (Help button / first run). */
export function openWalkthrough(): void {
  let i = 0;
  const body = h('div', { class: 'wk-body' });
  const dots = h('div', { class: 'wk-dots' });
  const prevBtn = h('button', { class: 'btn btn-sm', type: 'button' }, '← prev') as HTMLButtonElement;
  const nextBtn = h('button', { class: 'btn btn-sm btn-primary', type: 'button' }, 'next →') as HTMLButtonElement;
  const dontAsk = h('button', {
    class: 'btn btn-ghost btn-sm', type: 'button',
    title: 'never show this walkthrough again',
  }, 'don’t show again');

  const render = (): void => {
    const step = STEPS[i];
    body.replaceChildren(
      h('div', { class: 'panel-label' }, step.title),
      ...step.build(),
    );
    dots.replaceChildren(...STEPS.map((_, k) =>
      h('span', { class: `wk-dot${k === i ? ' on' : ''}` })));
    prevBtn.disabled = i === 0;
    nextBtn.textContent = i === STEPS.length - 1 ? '✓ start investigating' : 'next →';
  };

  prevBtn.addEventListener('click', () => { if (i > 0) { i -= 1; render(); } });
  nextBtn.addEventListener('click', () => {
    if (i < STEPS.length - 1) { i += 1; render(); return; }
    markWalkthroughDone();
    m.close();
  });
  dontAsk.addEventListener('click', () => { markWalkthroughDone(); m.close(); });

  const m = openModal('welcome to nexus', (b, close) => {
    b.append(body, dots,
      h('div', { class: 'row gap8 wk-nav' },
        dontAsk,
        h('span', { class: 'flex-spacer' }),
        prevBtn,
        h('button', {
          class: 'btn btn-sm', type: 'button', onclick: close,
        }, 'skip'),
        nextBtn,
      ));
    render();
  });
}

/** First-run gate: show the walkthrough when the flag is unset. */
export function maybeShowWalkthrough(): void {
  if (walkthroughDone()) return;
  openWalkthrough();
}
