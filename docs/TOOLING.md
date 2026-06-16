# Tooling & Workflow

How this project is built. Two tools, one shared source of truth (`CLAUDE.md`).

## Why two tools

This account does not have Anthropic model access enabled on AWS Bedrock. So the work is split along that constraint:

- **Building → opencode**, driving non-Anthropic models on Bedrock (cheap, fast, code-tuned).
- **Reviewing → Claude Code CLI**, driving Opus via the Claude subscription (no AWS bill, no Bedrock access needed).

This split is a feature, not a workaround: review is the most reasoning-heavy step, and routing it through the subscription keeps it off the per-token Bedrock meter entirely. The `code-reviewer` agent already lives in Claude Code's native format, so it needs no porting.

## Source of truth

One `CLAUDE.md` at the repo root serves both tools.

- **Claude Code CLI** reads `CLAUDE.md` and `.claude/agents/` natively.
- **opencode** loads it via the `instructions` field in `opencode.json` (below). Do **not** create an `AGENTS.md` — it would override `CLAUDE.md` in opencode and split the source of truth.

## Build side — opencode

`opencode.json` (repo root). Model IDs are placeholders — verify exact strings, regions, and model-access grants in the Bedrock console before relying on them.

```json
{
  "$schema": "https://opencode.ai/config.json",
  "instructions": [
    "CLAUDE.md",
    "docs/CURRENT_PHASE.md",
    "docs/phase1-observer-blueprint.md"
  ],
  "default_agent": "plan",
  "agent": {
    "plan": {
      "model": "amazon-bedrock/zai.glm-5",
      "temperature": 0.1
    },
    "build": {
      "model": "amazon-bedrock/qwen.qwen3-coder-480b-a35b-instruct",
      "temperature": 0.1
    },
    "debug": {
      "mode": "subagent",
      "model": "amazon-bedrock/zai.glm-5",
      "temperature": 0.2,
      "description": "Invoke only when a unit is stuck — a failing test that isn't obviously fixable. Diagnoses root cause; proposes a fix path.",
      "tools": { "write": false, "edit": false, "bash": true }
    }
  }
}
```

Agent roles and the reasoning behind each model:

- **`plan` → GLM 5 (reasoning).** Gate A: restates the unit, surfaces ambiguities, designs the test lists for Units 6–7. Read-only by design, so it cannot run ahead. This is the underdetermined work where thinking earns its tokens. `default_agent` is `plan`, so every session starts read-only.
- **`build` → Qwen3 Coder 480B (code specialist).** Gates B and C: write the failing tests, then the minimum implementation. The path is already pinned by the spec and the red tests, so this wants a fast, cheap, code-tuned model — not an expensive deliberator.
- **`debug` → GLM 5 (on-demand subagent).** Invoked only when a green won't come. Kept on-demand because subagents multiply token spend; it shouldn't fire every unit. MiniMax M2.5 is a viable swap here (token-efficient reasoning).

There is intentionally **no review agent in opencode** — review happens in Claude Code.

## Review side — Claude Code CLI

- File: `.claude/agents/code-reviewer.md` (Claude Code's native format, unchanged).
- Model: pinned to `opus` in the file's frontmatter.
- Invoke from inside the repo: *"Use the code-reviewer subagent to review the `<crate>` crate's changes."*
- Runs on the Claude subscription — does not touch the AWS bill.

## The per-unit loop

1. **opencode `plan` (Gate A):** paste the unit's restate prompt. GLM 5 restates and flags ambiguities. Confirm.
2. **opencode `build` (Gate B → C):** switch agents. Run red (failing tests), confirm they fail correctly, then green (minimum implementation).
3. **Claude Code CLI (review):** open the repo, invoke the `code-reviewer` subagent on the changes. Opus returns a verdict.
4. **opencode `build`** again if changes are needed; otherwise commit and advance.
5. **If stuck at step 2:** call opencode's `debug` subagent before thrashing.

The curated prompts for each unit live in `docs/phase1-build-runbook.md`.

## Caveats to re-check periodically

- **Model IDs and regions** differ across the Bedrock console; confirm each and request per-model access (the same gate currently blocking Anthropic applies per model).
- **Endpoint:** several open-weight models serve via the `bedrock-mantle` endpoint (`https://bedrock-mantle.<region>.api.aws/v1`, OpenAI-compatible) rather than `bedrock-runtime`. opencode's built-in Bedrock provider targets `bedrock-runtime`; for a Mantle-only model, configure an OpenAI-compatible provider pointing at the Mantle URL. Smoke-test each model with a one-line prompt before adopting it.
- **opencode schema drift:** field names can change release to release. If a key above is rejected, check opencode.ai/docs/config — the shape (per-agent model, instructions array, default_agent) is stable even if a name moves.
- **Model bake-off:** on hard Rust, measure cost-per-passing-unit, not cost-per-token. A stronger model that passes first-try can be cheaper end-to-end than a cheap one that needs three retries. Re-evaluate the `build` model against GLM 5 / MiniMax M2.5 on a couple of real units.