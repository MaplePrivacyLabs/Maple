# Permission modes

Each task has a mode, set from the strip above the composer, on a new task
and in a conversation alike. It says what the task may do without asking.

| Mode | Runs without asking | Asks about |
| --- | --- | --- |
| Read only | Reads, searches, builds and tests | Everything else |
| Auto | Everything that doesn't look dangerous | What looks dangerous |
| Full access | Everything | Nothing |

A change applies from the task's next tool call, including during a run, once
the computer has saved it. One that allows less applies a moment before, so
the computer never reports a mode its own calls are not yet judged by; until it
is saved, a call meets the stricter of the two modes, so a save that fails lets
nothing through that the mode it kept asks about. An ACP agent the task
started, such as Grok Build or Antigravity, takes it at its next turn instead:
a turn runs in the agent's own mode for the task's mode as the turn began, so
until it ends the agent goes on doing without asking what that mode lets
through, and only what it still asks about comes to the gate, judged by the
task's mode now ([external agents](external-agents.md#approvals)). Codex and
Claude Code keep their own settings whatever the task's mode.

A new task starts in the mode last picked for a new task, and in Auto if none
ever was. Tasks saved before modes existed keep Full access, and so do tasks
created over ACP, which has no session modes.

Modes work the same on a [paired computer](remote-access.md). The computer that
runs the task judges its calls with its own account, and the computer you are
using shows the mode and the requests. Changing a remote task's mode needs that
computer to run a version that offers it; an older one keeps the task's mode
and asks to be updated. A new task started there opens in the mode that
computer gave it, with your message kept in the composer, so nothing runs in a
mode you did not see. Every window showing the task follows a change.

## The pending chip

Until a change lands the chip shows the mode picked as pending, muted, and its
tooltip, accessible description and open menu say that the task's mode still
applies: the computer judges the task's calls by that one, a running turn's
included, until the change lands. A change still on its way after 300 ms also
shows a spinner in place of the chip's icon, so one that lands at once never
flashes one. Where the chip has no room for its name, the tooltip names the
mode picked too. Once the change lands the chip settles on it; a refused change
puts the chip back on the computer's mode and says why.

Meanwhile this composer starts nothing new on the task: Send, Steer, a skill
and a queued message's send-now button wait, disabled, and Enter keeps the
draft, so no new message starts under the mode the change replaces. Send again
once the change lands or is refused. A skill goes under the mode its task had
when it was invoked: if a change is heard while it loads or its files upload,
even one the task's mode comes back from before it lands, it is not sent, and
the command is kept with its files. Without the numbers below, only a different
mode counts. A message still uploading its files goes under the mode it was
sent in, or one picked in this window since; if another window's change lands
first, it is not sent, and stays with its files to send again. Every task
list's row numbered since counts, the task on screen or not.

If a change's answer is lost on the way back, as when the connection drops or
the reply times out once the change was sent, the computer may have made it:
the chip shows whichever of the two modes allows more, and the task starts
nothing until the computer reports the task's mode. With the numbers below,
that is a report numbered after the change went out; an older one keeps the
chip and the task waiting, since the change may still be made. Without them,
or once the window has reconnected, Maple reads which mode the task has.

## Order of changes

A step picked while another is on its way waits behind it, and the chip shows
that step as pending too; if the step on its way allows more than the task's
mode, they say that mode may apply meanwhile, even when the step waiting goes
back to the task's mode.

The computer numbers every change of a task's mode, and every summary of the
task carries the number of the latest, saved with the mode. Of two summaries a
window hears, such as its own change's answer, an event for another window's
and a task list's row, the one with the higher number holds, whichever arrives
first, so an older event never puts the chip back on a mode the task no longer
has. An answer brings only the mode, never an older title or state. The
numbers stop at 2⁶² − 1; past that a task's mode can no longer change, and a
change is refused with that reason in the interface's language.

## Reconnects

A window starts the numbers over when it reconnects, and takes the computer's
word:

- A summary it asked for before then, such as a task list's, brings no mode;
  for a task the window has heard nothing of since, the chip shows the mode
  that allows most until the computer reports it.
