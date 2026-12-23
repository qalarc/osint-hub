/**
 * Subject intake — the front door of an investigation.
 *
 * One form for everything known about a person. On submit every identifier is
 * recorded and linked to the person (POST /api/cases/{id}/intake; with no case
 * open, POST /api/intake creates one named after the subject). With "run the
 * investigation" ticked NEXUS queues one: LLM-led where the instance has a
 * model key (a model reads what is known and chooses each next lookup), else
 * the ordered pathway — anchors → name search → handle sweep → profile
 * enrichment → identity scoring → pivots. "driven by" makes the choice
 * explicit. A lone handle goes the other way first: the name behind it is
 * pulled, then that person is investigated.
 */
import { api, type IntakeBody, type IntakeDriver, type IntakeResult } from './api';
import { caps, onCapsChange } from './caps';
import { h, openModal, toast } from './dom';

export interface IntakeOptions {
  /** Active case id; null → the form asks for a case name and creates it. */
  caseId: string | null;
  /** Pre-fill from something already on screen (a clicked handle, a name). */
  prefill?: Partial<IntakeBody>;
  onDone(r: IntakeResult): void;
}

type ListKey = 'aliases' | 'usernames' | 'emails' | 'phones' | 'domains' | 'images';

/** Comma / semicolon / newline separated → trimmed list. */
function list(s: string): string[] {
  return s.split(/[\n,;]+/).map((x) => x.trim()).filter(Boolean);
}

// two rows each: the whole form should fit a laptop viewport without scrolling
const FIELDS: Array<{ key: ListKey; label: string; hint: string; rows: number }> = [
  { key: 'aliases', label: 'also known as', hint: 'nicknames, other spellings, maiden name', rows: 2 },
  { key: 'usernames', label: 'usernames / handles', hint: 'the ones already known — more are derived and swept · a profile address (https://linkedin.com/in/…) is taken as its handle and profile', rows: 2 },
  { key: 'emails', label: 'email addresses', hint: 'registrations + breach footprint follow', rows: 2 },
  { key: 'phones', label: 'phone numbers', hint: 'E.164 preferred, e.g. +61 4xx xxx xxx', rows: 2 },
  { key: 'domains', label: 'domains / websites', hint: 'one per line', rows: 2 },
  { key: 'images', label: 'photo URLs', hint: 'https://… — reverse-image search finds where it appears (a profile’s own picture is picked up when the browser reader is on)', rows: 2 },
];

