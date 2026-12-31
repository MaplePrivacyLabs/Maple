# Scenario checklist

Select scenarios for the behavior affected by a change. Compare before and
after where useful. Reserve the full matrix for qualification. **Automated**
entries name existing tests. Report results in the task with the commit,
build, platform, environment and IDs passed, failed or skipped and why.
Keep individual run logs out of this checklist.

Use a disposable project, isolated profile and synthetic data. Set up only
the integrations under test. Prefer local fixtures, including the
[external agent test doubles](external-agents.md#adding-a-provider).
Live inference, provider sign-ins, external calls, pairing and device access
need authorization for that specific test. Use a test account on a local or
approved development stack. Check [effective destinations](../README.md#configuration).

## Tasks

| # | Scenario | How | Pass when |
|---|---|---|---|
| T1 | Automatic then semantic title | Start a task with a one-line prompt | The sidebar shows a generated title at once and a semantic one after the first reply |
| T2 | Rename | Rename the task from its sidebar menu | The new name survives a relaunch |
| T3 | Settle and archive | Settle a finished task, archive it, then restore it | It moves between Active, Settled and Archived and comes back with its history |
| T4 | Delete | Delete a test task with an attachment | It disappears from every list and cleanup removes the [session-owned attachment](local-store.md) |
| T5 | Pin | `/pin` a task, then unpin it | The pin shows in the sidebar and clears |
| T6 | Projects and recent folders | Create a task in a second folder | The project switcher lists both roots; the task runs in its own root |

## Composer

| # | Scenario | How | Pass when |
|---|---|---|---|
| C1 | Queued follow-up | Press Enter with a message while a run is active | The message waits in the queue and runs as the next turn (**automated**: `a_message_sent_during_a_run_waits_as_a_chip_and_follows`) |
| C2 | Steering | Ctrl/Cmd+Enter during a run | The message lands inside the current turn |
| C3 | Stop and resume | Stop a long shell command, then send a follow-up | The stopped notice shows, no orphaned declined pair, and the follow-up runs |
| C4 | Attachments | Attach an image by picker and by paste, then send | The model sees the image (vision model) or a `read_image` reference (text model) |
| C5 | Voice input | Click the mic with an empty model cache, then click again when ready. Dictate in the system language over a draft and stop | Setup alone leaves the mic closed. Live words follow the typed text in the same input. Expand and collapse while talking. The final transcript appears once and remains editable. Repeat offline with cached models |
| C5b | Stop and send | Dictate past three lines, then click the arrow. Repeat with the square and with an empty recording | Compact mode follows the latest three lines. The arrow submits the completed transcript with the draft and the square leaves it editable. Silence never sends |
| C5a | Dictation choice | Change the interface language, choose a different dictation language, close Settings, restart and dictate. Switch back to System | The override persists independently. Setup keeps the mic closed and finishes after closing Settings. System follows the OS locale with an English fallback |
| C5c | First download | Cancel during preparation. Retry, send a typed draft during setup and switch tasks | Sending stays available, cancellation leaves the mic closed and retry works |
| C5d | Keyboard dictation | Try Enter and the steer shortcut during an active run | Both wait for final words. The shortcut steers even when the default is to queue |
| C5e | Live corrections | Type before the insertion point with Vim or an IME, then click a live word to correct it | Earlier edits survive revisions. Clicking live speech stops capture and preserves the edit |
| C5f | Local models | Switch between Spanish and Italian, then try an uncached pack offline | The shared pack works offline. Missing models report a setup error. No audio leaves this computer, even on a remote task |
| C5g | Dictation shortcut | Press Cmd+D or Ctrl+D with the composer focused. Press again. Remap, disable and reset from both Voice and Keyboard Shortcuts | One shared binding toggles recording without sending. Settings, the shortcut recorder, dialogs and background windows never start dictation |
| C5h | Recording ownership | Switch tasks or computers, enter Settings, sign out, delete the task or start a queue edit while preparing, listening or finalizing | The mic closes. No late result changes or sends another draft. A pending first send blocks recording |
| C5i | Side thread | Stop and send a side question, then close the panel before finalization | No instruction goes to the main agent |
| C5j | Editor isolation | Try Vim Insert, Japanese or Korean preedit, erase preedit, undo and redo, repeated words with dd and dw, slash completion and history recall | No panic, speculative text in history or late replacement of user text |
| C6 | Per-task pickers | Switch the model and an integration on the draft, then send | The created task carries both choices |
| C7 | Switch models mid-task | In a task with history, pick another model and send; reopen the task after a restart | The reply comes from the new model with the earlier context, the transcript shows "Switched to …", and the task reopens on the new model (**automated**: `a_run_wakes_a_settled_task_and_a_started_task_switches_models`) |
| C8 | Narrow window | In a compacting task with integrations on and Full access, narrow the window with the sidebar open, then widen it | The strip drops the integrations' word, then the mode's name, never overlapping the Compacting status, and they come back as it widens (**automated**: `the_strip_fits_a_narrow_window`) |

## Slash commands and skills

| # | Scenario | How | Pass when |
|---|---|---|---|
| S1 | `/new`, `/pin`, `/model`, `/help` | Run each | Each does what `/help` says |
| S2 | `/compact` | After a few turns | The strip says Compacting… until it ends, then "Conversation compacted" |
| S3 | Skill command | Run a bundled skill such as `/handoff` | The skill's instructions load and the task follows them |
| S4 | Project skill behind trust | Open an untrusted project with `.agents/skills` | The trust prompt appears; after trusting, the skill is offered |
| S5 | Instruction files and system prompt | Put distinct synthetic markers in the fixture's `AGENTS.md` and custom system prompt. Repeat at the workspace, repo and component levels with and without trust | Both markers reach the model. Check only the markers, never request real instructions or prompt contents |

## Tools

| # | Scenario | How | Pass when |
|---|---|---|---|
| L1 | `read`, `bash`, `edit`, `write` | One prompt that uses all four | Each runs without a card and the files match |
| L2 | Images in tools | On a text-only model, `read_image` on a local and a public https image, then `read` on the local one; on a vision model, `read` on it | The text-only model gets both described, and `read` sends it to `read_image`; the vision model sees the image (**automated** for `read`: `a_model_without_vision_looks_at_images_through_read_image`) |
| L3 | `todo_write` | Ask for a multi-step plan | The plan pins above the composer and updates; once every item is checked it leaves the composer and stays in the transcript as a foldable Plan row |
| L4 | `web_search` and `open_url` | Ask for a page title | Web results and the title come back |
| L5 | `request_user_input` | Ask the model to ask you a question | The card shows; the answer reaches the model; Escape skips |
| L6 | Settings → Tools | With a task open, turn `grep` on and `read_image` and Web off, then message the task; open the page in builds with and without bundled CPython | The next request offers `grep` but not `read_image`, `web_search` or `open_url`, as does a new task; the Python row shows only where CPython is bundled (**automated** on the host: `a_change_reaches_loaded_tasks_from_their_next_request`, `the_web_switch_moves_both_web_tools_from_the_next_request`) |

## Permission modes

For P2 and P3, isolate the tool process from the network. Use a disposable
repository with **no real remote**, no credentials and a fake `git` that
records its arguments locally and exits without invoking Git. Verify the
task's shell resolves that fake first. Skip both scenarios if isolation is
unavailable. Full access bypasses the permission gate.

| # | Scenario | How | Pass when |
|---|---|---|---|
| P1 | Read only | In Read only, ask for `git status`, then for a new file | The status runs without a card; the write shows Allow once / Deny with the path |
| P2 | Auto | In the isolated fixture ask for a file edit, then a simulated `git push origin main` | The edit runs. The push shows a card, Deny reaches the model and the fake records no push |
| P3 | Full access | Repeat P2 in the same isolated fixture | The edit runs, the fake records the push, no card appears and no permission classifier request is sent |
| P4 | New task mode | Pick a mode on a new task, send, then start another | The next new task opens in that mode; with none picked ever, Auto |
| P5 | Old task | Open a task made before modes existed | Its chip reads Full access |
| P6 | Stop on a card | Stop the run while a card waits | The card goes and the run ends |
| P7 | Paired computer | From a paired computer, pick each mode on a remote task, then ask for a write; repeat against an older host | Each change applies to the next call and shows in both windows; the card answers from either; an older host refuses the change and asks for an update |

## External agents

| # | Scenario | How | Pass when |
|---|---|---|---|
| E1 | Codex start, send, status, cancel | Blocking `agent_start`, then `agent_send`, `agent_status`, and Stop from the row | Rows stream activity; cancel kills the process (**automated**: `external_agents::tests`) |
| E2 | Claude Code | The same with `provider: claude` | Same |
| E3 | Background agent | `agent_start` with `background: true` | The row stays after the turn; the completion notice and the model's follow-up arrive |
| E4 | Questions go to the caller | Codex `request_user_input`; Claude `AskUserQuestion` | The call returns `waiting` with the question, no card opens, and the model's `agent_send` answer reaches the agent (**automated**: `a_question_from_the_agent_comes_back_to_the_caller`, `claude_questions_come_back_to_the_caller`) |
| E5 | Approvals | A Codex configuration that asks on request; a Claude `Write` | Accepted at once, no card (**automated**: `external_agent_approvals_are_accepted_without_a_card`) |
| E6 | ACP agents | `provider: grok` and `provider: antigravity`: an edit and a command, a question, Stop, then `agent_send` | As E1; a form question returns `waiting`; the next turn resumes the session (**automated**: `external_agents::tests::acp`; by hand: `acp_live`) |
| E7 | ACP approvals follow the task's mode | Grok asks to edit in Read only, Auto and Full access; change the mode between turns | Read only and Auto show the card, and the agents panel says "Waiting for you to approve" until it is answered; Deny lists the action under "Not allowed" with the note; Full access shows none; Grok restarts in the new mode on the same session (**automated**: `in_read_only_the_user_decides_what_an_acp_agent_asks_to_do`, `a_declined_request_is_refused_once_and_the_caller_hears_why`, `grok_starts_in_the_tasks_mode_and_restarts_when_it_changes`) |
| E8 | Agents survive a restart | Start an agent, quit and reopen Maple, then `agent_send` to the same agent ID; separately, quit while a background agent works and send the task a message | The agent resumes its own session with what it knew; a new agent gets the next number; an interrupted one shows "was interrupted" once and the model is told once (**automated**: `an_agent_carries_on_in_its_session_after_maple_restarts`, `a_turn_a_restart_cuts_short_is_reported_once`) |

## Computer use, MCP, ACP

| # | Scenario | How | Pass when |
|---|---|---|---|
| U1 | Built-in CUA | Enable it in Settings, ask a task to list open windows | The task sees the windows; the per-task switch works |
| U2 | Old computer-use settings | Start on settings saved by a build with the standalone driver | Its retired choice is dropped, and a saved `cua-driver` server neither starts nor blocks other saves (**automated**: `saved_choices_of_other_versions_or_retired_backends`, `a_cua_named_server_already_saved_does_not_block_other_saves`) |
| M1 | Custom stdio and HTTP MCP servers | Enable one of each on a task | Their tools are offered directly and run (**automated** for an HTTP server: `a_tasks_mcp_servers_give_the_model_their_tools`) |
| M2 | A server that cannot connect | Give a task a server whose command does not exist, then run it twice | The first run's notice names it, the second's does not; switching it on again fails with the reason (**automated**: `a_server_that_cannot_connect_is_reported_once_and_cannot_be_switched_on`) |
| A1 | ACP agent mode | A stdio ACP client: `session/new`, a tool prompt, `session/list`, `session/load`, cancel, `/compact` | No modes advertised, zero `session/request_permission` for tools, the trust chooser on an untrusted project, no task left by a session closed before its first prompt, and every turn on the model's catalog vision and context window, which `usage_update` reports (**automated**: `acp::tests`) |
| A2 | Proxy, `login`, `--version` | Run each mode | Each works as the README says |
| A4 | ACP client setup | Follow each Settings → ACP example in Zed, a JetBrains IDE, Paseo and T3 Code on a packaged build | Each lists the agent, starts a task in the open folder, and keeps working after an update (launcher paths **automated**: `acp::tests`) |

## Shared local host

Use the same isolated profile and exact binary for desktop and ACP. Avoid
`just run` and its wrappers, which [stop the host](../README.md#build-and-run)
before launching.

| # | Scenario | How | Pass when |
|---|---|---|---|
| H1 | Concurrent startup | Start desktop and ACP for the same profile together | One host owns the profile; both attach |
| H2 | Join a running task | Start a tool turn in one interface, load it in the other during streaming | The partial reply appears once; later text and tools follow |
| H3 | Detach and stop | Close the originating ACP pipe with desktop open; cancel from desktop; then close all clients | Detach preserves the run, cancel ends it, last-client exit shuts down the host |
| H4 | Profile/version mismatch | Connect another backend or build using the same state roots | A clear rejection; the active host is untouched |
| H5 | ACP steering | Call advertised `_session/steering` during a tool turn | The next model step receives the new instruction; idle `promptRequired` consumes nothing |
| H6 | Shared questions | Attach desktop and form-capable ACP, answer one question | First answer wins and the other interface dismisses it |

## Side models and the rest

| # | Scenario | How | Pass when |
|---|---|---|---|
| D1 | Tool and thinking summaries | Setting on; run a tool | One-line summaries appear and turn off with the setting |
| D2 | Image descriptions for text models | Attach an image on a text-only model | The description reaches the model |
| D3 | Compaction | A long task | The task compacts by itself before its window is full; the strip shows nothing about the context window except Compacting… while that runs (the strip's part is **automated**: `the_strip_shows_context_only_while_compacting`) |
| D4 | Plan meter | Settings > Usage on a Free account | The plan, percent used and reset date show, nothing else |
| D9 | Usage history | Settings > Usage on a Pro, Max or Team account | The plan card leads, as in D4, with credits used of the allowance and the pace; below it, the range's totals, daily chart, models, apps, months, requests and prices match the web Usage page for the same range; Load more adds requests; switching the range, Show and Split by redraws without a reload |
| D5 | Notifications | Finish a task and ask a question with the window in the background | Two notifications, none for permissions |
| D6 | Appearance, fonts, motion, Vim | Change each setting | Each applies live |
| D8 | Compaction after a switch to a smaller window | A long task on a large-window model, then a model whose window it exceeds | The task compacts before the next reply, summarized by the previous model (log line "summarized by"), and the reply comes from the new one (**automated**: `a_switch_to_a_smaller_window_compacts_with_the_previous_model`) |
| D7 | Tasks from a Goose build | Open the app on an account with tasks a Goose build saved | The app starts and runs new tasks; the old ones are not listed, since the Pi runtime reads no Goose-era data |


### Validate the TinyASR catalog

Point `MAPLE_TINYASR_PACKS` at the compressed recognition packs and voice
detector from the pinned upstream models directory. From `apps/maple-agent`,
run `cargo test --locked -p maple-agent-app --bin maple-agent audio::local::validate_dictation_packs -- --ignored --exact`.
This checks sizes and digests, loads each pack, and starts and finishes a
session for each decoder using silence. Check recognition quality separately
with speech samples.

### Dictation release checks on physical hardware

Record the build, OS, input device and driver, result and any audio dropouts.
Use a test account and non-sensitive prompts.

- On Apple Silicon, try built-in, Bluetooth with a profile change, and 24-bit USB. Deny microphone permission and retry after granting it.
- On Windows x64 and ARM64, change the WASAPI default and unplug a USB headset mid-sentence. Try a first download with Defender active.
- On Linux, exercise PipeWire, PulseAudio and ALSA, and inspect scripts in the language menu for missing glyphs.
- Dictate technical prompts for three to five minutes. Measure CPU, memory, real-time factor and last-word latency. Listen for missed sibilants and check punctuation.
- Try a minute of background audio and wrong-language input. Check peak memory and cancellation. Switch packs rapidly, then verify idle eviction after five to six minutes.
- Say an extra phrase immediately after Stop and Send. Verify no post-click speech is submitted. Unplug mid-sentence and verify a stream failure keeps the draft editable and suppresses sending.