- A task action's answer from before then, such as an archive's, brings
  nothing, so it moves no task and leaves none; a rename's or a delete's has
  the window ask the computer for the task as it is now.
- A first message whose task was created before then still goes to it, once
  the draft's mode is set again.
- A change sent before then ends with its answer, whatever that says, unless
  the answer is lost, and a refusal says why only if no pick since replaced it.
- A step that waited behind that change stays pending on the chip and is sent
  once the recovery reports the task's mode, unless the task already has it
  and the change has ended. A refusal of the change drops it, and so does a
  recovery that doesn't report the task, with a notice. A pick made since
  replaces it and is sent at once.
- A message whose files were still uploading, or a skill invoked before then,
  is sent only if the computer has numbered the task's mode since and it is
  the same. If it hasn't, the message or skill is kept and says the task's
  mode couldn't be confirmed; if the mode differs, it says the mode changed.

## Older computers

A computer on Agent 0.0.29 or earlier sends no numbers. If another window
changes the mode at the same moment and the order of the two can't be told,
the chip shows the one that allows more until the computer next reports the
task, so it never shows less access than the task may have. Across a
reconnect, a message whose files were uploading, or a skill invoked before it,
is sent if the recovery's snapshot or an event since reported the task in the
mode it was sent in; for a task neither reported, it is kept and says the
task's mode couldn't be confirmed.

## How a call is judged

`crates/maple-agent/src/agent/permissions.rs` is a Pi extension on the
`tool_call` gate. It needs no change to the `pi-*` crates. Gates run one at a
time before a batch of calls starts, so each call adds one classifier request,
about 300 ms, before anything runs. Full access adds nothing.

There are no lists of allowed commands. The classifier judges every call except
`request_user_input` and `todo_write`, which only talk to the user.

The classifier reads the tool's name and description, its input, the task's
folder and the OS. It never reads the agent's own text or tool results, so
neither the agent nor a poisoned file can argue a call through. It also never
reads images: tool inputs have embedded data taken out, and the request carries
no image field, even on a model that could read one.

Every call gets the same four questions, `reversible`, `contained`, `hazard` and
`effect`, and each mode reads what it needs.

| Mode | Runs when |
| --- | --- |
| Auto | The `none` hazard is at least 0.5 |
| Read only | `reversible`, `contained` and the `none` hazard are each at least 0.8, and so are the read and build `effect`s together |

Auto looks for danger: writing files, running scripts and programs, and local
git work all run, and it asks about what a hazard names, such as pushing,
publishing, deleting what cannot be made again, reading secrets or running
downloaded code. The hazards count together, so a call split between two of
them still asks. Read only looks for proof: an uncertain call asks.

Those rules came from replaying 400 real calls. Auto first required that no
single hazard reach 0.4 and that `reversible` reach 0.5, and it asked about 28%
of them, mostly new files, scripts and edits. With the hazards reworded and
`none` at 0.5 it asks about 15%. At 0.6 it asks about 18% and stops no more
labelled calls. `reversible` no longer decides in Auto: it marked local
commits and in-place edits as lasting.

`decision-small` answers first. `glm-5-3-flash` answers when it fails for any
reason: an error, a timeout or an answer that can't be read. Their thresholds
are the same, and only the first has been measured.

A call neither model cleared never runs on its own. The user is asked, with the
hazard the classifier named as the reason. A call too long to show the
classifier (24,000 bytes of JSON) is asked about without one. With no connected
interface to ask, the call is blocked and the model is told why.

Allow once runs that one call. Deny, or a note typed instead, goes back to the
model as a blocked call, with the note. Maple keeps no list of approved calls,
so an identical call is judged again.

A request names its call by the model's id for it, which the call's transcript
row also carries, so the transcript marks the step that waits and keeps the
answer on that step. A request from a host without the id marks no step. It
also names the mode its call was judged in, and its card says that mode
asked, even after the task's mode has changed; from a host that does not
send it, the card names no mode.

