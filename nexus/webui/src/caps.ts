/**
 * What this instance can do — read from /api/health by the rail.
 *
 * The server stays the source of truth for every decision: it refuses an
 * LLM-led investigation when no model key is configured. These flags only
 * decide what the workbench offers and how it explains itself.
 */
import type { Health } from './types';

export const caps = {
  /** A model key is configured: investigations can be LLM-led. */
  llm: false,
};

const listeners = new Set<() => void>();

export function setHealth(health: Health | null): void {
  const llm = health?.connectors?.llm === 'up';
  const changed = llm !== caps.llm;
  caps.llm = llm;
  if (changed) for (const cb of listeners) cb();
}

/** `cb` runs whenever a capability flips. → call to stop listening. */
export function onCapsChange(cb: () => void): () => void {
  listeners.add(cb);
  return () => { listeners.delete(cb); };
}

/** A task kind as a person reads it (kinds without a label pass through). */
export function kindLabel(kind: string): string {
  return KIND_LABELS[kind] ?? kind;
}

const KIND_LABELS: Record<string, string> = {
  agent_investigate: 'LLM-led investigation',
};
