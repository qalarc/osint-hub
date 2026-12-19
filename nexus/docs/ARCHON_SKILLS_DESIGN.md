# Archon × Agent Skills — Serving Design (2026-09-23)

> For agents working on nexus/archon. Context: `anthropics/skills` (177.6k★, MIT) — the
> Agent Skills spec: portable capability packages (SKILL.md + resources) that agents load
> on demand. Cloned: `investigation/public_repos/agent_tooling/agent-skills/`.
> We already consume skills daily (graphify, typesafe-ai skill, ~/.claude/skills) — this
> design makes **archon the qalarc-wide distributor of them**.

## The idea in one line

Archon already grounds answers in a curated canon (RAG pillar, sandboxes per case). Skills
are the same pattern for *capabilities* that the canon is for *facts*: curated, versioned,
retrieved on demand. Serve them from archon the same way it serves citations.

## Design

### 1. Skills as first-class archon content
- Each qalarc skill (org-specific or adapted third-party) lives in the archon canon as a
  content unit: `SKILL.md` + optional resources, tagged (`skill`, domain tags, agent-compat).
- Ingestion = existing canon pipeline (dedupe/versioning apply unchanged). A skill is just
  a well-shaped document with a contract.

### 2. Retrieval + delivery
- New API: `archon_skills(query?, agent?) -> [skill cards]` alongside `archon_ask`.
- Delivery modes: (a) **inline** — the SKILL.md body returned for the agent to absorb
  (fits qalcode/claude tool results); (b) **pointer** — path/URL for file-based skill dirs
  (the Claude Code convention) so agents can install into their own skill dirs.

### 3. Provenance & gating (the archon signature move)
- Every served skill carries provenance (upstream repo, license, our modifications) — same
  discipline as ATTRIBUTION.md in laya-integrations.
- **Jev gate on ingestion** (ties into the decision stack): skill safety/intent triage —
  `choice: safe|needs-review|reject` + `noul: requests network/exec/credentials` —
  calibrated filter before a skill enters the canon; log to a `skills-triage` Laya dataset.

### 4. First skills to seed the canon
| Skill | Source | Why |
|---|---|---|
| typesafe-ai (Jev usage) | typesafe-ai/skills | the decision-stack doctrine, machine-readable |
| osint-hub playbook | ours (write SKILL.md) | agents get correct osint_case usage without docs hunting |
| graphify | ours (existing skill) | proven internal, canon-native pilot |
| jev-seo | adapt from `seo_geo/jev-seo` (MCP docs) | SEO/GEO batteries for site agents |

### 5. Rollout
1. Phase 0: write 2 SKILL.md files by hand, ingest via existing canon tooling — prove the
   content-unit fit (no code changes).
2. Phase 1: `archon_skills` API + nexus MCP surface (`nexus_skills` tool).
3. Phase 2: Jev ingestion gate + license provenance fields.
4. Phase 3: sync adapter — pull upstream skill repos (anthropics/skills et al.) into the
   canon on a schedule, gated.

## Non-goals
- Not a skill *runtime* (agents execute skills their own way); archon is the librarian.
- No auto-execution or auto-install to agent environments without the gate + explicit ask.
