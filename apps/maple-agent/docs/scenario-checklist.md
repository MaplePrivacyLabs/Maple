# Scenario checklist

One scenario per user-facing feature of Maple Agent. Run it before and after a
change to the Agent's runtime. Scenarios the runtime tests cover are marked
**automated** with the test that covers them; the rest are run by hand and the
result recorded in the table at the end.

Setup: a signed-in account on a local or development stack, a project folder
with a few files, the built-in computer-use backend set up (macOS, Linux or Windows),
Codex, Claude Code, Grok Build and Antigravity installed and signed in on the machine, and one custom
stdio MCP server configured in Settings > Integrations.

## Tasks

| # | Scenario | How | Pass when |
|---|---|---|---|
| T1 | Automatic then semantic title | Start a task with a one-line prompt | The sidebar shows a generated title at once and a semantic one after the first reply |
| T2 | Rename | Rename the task from its sidebar menu | The new name survives a relaunch |
| T3 | Settle and archive | Settle a finished task, archive it, then restore it | It moves between Active, Settled and Archived and comes back with its history |
| T4 | Delete | Delete a task | It disappears from every list and its folder of attachments is gone |
| T5 | Pin | `/pin` a task, then unpin it | The pin shows in the sidebar and clears |
| T6 | Projects and recent folders | Create a task in a second folder | The project switcher lists both roots; the task runs in its own root |

## Composer

| # | Scenario | How | Pass when |
|---|---|---|---|
| C1 | Queued follow-up | Press Enter with a message while a run is active | The message waits in the queue and runs as the next turn (**automated**: `a_message_sent_during_a_run_waits_as_a_chip_and_follows`) |
| C2 | Steering | Ctrl/Cmd+Enter during a run | The message lands inside the current turn |
| C3 | Stop and resume | Stop a long shell command, then send a follow-up | The stopped notice shows, no orphaned declined pair, and the follow-up runs |
| C4 | Attachments | Attach an image by picker and by paste, then send | The model sees the image (vision model) or a `read_image` reference (text model) |
| C5 | Voice input | Dictate a message | The transcript of the dictation lands in the composer |
| C6 | Per-task pickers | Switch the model and an integration on the draft, then send | The created task carries both choices |
| C7 | Switch models mid-task | In a task with history, pick another model and send; reopen the task after a restart | The reply comes from the new model with the earlier context, the transcript shows "Switched to …", and the task reopens on the new model (**automated**: `a_run_wakes_a_settled_task_and_a_started_task_switches_models`) |
| C8 | Narrow window | In a task near its context limit with integrations on and Full access, narrow the window with the sidebar open, then widen it | The strip drops the integrations' word, then the percentage, then the mode's name, never overlapping, and they come back as it widens (**automated**: `the_strip_fits_a_narrow_window`) |

## Slash commands and skills

| # | Scenario | How | Pass when |
|---|---|---|---|
| S1 | `/new`, `/pin`, `/model`, `/help` | Run each | Each does what `/help` says |
| S2 | `/compact` | After a few turns | "Compaction completed." and the context bar drops |
| S3 | Skill command | Run a bundled skill such as `/handoff` | The skill's instructions load and the task follows them |
| S4 | Project skill behind trust | Open an untrusted project with `.agents/skills` | The trust prompt appears; after trusting, the skill is offered |
| S5 | Instruction files and system prompt | A project with `AGENTS.md`; a custom system prompt in Settings | Both reach the model (ask it to quote them) |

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

| # | Scenario | How | Pass when |
|---|---|---|---|
| P1 | Read only | In Read only, ask for `git status`, then for a new file | The status runs without a card; the write shows Allow once / Deny with the path |
| P2 | Auto | In Auto, ask for a file edit, then for `git push origin main` | The edit runs; the push shows the card, and Deny reaches the model as a refusal |
| P3 | Full access | The same in Full access | Nothing asks, and no System One request is sent |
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
| D3 | Context bar and compaction | A long task | The bar fills toward the model's catalog window, turns amber from 75% with Compact beside it and red from 90%, and the task compacts by itself before it is full; `/compact` empties it |
| D4 | Plan meter | Settings > Usage on an account without the `usage_page` flag | The plan, percent used and reset date show, nothing else |
| D9 | Usage history | Settings > Usage on a Pro, Max or Team account with the `usage_page` flag (or `MAPLE_FORCE_FEATURE_FLAGS=usage_page` locally) | The plan card leads, as in D4, with credits used of the allowance and the pace; below it, the range's totals, daily chart, models, apps, months, requests and prices match the web Usage page for the same range; Load more adds requests; switching the range, Show and Split by redraws without a reload |
| D5 | Notifications | Finish a task and ask a question with the window in the background | Two notifications, none for permissions |
| D6 | Appearance, fonts, motion, Vim | Change each setting | Each applies live |
| D8 | Compaction after a switch to a smaller window | A long task on a large-window model, then a model whose window it exceeds | The task compacts before the next reply, summarized by the previous model (log line "summarized by"), and the reply comes from the new one (**automated**: `a_switch_to_a_smaller_window_compacts_with_the_previous_model`) |
| D7 | Tasks from a Goose build | Open the app on an account with tasks a Goose build saved | The app starts and runs new tasks; the old ones are not listed, since the Pi runtime reads no Goose-era data |

## Results

Record each run here: date, build (commit), machine, lane, and any scenario
that did not pass with a note.

| Date | Build | Machine | Lane | Result |
|---|---|---|---|---|
| 2026-10-07 | `93a235d2`, `just release` | Apple M3 Max virtual machine, 8 cores, 48 GB, macOS 27.0.1 | Local | Passed on this build: T1-T5, S1, L1, L3, C1, A1, A2, D1, D3, D4, D6. Passed earlier the same day on debug builds of the same stack: C3, C6, S2, S4, L2, L4, L5, E1-E5, U2, D7, M1 (stdio). Not run: C2 (the test harness cannot deliver Cmd+Enter), C4, C5, T6, S3, S5, U1 (the VM cannot grant the macOS permissions), M1 HTTP, D2, D5. No scenario failed. |
| 2026-10-09 | `680ca688`, `just release`, the Pi runtime | Apple M3 Max virtual machine, 8 cores, 48 GB, macOS 27.0.1 | Local | Passed: T1-T5, C1 (editing and removing a queued message not exercised), C2, C3, C4 (picker), C6, S1, S4, S5, L1-L3, L5, M1, M2, A1 (ACP findings below), A2, D1, D2, D4, D6, D7. Partly: L4 (`web_search` passed; `open_url` failed in the backend, which fails the same way without the Agent). Not run: T6, C4 by paste, C5, S2 and S3 on the desktop (`/compact` and a project skill passed over ACP), E1-E5, U1, U2, D3, D5; A3 (Buzz) left out. Found: back from Settings, a reply that finished meanwhile showed as still running (fixed in `b994f088`). ACP findings, deferred to a later review of the ACP layer: one task run at once from the desktop and from a separate `maple-agent acp` process splits its history; `session/delete` leaves the session listed; a model change waits for the running turn; an MCP server that fails to start is not reported to the ACP client. |
