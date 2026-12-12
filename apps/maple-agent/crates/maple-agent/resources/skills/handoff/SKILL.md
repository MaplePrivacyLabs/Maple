---
name: handoff
description: Delegate a bounded implementation task to an external coding agent ({agents}) with its own context and permissions.
metadata:
  maple: external-agents
  argument-hint: "<what to hand off>"
---

# Hand work to an external agent

1. Call `list_agent_providers`. The agent runs in this project under its
   own account. Maple accepts requests from providers using their own
   approval settings. For providers following the task's permission mode,
   the user or Maple may refuse requests. Check which applies. If no suitable
   agent is available, explain the missing setup or permission and stop.
2. Use `list_agent_models` before specifying `model` or `effort`. Omit both
   to use the provider's defaults.
3. Write a self-contained briefing. The agent cannot see this conversation.
   Include the task and context, files to inspect, current state, prior
   attempts, decisions, allowed changes, exclusions and acceptance tests.
4. Call `agent_start` with `provider` and the briefing as `prompt`. Use
   `background: true` if you have independent work to continue. Otherwise,
   wait for the result. Maple reports questions and completion. Do not poll.
5. Reply with `agent_send` using the same `provider` and `agent_id`. Ask the
   user only about decisions that require their input.
6. Use the returned result or Maple's completion message. Call `agent_status`
   only to recheck state if needed. Inspect the changes yourself, check for
   refused actions and verify the acceptance criteria. Use `agent_send` for
   any follow-up.
