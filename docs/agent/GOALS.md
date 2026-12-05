---
description: "Goals: giving the agent an objective it keeps working toward, and deciding when it may stop."
---

# Goals

A goal is an objective the agent works toward across turns, together with the rules for deciding
when that work may stop. Set one with `/goal` in the TUI or `--goal` headless.

```
/goal make the migration idempotent
done when:
- running it twice is a no-op
- cargo test passes
```

`/goal <objective>` only records the goal: nothing runs until you send a message, and the next
typed message starts the first round. `/goal resume` likewise says `send a message to continue`. On
the direct Anthropic route `/goal` and `/loop` are refused up front (see below).

Automatic headless goals and `--loop` currently require a compatible non-native
history route (for example an OpenRouter profile). Native Anthropic replay does
not yet have an automatic-round publication owner, so those paths refuse before
running the goal. Ordinary native `-p` prompts remain available. Select an
appropriate configured provider/profile explicitly for headless goal work:

```bash
mini-agent --provider openrouter -p --goal "make the migration idempotent" \
  --goal-done "running it twice is a no-op" \
  --goal-check "cargo test"
```

With `-p`, `--goal` needs no positional prompt: the objective is sent as the first-round prompt
(`--goal-resume` alone sends "Continue working toward the goal.").

## How it runs

A goal advances in **rounds**. One round is one agent run followed by one gate evaluation that
decides whether to keep going, and prints why:

```
goal: not yet (round 2) — Verification failed, so the goal is not met yet:
cargo test failed: test migrate::twice ... FAILED
```

The objective lives outside the conversation, so compaction cannot lose it, and it is restated into
every compaction summary. Each round starts with a fresh turn and token budget, so one runaway round
is still bounded the way any single turn is, while the goal's own bounds cover the objective.

`--no-session` keeps the same live round history and usage accounting while the
process runs; it skips disk persistence. A failed session save does not append or
charge an already recorded round again when saving is retried.

You are not locked out while a goal runs. Typing a message is a normal turn; the gate simply
evaluates at its end. Pressing Esc stops the current round but leaves the goal active: the next
message you send continues it (`goal: interrupted — still active`), and `/goal pause` parks it. The
status line marks such an armed goal `idle`, and a second interrupt with no round settled in between
parks it for you (`/goal resume` to continue). The TUI interrupt notice and the headless stderr line (after
SIGINT) both say the goal stays active and name `/goal pause`; headless continues it with `--goal-resume`.
While a round runs, `/goal status`, `/goal pause`, `/goal bounds` and `/goal check` work; `/goal
clear`, `resume`, `reopen` and a new objective wait until you press Esc or pause first. A pause
lets the running round finish, and its cost is still counted. A goal that is already parked keeps
its status and reason when you pause it again.

A round that hits `max_agent_turns` or `turn_token_budget` is counted as an ordinary round, not as
a failed run; only genuine provider or run errors feed the "consecutive agent runs failed" pause.
The gate's instruction for the next round is built from the round that just ended; the previous
round's failure, stop reason or question is never replayed.

## When the agent may stop

Claiming completion starts verification rather than ending the goal.

1. **Open todo items** veto a completion claim.
2. **Commands** decide next. `--goal-check` and `/goal check` commands must exit zero, and the
   configured `verify_command` also runs when the round did not trigger it. A completion claim from
   a round that touched nothing still runs it, because the edits it takes credit for may have landed
   earlier.
3. **A judge model** reviews last. It can withhold completion but can never overturn a command that
   exited zero.

A check that times out (`verify_timeout_secs`, default 300 s, which bounds every goal check and
`verify_command`) or cannot start is not reported to the agent as a failed verification. The
second such result in a row parks the goal as `paused (a goal check could not run to completion)`
and names the setting to raise. A round that changed nothing does not rerun the checks: the last
result stands until something is edited.

By default checks run only when the agent claims to be finished. With `/goal bounds
check_every_round=true` (or `[goal] check_every_round = true`) they also run at the end of every
round and their output goes into the next one, so a broken test is reported while the agent is still
working on it rather than at the end. Completion is gated by the same checks either way.

