---
name: advisor
description: Ask one external agent ({agents}) for analysis without edits. Its configured permissions still apply.
metadata:
  maple: external-agents
  argument-hint: "<what to review or ask about>"
---

# Ask an advisor

1. Call `list_agent_providers`. For ordinary reviews, use an available
   provider with the no-edit instruction below. Maple accepts some providers'
   approval requests automatically. Neither approval settings nor a prompt
   guarantee read-only access. If the task requires enforced isolation,
   verify it independently before delegating.
2. Honor the requested reviewer. If unavailable or unable to meet a required
   constraint, explain the gap and give your own analysis. Use provider
   defaults unless a `model` or `effort` is requested, then check
   `list_agent_models` before specifying it.
3. Brief the advisor on the question, relevant files, constraints and desired
   answer. End with "This is analysis only. Do NOT edit, create, or delete
   any files."
4. Call `agent_start` with `provider` and the briefing as `prompt`. Use
   `background: true` if you have other work. Use the returned result or
   Maple's completion message. Do not poll. If Maple relays a question,
   answer with `agent_send` using the same `provider` and `agent_id`.
   Involve the user only for decisions that require their input.
5. Verify claims against the code, check for unexpected changes and tell
   the user what you checked.
