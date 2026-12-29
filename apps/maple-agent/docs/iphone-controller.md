# Maple Work on iPhone and iPad

Choose [Maple Work Dev on TestFlight](../README.md#control-a-mac-from-maple-work-dev-on-iphone-or-ipad)
or [Work Local on a simulator](../README.md#control-a-mac-from-work-local-in-simulator).
Sign in to start a [chat on this device](#chat-on-this-device) or
[control a computer](#pair-and-switch-computers). The label at the top
of a conversation tells you where the agent is running. Work remembers
your last destination, including a task on a paired computer.

## Workspaces on a wide screen

On iPad or an open iPhone Duo, **Workspaces** appears beside your conversation
when the window is wide enough. Your device is first, followed by paired
computers and their projects. Select a chat or task to switch. To make more
room for the conversation, tap **Hide Sidebar**. **Show Sidebar** brings the
list back. Work remembers that choice when you reopen the app.

Close the Duo or narrow the window to keep the current conversation on
screen. Use Back to browse Workspaces. Widen the window again to return to
your preferred layout. Hiding the sidebar leaves the conversation and draft
in place. A local chat stays on the device where you started it.

Work uses one resizable window. The sidebar and detail share the same
controller, active editor and account. The layout follows the window’s
horizontal size class, including when sharing the screen with another app.

## Sign in or register

Use **Create an account** to register with an email and password. Enter the
verification code under **Settings → Account** or on the Computers screen.
Verification and plan eligibility still apply before a computer can connect.

In Dev you can also choose Apple, Google or GitHub from either form.
Work opens Maple Auth in Safari. Dev may first ask for Cloudflare Access.
Confirm the intended Maple account in the browser. Cancel to abandon a
pending attempt. Use the same provider identity as on the computer.
Work Local uses the local account service and offers email only.

The phone uses [the desktop Work return contract](../../maple-auth/README.md#agent-return-contract).
One attempt opens an exclusive loopback listener with a random state and
an SDK-bound target. It expires after 15 minutes. The browser hands a
one-use grant to that listener. No provider secrets, custom URL handlers
or clipboard steps are required. Keep browser URLs out of support logs.

## Chat on this device

A fresh sign-in opens a new chat on **This iPhone** or **This iPad**. You can start
typing before a paired computer comes online. Sending a message still
needs a network connection.
Maple runs inference and handles web requests using your signed-in account.

- Type a question or [dictate it](#dictate-and-listen). Choose a model
  in the composer or keep the suggested one. New chats prefer the last available model you
  used on this phone, then the Work default.
- With an external keyboard on iPad, press **Return** to send or
  **Shift–Return** to start a new line. On iPhone and on either device’s
  on-screen keyboard, **Return** starts a new line.
- Ask Maple to search the web or read a public link. Expand a step to
  inspect what it did. Web lookups go through Maple to Exa automatically.
  Treat pages as untrusted and keep private details out of search queries.
- Open **Workspaces**. Your device comes first. Tap
  **+** beside it for a new chat or to resume an unsent first message.
  Files picked for a new chat stay with that draft while you switch chats
  in the app. Send the first message before closing Work to save them.
  Tap a recent title to reopen a conversation. When you have more
  than three chats, **All chats** shows the full history and lets you
  search titles on this device. One phone chat can run at a time.
  To delete an idle chat, swipe left or long press it, then confirm
  **Delete**.
- **Stop** or leaving the app can interrupt a reply. Work saves completed
  steps and offers **Continue** when it can resume. Returning to the app
  never starts a model request on its own. Continuing makes a new request
  from saved context. An unfinished step may run again.
- A recent chat can resume its Python session, including an open workbook,
  after the app restarts. [Local recovery](phone-code-mode.md#pick-up-where-you-left-off)
  lasts up to three days after the last successful cell. Save important
  results to **Files**.
- Tap **+** to [work with photos and documents](phone-code-mode.md).
  Choose from Files or Photo Library, or paste an image. Work reads PDF
  scans on the phone. Photos go to Maple vision or your selected image
  model. Tool results can include file contents. Open a draft and use
  **Share** to save it. The original stays in place.
- For projects, terminals or computer integrations,
  choose a [computer in Workspaces](#pair-and-switch-computers).
  Phone chats, computer tasks and their drafts stay with the place
  where you started them.

### How a phone chat works

The [phone host](../crates/maple-work-mobile/src/application/phone)
provides the account, store, lifecycle and tool selection. The phone and
desktop use the same [Work session](../crates/maple-work-session/src)
for Pi turns, model selection, streaming, compaction, tool validation,
web tools and transcript rendering. The phone offers the model one
[Python tool](phone-code-mode.md#implementation). Python can call
the V2 `web_search` and `open_urls` tools through Work. The phone has no desktop
daemon, shell or project directory. The phone limits a single message to 96 KiB and each chat’s
encrypted journal to 64 MiB.

The [chat store](../crates/maple-work-mobile/src/storage/chats.rs)
encrypts the index, Pi entries, documents and Python recovery records
with XChaCha20-Poly1305. Each account
and installation has its own key in the device-only Keychain, available
while unlocked. The store excludes its directory from device backups.
Signing out clears unsent text and the saved destination. Signing back in to
the same account on this installation restores saved chats. There is no
history sync or recovery after deleting the app or losing the phone.

## Pair and switch computers

The SwiftUI app uses the same device directory, pairing protocol and
remote task authority as desktop. The computer owns its files, agent,
tool processes, task history and queue. Quitting the phone app leaves
remote tasks running.

1. Sign in on both devices with the same verified, eligible account,
   project, API origin and build channel. For a TestFlight build use the
   installed **Maple Work Dev** desktop app. Unlock its profile locally
   if necessary. Enable access under **Settings → Remote computers**.
2. On your iPhone or iPad, open **Workspaces → Remote computers**.
   If you already paired one, choose **Manage computers** instead.
   Tap **Find computers**.
   Match the endpoint suffix, including
   when two computers have the same name. Generate a fresh code on that Mac,
   choose **Pair** and type or paste the eight characters. Letters are
   capitalized for you and the middle dash is optional. Each window allows one
   attempt within five minutes. If interrupted during confirmation, try
   **Finish pairing** before opening a new window.
3. In **Workspaces**, expand a computer, then a project. Tap a
   task to open it, or **+** next to the project to create a task there.
   In compact windows, Back returns straight to Workspaces. A task with unsent text on
   this device shows **Draft**. If it isn't among the recent tasks,
   use **Resume draft** under the computer. Choose **All tasks** to open
   the full task browser, including search, organization and host tools.
4. Repeat pairing for each Mac. Selection follows the endpoint ID. Use
   **Manage computers** to edit a saved entry even when the computer
   no longer advertises itself.

## Follow work across computers

Open **Activity** with the bell in Workspaces, Computers or Tasks.
The bell also appears in a phone chat when a computer needs your attention.
Tap **Review** on a collapsed computer to open a pending request. The
request still needs your decision inside the task.

While Work is open, each available paired computer has its own authenticated
connection. Workspaces shows up to five projects and four recent tasks per
project. Only the foreground conversation receives detailed transcript
updates. Looking at activity doesn't start an agent or confirm a pending
pairing. With no paired computers, phone chats skip device discovery.

- Each computer lists running tasks, questions and permission requests.
  The bell and a short in-app banner flag requests and completed or failed
  turns away from the open task. Stopping a run clears its marker.
- Tap an entry to open the task on that computer. Opening a completed
  task clears its marker. A request stays in the list until the host
  resolves it. Review the action inside the task before deciding.
- The list is live, not a persistent notification history. On suspension,
  Work drops the connections. Returning to the app checks the account,
  reconnects available paired computers and restores outstanding requests
  from the hosts. A turn that ended while disconnected won't produce a
  completion alert. Use **Find computers** to retry an unavailable host.

## Find and organize work

Search from **Computers** to see results grouped by connected computer.
A computer that could not answer is listed separately. Pick a result to
open that task on its original host. In **Tasks**, the magnifying glass
searches that computer. The **Projects** menu switches between projects,
pinned tasks and task states. The sort menu switches between recent activity
and manual order. Tap a folder to expand or collapse it.

- Long press a task for actions. Pins, manual order, collapsed projects
  and computer nicknames apply to this device. They do not rearrange
  the desktop sidebar.
- Renaming, marking a task settled or active, archiving and restoring
  change the computer’s records. Deleting a task removes its history
  from the computer for every controller. Check the name and computer
  in the confirmation first.
- Renaming a project leaves its directory in place. Archiving a project
  archives its tasks without deleting the directory. Restoring a task
  and reopening its project are separate. **Reopen project** changes
  the default folder on the computer and preserves its trust setting.

## Work with a task

- Open a project task to follow the conversation. Return to **Tasks** to
  see new tasks from the Mac. Tap **New task** and choose a project if
  there is more than one. The Mac starts its runtime if needed and opens
  an empty task with its last available starting model or the computer’s
  default, normally DeepSeek. No message is sent until you submit the draft.
  Choosing an empty **Maple Workspace** selects it as the computer’s
  default folder and creates it if needed. Project trust stays unchanged.
  Changing the model before sending the first message remembers that
  choice for new tasks on the same computer once the message is accepted.
- To choose a new default for a computer, use **Choose starting model**
  in the project’s menu. The picker shows both the Maple catalog name and
  the exact ID offered by that computer. You can search by either one.
  If catalog names are unavailable, the IDs still work.
- The folder appears above the first draft. Typing reveals the send
  arrow. Tap it to move the composer below the conversation. **Sending…**
  shows a local preview of your first message or reply while the Mac
  confirms delivery. If the Mac refuses it, the draft is still there.
  A preview never counts as a receipt or causes an automatic retry.
  Slash commands, queued messages and steers keep their own controls.
  On an iPad keyboard, **Return** queues a follow-up during a run.
  A message starting with **/btw** goes to **Ask** instead.
- On a narrow screen, swipe back or tap Back to return to the list. On a
  wide screen, choose from the sidebar. When navigating back, Work shows the
  previous list during the slide. Its actions resume when the Mac returns
  the current list. Leaving a chat lets the agent keep working.
- When the keyboard leaves little room, the draft takes priority. Tap the
  attachment count or dismiss the keyboard to see the full tray, subagents,
  side question and queued messages. With larger text in landscape, the
  access menu moves to the top bar to leave more room for the draft.
- Tap the task title above the computer name for **Task details**.
  Inspect the model, context usage, thinking effort and active subagents.
  Refresh for current figures. Effort is a Mac
  task setting. In an existing conversation, **Change model** previews a choice for the next ordinary
  send in this conversation. Leaving the task or losing contact with the
  computer clears that preview. A queued message or a steer stays on the
  current model.
- **Earlier messages** opens one page at a time. Use **Older** and **Newer**
  to browse. **Back to task** returns to the live conversation and your
  draft. The phone keeps the live subscription separate from the history
  page and drops that page if the host replaces the history or store.
- The dotted M shows Maple’s progress. **Reduce Motion** keeps it still.
  Thinking and tool calls start collapsed, with the latest short summary.
  Tap the step count to read the steps in place. Tap a step to see its
  report. **View full output** appears below the step when available.
  Failed tool calls stay grouped with retries. Files, turn errors and
  requests for a decision stay visible.
- **Summarize steps** in your device settings is on by default. It lets
  the computer use its summary model for missing labels in the latest
  turn. This can use additional tokens. The phone requests at most three at once
  and considers only the last 40 rows. An early thinking label stays in
  memory. The computer saves final labels with the corresponding steps
  so reopening the task can reuse them.
  Turning this off leaves saved labels and the desktop preference alone.
- During a long answer, scroll up to read without following new text.
  Tap the down arrow to jump to the latest message. Tables scroll horizontally.
  Code wraps to fit. **Copy code** includes the whole block.
  Review a web link before allowing the phone to open it. **Copy reply** joins
  all the displayed pieces with their original line endings and keeps
  the copy on this device. For large inputs and tool results in the action
  details, **View text** opens a scrollable reader.
- A paired iPhone or iPad has the same authority as a paired desktop. **Auto**,
  **Read only** and **Full access** configure the agent for that task.
  They apply on the Mac and to the same task on every client. Full access
  requires an explicit confirmation in this UI.
- **Review request** shows the host’s pending action. Review its scope
  before deciding. For a project write the phone can show the proposed
  file contents when one running parent call matches the request, run
  and path. A partial transcript, missing identity, subagent operation or
  large write can leave only the summary. A path alone does not describe
  the contents. Inspect the full action on the Mac when needed. An answer
  from another controller closes the request here. Ordinary questions use
  their own options and answer field. Selecting a circle replaces your
  single answer. Square choices let you select more than one option.
  **Skip question** lets the run
  continue without an answer. It cannot grant permission to a tool.
- While the Mac is working, start typing or attach a file to see **Steer**
  and **Queue**. The list with a plus queues a follow-up. **Steer** asks
  the current run to use the message at its next opportunity. Under
  **Queued messages**, edit or remove a waiting message, or steer it into
  this run. As on desktop, editing pauses automatic promotion of the queue.
  Cancel or save before closing it. Saving while idle can start a new
  turn. When the phone goes to the background it discards unsaved edits
  and asks the Mac to release the hold. If connectivity is lost first,
  reopen the waiting message and save or cancel the edit on a connected
  device.
  If the run stops first, an unconsumed message can return to the queue.
  Update both clients and the Mac host together. Older v7 hosts can ignore
  the run ID that protects a steer from reaching a replacement run.
- Send a follow-up or use **Stop** on the active run. If delivery is
  uncertain, use **Check delivery** to look up the original send ID.
  The controller never retries a mutation on reconnect. Check the task on
  the Mac before submitting another message after an interruption.

Draft text, pins and list order share a separate device-only Keychain
record, scoped to the account, computer and host store. Text drafts can
survive relaunch. Attachments do not persist with the text. Check for a
save warning before leaving the app. Forgetting the computer clears its
drafts. Signing out clears drafts for the account. After a restart the
phone can confirm delivery from a matching receipt. Without that receipt,
check the conversation before sending again.

## Project folders and commands

Open the folder menu in **Tasks** to create a scratch project or browse
folders on the selected Mac. **Create folder** creates a directory there.
**Use this folder** shows the path and protected resources before choosing
a model. Trust is a separate decision that affects that project on the Mac.
Check the computer and path and review the project's contents before
enabling instructions or skills. Opening a folder doesn't grant trust.

From **Tasks**, use **Computer options → Tools and integrations** to
change the computer’s tool switches, enable an available agent such as
Maple subagents, or choose the Computer use default for new tasks.
Finish setup on the computer for anything that needs a provider sign-in
or operating system permission.

In a conversation, open **Task details** to review project trust or
change the task's integrations. Enable a configured MCP server or agent
for just this task. Set up credentials, integrations and computer-use
permissions on the host. The phone never needs the host's provider keys.

- In the composer, open **+ → Skills and commands** or type `/help`.
  Selecting a skill or template inserts its name before the draft.
  Add any arguments before sending. The Mac resolves project commands
  with the resources available to this task. Remove attachments before
  using a command.
- `/btw` opens a side conversation, including during a live turn. A
  follow-up includes completed side exchanges. Close the sheet to keep
  watching the main turn and reopen it from the conversation. Clear the
  thread to start over. Side replies are transient and do not become
  part of task history.
- `/model` opens the model picker. Use **Compact context** or `/compact`
  while the task is idle to ask the host to compact the conversation.
- Open the running agent count to inspect active children and stop an
  external agent separately from its parent. A background agent can
  continue when the main turn has finished. Tap a tool row to inspect
  its recorded input, result and any structured agent report. Computer-use
  images omitted by the Mac are labeled as such. Stored attachments and
  project files open through the file viewer.

## Update a paired computer

In **Tasks**, open **Computer options → Computer updates**. Check the
computer and version first. **Check again** reads the status already on
the Mac. **Check for updates** asks the Mac to contact its release feed
and respects the computer’s own download preferences.

Only an eligible host can offer **Update and restart**. Inspect the target
version and build before confirming. Restarting can stop work and break
remote access, including from this phone. Do this only when you have
another way to reach that computer. It leaves the mobile app on its current
version. After reconnecting, return to the screen to check the result.
If it is unconfirmed, inspect the computer before clearing the result.
Clearing a result never cancels or repeats an installation.

## Dictate and listen

Tap the microphone beside the draft and grant microphone access on your
iPhone or iPad. Tap **Transcribe** to finish and send the audio to Maple using
this phone’s account. At ten minutes, recording stops and waits for your
choice. **Cancel** discards the recording. Check the draft before sending.
Transcription never starts a turn by itself.

Use **Read aloud** below a complete reply. The phone requests speech from
Maple and plays it with the native player. Pause, resume or stop in the
conversation. The [shared voice code](../crates/maple-work-voice) prepares
the text, skips code blocks and splits longer answers for playback. The
phone handles microphone permission, recording and audio interruptions.
These actions do not use the microphone or speakers on the paired computer.

## Settings on this device

Open the gear in **Workspaces**. Appearance, language, reading voice and
speed belong to this installation. Choose **System** to follow the phone
again. The globe on the sign-in screen also changes the app language.
Changing languages preserves task content and host-provided names.
The system manages its own permission dialogs.

- **Account** shows the current Maple profile, sign-in method and email
  verification status. Request or enter an email verification code when
  needed. Password accounts can change their password here.
- **Signed-in devices** shows current, active and ended sessions. Confirm
  before signing out another device or all others. Managed hosts are
  excluded from bulk sign-out unless selected. Pairing grants are separate.
  To revoke remote access, revoke the controller on the computer.
- **Usage and billing** shows the plan, account-wide usage, daily chart and
  breakdowns by model and app. Pick the last 30 days or a calendar month
  in the phone’s time zone. A missing cache count is distinct from zero.
  Local builds need the Local billing URL. Only the hosted Dev build can
  open the Stripe portal for an eligible existing customer, after confirmation.
- To end this phone’s Maple session use **Sign out**. To remove a computer’s
  saved pairing on the phone, forget the computer first.

## Send and open files

- Choose **+** for **Photo Library**, **Choose Files** or **Paste image**.
  Use the system Paste button to share an image from the clipboard. The
  phone starts transferring the selection to the current task when you pick it.
  Each message can include ten files of up to 30 MiB each, or 10 MiB per
  image. Wait for **Ready** before sending, queuing or steering. An
  attachment can be the whole message. Use the × to discard one.
- Switching computers keeps the draft and transfer with its original task.
  Leaving the app interrupts unfinished uploads. Remove an interrupted
  selection and choose the file again. Work never resends a prompt to
  recover an upload. A cancelled or abandoned upload can leave an unclaimed
  file on the Mac until the host cleans it up.
- Tap an attachment, a saved reply image or a linked project file. The Mac
  resolves links inside that task's project folder. Work reads up to 1 MiB
  at a time and verifies the version and digest of project files up to
  100 MiB. It never fetches web pages to make previews. Use **Share** to
  save a copy. Images, PDFs and small UTF-8 files have native previews.
  The phone removes its temporary copy when the preview closes and clears
  leftovers at the next launch.

## Test a phone chat

Sign in to a disposable Work Local simulator with a test account that can
use models. Open a fresh local chat with no draft on a device with no prior
chats. For a wide window, show the sidebar. From
`apps/maple-agent` with the Local environment loaded, run

```sh
nix develop --no-update-lock-file .#ios-simulator -c just ios-local-phone-test "$udid"
```

This opt-in test sends one short question through Maple, types a follow-up
without sending it and checks the reply and draft after backgrounding and
a process restart. It collapses the local section, opens a new chat with
**+** and reopens the original conversation. In a wide window it also
checks the sidebar preference after a relaunch and returns directly from
the computer directory. In Device Hub, try the same draft in the Closed,
Partially Open and Open poses of iPhone Duo.
It leaves the original chat and draft on that simulator.
The signed-out tests and transcript benchmark do not send this request.

## Test a return to a conversation

Use a dedicated Work Local simulator paired with an MDE host. Open a
synthetic task, leave the text `Keep this draft` in the composer without
sending it and wait for the draft to save. Leave the host running.
In the same Local environment, run this from `apps/maple-agent`.

```sh
nix develop --no-update-lock-file .#ios-simulator -c just ios-local-resume-test "$udid"
```

The test checks the same task and unsent draft across three Home and
return cycles and a process restart. It backgrounds the restored task
once more and checks that Back returns directly to Workspaces. The
draft stays on the simulator.
Use a separate, signed-out simulator for `ios-local-test`.

## Measure a heavy transcript

On an Apple Silicon Mac choose a dedicated iPhone or iPad simulator. From
`apps/maple-agent`, run the following with that simulator's UDID. No
server, account, pairing or model is required.

```sh
nix develop --no-update-lock-file .#ios-simulator -c just ios-bench "$udid"
```

Keep the simulator in the foreground. The first optimized build can take
a while. The replay takes about 42 seconds if the renderer keeps up.
The benchmark has a separate simulator app ID. It can't start either
deployment. Local and Dev builds exclude the replay code.

The [Rust fixture](../crates/maple-work-mobile/src/application/tests/transcript.rs)
visits 110 history pages with 10,000 generated messages and 1,000 tool
rows, including code, diffs, file references and omitted image metadata.
It returns to a live task, streams 4,608 lines across 384 updates, changes
a subagent's elapsed time 100 times and replaces the history on compaction.
Only the visible history page and the live task are retained. Files are
never fetched by this benchmark.

- Cargo prints bytes and timing per workload for publication, producing
  the next frame and serializing it with UniFFI. To measure just this
  part, use `cargo test --release --locked -p maple-work-mobile --lib profile_native_transcript -- --ignored --nocapture`
  in the desktop shell.
- The [optimized native replay](../ios/MapleWork/TranscriptBenchmark.swift)
  checks back navigation, provisional message handling and the visibility
  of pending and failed steps. It decodes the generated frames and uses
  the app's ordinary store and views.
  It targets 100 ms per history page and 48 ms per live update. It also
  scrolls four round trips through the final answer. Check the last line
  (4607), the file chip and the short replacement summary visually.
- The command prints and saves `target/ios/benchmark/measures.json`.
  Compare elapsed time, process CPU seconds, sampled physical footprint
  in MiB and main-thread display-link intervals on the same simulator.
  `50ms` counts intervals over 50 ms. The lazy stack estimates offscreen
  heights. Use the bottom gap as a hint and confirm the actual content.
  This test excludes network and model latency. It doesn't measure device
  frame rates or battery life.

## Hosted Dev relay

Use a dedicated simulator and an isolated **unpackaged** Mac profile. Both
must sign into the same eligible Dev test account. A packaged desktop app
has a different channel. Do not use production credentials.

In a separate desktop shell, without Local services exported, point the
fresh profile at Dev as follows. Keep the profile paths and settings for
all commands. Start from `apps/maple-agent`.

```sh
dev_setting() {
    python3 -c 'import json, sys; print(json.load(open("release-profiles.json"))["dev"][sys.argv[1]])' "$1"
}
export MAPLE_API_URL="$(dev_setting api_url)"
export MAPLE_BILLING_API_URL="$(dev_setting billing_api_url)"
export MAPLE_CLIENT_ID="$(dev_setting client_id)"
export MAPLE_FLAGS_URL=https://flags-dev.opensecret.cloud
export MAPLE_REMOTE_RELAY_ONLY=1 MAPLE_REMOTE_RELAYS=https://relay-dev.maple.ai/
export MAPLE_DISABLE_UPDATE_CHECK=1 VITE_OPEN_SECRET_PCR_ENVIRONMENT=development
unset MAPLE_REMOTE_BIND_LOOPBACK
just build
target/debug/maple-agent login
target/debug/maple-agent remote enable
target/debug/maple-agent remote status
```

In the `ios-simulator` shell run `just ios-dev-relay "$udid"`. This installs
`cloud.opensecret.maple.agent.native-dev-relay-simulator` with its own Keychain
group. The same phone UI runs in both builds. This target fixes the API,
project and relay at build time, ignores direct hints and disables IP
transports. A relay outage cannot fall back to a direct path or production.

Use the pairing and cleanup steps above and in the Local guide. To exercise
a cold Mac runtime, enable remote access without starting a task on the
Mac, then create one from the phone. Verify its title, model and answer on
the same Mac before cleanup.

## Where changes belong

The [native client](../ios/MapleWork) owns layout, navigation gestures,
the keyboard, sheets, system accessibility and scene lifecycle. The
[application core](../crates/maple-work-mobile/src/application) decides
which phone chat or computer task the user is controlling. The
[desktop daemon](../app/src/host.rs) owns remote execution and authorization.
The phone host handles local actions separately. A stale tap must never
start a request at the other destination.

1. Express a new action as a typed `Intent` and add the corresponding data
   to `WorkState` if needed. Extend the [shared remote protocol](remote-access.md#adding-task-features)
   only when the host needs a new capability.
2. In Rust, check that the action still applies to the current snapshot.
   A ticket is valid for one dispatch. A host change can invalidate it.
   Check the task, run, revision or approval again where the host acts.
3. Bind the control in SwiftUI. `WorkStore` consumes UniFFI frames on the
   main actor. A slow renderer can skip intermediate frames. Consecutive
   frames replace only changed text pieces. The original row ID still
   addresses the task's tool report and files. A sequence gap triggers
   a full replacement. Native text input sends edits against the current
   editor ID without waiting for a round trip per keystroke.
4. Exercise stale actions and reconnects in the [Rust tests](../crates/maple-work-mobile/src/application/tests.rs).
   Run `cargo test --locked -p maple-work-mobile -p maple-work-remote -p maple-work-session` in
   the desktop shell, then build the app and test the affected screens.

For an end-to-end check, pair two dedicated simulators independently to
one isolated host. Start a task on the Mac in **Read only** mode that asks
for one bounded file write. Review the same proposal on both phones.
Approve it once on one phone, check that the other closes the review, and
verify the file and result on the Mac. Send a follow-up from the phone.
Check that the other phone sees the same reply. Background a phone with a
draft, bring it back and confirm that it returns to the same task without
resending anything. Revoke one device and verify the other still works.

To check multiple hosts on one Mac, use separate temporary profiles with
distinct home, configuration, data and temporary directories. Pair both
phones with both hosts. Start tasks with identical titles in each profile,
check **Activity** on both phones and review a write on one host. Verify
that the other host still awaits review. Queue a follow-up on one phone
and steer it from the other while that same turn is running.

## Account operations and translations

The [account services](../crates/maple-work-mobile/src/services.rs) share
the current SDK session. Their worker is separate from task commands, so
playback and billing requests can’t block the Stop button. Billing uses a
scoped token and shares the [usage calculations](../crates/maple-billing/src/rollup.rs)
with desktop. Provider access on the Mac stays independent of phone login.

Use SwiftUI keys for interface text. Keep user content, paths and host
identifiers verbatim. Update the English, Spanish, German and Korean
`Localizable.strings` files together. Each line holds one quoted key and
value. Keep interpolation arguments in the same order. Translate microphone
permission text in each `InfoPlist.strings`. The Local UI test recipe
[compares](../scripts/check-ios-localization.py) the catalogs with Xcode’s
extracted keys and the shared voice list, and exercises language changes
before sign-in.

## Remote identity and recovery

The [shared controller](../crates/maple-work-remote/src) handles the
remote protocol. The [mobile account worker](../crates/maple-work-mobile/src)
owns the SDK session, controller identity, live connections and task commands.
The phone connects directly without local IPC. Host credentials and desktop
store files stay on the Mac.

The presentation loop drains the focused event feed during task reads and
sends. It can publish the first chunk immediately and combines subsequent
updates within a 16 ms window. A late read can retain newer, versioned
rows from the same task, store and history epoch. A gap still requires a
fresh host snapshot. Events never grant permissions, clear a pending send
or decide whether an operation succeeded.

A separate device-only Keychain record, available while unlocked, binds
the controller key and per-host grants to this installation, server,
project, channel and verified user. A pending remote send stores identifiers only.
Sign-out drops the session and live access. Signing in as the same verified
account restores its saved pairings. **Forget computer** removes the local
pairing and any pending receipt. Revoke the device on the Mac to invalidate
its authority there, including when the phone is lost or uninstalled.

When you switch apps, the app switcher hides your work. On return, the
phone keeps the last conversation or project list in place while it
checks your account and reconnects. A **Reconnecting…** indicator appears
if that takes a moment. If the phone is still finding a network, Work
retries the account and computer list reads for a short time. A locked
device, expired session or different account clears the previous screen.
Controls become available again when the host supplies fresh state.
The phone never resends a message or a decision
as part of reconnecting.

This screen cache stays in memory. If iOS closes the app, the phone
uses the last computer, store and task identifiers saved with your
device-only preferences. It can reopen a task only after checking the
account, pairing and host. An unavailable task or replaced store takes
you back to the computer's task list. Signing out clears the saved
destination and drafts. A fresh sign-in opens a local chat.

After losing the connection,
the phone drops the old subscription, attempts a bounded reconnect and
checks host state again. If access was revoked, forget the pairing and
open a new window on the computer. An older host without guarded task
settings cannot accept a send through this client.

Work has no background push notifications. MCP setup, system permissions
and some desktop-only commands still require the Mac.
