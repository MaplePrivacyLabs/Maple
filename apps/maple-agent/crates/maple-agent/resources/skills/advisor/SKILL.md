---
name: advisor
description: Ask another coding agent ({agents}) for read-only analysis or review of code, a plan, or a problem, briefed not to change anything. Use when the user wants a review, an audit, or advice from another model.
metadata:
  maple: external-agents
  argument-hint: "<what to review or ask about>"
---

# Ask an advisor

An advisor is asked to read and reason, not to change the project. Use it
for a code review, a design check, a bug hunt, or a second opinion on a
plan. The briefing is what asks for read-only work: the agent still runs
under its own approval settings or this task's permission mode, which may
let it edit files.

## Steps

1. Call `list_agent_providers`. If it is not available or no provider is
   usable, tell the user and do the review yourself.
2. Write a self-contained briefing: the question, the files to read, the
   constraints, and the shape of answer you want. End it with:
   "This is analysis only. Do NOT edit, create, or delete any files."
3. Call `agent_start` with `provider` and the briefing. Use blocking mode
   when the user is waiting on the answer; use `background: true` when you
   have other work to do first.
4. When the result arrives, read it critically. If it lists changed files,
   tell the user. Verify claims against the code before you pass them on,
   and say which points you checked.
5. For follow-up questions, call `agent_send` with the same `agent_id` so
   the advisor keeps its context.
