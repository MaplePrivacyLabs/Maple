# iPhone remote control

[Run Work Local on an Apple Silicon simulator](../README.md#control-a-mac-from-work-local-on-the-iphone-simulator).
It uses the same GPUI sign-in card, device directory, pairing protocol and
remote task authority as desktop. The host owns the files, agent, tool
processes, task history and queue. Leaving the conversation or quitting
the phone app does not stop a run.

## Pair and switch computers

1. Sign in on both devices with the same verified, eligible test account,
   project, API origin and unpackaged build channel. Unlock the Mac’s
   profile locally if necessary. On that Mac, enable remote access.
2. On the iPhone tap **Find computers**. Match the endpoint suffix, including
   when two computers have the same name. Generate a fresh code on that Mac,
   choose **Pair** and enter it in the secure field. Each window allows one
   attempt within five minutes. If interrupted during confirmation, try
   **Finish pairing** before opening a new window.
3. Use **Tasks → Computers** to switch. Repeat pairing for each Mac.
   Selection follows the endpoint ID. The phone subscribes to one computer
   and one foreground task at a time. A saved entry can be managed even
   when the computer no longer advertises itself.

## Work with a task

- Open a project task to follow the conversation. Return to **Tasks** to
  see new tasks from the Mac. Tap **+** on a known project and choose a
  model to start a task. The Mac starts its runtime when required.
- A paired iPhone has the same authority as a paired desktop. **Auto**,
  **Read only** and **Full access** configure the agent for that task.
  They apply on the Mac and to the same task on every client. Full access
  requires an explicit confirmation in this UI.
- **Review request** shows the host’s pending action. Review its scope
  before deciding. A path alone does not describe the contents of a write.
  If you need more detail, inspect the action on the Mac. Ordinary questions
  use their own options and answer field.
- Send a follow-up or use **Stop** on the active run. If delivery is
  uncertain, use **Check delivery** to look up the original send ID.
  The controller never retries a mutation on reconnect. Check the task on
  the Mac before submitting another message after an interruption.

## Identity and recovery

The [shared controller](../crates/maple-work-remote/src) handles the
remote protocol. The [mobile account worker](../crates/maple-work-mobile/src)
owns the SDK session, controller identity, live connection and task commands.
The phone connects directly without local IPC. Host credentials and desktop
store files stay on the Mac.

A separate device-only Keychain record, available while unlocked, binds
the controller key and per-host grants to this installation, server,
project, channel and verified user. A pending send stores identifiers only.
Sign-out drops the session and live access. Signing in as the same verified
account restores its saved pairings. **Forget computer** removes the local
pairing and any pending receipt. Revoke the iPhone on the Mac to invalidate
its authority there, including when the phone is lost or uninstalled.

Foreground access resumes from host state. After losing the connection,
the phone drops the old subscription, attempts a bounded reconnect and
checks host state again. If access was revoked, forget the pairing and
open a new window on the computer. An older host without guarded task
settings cannot accept a send through this client.

This is a development simulator target. It does not run a local agent or
deliver background push notifications. It currently covers the main task
loop. File attachments, desktop slash commands, MCP administration and
full desktop transcript rendering still require the desktop UI.