export function openIntakeModal(opts: IntakeOptions): void {
  const pre = opts.prefill ?? {};
  const join = (v: string | string[] | undefined): string => (Array.isArray(v) ? v.join('\n') : v ?? '');

  const nameIn = h('input', {
    class: 'input', type: 'text', value: pre.name ?? '', spellcheck: 'false',
    placeholder: 'Full name — the hub of the graph', 'aria-label': 'subject name',
  }) as HTMLInputElement;

  // no case open → this submission creates one (defaults to the subject's name)
  const caseIn = opts.caseId ? null : h('input', {
    class: 'input', type: 'text', spellcheck: 'false',
    placeholder: 'new case name (defaults to the subject)', 'aria-label': 'new case name',
  }) as HTMLInputElement;

  const inputs = new Map<ListKey, HTMLTextAreaElement>();
  for (const f of FIELDS) {
    const ta = h('textarea', {
      class: 'textarea textarea-sm mono intake-list', rows: String(f.rows), spellcheck: 'false',
      placeholder: f.hint, 'aria-label': f.label,
    }) as HTMLTextAreaElement;
    ta.value = join(pre[f.key]); // a textarea's value is its content, not an attribute
    inputs.set(f.key, ta);
  }
  const locIn = h('input', {
    class: 'input', type: 'text', value: pre.location ?? '', spellcheck: 'false',
    placeholder: 'city / country', 'aria-label': 'location',
  }) as HTMLInputElement;
  const notesTa = h('textarea', {
    class: 'textarea textarea-sm', rows: '2', spellcheck: 'false',
    placeholder: 'context, aliases in other scripts, what this is about…', 'aria-label': 'notes',
  }) as HTMLTextAreaElement;
  notesTa.value = pre.notes ?? '';

  const runIn = h('input', { type: 'checkbox', checked: true }) as HTMLInputElement;
  // who drives: the server picks for "automatic" — a model where a key is
  // configured, the ordered steps where none is
  const agentOpt = h('option', { value: 'agent' }, 'LLM-led') as HTMLOptionElement;
  const driverSel = h('select', {
    class: 'input input-sm', 'aria-label': 'who drives the investigation',
  },
    h('option', { value: 'auto' }, 'automatic'),
    agentOpt,
    h('option', { value: 'pipeline' }, 'ordered steps'),
  ) as HTMLSelectElement;
  driverSel.value = 'auto';
  const driverNote = h('span', { class: 'muted small intake-driver-note' });
  const driverRow = h('div', { class: 'intake-driver' },
    h('span', { class: 'muted small' }, 'driven by'),
    driverSel,
    driverNote,
  );
  /** The choice, the instance's model key and the checkbox — said in one line. */
  const explainDriver = (): void => {
    const llm = caps.llm;
    agentOpt.disabled = !llm;
    agentOpt.textContent = llm ? 'LLM-led' : 'LLM-led — needs a model key on this instance';
    if (driverSel.value === 'agent' && !llm) driverSel.value = 'auto';
    driverSel.disabled = !runIn.checked;
    driverRow.classList.toggle('is-off', !runIn.checked);
    const led = driverSel.value === 'agent' || (driverSel.value === 'auto' && llm);
    driverNote.textContent = !runIn.checked ? ''
      : driverSel.value === 'pipeline'
        ? 'a fixed order: anchors → name search → handle sweep → profile enrichment → identity scoring → pivots'
        : led
          ? 'the model reads what is known and chooses each next lookup — searches, pages, handle sweeps — until it is done or its budget runs out (14 turns, 10 searches at most). The subject\'s name, identifiers and what is found go to the model provider'
          : 'no model key on this instance, so the ordered steps run: derive handles from the name, sweep them, read each profile, score which accounts are really this person';
  };
  runIn.addEventListener('change', explainDriver);
  driverSel.addEventListener('change', explainDriver);
  explainDriver();
  const stopCaps = onCapsChange(() => { if (!driverRow.isConnected) stopCaps(); else explainDriver(); });
  const submitBtn = h('button', { class: 'btn btn-primary', type: 'submit' }, '◈ record subject') as HTMLButtonElement;
  const cancelBtn = h('button', { class: 'btn', type: 'button' }, 'cancel');

  const field = (label: string, control: HTMLElement, hint?: string): HTMLElement =>
    h('label', { class: 'intake-field' },
      h('span', { class: 'field-label' }, label), control,
      hint ? h('span', { class: 'muted small intake-hint' }, hint) : null,
    );

  const form = h('form', { class: 'intake-form', novalidate: true },
    h('div', { class: 'intake-cols' },
      h('div', { class: 'intake-col' },
        h('div', { class: 'intake-step' }, '1 · who'),
        caseIn ? field('case', caseIn) : null,
        field('name', nameIn, 'everything below links to this person'),
        field('also known as', inputs.get('aliases')!),
        field('location', locIn),
      ),
      h('div', { class: 'intake-col' },
        h('div', { class: 'intake-step' }, '2 · identifiers — one per line'),
        // no hint under these: the placeholder already says it
        ...FIELDS.filter((f) => f.key !== 'aliases').map((f) => field(f.label, inputs.get(f.key)!)),
      ),
    ),
    field('notes', notesTa),
    h('div', { class: 'intake-foot' },
      h('label', { class: 'intake-run' }, runIn,
        h('span', null, 'run the investigation now')),
      driverRow,
      h('div', { class: 'row row-end gap8' }, cancelBtn, submitBtn),
    ),
  );

  form.addEventListener('submit', (ev) => {
    ev.preventDefault();
    const body: IntakeBody = {};
    const name = nameIn.value.trim();
    if (name) body.name = name;
    for (const [key, el] of inputs) {
      const v = list(el.value);
      if (v.length) body[key] = v;
    }
    const loc = locIn.value.trim();
    if (loc) body.location = loc;
    const notes = notesTa.value.trim();
    if (notes) body.notes = notes;
    if (!body.name && !body.usernames && !body.emails && !body.phones) {
      toast('give at least a name — or a username, email or phone number', 'warn');
      return;
    }
    body.run = runIn.checked;
    if (runIn.checked) body.driver = driverSel.value as IntakeDriver;
    const caseName = caseIn?.value.trim() || name || body.usernames?.[0] || body.emails?.[0] || body.phones?.[0] || 'subject';
    submitBtn.disabled = true;
    submitBtn.textContent = '⠋ recording…';
    const p = opts.caseId ? api.intake(opts.caseId, body) : api.intakeNewCase(caseName, body);
    void p.then((r) => {
      m.close();
      opts.onDone(r);
    }).catch((e) => {
      toast(e instanceof Error ? e.message : String(e), 'error');
    }).finally(() => {
      submitBtn.disabled = false;
      submitBtn.textContent = '◈ record subject';
    });
  });

  const m = openModal('subject intake', (body, close) => {
    cancelBtn.addEventListener('click', () => close());
    body.append(form);
  }, { xl: true });
  void m;
  nameIn.focus();
}
