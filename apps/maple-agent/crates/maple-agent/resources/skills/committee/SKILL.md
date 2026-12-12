---
name: committee
description: Compare independent reviews from multiple external agents ({agents}) when the user requests several opinions.
metadata:
  maple: external-agents
  argument-hint: "<question or design to review>"
---

# Convene a committee

1. Call `list_agent_providers`. For ordinary reviews, use an available
   provider with the no-edit instruction below. Maple accepts some providers'
   approval requests automatically. Neither approval settings nor a prompt
   guarantee read-only access. If the task requires enforced isolation,
   verify it independently before delegating.
2. Honor requested reviewers and settings. By default, choose two or three
   different providers. If only one qualifies, start two independent reviews
   with it, varying models or effort when supported. Check `list_agent_models`
   before specifying a `model` or `effort`. If none qualify, give your own
   analysis. Disclose any gaps.
3. Write one briefing with the question, relevant files, constraints and
   expected answer. End with "This is analysis only. Do NOT edit, create,
   or delete any files."
4. Call `agent_start` for each reviewer with its `provider`, the same
   `prompt` and `background: true`. Keep reviews independent and do your
   own analysis. Answer questions with `agent_send` using the corresponding
   `provider` and `agent_id`. Ask the user only for decisions they must make.
5. Wait for every review to finish or fail. Use Maple's completion messages.
   Do not poll. Use `agent_status` only to recheck state if needed. Inspect
   any changes and verify claims against the code. Attribute each view,
   explain disagreements and flag missing or unverified opinions when
   giving your recommendation.
