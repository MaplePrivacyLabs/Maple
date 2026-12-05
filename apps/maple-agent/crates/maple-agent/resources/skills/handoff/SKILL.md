---
name: handoff
description: Hand a self-contained piece of work to another coding agent ({agents}) that runs in this project with its own context. Use when the user asks to delegate, hand off, or have another coding agent implement something.
metadata:
  maple: external-agents
  argument-hint: "<what to hand off>"
---

# Hand work to another agent

Maple can start another coding agent ({agents}) inside this project.
The agent runs with its own context and does not see this conversation.
An installed CLI agent uses its own account. A Maple subagent (`maple`) is
another Maple model in this task: it can read and search files, run
commands, edit and write files, use the web, and use the MCP servers enabled
for this task, but it has no Python, computer use or subagents of its own.

Some agents run under their own sandbox and approval settings, and Maple
accepts their approval requests; others, Maple subagents included, follow
this task's permission mode, so the user or Maple may refuse what they ask,
and the result lists what was not allowed. `list_agent_providers` says
which. An agent's questions come to you: answer them with `agent_send`, and
ask the user only when the answer is theirs to give.

## Steps

1. Call `list_agent_providers` first. If it is not available or no provider
   is usable, tell the user what is missing and stop: an agent switched off
   in Settings > Integrations or in this task's Integrations menu, or a CLI's
   install, PATH or sign-in command.
2. Write a self-contained briefing. The agent has zero context, so the
   briefing must carry everything:
   - **Task**: what to do, in one or two sentences.
   - **Context**: why, and what the project is.
   - **Relevant files**: paths the agent should read first.
   - **Current state**: what already works, what is broken.
   - **What was tried**: dead ends to skip.
   - **Decisions**: choices already made that it must not revisit.
   - **Acceptance criteria**: how to know it is done, including tests to run.
   - **Constraints**: what it must not touch or change.
3. Call `agent_start` with `provider`, the briefing as `prompt`, and
   `background: true` unless the user is waiting on the result right now.
4. Do not poll `agent_status`. Maple tells you when the agent finishes or
   asks a question, in this turn or the next. Continue with other work
   meanwhile.
5. When Maple reports the end, call `agent_status` once, read the changed
   files yourself, and verify the acceptance criteria before you rely on
   them. If more is needed, call `agent_send` with the same `agent_id` so
   the agent keeps its context.

Agents take time. Ten to thirty minutes is routine for a real task.