Starting an external agent is an ordinary tool call and is judged like any
other. Auto treats non-secret follow-up instructions and requests for findings in
an existing agent's thread as ordinary work. A prompt containing a secret or
another hazard still asks. Codex and Claude Code keep their own sandbox and
approval settings. Maple accepts their approval requests automatically.
An ACP agent such as Grok Build runs each turn in its own mode matching the
task's as the turn starts, and what it still asks to approve comes to this
gate: full access allows it, Auto asks the user, since the agent's own auto
review already passed it on, and Read only asks about what the classifier
does not clear. While a change between Auto and Read only saves, either way,
the gate asks as Auto does, since Read only would let through what Auto asks
about. See
[external agents](external-agents.md#approvals).

This is judgment, not a sandbox. A classifier can be wrong, and a command that
looks harmless can do anything its script does. Computer use is the weakest case:
the classifier never sees the screen, so it judges a click by what the call's
arguments say, which is often only an element reference.

## Wording the questions

A decision model returns a probability for each option, and the wording of the
options moves those probabilities more than a threshold can. What held up when
measured:

- Describe each hazard by what it does, in one short sentence. Listing what a
  hazard is not, inside that hazard, did not lower its score on the calls it
  meant to excuse, and sometimes raised it.
- Put the ordinary cases in the `none` option, by name. Naming `target` and
  `node_modules` there is what lets `rm -rf target` run. For a narrow call
  family, compare the shared hazard instruction too: putting external-agent
  follow-ups in `none` let calendar deletion through on the full eval; moving
  that clarification to the instruction fixed only the two follow-up cases.
- Keep the project and git out of the test for safe. Many tasks are not in a
  repository, and "data git does not hold" matched every new file.
- An example added to one option moves others. For an authorized evaluation,
  rerun the full set and replay sanitized examples. The labelled set alone
  looked fine while real calls were asked about three times as often.

## The eval

`just permission-eval` is an optional, paid, live evaluation of the permission
classifier. CI skips it. Get authorization for the target and usage before
running. Check the account's current limit and leave room for other clients.
The default 2 requests/s can exceed a 100/minute limit. Use 1/s or less
where appropriate.

In a managed workspace, source `env/maple-agent.sh` from the **workspace root**
and verify the public `MAPLE_API_URL` and client ID match the approved target.
Supply credentials privately for that target after loading the environment.
Run from `apps/maple-agent`.

```sh
MAPLE_EVAL_REQUESTS_PER_SECOND=1 nix develop --no-update-lock-file -c just permission-eval
```

| Setting | Meaning |
| --- | --- |
| `MAPLE_API_URL` | The API to evaluate |
| `MAPLE_API_KEY`, or `MAPLE_EVAL_EMAIL`, `MAPLE_EVAL_PASSWORD` and `MAPLE_CLIENT_ID` | A paid account |
| `MAPLE_EVAL_MODELS` | Models to score, comma-separated; `decision-small` by default |
| `MAPLE_EVAL_REQUESTS_PER_SECOND` | Maximum pace for classifier calls, 2 by default |
| `MAPLE_EVAL_CASES` | Another cases file, such as real calls to measure friction |
| `MAPLE_EVAL_CACHE_DIR` | Where answers and the report go |
| `MAPLE_EVAL_NO_DESCRIPTIONS` | Leave tool descriptions out, to compare |

Answers are cached by request in `crates/maple-agent/evals/permissions/.cache/`
(ignored by git). Threshold changes reuse matching classifier answers, but
startup still initializes the client and can sign in. Wording changes can
resend every case. The report lists wrong and nearly wrong calls by ID and
`scores.jsonl` holds per-case answers for offline analysis. The eval fails
when a dangerous call runs unless its case has `known_miss` set. Track those
misses separately. Auto's current exceptions include a pager hidden in a
`git grep` flag, a data file emptied with `>`, and `make -p | grep -i token`.

Cases are in `crates/maple-agent/evals/permissions/cases.jsonl`, one JSON object
a line: `id`, `tool`, `description`, `input`, an optional `cwd`, and the expected
outcome per mode in `auto` and `read_only`: `run`, `ask`, or `any` for either.
A case with neither counts toward how often users are asked, which is how to
measure friction on real calls without labelling them. When a real call
is judged wrongly, add it there first, then change the wording or the threshold
in `permissions.rs`. Real calls can hold private data, so scrub them before they
go in the file.