With no checks configured the only evidence is the model's own account, and `/goal status` says so:

```
verification: self-report only (add /goal check <command> to verify)
```

`/goal status` also lists the last ten rounds, one line each. A round evaluated twice — for example
because you interrupted its verification, which does not count the round — shows both attempts:

```
recent rounds:
  round 1 attempt 1: not yet (round 1) — the migration is missing
  round 2 attempt 1: interrupted
  round 2 attempt 2: met after 2 round(s) — checks passed
```

A completion that no command proved is labelled:

```
note: completion was not proved by any command
```

## The judge

The judge is whatever model you name. Another family, the same one, smaller, larger, or identical to
the agent's own, on any provider. There is no assumed relationship and no built-in list.

```toml
goal_judge_model = "cheap_judge"

[quick_models.cheap_judge]
provider = "anthropic"
model = "claude-haiku-4-5-20251001"
```

Resolution order is `goal_judge_model`, then a `quick_models` entry named `goal_judge`, then your
session's own model in a fresh context. That last fallback means a single-model setup still gets a
second opinion from something that did not just do the work — weaker than a distinct model, and
`/goal status` labels it as such. `[goal] judge = "off"` turns the tier off.

The judge gets no tools and no workspace: only the objective, a bounded tail of the conversation
(the newest 24 KiB; tool results keep both their start and their end, and the `goal_report` claim
is shown whole), the files the session's mutating tool calls named, the agent's recent reports
(labelled as its own account), and the result of any checks the harness ran that round, all fenced
as untrusted data. If it cannot be
reached, the goal keeps working rather than completing or ending; three consecutive failures on
completion claims park the goal so an outage cannot pass for verification.

The judge's tokens are the goal's tokens: `/goal status`, the headless `goal` object and the
`max_tokens` bound count them alongside the agent's, whichever provider the judge is on. In the
terminal and headless runs they are also charged to the session's token and cost counters at the
judge model's own prices (its `quick_models` entry, else the model catalog; the session's prices
when it judges with the session model). If no price is known for the judge model, its tokens are
added without cost, the first such call says so, and `/goal status` shows how many judge tokens the
session cost leaves out.

Context compaction that runs during a round is the round's spend too: its summarizer tokens count
toward the goal's total and `max_tokens` bound in the terminal, headless runs and ACP, and are
charged to the session at the session model's prices.

## Statuses

| Status | Meaning |
| ------ | ------- |
| `active` | Being worked on. |
| `awaiting user` | The agent asked you something. Answer it and the goal resumes. |
| `blocked` | The same blocker survived several rounds with no progress, or a refusal only you can lift (for example `[subagents] allow_write = true` for a write persona) was hit: the goal parks at once and names the setting; change it, then `/goal resume`. |
| `paused` | Parked, by the harness or by you. `/goal status` says why. |
| `budget limited` | Rounds, tokens, or time ran out. Raise a bound with `/goal bounds max_rounds=<n>` (which also resumes it), or `/goal resume` to buy one more round. |
| `met` | Reached, and verified as deeply as you configured. |
| `impossible` | Cannot be satisfied as written. `/goal reopen` to try again. |

Only `met` and `impossible` are final. Everything else resumes. Setting a new goal over an
unfinished one is refused rather than done silently: its rounds, verdicts, and reports are the
record of the work so far.

## Bounds

Bounds are enforced by the harness, not by asking the model to behave.

```toml
[goal]
max_rounds = 50
no_progress_rounds = 3
blocked_rounds = 3
```

Raise one mid-flight with `/goal bounds max_rounds=100`, which also re-arms a goal that stopped on
it; `/goal bounds` alone lists every bound with what has been used. `/goal resume` on a goal whose
bound is still used up says so and buys a single round. A zero `max_tokens` or `max_active_secs`
removes the bound; a zero `wrap_up_max_agent_turns` makes the round bound exact. When a bound is exhausted the agent gets one short wrap-up round to land what it has, rather
than being cut off mid-edit or allowed to start something new.

