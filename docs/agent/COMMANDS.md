---
description: "Complete reference of mini-agent slash commands, keyboard shortcuts, and input prefixes for the terminal UI."
---

# Slash Commands

For ad hoc main-agent instructions, use `--system-prompt <text|@file>` or
`--append-system-prompt <text|@file>` at launch. See [system instructions](CONFIG.md#ad-hoc-system-instructions)
for retained safety/tool guidance, file limits and placement.

For shell flag completion outside the TUI, run `mini-agent --completions <shell>`
with `bash`, `zsh`, `fish`, or `powershell`. This exclusive local command prints the installed
binary's completion script and exits. See [installation instructions](GET_STARTED.md#shell-completions).

All slash commands are available from the TUI input prompt. Commands with a
fixed set of arguments open a second picker after the command is selected.
Press `Tab` after an exact or partially completed command (including pasted or
history-recalled input) to show and filter every valid choice. Commands whose
argument is free-form print their dedicated usage when it is omitted.
In an argument picker, `Enter` fills the highlighted value into the input and a
second `Enter` runs the command (the picker's hint line says "enter to fill, enter
again to run"; the `/model` picker's header says the same); `Tab` fills it too
and keeps editing. This two-step contract is deliberate (pinned by the picker test
`argument_enter_and_tab_select_without_submitting`): a value pick never runs a
command, such as a model switch, in the same key event. `/undo` is the one
exception and runs on `Enter`. Typing a space after an exact free-form command
such as `/add` closes command completion and starts ordinary argument entry.

While the main agent is running, `/help` (including `/help keys`), bare `/model`,
`/sessions`, `/sessions --all`, bare `/sandbox`, `/jobs` and `/tasks` remain available as views. Busy session
listing is a bounded text catalogue; it does not open a resume picker, create storage,
or repair file permissions. Model switches and session load/delete selectors wait until
the active turn settles. These views do not warm a model, save the session, or advance a
queued goal. Existing `/queue`, `/btw`, and loop/goal stop controls retain their behavior.
Every [`/cron`](#cron) verb also works while busy; a schedule only fires once the TUI is idle.

The default footer keeps shared todo progress (`todo:<done>/<total>`) and queued inputs
(`queue:<n>`) visible when nonempty, subject to the usual whole-item width priorities.
Completed and cancelled todos count as done; a temporarily locked store displays `todo:?`.
A custom `[statusline]` that does not place `queue` still shows `queue:<n>` while inputs
are queued, appended to the first line; nothing is added when the queue is empty.

## Session

| Command | Description |
| ------- | ----------- |
| `/clear` | Clear the current session (all messages, tokens, compactions) and persist the change immediately. |
| `/new` | Alias for `/clear`. |
| `/undo` | Remove the last user turn, including its tool calls/results and assistant responses, persisting both the shorter history and its redo point immediately. An explicit `!command` interaction is one user turn. The working tree is never touched. |
| `/undo stash` | Same as `/undo`, then `git stash` the working tree. There is no interactive prompt; stashing only happens when asked for explicitly. |
| `/redo` | Restore whatever the most recent `/undo` or `/rewind` removed and persist the restored history immediately. |
| `/rewind` | Pick an earlier user turn, confirm, and put its input back in the editor. Shell turns are labeled `[shell]` and restore only `!command`, without captured output. `/redo` restores the removed transcript. The picker opens on the newest turn (at most 50 rows are shown); type to filter by text, PgUp/PgDn/Home/End move, Backspace edits the filter. |
| `/retry` | Load the last user message into the input editor for editing. |
| `/copy [N]` | Copy the last assistant reply to the clipboard, or only its Nth fenced code block (1-based; `~~~` and longer fences count). Uses the same clipboard path as a mouse selection (locally the platform tool, else an OSC 52 request that the terminal cannot confirm; over SSH OSC 52 first, and inside tmux `tmux load-buffer -w` then a passthrough OSC 52; `MINI_AGENT_CLIPBOARD=auto|osc52|helper|tmux` overrides the choice, and a payload too large for one OSC 52 request is refused with a message) and the same 4 MiB cap: a larger reply is not copied and the error says so, so use `/copy N` for one block or `/export`. The outcome and byte count, or why nothing was copied, is always shown. |
| `/quit` | Exit mini-agent. |
| `/exit` | Alias for `/quit`. |
| `/sessions` | Open the recent-session picker, filtered to the captured current workspace. The picker opens at once showing `loading sessions…` while the catalogue is read off the UI task; a query typed meanwhile filters the rows when they arrive, and a listing error is shown inside the picker. Type to filter; rows show title, relative time, workspace, and message count. Tab toggles All workspaces; Enter resumes the exact selected record after a fresh private reload, and Esc cancels. Up to 100 rows are shown within bounded directory/file budgets. Names win over generated titles and first-user-message fallback. |
| `/sessions --all` | Open the picker with All workspaces explicitly selected. Choosing foreign history creates a fresh session in the current workspace; foreign approvals and hidden redo are removed. |
| `/sessions <id-or-name>` | Load a session: an exact ID or exact case-insensitive name wins, otherwise a unique ID prefix or name substring. A same-workspace session another process owns is forked under a new ID. Foreign history always forks into the current workspace without foreign approvals or hidden redo. |
| `/sessions delete <id-or-name>` | Delete a saved session using the same selection rules. The active session cannot be deleted; load another session first. |
| `/fork [n]` | Branch into a new session named `<name> (fork)` and switch to it. Without `n`, keep the current history. With `n`, use the one-based user-turn numbering shown by `/rewind`, keeping that input (including ordered media) and dropping its answer and later turns. The source file stays unchanged. |
| `/rename <name>` | Rename the current session. |
| `/history [n\|text]` | Show global chat history across sessions: the last `n` entries (default 10, at most 1,000), or the newest 50 entries containing `text` (case-insensitive). `Ctrl+R` searches interactively. |
| `/export [file]` | Export the current session to a standalone HTML page (default `mini-agent-session-<id>.html`), Markdown with `.md`, or JSONL with `.jsonl`. Quote a file name that contains spaces. Markdown writes user and assistant messages as Markdown (headings, lists, tables and code blocks survive) with raw HTML shown as text and links to unsafe schemes turned into literal text, a note per compaction saying how many messages it summarised and where its `.precompact-<n>.jsonl` sidecar is, and keeps fenced blocks for tool arguments; each tool result shows at most 16 KiB with an omission notice and any recorded full-output path. Export does not read that path and refuses to overwrite an existing file. Markdown is a readable transcript; use JSONL for `/import`. Requires the `export` feature (default-on). |
| `/import <file>` | Import a session from a versioned mini-agent JSONL export (or a native session JSON document), save it, and load it. Schema markers select the format deterministically; imports accept the same 100,000 messages as a saved session and up to 48 MiB of JSONL (the 32 MiB session-snapshot cap plus framing), so any saved session can be exported and re-imported, and external native files cannot inject a hidden redo snapshot. Requires the `export` feature. |
| `/share` | Show what sharing would publish: the HTML export's size, how many tool outputs it contains (tool output can include file contents and secrets such as `.env` values), and that a secret gist is readable by anyone with the link. Nothing is uploaded. |
| `/share confirm` | Upload the HTML export as a secret GitHub gist and print the URL. The upload gives up after 10 seconds connecting or 30 seconds in total. The credential is `GITHUB_TOKEN`, then `GH_TOKEN`, then the GitHub CLI's stored login (`gh auth token`); the reply says which source was used. The gist id is saved in the session, so a second `/share confirm` updates the same gist (a gist deleted elsewhere is recreated). Requires the `export` feature. |
| `/unshare` | Delete the session's shared gist and forget its id (a gist that is already gone counts as deleted). Uses the same credential sources as `/share confirm`. |
| `/queue` | List input queued while the agent is busy (same as `/queue ls`). Interrupting or failing the main run drops queued inputs and reports how many were dropped. |
| `/jobs` | List this session's retained background job IDs, command summaries, statuses and exit codes; captured output is not included. Works while the main agent runs. |
| `/notices` | Print the last 20 status-line notices (copy confirmations, `/expand` errors, "opening <url>"). The status line shows a notice for a few seconds and truncates it; error notices are also written to the transcript. |
| `/jobs stop <job-id>` | Request cancellation of that exact owned job. `stopping` is a request, not proof of cleanup; the record stays owned until its process family settles. Works while busy. |
| `/queue clear` | Empty the queue. |
| `/queue pop` | Remove the last queued input. |
| `/welcome` | Show the welcome/onboarding screen. |
| `/tutorial` | Alias for `/welcome`. |
| `/tutor` | Open the full getting-started guide in `less`, or print it when no pager is available. |

Use `mini-agent -c --fork-session` to continue the latest saved session under a new
ID, or combine `--fork-session` with `--session <id-or-name>` or `--resume`.
The branch is saved even before a new model turn; `--name` overrides its generated
name. CLI forking requires a saved-session selection and conflicts with `--no-session`.
In an ephemeral TUI, `/fork` switches the in-memory branch without writing a file.

Forking requires a settled conversation. Branches retain recorded usage and budget
uncertainty, so branching cannot reset spending limits. Explicit branches discard
session approvals and hidden redo; runtime ownership is fresh. Forking does not
change files in the working tree.

HTML exports treat every session field as untrusted. Raw HTML is displayed as escaped text;
assistant Markdown keeps normal formatting, HTTP(S)/`mailto:` or relative links, and HTTPS images,
while executable/active schemes, non-HTTPS images, and tags are removed. The page also carries a
restrictive Content Security Policy as defense in depth. JSONL exports preserve the original text
and, for newly recorded tool interactions, the correlated tool-call name, arguments, identifier,
and bounded tool result used to resume the model conversation. Older exports without those optional
fields remain importable and replay their tool records as labeled transcript text. The JSONL header
also carries the session's token and cost totals and its context window. Version 2 additionally
preserves compaction records, generated titles and provider-native tool-call reasoning/provenance;
`/import` accepts older version-1 exports too. Replay metadata must correspond to the visible
transcript. Permission grants and concealed undo/redo history are never accepted from an import.
A goal travels as its objective, criteria, status and progress; `/import` restores it. An imported goal takes its
checks, judge and bounds from the importing installation, never from the file, and a status this
build does not know parks it.

## Provider & Model

| Command | Description |
| ------- | ----------- |
| `/provider` | Show the current provider and usage; press `Tab` to list providers. |
| `/provider <name>` | Switch to a different provider. |
| `/model` | Show the current model. From the command picker, Enter on `/model` opens the model picker: Tab switches between quick aliases and the provider's models, and the current model is marked `(current)`. |
| `/model <alias\|id>` | Switch model: a `[quick_models]` alias first (which may also switch provider and pricing), otherwise a raw model id on the current provider. Raw ids resolve pricing from the live listing, baked catalog, then a matching quick model, as at startup. Unknown prices reset both rates to zero and show a yellow note explaining that costs are not tracked. Switching to a catalog text-only model shows a notice when the conversation holds images: requests carry a text placeholder instead of each image (the saved session keeps them). |
| `/models` | List quick models and the provider's available models. |
| `/models refresh` | Re-fetch the provider's model list (also retries a listing that failed recently). |
| `/models catalog-refresh` | Fetch the latest model catalog (context windows, output limits, prices, long-context tiers) from models.dev into the user cache; it overlays the embedded snapshot from the next start. `/models` shows which catalog is in use and its age. |
| `/models <name>` | Same as `/model <name>`, kept for compatibility. |
| `/models-add <name> <provider> <model>` | Save a new quick model to the config file. |
| `/login openai [new\|<number>]` | Sign in to a ChatGPT subscription in the browser. `new` registers another account or workspace; a number reauthorizes a registration listed by `/provider`. See [PROVIDERS.md](PROVIDERS.md). |
| `/login copilot` | Run the GitHub Copilot device authorization (one account per GitHub host). `/login anthropic` explains why no Anthropic subscription login exists. A running turn must finish first. |
| `/logout openai\|copilot` | Revoke (where supported) and clear the saved login for that provider. |

## Context Files

| Command | Description |
| ------- | ----------- |
| `/add` | List files currently added to context (with sizes), numbered from 1: files first, then pending media. |
| `/add <path>...` | Add one or more files to the agent's context (absolute or relative paths). Quote a path that contains spaces (`/add "my notes.md" src/lib.rs`). |
| `/drop <number\|path>...` | Remove files or pending media from the agent's context. A number is the one-based position shown by `/add` (files, then media); all numbers are resolved against the list as shown before anything is removed. Use `./3` for a file literally named `3`. |
| `/drop-all` | Remove all added files from the agent's context. |

After `/add `, Tab opens captured-workspace file completion for the current unquoted operand.
Enter selects one quoted literal path and leaves the draft in the editor; it does not submit
a prompt. `$`, `@`, and shell punctuation in a selected name remain literal. Existing quoted
operands are retained; an unfinished quote or Unix escape is left for manual editing.
This picker lists workspace files, rather than MCP resources.

Files added with `/add` are included alongside the conversation in each request,
useful for giving the agent reference documentation or code without cluttering
the chat directly.

## Initialization

| Command | Description |
| ------- | ----------- |
| `/init` | Create an AGENTS.md file for the current project by delegating to the agent. |
| `/init force` | Overwrite the existing AGENTS.md if one already exists. |

Requires a `code` prompt to be configured (run `/regen-prompts` to restore
built-in prompts, or create a custom `code.md` prompt).

## Security

| Command | Description |
| ------- | ----------- |
| `/mode` | Pick a security mode. In the TUI, accepting `/mode` from completion (Tab, or Enter on the full name) opens a picker listing every mode with a one-line description, the current mode highlighted and marked `(current)`; choosing one inserts `/mode <name>` for Enter to apply. Submitting a bare `/mode` (or running without a permission system) prints the current mode and the same described list as text. |
| `/mode standard` | Allow path tools within CWD, ask for external paths and for writes to `.git/config` or `.git/hooks`. Config rules apply. |
| `/mode restrictive` | Ask for every operation. Config rules skipped. |
| `/mode readonly` | Allow reads only; deny writes, edits, shell, and everything else. Approving a plan preserves this read-only ceiling. |
| `/mode planwrite` | Read-only except for the built-in, workspace-contained plan-file write exception. |
| `/mode guarded` | Allow reads; ask for writes, edits, shell, and everything else. Config rules apply. |
| `/mode yolo` | Allow everything; ask for destructive shell commands. Config rules apply. |
| `/permissions` | Open the approval-mode picker. |
| `/permissions auto` | Auto-approve workspace-safe operations; equivalent to `/mode standard`. `auto-approval` is accepted as an alias. |
| `/permissions manual` | Ask before every operation; equivalent to `/mode restrictive`. `manual-approval` is accepted as an alias. |
| `/permissions rules` | List this project's persisted `(p)`/`(r)`/`(d)` approvals (see `persist_project_approvals` in CONFIG.md) plus the configured allow/ask/deny rules and built-ins. |
| `/permissions forget <n\|all>` | Remove persisted project approval `n` (from `/permissions rules`) or all of them, in the store and in the running session. |
| `/permissions session` | Numbered list of the grants the running session auto-allows (prefix, folder, workspace-edit, exact and web-origin grants), restored on `--resume`. |
| `/permissions revoke <n\|all>` | Remove session grant `n` (or all); the checker is rebuilt and the session saved, so the next matching call asks again. |
| `/permissions yolo` | Allow everything except destructive shell commands, which still ask; equivalent to `/mode yolo`. |
| `/mode accept` | Alias for `/mode standard`, matching `default_permission_mode`. |
| `/sandbox` | Show the current ordinary command filesystem profile and describe `workspace`, `host-read` and `host-full`. Works while the agent runs. |
| `/sandbox <profile>` | Switch this idle session's profile and rebuild its agent, without saving config. Active turns, background tasks and commands must settle first. Profiles never widen the JS worker; see [CONFIG.md](CONFIG.md) (`sandbox-profile`). |
| `/sandbox network <deny\|allowlist\|allow>` | Switch this idle session's shell network policy and rebuild its agent, without saving config; refused above a managed `max_network` ceiling and while commands run. `allowlist` asks per host. Bare `/sandbox` also lists hosts the allowlist proxy recently refused. |

Prompts can set the security mode automatically via `%%mode=<mode>` on
the first line. When a prompt with `%%mode=last_user_mode` is activated,
the mode reverts to whatever was last set explicitly by `/mode`, Shift+Tab, or
startup config. See Prompts & Themes below.

## Hooks

Requires the `hooks` feature (default-on; absent in lite/no-default builds; see [CONFIG.md](CONFIG.md#hooks)).

| Command | Description |
| ------- | ----------- |
| `/hooks` | Show whether a hook dispatcher is installed and, if so, each configured event with its handler count. |

Run `mini-agent --hooks-test <tool> [--hooks-test-input <json>]` from the
shell (not a slash command) to dry-run `PreToolUse` hooks for a tool without
starting a session or making a model call. See
[CONFIG.md](CONFIG.md#hooks) for the full hooks configuration reference.

## Prompts & Themes

| Command | Description |
| ------- | ----------- |
| `/prompt` | List available prompts. |
| `/prompt <name>` | Activate a named prompt. Also applies `%%mode=` and `%%agent=` header directives when present (see below). |
| `/prompt default` | Clear the active prompt. |
| `/agent` | List main-agent personas resolved for the active workspace. |
| `/agent herdr` | [Coordinate native tasks and interactive Herdr workers](SUBAGENTS.md#coordinate-workers-with-herdr) from the main agent. |
| `/agent <name>` | Apply a persona to the main loop and activate its optional `mode:` prompt. The confirmation states that only the persona prompt changes (and the security mode, when its prompt mode sets one); the tool set is unchanged. |
| `/agent default` | Clear the active main-agent persona. |

Prompts may start with contiguous `%%mode=<mode>` and `%%agent=<name>`
directives in either order. They automatically switch the security mode and
main-agent persona when activated. Valid security modes:
`standard`, `restrictive`, `readonly`, `planwrite`, `guarded`, `yolo`. Use
`%%mode=last_user_mode` to restore the mode the user last set via `/mode`
or startup config; `%%agent=default` clears the persona. Directive lines are
stripped before the prompt reaches the agent. Project prompt directives and
project persona definitions require the existing project-config trust binding.

Example `ask.md`:
```markdown
%%mode=readonly

## Read-Only Mode

You are in read-only mode. Only read files and explore.
```
| `/theme` | List available themes. |
| `/theme <name>` | Activate a named theme. |
| `/theme default` | Clear the active theme (use config colors). |
| `/regen-prompts` | Restore built-in prompts to the prompts directory. |
| `/regen-themes` | Restore built-in themes to the themes directory. |

A theme must contain valid JSON before `/theme <name>` changes the active or
saved choice. Invalid JSON reports the parse error with its line and column,
leaving the previous theme active. If a saved theme is broken or unavailable
at startup, mini-agent reports the problem and uses config colors; fixing the
file restores that saved choice on the next start. Unreadable prompt and theme
files are skipped with a warning containing their path and read error.

## Conversation

| Command | Description |
| ------- | ----------- |
| `/cost` | Show recorded session spend by requested provider/model and token category, today in UTC and all-time private ledger observations. A bounded read-only query; legacy estimates and incomplete/unpriced observations are labeled. Totals read `uncached input / cached / cache write / output`; a `Rate limits` section shows the latest provider rate-limit and plan-window headers with a warning below 10% remaining. See [COST_TRACKING.md](COST_TRACKING.md). |
| `/compress [instructions]` | Compress conversation history to free context window space. The summarizer receives the history, the previous summary and your instructions in fenced sections; closing tags of those fences inside the text (such as `</message>` or `</transcript>` in a tool result) are neutralized with U+2060 WORD JOINER, and the summarizer is told the fenced history is data, not instructions. |
| `/compact [instructions]` | Alias for `/compress`; after a manual compaction, show the active summary. |
| `/compact show` | Show the active saved summary without making a provider request or changing session history. Imported file-request metadata remains untrusted historical data. |
| `/compact undo` | Restore the transcript the newest compaction replaced from its `.precompact-<n>.jsonl` sidecar and drop that compaction record. Not available on native Anthropic sessions or while a turn runs; rewind checkpoints of the summarized turns stay retired. |
| `/context` | Inspect the captured preamble, conversation and retained tool-result estimates, registered tool metadata, compaction state and next-request pruning projection. Works during a turn; makes no model request and does not change or save the session. |
| `/doctor` | Show bounded build, config/key source, provider/pricing, cached sandbox/JS/integration and terminal metadata. Works during a turn, without starting an agent or saving history. |
| `/top`, `/bottom` | Scroll the transcript to its start or end. A key-independent fallback for terminals without Home/End or PageUp/PageDown; they print nothing and work while a turn runs. |
| `/editsys` | Show the current edit system mode (similarity or hashedit). |
| `/editsys similarity` | Use SEARCH/REPLACE with exact/whitespace matching and explicit fuzzy opt-in (default). |
| `/editsys hashedit` | Use CRC-32 tag-based edits (token-efficient, CAS-guarded). |
| `/btw <message>` | Ask a quick side question in parallel, without touching the main conversation. It forks the current context (including the main agent's in-flight turn, if any), answers using read-only tools (read/grep/find_files/list_dir, no writes or shell), and prints the answer inline. Works even while the main agent is running. Nothing is written to history; its token cost is shown separately as `btw:$…`. Ctrl-C cancels an in-flight `/btw` without disturbing the main agent. |
| `/effort [low\|medium\|high\|xhigh\|max\|default]` | Inspect or set main-session effort. Changes persist with the session, affect the next request and leave reasoning display preferences unchanged. Stop the active turn first; unsupported backend/model levels are refused. Every non-Claude OpenRouter model takes `reasoning.effort` (xhigh/max cap at `high`), Ollama takes `think`, and Claude/Gemini ids on Copilot take `reasoning_effort`. `default` clears the session effort override. |
| `/reasoning [on\|off]` | Set actual thinking on supported native Claude routes; unsupported off requests explain the restriction. `default` clears an explicit native mode. On other routes this retains the existing prompt preference. |
| `/thinking` | Alias for `/reasoning`. |
| `/steer <message>` | While a turn runs, hold text messages (up to 64 KiB in total) for the next settled tool batch instead of queueing them; each is delivered as its own user message, in order, and none interrupts tools. See [mid-turn steering](TOOL_RUNTIME.md#mid-turn-steering) and `running_input` in [CONFIG.md](CONFIG.md). |
| `/review [msg]` | Run a one-shot code review. Activates the `review` prompt in readonly mode, submits a review message, and restores the previous prompt afterward. Without a message, auto-generates one based on session and worktree context. |
| `/review --base <ref> \| --commit <sha> \| --uncommitted \| --pr <n> [--post] [--security] [focus]` | Review an explicit change set. `--base` reviews only this branch's own commits (`<ref>...HEAD`), `--commit` one commit, `--uncommitted` staged and unstaged changes against HEAD; the file list and a diff bounded to 48 KiB are placed in the review message (resolved with the structured git tool, so git permissions apply). `--pr` tells the model to read the pull request with `gh pr view`/`gh pr diff` through the shell tool. `--post` adds an instruction to draft review comments, show them, and submit them with `gh pr review` only after you confirm in the conversation (the shell approval prompt still applies); nothing is posted automatically. `--security` focuses the review on security (or uses a `security-review` prompt when you have one). A modal four-item target picker is not built; a bare `/review` keeps its automatic message. |
| `/feedback [text]` | Show a draft issue (what happened, build/version/target/terminal/features and the `/doctor` report) with home-directory paths and credential-looking text redacted, and no transcript. `/feedback --open [text]` opens the repository's new-issue page with that draft prefilled in the browser (or prints the address when none can be opened). Nothing is submitted for you. |
| `/release-notes` | Print the CHANGELOG section for the running version (the Unreleased section when the version has no heading yet), embedded at build time. `mini-agent update` reminds you of it after a successful install. |
| `/plugins` | List installed plugins and their commands, agents, skills and hook/MCP approval state. Read-only: install, remove, update and approve with `mini-agent plugin` (see below). |
| `/expand [n\|all]` | Unfold a folded tool result in place: the latest without an argument, the `n`th latest expandable result (`1` = latest), or every retained result with `all`. Works while the agent is running and reports only on the status line. |
| `/collapse [n\|all]` | Fold tool results back to their one-line summary; same arguments as `/expand`. |
| `/toggle` | Show toggleable features, runtime availability, and current-workspace learned-skill service failures or degradation with retry status. |
| `/toggle todo [on\|off]` | Enable or disable todo-list tools. |

### Tool output

Tool calls stay compact in the transcript. Each call keeps its `◈ name "arg"`
row, and its result becomes one summary row under it:

| Row | Meaning |
| --- | ------- |
| `  ▸ 126 lines, 4963 chars` | Folded result; unfold with `Ctrl+T` (the newest result in view, else the latest; the newest summary shows a `(Ctrl+T)` hint), `/expand [n]`, or a click on the row. |
| `  ▾ 126 lines, 4963 chars` | Unfolded result; the full output follows. Fold it again the same way. |
| `  ⎿ ok: 3 files` | A short one-line result shown verbatim; there is nothing to unfold. |
| `  ✗ Error: file not found (3 lines, 80 chars)` | A failed call: its first line always stays visible, and the rest unfolds like any result. |

`tool_output` in the config picks the initial form: `collapsed` (default),
`preview` (the summary plus the first `show_tool_details` lines, default 3) or
`full` (start unfolded). Folding never changes what the model sees or what the
session stores.

The startup banner reports JavaScript or learned-skill unavailability only after
the containment probe has made a refusal decision. While the initial agent is
still being built, the pending probe adds no warning; `/toggle` shows the
current runtime report once it is available.

`--print-config` reports an eligible JavaScript worker as `not probed`; configuration display
starts no JavaScript worker and does not attest containment or advertise worker capabilities.
Actual agent startup still requires the full containment probe and executable-content proofs.

## Git commands (feature-gated)

Requires `git-worktree`, included in the default build, a usable captured workspace
and the ordinary native Git/shell containment boundary.

| Command | Description |
| ------- | ----------- |
| `/diff [path\|turn]` | Show the native Git working-tree diff, optionally for one literal quoted path or the latest turn's edit/write request paths. Added, removed and hunk rows use the diff colors. |
| `/commit [msg]` | Preview a commit of the latest turn's native edit/write request paths. A supplied message is literal; otherwise a tool-free request drafts a message from the selected diff. |
| `/pr` | Draft a bounded title/body from recent local commits and the working-tree diff, preview them, then run `gh pr create` through the ordinary shell tool. Requires `gh` on the retained shell's PATH and existing GH authentication. |

A turn's request paths identify attempted native edits or writes; a failed request
or imported history does not prove a file changed. No shell/MCP output is parsed
as a file selection. Commit candidates are frozen before generation and cannot
expand to directories or descendants. Existing unrelated staged paths are refused;
the actual commit uses `--only` for the confirmed literal paths.

The preview asks for **Y** to execute, **N** or Esc to decline, or **B** to edit
the commit message / append a PR note. Editing returns to the preview and still
requires Y. Confirmation belongs to the same live session and captured workspace;
a stale proposal cannot run. Ordinary tool permissions and hooks still apply after
Y, and a hook cannot rewrite confirmed operands. Ctrl-C cancels owned work and
discards queued submissions; a cancelled stage can leave approved partial changes
in the index, so review them before retrying.

Proposal generation uses the current provider/model, no tools, a 1024-token output
cap, a 30-second deadline and bounded context/output. Hosted tool/state overrides
are removed, while declared provider privacy/routing constraints are validated.
Observed auxiliary usage is charged once at captured model prices to Session spend;
it does not recalibrate the main conversation context. Declining, malformed output
or cancellation retains usage already observed. `/pr` reports a URL only from a
successful actual foreground command with complete bounded stdout, never from
model text or a hook's rewritten display text. These controls do not add a
headless `--commit` flag; programmatic agents retain the native Git/shell tools.

## Memory (feature-gated)

Requires the `memory` feature, which is included in the default build.

| Command | Description |
| ------- | ----------- |
| `/memory` | Show memory status (MEMORY.md, scratchpad, daily log). |
| `/memory status` | Same as `/memory` (explicit status check). |
| `/memory search <query>` | Search all memory files with case-insensitive keyword matching. |
| `/memory read long_term` | Read the global MEMORY.md file. |
| `/memory read scratchpad` | Read the project scratchpad (open checklist items). |
| `/memory read daily [date]` | Read a daily log (defaults to today; use YYYY-MM-DD for past). |
| `/memory read note <name>` | Read a named note. |
| `/memory write long_term <content>` | Append to the global MEMORY.md. |
| `/memory write scratchpad <content>` | Append to the project scratchpad. |
| `/memory write daily <content>` | Append to today's daily log. |
| `/memory write note:<name> <content>` | Append to a named note. |
| `/memory editor` | Open MEMORY.md in your system `$EDITOR`. |
| `/memory projects` | List project memory directories (slug, recorded checkout path, `[current]`, missing paths flagged). |
| `/memory adopt <project>` | Move another project's notes into the current project after a checkout moved; refused when the current project already has notes. |
| `/memory clear scratchpad` | Clear all scratchpad items. |
| `/memory clear daily` | Clear all of today's entries. |

Long-term memory (MEMORY.md) and open scratchpad items are automatically injected
into every request. The two most recent non-empty daily logs are also included;
they are not assumed to be today and yesterday. Notes and older daily logs are
accessible via `/memory read` and `memory_search`.

## MCP (feature-gated)

| Command | Description |
| ------- | ----------- |
| `/mcp` | Show configured origins, inactive definitions, retained peers and observed connection/catalogue attempts; no probe. |
| `/mcp add [--project] [--allow-local] [--oauth] [--sse] [--env KEY[=VALUE]]… [--header 'Name: value']… <name> <command|url> [args…]` | Save a named definition and reconnect. Flags are read only before the command or URL; everything after a command is the server's argv verbatim (so `--`, `--project` and `--allow-local` reach the server), while a URL server's trailing flags still count. `--env KEY` inherits the variable (no secret stored), `--env KEY=VALUE` stores a value, `--header` and `--oauth` apply to URL servers, `--sse` selects the legacy SSE transport. Project JSON requires explicit whole-file trust review (values are redacted in it). Arguments are literal, not shell expressions. |
| `/mcp enable <name>` / `/mcp disable <name>` | Flip the entry's `enabled` flag in its owning source without removing it; disabling closes the connection, enabling reconnects. |
| `/mcp remove <name> [--project]` | Remove the selected owning definition and close its retained peer. |
| `/mcp <server>` | List tools of a specific MCP server, with the server's last log lines (`notifications/message`, bounded, shown as untrusted output). |
| `/mcp reconnect <server>` | Reconnect a configured server from its current definition: revives a stdio server that exited or a remote server whose automatic reconnection gave up. `/mcp` shows such servers as `disconnected` or `failed`. |
| `/mcp login <server>` | Run the OAuth 2.0 login flow for a URL server, then reconnect it. A URL server without an `oauth` block attempts discovery with dynamic registration and, on success, saves `oauth = true` through the same approved edit. Outside the TUI use `mini-agent --mcp-login <server>`. |
| `/mcp logout <server>` | Remove a server's stored OAuth token. |
| `/mcp:<server>:<prompt> [JSON arguments]` | Expand a cached server prompt as literal user-turn data, then use ordinary model admission. |
| `/add mcp:<server>:<uri>` | Read bounded server text through ordinary MCP permission and add a runtime-only resource snapshot. |
| `/drop mcp:<server>:<uri>` | Remove a runtime resource snapshot; cancel a pending resource selection first. |

See [MCP prompts, resources and forms](MCP_INTERACTION.md) for cached picker operands, `@mcp:` mentions, bounds and form handling.

See [MCP configuration and live operations](MCP_CONFIGURATION.md) for source precedence, reviewed project trust, literal quoting and explicit loopback policy.

## Advisor

Full builds include [advisor support](CONFIG.md#advisor). Consultations are off by default.
The following commands change the current session.

| Command | Description |
| ------- | ----------- |
| `/advisor` | Show current advisor status (enabled, mode, model, max uses, failure threshold and context limit). |
| `/advisor on` | Enable the advisor tool. |
| `/advisor off` | Disable the advisor tool. |
| `/advisor handoff` | Toggle human handoff mode on. |
| `/advisor handoff on` | Enable human handoff mode (route calls to the user). |
| `/advisor handoff off` | Disable human handoff mode (use advisor model). |
| `/advisor model <name>` | Change the advisor model. |
| `/advisor max-uses <n>` | Set max advisor calls per request (0 = unlimited). |
| `/advisor failure-threshold <n>` | Set consecutive failed rounds before automatic consultation. Default 3. Use 0 to disable automatic calls. |
| `/advisor context-limit <n>` | Set max kilobytes of conversation context sent to advisor. |

## Subagents (feature-gated)

Requires the `subagents` feature (default-on; see [SUBAGENTS.md](SUBAGENTS.md)).

| Command | Description |
| ------- | ----------- |
| `/subagent-model` | Show the model currently used for subagents. |
| `/subagent-model <name>` | Switch the subagent model. |
| `/subagent-models` | List quick models available for subagents. |
| `/subagent-models <name>` | Switch subagents to a named quick model. |
| `/tasks` | List this session's background `task` jobs (`run_in_background: true`) as `id-prefix  status  age  agent  label`. Works while the agent runs. Every `/tasks` verb accepts a unique id prefix (at least 4 characters), as `/sessions` does. A finished task wakes an idle session with a `⟳ background task ... reported` line, like a finished shell job. |
| `/tasks result <id>` | Show the retained report of that task. A cancelled task keeps the reports of children that had already finished. |
| `/tasks cancel <id>` | Request cancellation; the task reports `cancelling` until its model, approvals and effects settle. |
| `/tasks clear` | Forget every finished background task whose completion was already delivered; running tasks and undelivered results stay. A full 32-entry history also drops its oldest such entry automatically. |

`/model-subagent` and `/models-subagent` remain accepted as hidden aliases
for `/subagent-model` and `/subagent-models`. Without the `subagents` feature,
either spelling prints that the feature is required.

## Worktree (feature-gated)

| Command | Description |
| ------- | ----------- |
| `/worktree <name>` | Create a git worktree on a new branch and `cd` into it; when a worktree of that name was already created by `/worktree`, re-enter it instead. `/worktree` with no name (or `/worktree list`) lists the worktrees `/worktree` created, with branch, base, dirty state and age. |
| `/wt-merge [--pull] [branch] [-m message]` | Merge the worktree branch back into the target branch. The merge is local: the squash lands on the target as it is and the target is not fetched or pulled; when its upstream is ahead in already-fetched refs, the number of commits behind is reported. `--pull` fetches the target's own remote and pulls first (a failure leaves the repository unchanged). The squash commit message is `Merge worktree <branch>` with the source commits as a body (the harness's auto-commits omitted), or the `-m` text. Uncommitted tracked changes in the main checkout are stashed and restored; ignored files never block the merge, and untracked files only when they collide with a merged path. Without a branch the target is the one the worktree was created from (recorded as `branch.<name>.mini-agent-base`), else the branch checked out in the main repository, `origin/HEAD`, `init.defaultBranch`, then `main`/`master`; the chosen target and its source are printed before merging. The exit auto-merge uses the same rule and refuses (instead of assuming `main`) when none applies. |
| `/wt-exit` | Exit the worktree and return to the main repo. The worktree directory and its branch are kept; the message names `/worktree <name>`, `/wt-merge` and `/wt-discard <name>`. |
| `/wt-discard [name] [--force]` | Remove a worktree created by `/worktree` and its branch without merging (no name: the worktree you are in, after `/wt-exit`). Refuses uncommitted changes and commits not merged into the base branch unless `--force` is given. |

During a merge, a dirty worktree requires an explicit `c` to commit all changes;
a conflict offers `l` to leave it for manual resolution. Uppercase action keys
also work. `a`, Enter, Escape, Ctrl-C, or Ctrl-D selects abort. Closing the input
channel also aborts. Background events are queued for processing after the prompt.
The target branch is pulled before the merge when it has upstream configuration.
For a local-only target branch, the merge uses its local tip without requiring a remote.

Cleanup preserves a source worktree containing ignored files such as `target/`,
`node_modules/`, or `.env`, even after a successful merge. The message lists
untracked and ignored paths separately. For ignored-only contents it prints a
quoted `git -C <main-repo> worktree remove --force -- <worktree>` command
(PowerShell quoting on Windows, shell quoting elsewhere). Inspect those paths,
return to the main repository, and run it only if their contents may be deleted;
the source branch remains available. Untracked files must be committed or moved
before cleanup. A dirty main workspace with either kind of extra file also
requires a manual commit or stash before merging.

## Remote view (feature-gated)

Builds with `--features remote` add `/remote`, a browser view of the running
session. It is off until you ask for it and works while a turn is running.

| Command | Effect |
| --- | --- |
| `/remote on [--port <n>]` | Start a loopback-only server and print a URL carrying a random access token. The URL is shown once; `/remote off` and `on` again issues a new one. |
| `/remote on --host <ip> --allow-non-loopback` | Listen on a non-loopback address. Both flags are required; a warning is printed because there is no TLS (use an SSH tunnel or TLS proxy). |
| `/remote off` | Stop the server and drop every browser connection. |
| `/remote` or `/remote status` | Show whether it is on and the listening address (never the token). |

The page shows the transcript as it streams, lets you send a steering message to
the running turn (the same queue as `/steer`), answer a permission ask with
Allow (once) or Deny, and cancel the run (the same path as Ctrl-C). A permission
prompt stays usable at the terminal; the first answer wins and the browser's ask
disappears when the terminal answers. Remote answers never create session or
project grants, and prompts that offer a grant are answered at the terminal only.
See [remote control](../development/remote-control.md).

## Loop (feature-gated)

`--loop` is a preset over [goals](GOALS.md): it sets a goal from the loop prompt
and the goal driver runs its rounds. An iteration is a goal round in restart
mode, so each one starts from a clean conversation carrying the objective, the
plan file and a summary of the round before it. `--loop-max N` runs exactly N
iterations, and a validator that passes while the agent reports the objective
met can end the loop before the cap. `--loop-max 0` runs nothing at all.
Interrupting during a validator ends the loop cleanly and reports
`goal: interrupted during verification`; the round's work is saved first, and
the interrupted round is not counted against the goal. A loop that stops for a
reason of its own — blocked, waiting on you, or stalled — exits with that
reason's code rather than reporting success. A loop that spends `--loop-max` iterations without the objective met
(validator still failing) exits `24` like a budget-limited goal and names `--loop-max` and `--goal-resume` on
stderr; only a met loop exits `0`. `/goal status` describes a running loop, and round records
are written under the goal transcript directory rather than a separate one.

`--loop-plan <path>` selects the plan used for both reading progress and the
model's update instructions (default: `LOOP_PLAN.md`). When that file exists,
startup asks whether to resume if stdin is a terminal; unattended runs resume
automatically without reading stdin. To start fresh unattended, remove the plan
before launching or select a new path. `/loop` uses `LOOP_PLAN.md` in the
current workspace (the worktree, after `/worktree`). A loop that is already
running follows the session when `/worktree` switches workspace (in either
direction): later iterations read the new workspace's `LOOP_PLAN.md`, which is
seeded with a copy of the current plan when the new workspace has none; an
existing plan there is used as it is. Each iteration re-reads the plan and shows at most its first 32 KiB, so
a plan that keeps growing cannot overflow the context.

The optional `--loop-run <command>` validator uses the selected process sandbox
and the same captured shell contract as the model-visible shell tool (`-c` for
Bash/sh or `-Command` for PowerShell/pwsh). Loops and goals share
one bounded runner: each validation has a 30-second deadline, 1 MiB caps for stdout
and stderr, and a 1.5 MiB combined cap. Timeout, cancellation, output-limit,
launch-failure, and nonzero-exit results are recorded with explicit status and
separate sanitized stdout/stderr sections. Resource-limit cancellation reaps
the direct validator everywhere and, on Unix, kills its complete process group
before the next iteration. Cancellation is operation-scoped: headless Ctrl+C
or Unix SIGTERM waits for that validator's cleanup before exiting, while interactive
Ctrl-C/Ctrl-D is routed semantically (`/btw` first, then verification or the main
run) and never uses cancellation to stop unrelated sandbox commands.
Each verification carries a generation ID, so cancelling and starting a new round
immediately retires the old generation; a late completion cannot advance or
respawn the replacement round.

When a main run is interrupted after assistant or tool progress, the partial
transcript is retained so on-disk edits stay explainable on resume. Any tool call
whose result was not observed is recorded with an unknown-outcome marker. Only
a failure before any agent progress restores the original prompt to the editor
and rolls the transcript back.

| Command | Description |
| ------- | ----------- |
| `/loop [prompt]` | Start the iterative coding loop (bounded to 100 iterations). |
| `/loop stop` | (Only when nothing follows; `/loop stop the flaky test` starts a loop.) Stop future rounds of the active loop, even during a round. The current agent run finishes; an in-flight verification is cancelled. |
| `/loop status` | Show current loop status, including during an active round. Like `stop`, it is a verb only on its own: `/loop status page returns 500` starts a loop. |

`/loop` is not a timer: it starts round 1 immediately. To repeat a prompt on a
schedule, use [`/cron`](#cron); a `/loop` whose first argument is an interval
such as `5m` is refused with a `did you mean /cron 5m ...?` hint rather than
starting a round.

## Plugins, imports and scheduled runs (command line)

These are subcommands of the binary, handled before the interactive session starts.

`mini-agent plugin install <path|git-url|name@marketplace> [--ref REF]` installs a plugin in
Claude Code's layout (`.claude-plugin/plugin.json`, `commands/`, `agents/`, `skills/`,
`hooks/hooks.json`, `.mcp.json`). The tree is copied (no symbolic links; at most 512 files, 1 MiB
per file, 8 MiB total) into `<data_dir>/plugins/<name>/` with a SHA-256 of its content; git sources
are `https://`, `ssh://` or `user@host:path` shallow clones, never prompting, with the resolved
commit recorded. Commands become `/<plugin>:<name>` (files under `<config_dir>/commands/<plugin>/`),
agents become `<plugin>-<name>` (files in the agents directory), skills load from the installed
directory (listed as `<plugin>:<name>`; your own same-named skill wins). **Hooks and MCP servers are
inactive** until `mini-agent plugin trust <name>` shows each hook command and MCP server and you
confirm (`--yes` for scripts); approval is bound to the content hash, writes the reviewed hooks to
`<config_dir>/settings.json` and the servers to `config.toml` as `mcp_servers."<plugin>.<server>"`
(credential-looking env values become `${NAME}` references), and `${CLAUDE_PLUGIN_ROOT}` expands to
the installed directory. `plugin update [name]` re-fetches from the recorded source; a changed
content hash removes the activation and requires a new `plugin trust`. `plugin remove <name>` undoes
everything the plugin wrote. `plugin marketplace add|list|remove` registers marketplace indexes
(`.claude-plugin/marketplace.json` in a directory, a JSON file, or a git URL) that
`install <plugin>@<marketplace>` resolves.

`mini-agent import-settings <claude|codex|opencode> [--dry-run] [--yes]` reads another agent's
user settings read-only and previews a diff of the resulting `config.toml`: MCP servers, permission
rules (`permission-allow`, `-allow-prefix`, `-ask`, `-deny`), the model when unambiguous, and
copies of custom commands and agents. Credential-looking values are never copied (they become
`${NAME}` references and are listed), hooks are never imported (global hooks are trusted without a
prompt) and anything without an equivalent is listed. Existing keys, servers and the existing
`model` win. Nothing is written without confirmation (`--yes` confirms; `--dry-run` never writes).
`--setup` points to it when such settings are detected.

`mini-agent schedule add (--daily HH:MM | --weekdays HH:MM | --every 30m) --prompt TEXT
[--workspace DIR] [--permission-mode MODE] [--max-budget-usd N] [--timeout 1h]`, `schedule list`,
`schedule remove <id>` and `schedule run <id>` install per-user OS timers: a launchd agent
(`~/Library/LaunchAgents/com.mini-agent.schedule.<id>.plist`) on macOS, a systemd user timer
(`mini-agent-schedule-<id>.timer`, `Persistent=true` so a missed fire runs at the next start) on
Linux and a Task Scheduler task (`schtasks`) on Windows. The timer runs `mini-agent schedule run
<id>`, which runs one headless turn in the workspace (`-p`, session `sched-<id>`: created by the
first run, resumed by later ones after a success) and records `<id>.last.json` and `<id>.log` under
`<data_dir>/schedules/`. Runs are ordinary `-p` runs: asks are denied unless rules allow them, and
`terminal_notify` and the status-socket signals behave as configured. There is no daemon. The
Linux and Windows installers follow the documented command grammars and have not been exercised on
those systems.

## Cron

`/cron` repeats a plain prompt in the current session, either on a fixed
interval or self-paced (the model chooses each next fire). It is available in
every build and every verb works while the agent is running; arming, listing
and stopping only edit the schedule.

| Command | Description |
| ------- | ----------- |
| `/cron <interval> <prompt>` | Arm a schedule. The interval is digits plus `s`, `m` or `h` (`90s`, `5m`, `2h`). The minimum is `1m` (a shorter interval is raised to it with a notice) and the maximum is `24h`. The first fire is one interval from now. |
| `/cron <prompt>` | Arm a self-paced schedule (see below). Any first word that is not an interval and not `list`, `stop` or `run` starts the prompt; `resume` is a verb only on its own. A lone `status`, `clear`, `pause`, `help`, `delete`, `cancel` or `remove` is refused with a `did you mean /cron list or /cron stop` hint instead of arming a schedule. The first fire runs at the next idle point. |
| `/cron` or `/cron list` | List schedules: id (`c1`, `c2`, ...), `every <interval>` or `self-paced`, time until the next fire (`due at next idle` for a parked fire, `running` while a self-paced fire's turn has not chosen one yet, `suspended` after the USD budget refused a fire, `disarmed` for a schedule restored with a resumed session), fires so far out of `cron_max_fires`, and the prompt. |
| `/cron stop <id>` / `/cron stop all` | Remove one schedule or every schedule. |
| `/cron run <id>` | Mark a schedule due now; it fires at the next idle point without waiting for its deadline. |
| `/cron resume` | Re-arm the schedules saved with a resumed session. Each keeps its id and fire count and gets a fresh deadline one interval from now; missed fires are never caught up. With nothing saved it prints a one-line notice. |

- **Prompts, plus a read-only slash allowlist.** A payload starting with `!`
  is always refused with a one-line reason. A payload starting with `/` is
  refused unless it is exactly one of `/goal status`, `/tasks`, `/jobs` or
  `/cost` (interval schedules only). Those commands only read and print: they
  never start a model run, edit the session or touch a running turn. Such a
  fire runs the command through the normal slash dispatcher at the idle point
  instead of starting a turn, so it needs no model request and no budget.
  Everything else (`/steer`, `/btw`, `/queue`, `/loop`, `/cron`, any other
  command or argument form) stays refused, so a schedule can never re-arm
  itself or steer a turn.
- **Self-paced schedules.** A `/cron <prompt>` schedule has no interval.
  While a self-paced entry exists, the model is offered the
  `schedule_wakeup` tool (it only succeeds in a fire's turn) (`delay_secs` integer, `reason` string, `noop`
  boolean; see [TOOL_RUNTIME.md](TOOL_RUNTIME.md#turn-scoped-cron-tool)). The
  delay is clamped to `60..=3600` seconds (`5` becomes 60, `99999` becomes
  3600) and the next fire is set that long after the turn ends; the last call
  of a turn wins. A turn that ends (or is interrupted) without a call stops the
  schedule with a notice, so a self-paced schedule cannot run away. The next
  delay is never read from the response text. The chat shows
  `⟳ cron c1 (self-paced): <prompt>` for each fire and
  `⟳ cron c1: next wakeup in 5m · <reason>` after it. A self-paced prompt
  cannot be a slash command, and one whose second word is an interval
  (`/cron every 5m x`) is refused with a hint to put the interval first.
  `cron_max_fires` applies as for interval schedules.
- **Noop collapse.** A self-paced fire whose call sets `noop: true` ends with
  one line `⟳ cron c1: no change · next in 10m · <reason>`. When the next fire
  of the same schedule is also a noop and nothing else was written to the
  chat in between, that fire's marker and output are removed from the chat
  view and the line is rewritten as `⟳ cron c1: no change ×2 ...` (`×3`, ...).
  This is display-only: every fired prompt and response stays in the session
  as ordinary messages.
- **Idle-only firing.** A schedule fires only when no run, live goal
  (running, paused or waiting), permission or question prompt, unanswered
  model question, chain or plan prompt, pending Git proposal or Git command,
  MCP admin operation, background-task permission or question request, attached image, or queued or deferred input is active. A deadline
  that passes while busy parks **one** fire that runs at the next idle point,
  after any queued input; there is no catch-up, however many deadlines were
  missed. Each fire restarts the interval from the moment it starts, so a long
  turn cannot fire twice.
- **What a fire does.** The chat shows a host marker
  `⟳ cron c1 (every 5m): <prompt>` instead of the `> ` echo of typed input,
  and the prompt runs as a normal turn in the current session. The marker is
  display-only: the session records the prompt as an ordinary user message,
  so it appears in history and `/rewind`. `UserPromptSubmit` hooks see
  `"origin": "scheduled"` (see [CONFIG.md](CONFIG.md)), and usage is recorded
  with request kind `scheduled`. A permission prompt opened by a fired turn
  waits for your answer like any other; it is never auto-approved, and no
  other schedule fires until it is answered.
- **Interrupting.** Ctrl-C stops a running fire's turn but keeps its
  schedule (the prompt is not loaded into the editor); a self-paced schedule
  is kept only when the interrupted turn had already called
  `schedule_wakeup`. Esc at an idle, empty editor clears parked fires without
  removing interval schedules, and clears the pending wakeup of every
  self-paced schedule, which stops it (it has no interval to fall back to).
  Quitting stops every schedule; the session file keeps them disarmed (see
  below).
- **Bounded.** At most 16 schedules per session, and each is removed after
  `cron_max_fires` fires (default 24, see [CONFIG.md](CONFIG.md)).
- **Spend.** When `max_budget_usd` is unset, arming the first schedule prints a
  one-time warning that scheduled turns are unbounded in spend (a
  `max_session_input_tokens`/`max_session_total_tokens` ceiling also counts as a bound).
  When the USD or token
  budget refuses a fire, every schedule is suspended with one notice and kept
  (`/cron list` shows them; `/cron stop all` removes them).
- **Saved disarmed.** Schedules are saved with the session (id, interval,
  prompt, fires so far and the wall-clock time the next fire was expected),
  updated whenever one is armed, stopped, fired or retired. They only fire in
  the process that armed them: quitting, `/sessions`, `/new`, `/clear` or any
  other session switch stops them. Resuming a session with saved schedules
  (`/sessions`, `--continue`) never re-arms them on its own, to avoid surprise
  spend; it shows one notice such as `this session had 2 /cron schedules (c1
  every 5m: ...); /cron resume to re-arm`. Until then `/cron list` shows them
  as `disarmed`, `/cron stop` removes them, and new schedules take ids after
  the saved ones. A session without schedules is saved exactly as before, and
  older builds ignore the field. A self-paced schedule is saved with
  `"dynamic": true` (the key is omitted for interval schedules); one saved
  while its fire was running is saved as not running. `/cron list` shows it as
  `disarmed (self-paced)`, and `/cron resume` parks its next fire for the next
  idle point (no catch-up). While a self-paced fire's turn runs, the statusline
  `cron` item reads `running` until the turn chooses its wakeup, then shows
  that countdown.
- **Relative times.** Deadlines use a monotonic clock that does not advance
  while the machine is suspended, so times are always shown relative to now
  (`in 4m`).
- **ACP.** An ACP client sends `/cron` as the sole text block of a
  `session/prompt`; the server advertises it in `available_commands_update`.
  ACP supports only `/cron <interval> <prompt>`, `/cron` / `/cron list` and
  `/cron stop <id>|all`. Self-paced `/cron <prompt>` (ACP turns do not offer
  the turn-scoped `schedule_wakeup` tool), `/cron run` (there is no host idle
  point to park a manual fire in), `/cron resume` (ACP schedules are never
  saved) and `/` or `!` payloads (no host slash dispatcher or shell-line path
  runs a fire) are refused with JSON-RPC `-32602` and a one-line reason.
  `/cron` is answered without starting a turn, so it also works while a turn
  runs. Schedules belong to one ACP session and are dropped on
  `session/close`, when the session is replaced by a load, and on connection
  teardown. A fire starts only when that session has no prompt in flight, no
  unanswered question and no running goal; it then runs exactly like a client
  prompt with request kind `scheduled` (`UserPromptSubmit` sees
  `"origin": "scheduled"`) and streams through the usual `session/update`s,
  preceded by a host-labelled `agent_message_chunk`
  `cron c1: scheduled turn (fire 1/24, every 5m): <prompt>` whose
  `_meta.cron` is `{"origin": "scheduled", "event": "started", "id", "fire",
  "max_fires", "retired"}`. A fire's turn that is cancelled, fails or ends
  waiting for an answer is reported the same way (`event` `finished` or
  `failed`). A client prompt that arrives while a fire runs gets the usual
  "already has an active prompt" error; two turns never interleave, and
  `session/cancel` cancels a running fire while keeping its schedule.
  `cron_max_fires`, the 16-schedule bound, the unbounded-spend warning and
  budget suspension apply as in the TUI. While any schedule is armed the
  session holds one idle lease, so `--idle-exit` does not stop the server
  between fires; the lease is released when the last schedule is removed.

## Goal (feature-gated)

A goal is a persistent objective the agent works toward across turns. It advances in **rounds**: one
agent run, then one gate evaluation that decides whether to keep going and says why. Every round
starts with a fresh turn and token budget, so a single runaway round is still bounded by
`max_agent_turns` while the goal's own bounds cover the objective as a whole.

The objective lives outside the conversation, so compaction cannot lose it, and it is restated into
every compaction summary.

A completion claim is verified before it is accepted. With `--goal-check` or `/goal check` the
command must exit zero; the configured `verify_command` also runs when the round did not trigger it.
A judge model then reviews the claim unless it is switched off. A judge can withhold completion but
can never overturn a command that exited zero, and `/goal status` labels a completion no command
proved.

A goal never changes the security mode, the permission allowlist, or the sandbox policy.

| Command | Description |
| ------- | ----------- |
| `/goal <objective>` | Set the objective. Lines after a `done when:` line become criteria. |
| `/goal status` | Objective, criteria, status, round, bounds used, check commands, judge, last decision. |
| `/goal check <cmd>` | Require a command to exit zero before the goal may be reported complete. |
| `/goal bounds [<k>=<v>]` | Change `max_rounds`, `max_tokens`, `continuation`, and the rest; with no argument, list them. Works while a round runs. |
| `/goal pause` / `/goal resume` | Park the goal, or put it back to work (send a message to continue). |
| `/goal reopen` | Reopen a goal that was declared impossible. |
| `/goal clear` | Discard the goal. Setting a new one over an unfinished goal is refused. |

Headless flags: `--goal`, `--goal-done` (repeatable), `--goal-check` (repeatable),
`--goal-max-rounds`, `--goal-continuation continue|restart`, `--goal-replace`, `--goal-resume` (with
`--continue`: resume the parked goal). A goal with
`--no-tools` is refused: the agent could never report progress, so every round would look like a
stall.

In `-p` mode the run continues until the goal stops, and the exit code says why:

| Exit | Meaning |
| ---- | ------- |
| `0` | The objective was met. |
| `20` | Impossible as written. |
| `21` | Blocked by something the agent cannot remove. |
| `22` | Waiting for an answer from you. |
| `23` | Paused: no progress, a judge outage, a context overflow, or repeated run failures. |
| `24` | Budget limited: rounds, tokens, or time ran out. |

`--output json` adds a `goal` object with the status, rounds, tokens, the evidence that backed the
verdict, and the last reason. Goal round records are written under `state/goals/<goal-id>`.

## Shell Commands

Prefix a message with `!` to run it as a shell command instead of sending it to
the agent. The command and its captured output are stored in the session history
as one user message (``User ran `!cmd`:`` followed by the output in a fenced
block), so the model sees the output as something you shared, never as its own
reply. `/undo` removes that message, and `/retry` reloads the original `!cmd`.
After process cleanup, the command and captured result are saved immediately unless
`--no-session` is set. In the TUI, a save failure shows a warning and retains the live transcript.
While the command runs, the TUI shows a live tail of its output (the last 12
lines, refreshed at most every 100 ms) under the echoed command; when it exits
the tail is replaced by the saved final output. While it runs, typing, cursor keys,
resize and scrolling keep working in the prompt, a notice says which key cancels
(the `interrupt` binding, default Ctrl+C; Ctrl+D also cancels), and other keys such
as Enter wait until the command ends.
Works in both TUI and `--print` mode.
In `--print` mode, a failed command or empty `!` exits nonzero. Captured output is still
rendered and saved before reporting a command failure; `--output json` marks that result
with `"stop_reason":"failed"`. A run that fails mid-flight (for example a provider 401) adds an
`error` string with the same text stderr receives; successful results carry no `error` key.

An empty or whitespace-only `-p` prompt is a local usage error (exit 2) before
provider and session initialization. Text mode reports `no prompt given` on
stderr; `--output json` (or the final `--output stream-json` record) emits a result with `stop_reason: "failed"`, zero usage
and cost, and the same message. No provider request or session message is created.
`-p --goal <objective>` needs no prompt: the objective is the first-round prompt, and
`-p --goal-resume` without a prompt sends "Continue working toward the goal."; a blank
`--goal` value still fails as above.

`@agent:<name>` mentions in a `-p` prompt are plain text unless the opt-in
`headless_agent_mentions = true` config key is set (default off, so scripts that
pipe arbitrary text keep working). With it on, and the `subagents` feature
compiled in, the typed prompt is resolved exactly as in the TUI: resolved
`@agent-<name>` aliases are rewritten to `@agent:<name>`, that normalised text is
what the session saves and hooks see, and the first model request carries the
non-persisted routing note. An unknown canonical name exits nonzero before any
provider request, with the error naming the valid personas on stderr (and in the
`--output json`/`stream-json` failure result). Piped stdin, `!` commands and
`--loop` runs are never parsed. See
[SUBAGENTS.md](SUBAGENTS.md#referencing-a-specialist-with-agent).

At startup, mini-agent resolves the configured shell once against the canonical
workspace and captured `PATH`. Supported Windows contracts are Command Prompt
(`cmd.exe`; the default is `pwsh.exe`, then `powershell.exe`, then `cmd.exe`; `powershell.exe` is skipped while the sandbox is on), PowerShell/pwsh with `-Command` and Bash/sh with `-c`; Unix uses Bash/sh with `-c`. The resolved
executable identity and argument contract are retained across agent rebuilds.
If the executable is missing or unsupported, the model-visible compatibility
tool named `shell` and its prompt guidance are omitted, and shell execution fails
closed. `--no-tools` performs no shell lookup.

Shell commands use the configured general sandbox when it is enabled. Running
with `--no-sandbox` is an explicit user-trusted bypass that inherits the parent
environment. If a sandbox enabled only by defaults is unavailable, startup may
continue unsandboxed after warning, but audit and failures label that condition
`unsandboxed-unavailable-default-fallback:<backend>` rather than claiming the
operator chose the bypass. An explicitly requested unavailable sandbox still
fails closed. Output is capped (1 MiB per stream, 1.5 MiB combined), commands
time out after `command_timeout_secs` (default 120 seconds; `!timeout=<seconds> <command>` sets it per command, up to 600; a timed-out run reports the deadline and how to raise it), and TUI `Ctrl+C`/`Ctrl+D` cancels the whole process
tree before accepting the next command.
In `--print` mode, `Ctrl+C` or Unix `SIGTERM` cancels the explicit shell command
and waits for its owned process group to terminate, the direct child to be reaped,
and the command audit to finish before exiting with a nonzero interruption error.
That wait is bounded: a second `Ctrl+C`/`SIGTERM`, or 10 seconds without the cleanup
finishing, stops waiting and exits with status 130.

| Example | Description |
| ------- | ----------- |
| `!ls -la` | List files in the current directory. |
| `!git status` | Check git status without involving the agent. |
| `!cargo test` | Run tests and capture the output. |
| `!timeout=300 cargo test` | Same, with a 300 s deadline for this command only (1–600 s; the default is `command_timeout_secs`, 120 s). |
| `!` | Empty command shows an error. |

If you want to run a command and then discuss the output with the agent, just
type `!<command>` first (it stores the command and output as one user message), then
follow up with a normal message asking the agent about it.

In the TUI, typing `!` into an empty input opens a picker of shell commands you
ran before (from the global chat history), newest first. Typing filters it, and
commands that start with the typed text rank first. Tab inserts the highlighted
command and Enter inserts it too, unless nothing matches or the highlight is
exactly what you typed, in which case Enter runs the command. Up/Down move the
highlight, Escape closes the picker and keeps what you typed, and Backspace on
the bare `!` removes it. With no earlier `!` commands the picker stays closed.

## Prompt Shortcut

Prefix a message with `.` to quickly switch prompts or run a one-shot query with
a different prompt.

| Example | Description |
| ------- | ----------- |
| `.` | Open the prompt picker (same as `/prompt` picker). |
| `.ask` | Switch to the `ask` prompt (same as `/prompt ask`). |
| `.plan what files changed?` | Temporarily use the `plan` prompt for this query, then restore the previous prompt and security mode. |

The `.[prompt] [msg]` syntax is a one-shot: it sets the prompt, submits the
message, and after the response restores the previous prompt and
`last_user_mode`. The submitted message is echoed once. Leading whitespace before a
dot shortcut is ignored both while idle and while a run is active.

An unknown dot name followed by a message is ordinary text: `.gitignore is wrong`
is sent to the model, and queues normally during an active run. Ellipses such as
`...continue` and dotted filenames such as `.config.toml` are ordinary text too.
An unknown bare name such as `.unknownprompt` reports a prompt-name error; `.`
and known prompt shortcuts remain commands and require the main run to be idle.

## Learned-skill and Agent Skill CLI flags

These are shell flags, not slash commands. Every one of them requires a build with the `skills`
feature; without it the flag does not exist and `clap` rejects it as an unexpected argument. Each
learned-skill flag runs before provider initialization and exits without starting a session, and
most of them conflict with one another so only one lifecycle action runs per invocation. The full
reference — package format, held-out suites, feedback semantics, stats columns — is in
[SKILLS.md](SKILLS.md).

| Flag | Description |
| ---- | ----------- |
| `--distill-learned-skill <SESSION_ID> <TOOL_CALL_ID>` | Turn the JavaScript of one persisted `js` tool call into a proposal package for `--import-learned-skill`, then exit. Asks the configured provider **once** to generalize the snippet; without a usable answer it writes a `TODO`-marked scaffold instead and says so. Imports, verifies, approves and activates nothing. See [SKILLS.md](SKILLS.md#distilling-a-recorded-javascript-tool-call). |
| `--distill-learned-skill-out <PATH>` | Write that package to `PATH` instead of `<local-data>/skills/distilled/<tool-call-id>.json`. Either way an existing file is never overwritten — a distilled package is an editable draft. Only valid with `--distill-learned-skill`. |
| `--import-learned-skill <DIR_OR_JSON>` | Import and contained-verify learned-skill JSON package(s) for approval. A directory imports 1–32 sorted `.json` files. |
| `--install-learned-skill-seeds` | Import and contained-verify the five bundled pure seed packages. Reports each seed independently and is idempotent. |
| `--list-learned-skill-proposals` | List proposals still awaiting an operator decision, as TSV, then exit. A `verified` proposal whose reason is `held_out_suite_required` is listed but is not approvable. |
| `--list-learned-skill-suites` | List trusted held-out suite IDs and enabled state, without hidden cases or fixtures. Supports `--learned-skill-json`. |
| `--disable-learned-skill-suite <SHA256>` | Disable one trusted suite as the local owner, preserving its data and historical reports. Repeated disabling is idempotent; validated reimport re-enables it. |
| `--learned-skill-proposal <SHA256>` | Print one proposal's admission outcome, including the `reason_code` and `report_id` of a rejected or deferred decision, then exit. Unlike the listing, this also finds terminal proposals. |
| `--learned-skill-stats` | Print the per-revision usage table (TSV) and exit. See [Reading `--learned-skill-stats`](SKILLS.md#reading---learned-skill-stats) before drawing conclusions from the `success` column. |
| `--approve-learned-skill <SHA256>` | Approve an evaluated proposal into the non-retrievable canary state. Requires `awaiting_approval`. |
| `--reject-learned-skill <SHA256>` | Reject a proposal awaiting approval as the authenticated local owner. Requires no embedding credentials or verifier; approved proposals are ineligible. |
| `--activate-learned-skill <SHA256>` | Activate an approved **lineage-root** skill after its held-out baseline. Deliberately refuses a replacement. |
| `--promote-learned-skill <SHA256>` | Promote an approved replacement canary over its active or quarantined predecessor, superseding it and preserving lineage. |
| `--retire-learned-skill <SHA256>` | Administratively disable an `active` revision, preserving the revision and its lineage. |
| `--reevaluate-learned-skill <SHA256>` | Requeue a proposal awaiting approval to refresh its evaluation, or one parked as `verified` with `held_out_suite_required` or `deferred` after an infrastructure outage or exhausted attempt budget. |
| `--compact-learned-skill-events` | Aggregate raw telemetry older than the 30-day retention window into daily rows, then delete it. |
| `--purge-learned-skill <SHA256>` | Coordinated, tombstoned privacy purge of one revision and its dependent records. |
| `--purge-learned-skill-force` | Permit that purge to delete a revision that is not in a terminal lifecycle status, or whose dependent revisions would be re-rooted. Only valid with `--purge-learned-skill`. |
| `--learned-skill-feedback <SHA256>` | Submit authenticated local-owner feedback for one learned skill. Requires the three flags below. |
| `--learned-skill-feedback-kind <KIND>` | `positive`, `negative` or `severe`; the flag itself rejects any other value. |
| `--learned-skill-feedback-reason <CODE>` | Reason code: 1–64 bytes of lowercase ASCII letters and `_`. For `severe`, only `integrity`, `permission_violation` or `unsafe_effect` are accepted. |
| `--learned-skill-feedback-key <KEY>` | Caller-chosen idempotency key: 1–128 bytes of ASCII letters, digits, `.`, `_`, `:` or `-`. Re-using it with a different payload is an error. |
| `--learned-skill-feedback-invocation <SHA256>` | Optional. Attribute the report to one exact invocation. Must be 64 lowercase hex characters naming a retained `invoked` event for that skill, within the 30-day raw-telemetry window. |
| `--learned-skill-json` (alias `--json`) | Emit learned-skill operator command results as one JSON object per line. The two tabular listings stay TSV. |
| `--import-agent-skill <PATH>` | Validate and install one local Agent Skills directory or ZIP archive, and point that skill's `ACTIVE` marker at the new digest. See [CONFIG.md](CONFIG.md#importing-portable-agent-skills). |

The four `--learned-skill-feedback-*` flags currently carry no `help` text of their own, so
`--help` shows them with a value name and no description. Until that is fixed, this table is the
reference for what each accepts.

Apart from the two TSV listings, every learned-skill command reports one line in a single shared
shape — `learned-skill <command>: name=value …`, with `-` for an absent value — so one parser
handles all of them. For example:

```text
learned-skill import: id=<sha256> proposal_id=<sha256> status=awaiting_approval reason_code=- report_id=<sha256> idempotent=false next_attempt_at=- blocked_by=-
learned-skill feedback: id=<sha256> feedback_id=<sha256> kind=severe status=quarantined quarantine=applied quarantine_reason=-
learned-skill distill: path=<path> id=<sha256> export=<name> tier=pure tests=2 held_out_cases=3 generalization=model effects=- complete=true
```

`--distill-learned-skill` adds one or two follow-up lines after that shared line: a
`learned-skill distill note:` line whenever it fell back to a scaffold or saw effect globals in the
recording, and always a `learned-skill distill next:` line carrying the exact
`--import-learned-skill` command to run. Under `--learned-skill-json` all of it collapses into the
one JSON object, which carries the extra `note` and `next_command` fields.

## General

| Command | Description |
| ------- | ----------- |
| `/help` | Show the full help message listing all commands and keybindings. |

## Keybindings

| Shortcut | Action |
| -------- | ------ |
| `Enter` | Send message. |
| `Shift+Enter` or `Alt+Enter` | Insert newline. Shift+Enter is only distinguishable from Enter in terminals that speak the kitty keyboard protocol (kitty, WezTerm, Ghostty, iTerm2 with CSI u enabled, recent Windows Terminal); in macOS Terminal.app, the default VS Code integrated terminal and tmux without `extended-keys` it arrives as a plain Enter and sends the draft. Alt+Enter needs the terminal to send ESC-CR (Terminal.app: enable "Use Option as Meta key"). |
| `Ctrl+J` or `\` then `Enter` | Insert newline in any terminal. A lone Ctrl+J inserts a newline; a trailing backslash before the cursor is replaced by a newline when you press Enter (a doubled `\\` still submits). A Ctrl+J that arrives inside a paste burst is treated as pasted text. To bind another key, add a `newline` entry to your keybindings config (defaults: `shift+enter`, `alt+enter`); in tmux set `extended-keys on` to pass Shift+Enter through. |
| `Ctrl+C` | Cancel the current agent response, validation, or shell command. Typed follow-up drafts remain in the editor unless the failed prompt is restored; in that case Ctrl+Y can recover the displaced draft. A prompt restored by an interrupt before any agent progress is typed over: the first printable character or paste replaces it (the old text goes to the kill ring, so Ctrl+Y recovers it), while cursor and edit keys keep it editable and Enter resends it unchanged; a dim notice says so. Queued inputs are dropped with a count. When idle it clears a non-empty draft (Ctrl+Y brings it back). The first press immediately acknowledges the interrupt and arms exit before cleanup begins; only a second consecutive `Ctrl+C` exits, with a shutdown acknowledgment. Any intervening key or paste disarms exit. |
| `Ctrl+D` | Same interrupt behavior as `Ctrl+C` while something runs. When idle it deletes the character under the cursor in a non-empty draft and quits on an empty input. |
| `Ctrl+Shift+C` | Copy selected text through the Unicode clipboard on Windows. |
| `Ctrl+V` | Paste Unicode clipboard text at the cursor on Windows. |
| `Ctrl+W` | Delete word backwards. |
| `Ctrl+C` (idle) | Clear the whole draft, multi-line included, wherever the cursor is. `Ctrl+Y` brings the cleared draft back. A second `Ctrl+C` on the empty input quits. |
| `Ctrl+U` | Delete everything before the cursor. |
| `Ctrl+K` | Delete everything after the cursor. |
| `Ctrl+A` / `Ctrl+E` | Move to the start/end of the current input line; pressing again at the edge stays put. |
| `Ctrl+B` / `Ctrl+F` | Move one character left/right. |
| `Alt+B` / `Alt+F`, `Alt+Left` / `Alt+Right`, `Ctrl+Left` / `Ctrl+Right` | Move one word left/right. Words are separated by any whitespace, including newlines. |
| `Alt+D` | Delete the next word. |
| `Alt+Backspace` | Delete the previous word (like `Ctrl+W`). |
| Other `Ctrl`/`Alt` letters | Ignored in the input and pickers; they never type the plain letter. With macOS Option-as-Meta enabled, Option-layer characters such as `@` on a German layout arrive as `Alt`+letter, so disable Option-as-Meta (or use the right Option key without it) to type them. |
| `Ctrl+X Ctrl+S` | Send the queued prompts (typed while a turn runs) to the model now (`send_queue`, a two-key chord: the first key waits 1.5 s for the second, any other second key is handled normally). Each queued prompt is delivered in order as its own steering message at the next tool-batch boundary, like `/steer`; if steering is unavailable (or a prompt contains an `@agent:` mention, which would lose its routing) the remaining prompts stay queued and the reason is shown. With nothing running the queued prompts start automatically as before, and an empty queue reports it. `/steer` and `running_input = "steer"` remain the direct routes. Rebind under `[keys]` ([CONFIG.md](CONFIG.md#keyboard-bindings-and-vim-editing)). |
| `Ctrl+Y` / `Alt+Y` | Yank the last deletion / rotate the kill ring. |
| `Ctrl+G` | Open the current input in the system editor (`$EDITOR`). |
| `Ctrl+O` | Launch `lazygit` (git TUI) in the project directory. (It was `Ctrl+H`, which many terminals send for Backspace; `Ctrl+H` is now always backspace.) tmux leaves `Ctrl+O` unbound by default; zellij's default keymap claims it for its session mode, so there switch zellij to locked mode (`Ctrl+G`) first or use zellij's `unlock-first` preset, as for `Ctrl+G` and the other editing keys. |
| `Ctrl+R` | Reverse history search (`history_search`): the input becomes the query and a list shows matching prompts from the global and session history, newest first (exact, prefix, then substring matches). Up/Down or `Ctrl+R` again move through matches, Enter or Tab inserts the entry for editing (never submits), Esc restores the draft. |
| `Alt+S` | Find in the transcript (`transcript_search`; also `/find <text>`): a one-line query opens in the prompt area and each keystroke jumps to the first match at or below the viewport top (smart case: ASCII case-insensitive unless the query has an uppercase letter). Enter then steps with `n`/Enter (next) and `N`/Shift+Enter (previous), wrapping; `/` edits the query, `q` leaves the view on the match, Esc restores the scroll position the search began from. The match row is highlighted; a collapsed tool result that holds the text only in its hidden form is unfolded when stepped to. A match split across a wrapped row is not found. |
| `Alt+R` | Cycle reasoning display (`cycle_reasoning`; was `Ctrl+R`): collapsed → full → off → collapsed. Saves the preference globally. Click a reasoning header to expand or collapse that block. Rebind either action under `[keys]`. |
| `Ctrl+T` | Fold or unfold the latest tool result in place (see Tool output above). Use `/expand n` for an older one, or click a result's summary row. |
| `Ctrl+Z` | Unix only: suspend mini-agent to the shell (restores the terminal, then SIGTSTP); `fg` re-enters the alternate screen, mouse/paste/keyboard modes and repaints. Inert while a permission, question or chain prompt or a picker is open, and when you bind `Ctrl+Z` under `[keys]` (for example `undo = ["ctrl+z"]`). Windows has no job control. |
| `Shift+Tab` | With no picker open, cycle permission modes: standard → guarded → yolo → standard. Works while idle or running, including during an approval; the existing request remains unanswered. The status line flashes the new mode. Customize the ring with global `permission_mode_cycle`; in pickers Shift+Tab still moves the highlight. |
| `/` | Open the command picker at the start of the input. Typing filters it, and commands that start with the typed text rank first. Tab inserts the highlighted command. Enter runs a command typed in full and otherwise inserts the highlighted one. A space after a command typed in full closes completion and types the space; for a command with an argument picker (`/model `, `/models `, `/theme `, `/mode `, ...) it opens that picker instead. Argument pickers follow the monochrome setting like every other picker. Up/Down or Shift+Tab move the highlight, Backspace on the bare slash removes it, and Escape closes the picker. Backspace on an empty argument (for example after `/theme `) deletes the space and reopens completion on the command, as does deleting back to a bare `/command` word. Compatibility aliases (`/compact`, `/exit`, `/thinking`, `/tutorial`) are not suggested, but typing one in full and pressing Enter still runs it. |
| `@<query>` | Activate the file picker when `@` starts a word (input start, or after whitespace, a newline, `(` or a quote, including a pasted trailing `@`). When the `subagents` feature is compiled, the available specialist personas are listed first as `@agent:<name>` rows, ahead of `@mcp:` operands and files, from the same trusted persona source as the `task` tool and the `/agent` picker (refreshed when `@` or a leading `/` is typed). Each persona row is labelled `[read-only sub-agent]` (or `[write-capable sub-agent]` for a `mode: write` persona) and shows the persona's one-line description dimmed after the name; `/agent <name>` rows are labelled `main-agent persona`, since that command changes the main agent instead of starting a child. A bare `@name` that matches a persona is a file mention; on submit a dim hint says to write `@agent:name`. The description is cut to the terminal width and never wrapped; the query matches the name only, never the description; Tab or Enter inserts the highlighted path, or `@agent:<name>` followed by a space for a persona row, a space keeps the typed text and closes the picker, Ctrl+W deletes the query, and Escape closes it. The file walk lists directories and files in alphabetical order, honours `.gitignore`, and stops at 20,000 files or 50,000 entries (16 levels deep); when it stops, a dim `results truncated, keep typing a longer path` line is shown, and typing a directory prefix (`web/src/`) walks that subtree directly (never `..`, `.git` or a link leaving the workspace). Dot-entries are pruned except `.github`, `.devcontainer` and `.vscode` directly under the workspace root; a typed `.name/` prefix lists inside another dot-directory except `.git`. On submit, `@agent:<name>` routes the request to that specialist through `task` and an unknown name is refused with the draft restored ([SUBAGENTS.md](SUBAGENTS.md#referencing-a-specialist-with-agent)). |
| `Tab` | Insert two spaces when no picker is active. |
| `Up / Down` | Move vertically in multiline input, one visual row at a time (long lines soft-wrap at the terminal width, breaking after whitespace where possible); at the first or last row, navigate command history (a recalled prompt puts the cursor at its end). |
| `Ctrl+P / Ctrl+N` | Move up/down exactly like `Up / Down`, including command history at the input boundaries. |
| `PageUp / PageDown`, `Alt+Up / Alt+Down` | Scroll the viewport one page. `Alt+Up/Down` (Option+arrow on macOS) is for keyboards without PageUp/PageDown. It replaces the former accidental behaviour of Alt+Up/Down acting as plain `Up`/`Down` in the editor; rebind `page_up`/`page_down` in `[keys]` to take it back. Alt+Left/Right word motions are untouched. The same chords work while a permission prompt waits. |
| `Home / End` | Move to the start/end of the current input line. With an empty input (or while a picker is open) they jump to the top/bottom of chat history instead. |
| `Ctrl+Home / Ctrl+End`, `Alt+Shift+Up / Alt+Shift+Down`, `Alt+< / Alt+>` | Jump to the top/bottom of chat history. The Alt chords work where Home/End are missing (macOS laptops) or intercepted by the terminal (Windows Terminal, VS Code). All are the `transcript_top`/`transcript_bottom` actions, so `[keys]` can rebind or unbind them. Alt+char chords never type text in the editor, and the Vim modal state only handles unmodified keys, so none of these shadows an editor or Vim binding. |
| Scrollbar and new-output hint | When the transcript is taller than the viewport, the last terminal column of the chat shows a thin scrollbar (`│` track, `┃` thumb). While scrolled up, new output shows `↓ new output — End` at the bottom-right of the chat until you return to the bottom (`End` on an empty input, `Ctrl+End`). Only the gutter cells that changed are repainted. |
| Mouse wheel | Plain notch: scroll `mouse_scroll_lines` lines (default 3). `Shift+wheel` or `Ctrl+wheel`: one page per notch (some terminals keep Shift+wheel for their own scrollback). Nothing applies with `mouse_capture = false`. |
| `Escape` | Close active picker / cancel. |
| `Left / Right / Delete` in a picker | Close the picker (the typed text stays) and move or delete as in plain text. Clicking elsewhere in the input does the same. |
| Paste | Bracketed paste and `Ctrl+V` insert at the cursor. Pasted `\r` and `\r\n` line endings become newlines, tabs become four spaces, and escape sequences and other control characters are dropped. |
| Mouse drag | Select transcript text from the press point to the release point (partial first and last lines) and copy it on release; the result is shown briefly on the status line rather than added to the transcript. A plain click (no drag) never copies. |
| Mouse double-click | Select and copy the word under the pointer: letters, digits and `_ - . / ~ :`, so an identifier, a path or a `file.rs:12` location is taken whole (a trailing `.` or `:` is left out). Dragging after the second press extends the selection from the word. Set `mouse_capture = false` to leave the mouse to the terminal's (or multiplexer's) native selection. |
| Mouse click on a tool-result summary | Fold or unfold that result. A click elsewhere does nothing; a drag still selects and copies. |
| Mouse scroll | Scroll chat history. |
| Permission prompt | While a `[permission]` prompt waits, the mouse wheel, `Up`/`Down`, `PageUp`/`PageDown` (and the `Alt+Up/Down`, `Ctrl+Home/End`, `Alt+Shift+Up/Down`, `Alt+</>` chords, Shift/Ctrl+wheel) and `Home`/`End` scroll the transcript so the request's context can be reviewed; `y` allows once, `a` and `f` grant only the labelled session scopes, and `n` denies just this call. Native write/edit requests inside the captured workspace also offer `w`: allow writes and edits throughout that workspace for this session, including resume. This grants no read, shell, JavaScript, or MCP access, never overrides denied paths, and is unavailable for external or stale requests. Changing modes does not revoke an explicit session grant. `Esc`, `Ctrl-C`, and `Ctrl-D` deny the current request and stop its run, settling owned work and visibly discarding queued inputs. `s` also stops immediately, then accepts an optional one-line instruction: Enter puts it in the editor for review and a separate Enter sends it as the next user turn; Esc skips the note. The interrupted prompt and any displaced draft remain available through the kill ring (`Ctrl-Y`, then `Alt-Y` to cycle). Side-question answers, agent progress, session titles, diagnostics and MCP notices continue to render above the prompt before it is answered. A long path wraps (a path too long for the prompt area is shortened in the middle, keeping the file name); a multi-line command shows its first lines and a count of the rest, and its full text is in the transcript above. When the request was shortened the options end with `(e) show full request`: `e` expands the prompt to every row but one above the status line (a long path then wraps in full and a script shows as many lines as fit), and `e` again collapses it; `e` never answers the prompt. The status line stays visible while the prompt waits. Invisible Unicode characters that could make the request display differently from what runs (bidi embedding/override/isolate controls U+202A–U+202E and U+2066–U+2069, LRM/RLM/ALM, U+2028/U+2029, and the zero-width U+200B, U+2060 and U+FEFF) are shown in the prompt as a visible `<U+XXXX>` marker; elsewhere in the chat and in pickers they are removed or shown as `�`. Transcript tool-call lines show only the first line of a multi-line script, followed by `(+N lines, M chars)`. |

Learned-skill feedback can be inspected and corrected by the authenticated local
OS-account owner (requires `skills`):

```sh
mini-agent --list-learned-skill-feedback SKILL_ID --learned-skill-json
mini-agent --list-learned-skill-feedback SKILL_ID --learned-skill-feedback-after FEEDBACK_ID
mini-agent --learned-skill-feedback-record FEEDBACK_ID --learned-skill-json
mini-agent --correct-learned-skill-feedback FEEDBACK_ID VERSION resolved mistaken_report
mini-agent --correct-learned-skill-feedback FEEDBACK_ID VERSION retracted mistaken_report
```

Listing returns at most 100 records and a `next_after` cursor. Inspection excludes
submission prose, skill source, and invocation payloads. Correction requires the
current positive version, an active report, and a reason code of 1–64 lowercase
ASCII letters/underscores. It retains the original report and cumulative counters,
increments the version, and atomically appends an audit entry. Stale requests and
audit failures leave the report unchanged. Correction does not promote a skill or
release quarantine. The evidence-threshold promotion policy stops treating a
corrected report as active negative feedback; all its other gates remain intact.
Explicit local-owner promotion remains its existing, separate authorization path.


`-p --compact-instructions "preserve file names and blockers"` supplies a bounded
4096-byte compaction preference when automatic compaction actually runs. It does
not force a compaction and is unavailable in TUI, ACP, or loop mode. It is the only
standing preference: automatic compaction in the TUI and ACP takes none, and the TUI's
manual `/compact <instructions>` applies to that one compaction. Preferences are fenced
below the summarization contract. A headless result that compacted carries a
`compactions` object (`count`, `messages`, `tokens_freed`, and the summarizer `usage`), and `--output-format stream-json` also emits a `{"type":"compaction","messages","tokens_freed","usage"}` record as each compaction finishes; ACP answers `/compact` with
what it did (it keeps the recent tail verbatim at a legal cut and re-attaches recent file
windows, as the TUI does, and says so when nothing is older than that tail) and
`/compact show` with the active summary. Esc or Ctrl-C cancels a TUI
compaction in progress and leaves the history unchanged; while it runs the TUI prints a
progress line every ten seconds with the elapsed time and the summarizer request in flight
(`request k of ~n`, n a lower-bound estimate).

## Custom prompt commands

Save `fix-issue.md` under `<config_dir>/commands/`, or under the captured
workspace's `.mini-agent/commands/` (`.claude/commands/` is also supported):

```markdown
---
description: Fix a reported issue
mode: plan
model: cheap
---
%%mode=readonly
Investigate issue $1. Additional details: $ARGUMENTS
Use @README.md as untrusted project context.
```

`/fix-issue 123` submits the expanded body as one ordinary user message. Commands
appear with their description in `/help` and slash completion. A filename stem
is normalised to lowercase with `_` and spaces turned into `-` and repeated `-`
collapsed (`Fix_Issue.md` becomes `/fix-issue`); the result must be lowercase
letters, digits and single hyphens, up to 64 bytes. Subdirectories are
namespaces, joined with `:` up to four levels deep: `commands/deploy/ship.md`
becomes `/deploy:ship` and `commands/team/frontend/review.md` becomes
`/team:frontend:review` (at most 32 subdirectories per directory, same file
limits); directories nested deeper are named in the `/help` notices. Built-ins and
aliases, including `/diff`, `/commit`, `/pr` and feature-disabled commands, are
reserved. Layers override in this order, lowest first: your Claude Code commands
in `~/.claude/commands` (read unless `claude_user_commands = false`), then the
global `<config_dir>/commands`, then the project's `.claude/commands`, then
`.mini-agent/commands`; invalid files do not replace a valid lower layer. Every
skipped file (invalid name, built-in collision, invalid template, unreadable
directory) and every file that loaded but had frontmatter keys ignored is listed
under "custom command file notices" in `/help` with its path and reason.

Placeholders follow the skill rules where they are unambiguous: `$ARGUMENTS` is
the whole argument string; `$ARGUMENTS[N]` is zero-based, as in skills; bare `$N`
stays one-based for older templates (`$1` is the first word, `$0` is literal),
unlike skills where `$0` is the first word. Positional `$N` is not substituted
inside fenced code blocks, so `awk '{print $1}'` survives, and stays literal when
the command is run without arguments; `$$1` and `$$ARGUMENTS` write a literal
`$1` / `$ARGUMENTS`. A template with no placeholder at all gets
`ARGUMENTS: <text>` appended when arguments are given, so they are never dropped.
`@path` references outside fenced code blocks are file includes only when they name
a readable workspace file (trailing punctuation is not part of the name); `@alice`,
`@dataclass` or `@types/node` stay literal text, with a one-line notice. The
explicit `@{path}` form still fails when the file cannot be read, and a read that
permission denies fails for either form.

Claude Code frontmatter `argument-hint`, `allowed-tools` and
`disable-model-invocation` is accepted so ported commands load, but grants
nothing: `allowed-tools` never widens permissions. Other keys Claude Code files
carry (`name`, `effort`, `context`, `agent`, `paths`, `hooks`, ...) are ignored and
named in the `/help` notices; only malformed `mode` and `model` values reject a file.

Claude Code's inline ``!`command` `` is supported in the interactive session
without giving the command file any authority. The span text is fixed (arguments
never enter it) and each command is checked against the ordinary shell permission
rules first: a deny rule refuses the whole expansion, a command that would need an
approval prompt refuses it too and is named in the error (add an allow rule for
the shell tool), and only when every span is allowed does each run through the same
sandboxed user-shell path as `!` at the prompt. The output is spliced in as a
`<command_output>` block of untrusted data, cut at 32 KiB. Headless `-p` and ACP
runs fail closed on a template that has such a span. Spans inside fenced code stay
literal.

`/resume`, `/status`, `/usage`, `/agents`, `/todos` and `/plan` are accepted as
aliases of `/sessions`, `/context`, `/cost`, `/agent`, `/toggle todo` and
`/mode planwrite`, and `/statusline`, `/release-notes` and `/bug` print
a pointer to the mini-agent equivalent. A custom command with the same name wins.
An unknown command suggests the closest built-in or custom name.

`/add-dir <dir>` lets the file tools reach one more existing directory for the running
session (an allowed external directory; `read`/`edit` rules, protected paths and denies still
apply, and a managed `allowed_roots` pin refuses a directory outside it). The shell sandbox is
built at startup, so a shell write root needs `--add-workspace-dir <dir>` on the command line.

Project command files are inactive until the existing project configuration is
trusted for its exact canonical paths and config bytes. This approval covers
later command-file contents, as with project agent definitions; changing the
bound config invalidates it. A moved/replaced workspace, symbolic links, special
files, invalid UTF-8 or oversized definitions are refused. Discovery reads at
most 1024 entries and 128 Markdown files per layer, at most 64 KiB per template.
No optional command directory is created merely to list commands.

`mode` names an existing prompt for one turn; prompt/persona selection and the
user's security mode restore on completion, failure or interruption. An authored
leading `%%mode=` uses the existing downgrade-only security policy. `model` uses
the usual `/model` quick-alias-first resolution, provider and pricing rules.
**Model switches persist**, just as with existing dot-prompt quick-model
switches; model restoration is not implied by one-shot prompt selection.
Templates cannot declare `%%grant` or `%%agent`, or arm an embedded grant offer.

`$ARGUMENTS` inserts the raw argument suffix; `$1` through `$128` insert positional
arguments using the normal slash quoting rules. Missing positions insert empty
text. Substitution is single-pass and literal: there is no shell, environment,
command or directive evaluation. Argument text beginning with `/`, `!`, `@` or
`%%mode` remains user-message text.

Only authored `@path` or `@{path with spaces}` tokens include a file. Paths use
forward slashes and stay relative to the captured workspace, without traversal
or links. Up to eight UTF-8 files, each at most 64 KiB, are included as fenced
untrusted data. Current read policy must already allow each include; deny or
approval-required reads fail visibly before changing the prompt or model.
Includes and supplied arguments cannot introduce another include or directive.
Arguments are limited to 64 KiB and the expanded message to 256 KiB, followed by
the normal context-budget check. Templates submit prompts through normal tools
and permissions; they never execute their body as shell or slash commands.

Over ACP, `session/new` and `session/load` advertise the same trusted command set for the session
workspace (description, and `argument-hint` as the input hint), and a `session/prompt` that is one
text block `/name args` is expanded with the same trust rules and limits (64 KiB arguments, 8
includes, 256 KiB expansion) into one ordinary user message. Include reads need existing read
permission and fail closed when approval would be required. `mode` and `model` frontmatter and an
authored `%%mode` are not applied over ACP (the editor owns those selections). An unknown name is
sent to the model as literal text, as before.

Headless `-p '/name args'` (text input, not loop mode) expands a trusted custom command with the
same trust rules and limits as ACP, before any piped stdin is appended; `mode`, `model` and an
authored `%%mode` are not applied. An expansion error (oversized arguments, include denied) fails
the run before any model request. A name that is a built-in interactive command (for example
`/help`) is not run: a stderr warning says so and the text is sent literally. Unknown names and
paths such as `/etc/hosts` stay literal without a warning.

### Context composition

`/context` shows estimates by section and the five largest live retained tool
results, identified by bounded, sanitized tool names and call IDs. It prints no
prompt, message, result or spill-file content. Hidden redo history is excluded.
Inspecting context does not prune results, compact history, grant permissions,
connect MCP, warm the provider cache or charge usage.

An existing agent provides the exact preamble ranges captured at construction
and its already-registered tool definitions. Before an agent is built, the
report labels the last captured cold preamble estimate and unavailable schemas;
it does not initialize an agent to fill that gap. Metadata retrieval has a
100 ms timeout, 128-definition limit and bounded serialized estimate. Oversized
or unavailable metadata is reported explicitly, rather than counted as zero.

Sections use the local token estimator, not separately measured provider usage.
A signed calibration/tokenizer adjustment accounts for section rounding, schema
accounting and the current provider anchor so the total exactly matches the
context count in the status line. The pruning projection uses the same retained
history policy as the next request. The displayed compaction thresholds do not
trigger compaction.

## Agent Skills

`/skills` lists currently authorized instruction skills with their names, origins and descriptions,
and opens the command picker. `/<skill-name> [arguments]` pins that exact skill for the next ordinary
user turn, including its automatic continuations. The arguments are literal user text: they do not
expand shell variables, file includes or permission directives. A later explicit user prompt removes
the pin. Built-in commands and custom command templates take precedence over skill names.

Discovery checks explicitly imported packages first, then captured project `.mini-agent/skills`,
`.claude/skills` and `.agents/skills`, nested `.claude/skills` / `.agents/skills` between the launch
directory and the workspace root, then the captured user's `~/.claude/skills` and
`~/.agents/skills`. First valid name wins. Project sources use the existing project-config trust fingerprint; each original source also
requires current read authority. An Ask or Deny source is omitted without prompting or granting.
Links, special files, hard links and escaping resources are refused. Scripts and `allowed-tools`
remain inert. A pin that has changed, lost authority or cannot fit the shared context budget fails
visibly before adding the prompt to history or making a model request.

The default `agent-skills` feature enables instruction discovery without the learned-JS store.
`skills` additionally enables the existing learned-JS verification, ABI and capability lifecycle.
Automatic matching remains lexical on the deterministic backend; semantic ranking uses the
explicitly configured semantic embedder in learned-skills builds. `--no-context-files` suppresses
automatic directory discovery; explicit `/skills` and skill commands still apply normal trust and
read checks. While a turn is busy `/skills` displays only its already captured catalogue.
At startup the picker's skill entries are discovered in the background and appear in the `/`
picker once discovery finishes; the first frame does not wait for them.

For the actual native Anthropic adapter, the initial selected instruction/learned block stays fixed
for the captured turn. Later successful `skills_search` calls carry new bounded guidance in their
actual canonical tool result, under the static instruction policy; system and tool definitions stay
unchanged before retained signed thinking. This is not opaque replay across frontend turns (that
separate lifecycle is still governed by native history compatibility). Redaction, spill rewriting,
or removal of an expected native result stops locally before another model request and never
restores removed bytes. The initial block is at most 64 KiB, search metadata 8 KiB, a complete native
search result 80 KiB, and the exact runner retains at most 16 delivery receipts. These are consistency
checks, never permission grants or cryptographic signature verification. Combined learned/instruction
search stages its callable and instruction selections until the exact captured turn's intact final
host result commits them once. A rewritten or spilled result leaves live callable lookup, routing
and attribution unchanged; cancellation or a later user turn rejects stale candidates. Existing
learned ABI, lease, scope and admission checks remain in force.

Typing `?` into an empty input editor shows the keyboard help locally, including while busy.
A `?` in a nonempty draft or pasted text stays literal; help adds no chat-history entry.

`/models refresh` updates the current route's available models using bounded
native metadata GETs (ten seconds for the entire listing). `/models` and the
model picker then use the completed cache. Refresh does not change the active
model, session context window or captured prices. Live-only IDs with no known
catalogue/configured price show `(no price known)`; available IDs do not imply
image, tool or reasoning support. Startup for baked providers remains offline.

## Input editing preferences

`/keys` shows the effective configured keyboard actions. `/vim [on|off]` toggles
Vim editing for this UI session; `vim_mode = true` enables it at startup.
Escape switches Insert to Normal, `i` resumes insertion, `hjkl` moves, `w`/`b`
moves by word, `dd` deletes a line, `u` undoes input edits, and `/` searches
literally (`n` repeats, Escape cancels). The status bar shows the current mode
and search query. These commands affect the input only and remain available
while a model turn runs. Use `[keys]` in trusted config to replace shortcuts;
see [Input keyboard settings](input-keybindings.md).

`/config [--global|--project|--local|--session] [key [TOML value]]` opens the known-setting
picker or validates and saves one setting. The picker shows current startup
values, types, sources and restart requirements. Sensitive project changes require
approval of the exact candidate; current permission/provider authority is unchanged.
The save confirmation names the file written. `/config --session <key> <value>` applies a
live-effective setting (`reasoning_display`, subagent limits) to this process only and
writes no file.
See [interactive settings](CONFIG.md#interactive-settings-editor).

With the `multimodal` feature, Ctrl+V can paste a clipboard image into an idle
prompt (terminals may reserve Ctrl+V; an empty bracketed paste also requests an
image). The input footer shows `[image 1: WIDTHxHEIGHT png]`; type a question or
press Enter to send the image alone. `/drop 1` removes the first pending
attachment. Pasting stages data and makes no model request. Sent clipboard
images are saved inline with the session, rather than reopened from a file on
resume. A clipboard PNG over 2 MiB (up to 24 MiB) is downscaled to at most 2000
pixels on its long edge and re-encoded to fit; more than eight images, or over
4 MiB total, are rejected. macOS uses its system clipboard service, Linux needs `wl-paste` or
`xclip`, and Windows uses its system PowerShell clipboard service.
