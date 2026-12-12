---
name: committee
description: Compare independent reviews from multiple external agents ({agents}) when the user requests several opinions.
metadata:
  maple: external-agents
  argument-hint: "<question or design to review>"
---

# Convene a committee

1. Call `list_agent_providers` and check availability and approvals. Maple
   automatically accepts some providers' approval requests. A no-edit prompt
   cannot prevent writes. If the user requires enforced isolation, use only
   reviewers with verified isolation. Disclose unavailable reviewers and
   give your own analysis if no suitable reviewers remain.
2. Call `list_agent_models` before specifying a `model` or `effort`. Respect
   requested choices. Otherwise vary models or efforts where supported.
3. Write one briefing with the question, relevant files, constraints and
   expected answer. End with "This is analysis only. Do NOT edit, create,
   or delete any files."
4. Start two or three independent reviewers when available. Use
   `agent_start` with each `provider`, the same `prompt` and `background: true`.
   Keep their answers separate and do your own analysis. Do not poll.
   Maple reports questions and completion. Answer via `agent_send` with
   the corresponding `provider` and `agent_id`.
5. Once each finishes, check its result with `agent_status`, inspect any
   changes and verify its claims against the code. Attribute each view,
   explain disagreements and give your recommendation. Identify any
   missing or unverified opinions.
