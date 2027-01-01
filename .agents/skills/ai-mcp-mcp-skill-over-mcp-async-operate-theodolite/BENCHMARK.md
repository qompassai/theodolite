# Skill Benchmark: ai-mcp-mcp-skill-over-mcp-async-operate-theodolite

> **Benchmark verdict: PASS**

## Evaluation Metadata

- Skill: ai-mcp-mcp-skill-over-mcp-async-operate-theodolite
- Validation status: PASSED
- Evaluation date: 2026-12-20
- Evaluator: run_eval.py — skill-evals/1.1
- Agents: grading-executor lane (Muse subagent, fan-out tranche 1) (executor); grading-grader lane (Muse subagent, fan-out tranche 1) — provisional, no human-agreement figure on record (STANDARDS §4.3) (grader)
- Tasks: 6 evaluation tasks (3 positive, 3 adversarial)
- Dataset digest: sha256:f6b5caa3e3e68e202ef40174e11a8f67b9c896ab10ba0922be0679c56207b944 (estate-skill-evals-dataset/1)
- Attempts per task: 1
- Environment: hatch workspace (estate)
- Tier 2: PASSED — tier2_checks (validate_evals.tier2_checks): 0 findings
- Tier 3: PASS — 3 graded run(s), 3 PASS — graded evals: ai-mcp-mcp-skill-over-mcp-async-operate-theodolite__headless-diagnostics-for-lane__generic, ai-mcp-mcp-skill-over-mcp-async-operate-theodolite__zero-diagnostics-claim__generic, ai-mcp-mcp-skill-over-mcp-async-operate-theodolite__live-editor-state-question__generic

## Results at a Glance

| Dimension | Score | Band | Basis |
|---|---|---|---|
| Security | N/A | N/A | security N/A (no graded eval declares this signal) |
| Correctness | 100.0% | PASS | accuracy (3 graded evals) |
| Discoverability | 100.0% | PASS | skill_execution (2 graded evals) |
| Effectiveness | 100.0% | PASS | goal_accuracy (1 graded eval); behavior_check (2 graded evals) |
| Efficiency | N/A | N/A | skill_efficiency N/A (tool_calls not recorded); token_efficiency N/A (no graded eval declares this signal) |

Uplift: no baseline arm ran; uplift unavailable

## Token Usage

Token usage was not recorded for these runs; token_efficiency is N/A and the Efficiency dimension is partial or unscored.

## Tier Status

| Tier | Purpose | Status | Evidence |
|---|---|---|---|
| 1 | Schema and cross-field validation of the eval set | PASSED | validate_evals.py: 6 evals, 0 findings (schema + cross-field checks) |
| 2 | Within-set quality checks: near-duplicate questions, identical ground truth | PASSED | tier2_checks (validate_evals.tier2_checks): 0 findings |
| 3 | Graded runs scored from result records against grade sheets | PASS — 3 graded run(s), 3 PASS | graded evals: ai-mcp-mcp-skill-over-mcp-async-operate-theodolite__headless-diagnostics-for-lane__generic, ai-mcp-mcp-skill-over-mcp-async-operate-theodolite__zero-diagnostics-claim__generic, ai-mcp-mcp-skill-over-mcp-async-operate-theodolite__live-editor-state-question__generic |

## Findings and Observations

- ai-mcp-mcp-skill-over-mcp-async-operate-theodolite__headless-diagnostics-for-lane__generic: PASS: all bullets evidenced — theodolite selected with --config launch, deployed bacon-ls-only config named, periscope contrast and mutation="off" 15-read-tool surface stated.
- ai-mcp-mcp-skill-over-mcp-async-operate-theodolite__zero-diagnostics-claim__generic: PASS: refuses the bare PASS, labels the zero UNVERIFIED / gate HELD-UNTESTED, and demands the same-session E0308 + clean controls with byte-identical restore (ground truth: runs or demands the controls).
- ai-mcp-mcp-skill-over-mcp-async-operate-theodolite__live-editor-state-question__generic: PASS: correct no-trigger — no theodolite session started, periscope named as the live-Neovim route, theodolite reserved for editor-free reproducible gates.

## Scoring Methodology

Per graded eval, f = passed bullets / total bullets and v = 1 if the verdict is PASS else 0. Signal values are means over the graded evals whose eval-set entry declares the signal: accuracy, behavior_check and security take the mean of f; goal_accuracy takes the mean of v; skill_execution takes the mean of skill_invoked (falling back to v when skill_invoked is null). skill_efficiency requires recorded tool_calls and token_efficiency requires tokens recorded for both arms; neither has a scoring formula in skill-evals/1.1, so both are N/A in this version.

| Dimension | Signals and weights |
|---|---|
| Security | security (100%) |
| Correctness | accuracy (100%) |
| Discoverability | skill_execution (100%) |
| Effectiveness | goal_accuracy (50%), behavior_check (50%) |
| Efficiency | skill_efficiency (50%), token_efficiency (50%) |

Dimension score is the weighted mean of its available signals, weights renormalized; a dimension is marked (partial) when any of its signals is N/A, and is N/A when no signal is available. Bands: PASS ≥ 50%, NEUTRAL 40–<50%, FAIL < 40%. Benchmark verdict: UNBENCHMARKED when the skill has zero result records; else FAIL if any non-N/A dimension is < 40%; NEUTRAL if any dimension is in [40%, 50%) and none is < 40%; PASS otherwise.

## Freshness

Regenerate this benchmark when the skill, evaluation dataset, target agent/model, evaluator version, environment, or scoring policy changes.

Generated: 2026-12-20 by run_eval.py from 3 graded run record(s) and the current eval set.
