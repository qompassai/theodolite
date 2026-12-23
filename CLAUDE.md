# CLAUDE.md — theodolite

Read `AGENTS.md` first: it is the primary instruction file for this
repo. Do not assume another instruction file was auto-loaded. If
anything here conflicts with `AGENTS.md`, surface the conflict
instead of silently weakening the repo rules in `AGENTS.md`.

## Claude Code notes

- Skills discovery: `.claude/skills/` if present; the evidence pack
  lists no skills entries for this repo.
- Memory: repo memory, if present, lives under `.agents/memory/`.
- Preferred verification route: theodolite is itself the estate's
  LSP bridge — code in this repo is validated through its bounded
  read tools (`diagnostics`, `hover`, `definition`, `references`)
  where a session is available, and the surface must stay a closed
  list: do not add a generic LSP passthrough while working here.
- Read `docs/CHARTER.md` before changing routing or mutation
  posture; it is the consumer charter of record.
