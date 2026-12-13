---
name: handoff
description: Use when the user asks to delegate implementation or hand off a task to another coding agent ({agents}).
metadata:
  maple: external-agents
  argument-hint: "<what to hand off>"
---

# Hand work to another agent

1. Call `list_agent_providers`. Installed CLI agents run in this project under
   their own accounts. A Maple subagent (`maple`) runs as another Maple model
   in this task (including enabled MCP servers) without Python, computer use,
   or subagents of its own. Maple accepts requests from providers using their
   own approval settings. For providers following the task's permission mode
   (Maple subagents included), the user or Maple may refuse requests. Check
   which applies. If no suitable agent is available, explain the missing setup
   or permission and stop.
2. Use `list_agent_models` before specifying `model` or `effort`. Omit both
   to use the provider's defaults.
3. Write a self-contained briefing. The agent cannot see this conversation.
   Include the task and context, files to inspect, current state, prior
   attempts, decisions, allowed changes, exclusions and acceptance tests.
4. Call `agent_start` with `provider`, the briefing as `prompt` and
   `background: true` unless the user wants a blocking call. Background
   work can take minutes. Continue independent work, then end this turn
   if the result is pending. Maple delivers questions and results. Do not poll.
5. For answers or follow-ups use `agent_send` with the same `provider`
   and `agent_id`. Pass `background: true` again to stay in the background.
   Ask the user only about decisions that require their input.
6. Use the returned result or Maple's completion message. Inspect changes,
   check for refused actions and verify the acceptance criteria yourself.
