---
name: committee
description: Compare independent reviews from multiple coding agents ({agents}) when the user requests several opinions.
metadata:
  maple: external-agents
  argument-hint: "<question or design to review>"
---

# Convene a committee

1. Call `list_agent_providers`. For ordinary reviews, proceed with the
   no-edit instruction below. Maple automatically accepts some providers'
   approval requests, while others follow this task's permission mode. The
   tools cannot verify a read-only sandbox. If enforced isolation is required
   and hasn't already been established, explain the limitation and review
   locally.
2. Honor requested reviewers and settings. By default, choose two or three
   different providers. If only one qualifies (including `maple`), start two
   independent reviews with it, varying models or effort when supported.
   Check `list_agent_models` before specifying a `model` or `effort`. If none
   qualify, give your own analysis. Disclose any gaps.
3. Write one briefing with the question, relevant files, constraints and
   expected answer. End with "This is analysis only. Do NOT edit, create,
   or delete any files."
4. Call `agent_start` for each reviewer with its `provider`, the same
   `prompt` and `background: true`. Keep reviews independent. Each task
   has four external agent slots, including finished agents. If full,
   disclose the shortfall and work with the reviews you could launch.
5. Do your own analysis. Answer questions with `agent_send` using the
   corresponding `provider`, `agent_id` and `background: true`. Ask the
   user only for decisions they must make.
6. If any reviews are pending, end this turn. Maple delivers each result.
   Do not poll. Once all launched reviews finish or fail, inspect changes
   and verify claims against the code. Attribute each view, explain
   disagreements and flag missing opinions when giving your recommendation.
