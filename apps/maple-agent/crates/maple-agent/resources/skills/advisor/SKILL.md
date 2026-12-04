---
name: advisor
description: Ask another coding agent ({agents}) for a second opinion, code review or analysis without edits.
metadata:
  maple: external-agents
  argument-hint: "<what to review or ask about>"
---

# Ask an advisor

1. Call `list_agent_providers`. For ordinary reviews, proceed with the
   no-edit instruction below. Maple automatically accepts some providers'
   approval requests, while others follow this task's permission mode. The
   tools cannot verify a read-only sandbox. If enforced isolation is required
   and hasn't already been established, explain the limitation and review
   locally.
2. Honor the requested reviewer. If unavailable or unable to meet a required
   constraint, explain the gap and give your own analysis. Use provider
   defaults unless a `model` or `effort` is requested, then check
   `list_agent_models` before specifying it.
3. Brief the advisor on the question, relevant files, constraints and desired
   answer. End with "This is analysis only. Do NOT edit, create, or delete
   any files."
4. Call `agent_start` with `provider` and the briefing as `prompt`.
   Use `background: true` if you have other work. Answer questions with
   `agent_send` using the same `provider`, `agent_id` and background setting.
   Involve the user only for decisions that require their input.
   If the review is still running when your work is done, end this turn.
   Use the returned result or Maple's completion message. Do not poll.
5. Verify claims against the code, check for unexpected changes and tell
   the user what you checked.
