# Permission modes

Each task has a mode, set from the composer: a new task's `+` menu, or the
frame around a task's composer. It says what the task may do without asking.

| Mode | Runs without asking | Asks about |
| --- | --- | --- |
| Read only | Reads, searches, builds and tests | Everything else |
| Auto | Everything that doesn't look dangerous | What looks dangerous |
| Full access | Everything | Nothing |

A change applies from the task's next tool call, including during a run. While
a change is on its way to the computer, the composer starts nothing new: Send,
Steer, a skill and a queued message's send-now button wait, disabled, and Enter
keeps the draft, so no new message starts under the mode the change replaces.
A turn already running keeps the mode the computer has until the change lands.
Once the change lands, or is refused, send again. If its answer is lost on the
way back, as when the connection drops or the reply times out once the change
was sent, the computer may have made it: the chip shows whichever of the two
modes allows more, and the task starts nothing until Maple reads which mode the
task has. If another window changes the
mode at the same moment and the order of the two can't be told, the chip shows
the one that allows more until the computer next reports the task, so it never
shows less access than the task may have. A new task starts in the mode last
picked for a new task, and in Auto if none ever was. Tasks saved before modes
existed keep Full access, and so do tasks created over ACP, which has no
session modes.

Modes work the same on a [paired computer](remote-access.md). The computer that
runs the task judges its calls with its own account, and the computer you are
using shows the mode and the requests. Changing a remote task's mode needs that
computer to run a version that offers it; an older one keeps the task's mode
and asks to be updated. A new task started there opens in the mode that
computer gave it, with your message kept in the composer, so nothing runs in a
mode you did not see. Every window showing the task follows a change.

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
An ACP agent such as Grok Build runs in its own mode matching the task's, and
what it still asks to approve comes to this gate: full access allows it, Auto
asks the user, since the agent's own auto review already passed it on, and
Read only asks about what the classifier does not clear. See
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