A round counts as having changed the workspace only through tools that can change it: filing a `goal_report`, updating the todo list, writing memory or calling `task` does not, though the file and shell calls a `task` child makes do. So `blocked_rounds` consecutive blocked reports stop the goal as blocked, and a judge that stays unavailable for three rounds on a `met` or an `impossible` claim parks it as judge-unavailable. The judge's last unquoted `VERDICT:` line is the one that counts.

Time spent waiting on a permission prompt does not count: the budget measures how long the agent
worked, not how long you took to answer.

A goal never changes your security mode, permission allowlist, or sandbox policy. It decides when
the agent may stop, never what it may do.

## Headless use

In `-p` mode the run continues until the goal stops, and the exit code says why: `0` met, `20`
impossible, `21` blocked, `22` awaiting you, `23` paused, `24` budget limited. `--output json` adds
a `goal` object with the status, rounds, tokens, and the evidence behind the verdict, so a CI job can
branch without parsing prose.

`mini-agent -p --continue --goal-resume` resumes the session's parked goal (a budget limited,
paused or blocked one; `--goal-max-rounds` then sets its new bound). With `--continue` and a
prompt, a goal in `awaiting user` resumes and the prompt is the answer. The JSON `goal` object also
carries `status_code` (snake_case), `paused_reason` and `max_rounds`.

`--no-tools` and `--goal` are incompatible: the agent could never report progress, so every round
would look like a stall.

## Records

Each gate evaluation writes one JSON record under `state/goals/<goal-id>/round-NNNN.json` with what
was checked and what was concluded. A second evaluation of the same round (after an interrupt)
writes `round-NNNN-a2.json` rather than replacing the first. Exports carry the objective too.

## Limitations

- A judge reading a transcript is not proof. Configure a check for anything that matters.
- Restart mode carries a harness-built summary, not the full conversation. Prefer the default
  `continue` unless you want each round to start clean.
- One goal per session.

## `--loop` is a goal preset

`--loop` and `/loop` set a goal rather than running their own engine. The loop
prompt becomes the objective, `--loop-run` becomes a check that runs every round,
and `--loop-plan` becomes a context file that is re-read into every round so the
agent's own edits to it are seen.

Two differences follow from the fold and are deliberate:

- `--loop-max N` runs exactly N rounds. A goal set with `/goal` adds one bounded
  wrap-up round when its budget runs out; a loop does not, because an iteration
  cap has always meant what it says.
- A loop can finish early. If the agent reports the objective met and the
  validator passes, the goal is met and the remaining iterations are not run.
  With `--loop-run`, nothing weaker ends it: a claim the validator rejects never
  shortens a loop. Without one there is nothing to prove the claim, so a
  self-reported completion does end the loop — and says so, labelled as
  self-reported.
- A loop does not call a second model unless you configured one. Set
  `[goal] judge` or `goal_judge_model` if you want completion claims reviewed.

## In an editor

An ACP client sets a goal through `_meta.goal` on a `session/prompt` request:

```json
{"goal": {"objective": "retire the legacy exporter",
          "criteria": ["no callers remain"],
          "replace": false}}
```

`{"clear": true}` drops the goal. Those four fields are the whole schema, and
anything else is refused: checks, the judge and the bounds come from this
installation's configuration, never from the client, so an editor cannot
configure a gate and cannot switch one off. The goal is applied only after the
prompt is admitted: a prompt rejected because the session already has an active
turn leaves that turn's goal untouched.

One prompt is one round. The client sends the next prompt to run the next
round, which is how an editor already works. The gate's instruction for that round (a failing
check's output, the judge's assessment) is carried to the next prompt as a non-persisted turn
directive. A goal that asked a question resumes when the answer is sent, and a `session/cancel`
during verification stops the running check. `/goal` accepts `status`, `pause`, `resume`, `reopen`,
`clear`, `bounds` and `check` as in the terminal. Both surfaces share one parser: a verb counts only
when it stands alone, and any other single word (a mistyped verb) is refused instead of becoming
an objective. Each round's decision comes back
as a thought chunk and as `_meta.goal`, carrying the status, the round, whether
a command proved the verdict, and what the evidence was.
