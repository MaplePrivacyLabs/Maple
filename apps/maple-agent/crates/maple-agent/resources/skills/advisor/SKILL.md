---
name: advisor
description: Ask one external agent ({agents}) for analysis without edits. Its configured permissions still apply.
metadata:
  maple: external-agents
  argument-hint: "<what to review or ask about>"
---

# Ask an advisor

1. Call `list_agent_providers` and check availability and approvals. Maple
   automatically accepts some providers' approval requests. A no-edit prompt
   cannot prevent writes. If required isolation cannot be verified, keep the
   review local and explain which outside review you could not obtain.
2. Use `list_agent_models` before specifying a `model` or `effort`. Use
   provider defaults when neither is requested. If the requested reviewer
   is unavailable, disclose that and give your own analysis.
3. Brief the advisor on the question, relevant files, constraints and desired
   answer. End with "This is analysis only. Do NOT edit, create, or delete
   any files."
4. Call `agent_start` with `provider` and the briefing as `prompt`. Use
   `background: true` if you have other work. Maple reports completion.
   Do not poll. Send answers or follow-ups with `agent_send` using the same
   `provider` and `agent_id`.
5. Verify claims against the code, check for unexpected changes and tell
   the user what you checked.
