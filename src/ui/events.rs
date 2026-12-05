use compact_str::CompactString;

use crate::cli::Cli;
use crate::config::Config;
use crate::context::ContextFiles;
use crate::session::{MessageRole, Session};
use crate::ui::feed::BlockStyle;
use crate::ui::renderer::Renderer;

pub fn format_time(rfc3339: &str) -> CompactString {
    let dt = rfc3339.parse::<jiff::Timestamp>().ok();
    let dt = match dt {
        Some(dt) => dt,
        None => return CompactString::new(rfc3339),
    };
    let local = dt.to_zoned_datetime(jiff::tz::TimeZone::system());
    let now = jiff::ZonedDateTime::now();
    if local.date() == now.date() {
        CompactString::new(local.strftime("%H:%M").to_string())
    } else if local.year() == now.year() {
        CompactString::new(local.strftime("%b %d %H:%M").to_string())
    } else {
        CompactString::new(local.strftime("%Y-%m-%d %H:%M").to_string())
    }
}

pub fn render_session(
    renderer: &mut Renderer,
    session: &Session,
    _cli: &Cli,
    cfg: &Config,
    context: &ContextFiles,
) -> anyhow::Result<()> {
    renderer.clear_content()?;
    let feed = renderer.feed_mut();
    if context.agents.is_some() {
        feed.push_line(BlockStyle::System, "[system] loaded AGENTS.md");
        feed.push_line(BlockStyle::Plain, "");
    }
    #[cfg(feature = "archmd")]
    if context.architecture.is_some() {
        feed.push_line(BlockStyle::System, "[system] loaded ARCHITECTURE.md");
        feed.push_line(BlockStyle::Plain, "");
    }
    if !session.compactions.is_empty() {
        feed.push_line(
            BlockStyle::System,
            format!(
                "compacted {} times (saved ~{} tokens)",
                session.compaction_count(),
                session
                    .compactions
                    .last()
                    .map(|c| c.token_savings)
                    .unwrap_or(0),
            ),
        );
        if let Some(summary) = session.compacted_context().0 {
            feed.push_line(
                BlockStyle::System,
                format!(
                    "previous summary ({} lines, /compact show)",
                    summary.lines().count()
                ),
            );
        }
        feed.push_line(BlockStyle::Plain, "");
    }
    push_session_records(
        feed,
        &session.messages,
        cfg,
        Some(&session.tool_call_provenance),
    );
    if session.messages.is_empty() {
        feed.push_line(
            BlockStyle::Welcome,
            welcome_header(&session.model, &context.workspace_root),
        );
        feed.push_line(
            BlockStyle::Welcome,
            "──────────────────────────────────────────────────",
        );
        push_runtime_availability(feed, &crate::provider::js_runtime_report());
        feed.push_line(
            BlockStyle::Welcome,
            "Ready to code; type a request or '/' for commands",
        );
        feed.push_line(BlockStyle::Welcome, "Run /welcome or /tutor to get started");
        feed.push_line(BlockStyle::Plain, "");
        feed.push_line(BlockStyle::Plain, "");
    }
    Ok(())
}

/// The first welcome line. The workspace directory name comes from the
/// filesystem, so it is sanitised like any other untrusted terminal text.
fn welcome_header(model: &str, workspace_root: &std::path::Path) -> String {
    let cwd_str = workspace_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(".");
    format!(
        "[>] {} {} | {} | {}",
        crate::product::PUBLIC_NAME,
        env!("CARGO_PKG_VERSION"),
        model,
        sanitize_output(cwd_str),
    )
}

/// The line number a diff row's gutter shows, when it carries one.
fn diff_row_number(row: &crate::agent::tools::mutation_diff::DiffRow) -> Option<u32> {
    use crate::agent::tools::mutation_diff::DiffKind;
    match row.kind {
        DiffKind::Delete => row.old_line,
        DiffKind::Add | DiffKind::Context => row.new_line,
        DiffKind::Hunk | DiffKind::Notice => None,
    }
}

/// Append a bounded historical mutation preview without opening its path.
/// Rows contain inert text; semantic colors are renderer-owned, never ANSI
/// supplied by files/model output. The ordinary result text limit is separate.
pub(crate) fn push_mutation_diff(
    feed: &mut crate::ui::feed::Feed,
    anchor: &str,
    diff: &crate::agent::tools::mutation_diff::MutationDiff,
    cfg: &Config,
) {
    use crate::agent::tools::mutation_diff::DiffKind;
    if !diff.bounded()
        || matches!(
            cfg.show_tool_details
                .as_ref()
                .map(|setting| setting.resolve()),
            Some(crate::config::ResolvedShowToolDetails::Off)
        )
    {
        return;
    }
    let limit = cfg.mutation_diff_options().max_lines;
    if limit == 0 {
        return;
    }
    if diff.imported {
        feed.place_after_anchor(
            anchor,
            BlockStyle::ToolResult,
            "Imported recorded mutation preview (not current file state)",
        );
    }
    // Right-aligned line-number gutter: the new line for added and context
    // rows, the old line for deleted rows. Rows stored without numbers (older
    // sessions) and non-code rows render without a gutter, as before.
    let gutter_width = diff
        .rows
        .iter()
        .take(limit)
        .filter_map(diff_row_number)
        .max()
        .map_or(0, |max| max.to_string().len());
    feed.place_rows_after_anchor(
        anchor,
        diff.rows.iter().take(limit).map(|row| {
            let (style, prefix) = match row.kind {
                DiffKind::Add => (BlockStyle::DiffAdd, "+"),
                DiffKind::Delete => (BlockStyle::DiffDel, "-"),
                DiffKind::Context => (BlockStyle::ToolResult, " "),
                DiffKind::Hunk => (BlockStyle::DiffHunk, ""),
                DiffKind::Notice => (BlockStyle::ToolResult, ""),
            };
            let gutter = match diff_row_number(row) {
                Some(number) => format!("{number:>gutter_width$} "),
                None if gutter_width > 0
                    && matches!(
                        row.kind,
                        DiffKind::Add | DiffKind::Delete | DiffKind::Context
                    ) =>
                {
                    " ".repeat(gutter_width + 1)
                }
                None => String::new(),
            };
            (
                style,
                format!("{gutter}{prefix}{}", sanitize_for_review(&row.text)),
            )
        }),
    );
    let omitted = diff
        .omitted_rows
        .saturating_add(diff.rows.len().saturating_sub(limit));
    if omitted > 0 {
        feed.place_after_anchor(
            anchor,
            BlockStyle::ToolResult,
            format!("(+{omitted} more diff rows omitted)"),
        );
    }
    if diff.clipped_rows > 0 {
        feed.place_after_anchor(
            anchor,
            BlockStyle::ToolResult,
            format!("({} long diff rows clipped)", diff.clipped_rows),
        );
    }
}

/// Replay stored messages into the feed. A tool result is placed directly
/// under its own call (matched by tool-call id), as the live view does, so a
/// response that issued several calls before any result replays as
/// call/result pairs instead of all calls followed by all results. Results
/// without a retained call are appended in stored order.
#[cfg(test)]
pub(crate) fn push_session_messages(
    feed: &mut crate::ui::feed::Feed,
    messages: &[crate::session::SessionMessage],
    cfg: &Config,
) {
    push_session_records(feed, messages, cfg, None);
}

/// Replay one stored message as a single block whose every line carries
/// `prefix`. The feed wraps each line on its own, so the rows are those of one
/// block per line, without spending a block (and its caches and retention
/// slot) on each line of a long prompt. An empty message adds nothing.
fn push_prefixed_message(
    feed: &mut crate::ui::feed::Feed,
    style: BlockStyle,
    prefix: &str,
    content: &str,
) {
    let safe = sanitize_output(content);
    let mut text = String::with_capacity(safe.len() + prefix.len() * 4);
    for (index, line) in safe.lines().enumerate() {
        if index > 0 {
            text.push('\n');
        }
        text.push_str(prefix);
        text.push_str(line);
    }
    if !text.is_empty() {
        feed.push_block(style, text);
    }
}

fn push_session_records(
    feed: &mut crate::ui::feed::Feed,
    messages: &[crate::session::SessionMessage],
    cfg: &Config,
    provenance: Option<
        &std::collections::BTreeMap<CompactString, crate::session::PersistedCallProvenance>,
    >,
) {
    let mut shown_reasoning = std::collections::BTreeSet::new();
    for msg in messages {
        match msg.role {
            // Stored text is raw (the live view sanitised only what it
            // painted), so every role is sanitised again on replay.
            MessageRole::User => {
                push_prefixed_message(feed, BlockStyle::User, "> ", &msg.content);
            }
            MessageRole::Assistant => {
                feed.push_block(BlockStyle::Agent, sanitize_output(&msg.content).to_string());
            }
            MessageRole::System => {
                push_prefixed_message(feed, BlockStyle::System, "# ", &msg.content);
            }
            MessageRole::ToolCall => {
                if let Some(recorded) = msg.tool_call_id.as_ref().and_then(|id| provenance?.get(id))
                {
                    for item in &recorded.reasoning {
                        if item
                            .id
                            .as_deref()
                            .is_some_and(|id| shown_reasoning.contains(id))
                        {
                            continue;
                        }
                        // Only human-readable recorded text is presentation.
                        // Signatures, encrypted and redacted payloads stay opaque.
                        let mut text = String::new();
                        for block in &item.blocks {
                            let content = match block {
                                crate::session::PersistedReasoningBlock::Text { text, .. }
                                | crate::session::PersistedReasoningBlock::Summary { text } => {
                                    text.as_str()
                                }
                                _ => continue,
                            };
                            let remaining = (2 * 1024 * 1024usize).saturating_sub(text.len());
                            if remaining == 0 {
                                break;
                            }
                            if !text.is_empty() {
                                text.push('\n');
                            }
                            let mut end = content.len().min(remaining.saturating_sub(1));
                            while !content.is_char_boundary(end) {
                                end -= 1;
                            }
                            text.push_str(&content[..end]);
                        }
                        if !text.is_empty() {
                            if let Some(id) = item.id.as_deref() {
                                shown_reasoning.insert(id);
                            }
                            feed.push_block(BlockStyle::Reasoning, text);
                        }
                    }
                }
                feed.push_anchored_block(
                    msg.tool_call_id.as_deref().unwrap_or(""),
                    BlockStyle::Tool,
                    format!("◈ {}", replayed_tool_call(&msg.content)),
                );
                if let Some(diff) = &msg.recorded_diff {
                    push_mutation_diff(feed, msg.tool_call_id.as_deref().unwrap_or(""), diff, cfg);
                }
            }
            MessageRole::ToolResult => {
                let block = tool_result_block(&msg.content, persisted_error(msg), cfg);
                let anchor = msg.tool_call_id.as_deref().unwrap_or("");
                if feed.place_block_after_anchor(anchor, block) {
                    // Sits under its call, before the call's own spacer.
                    continue;
                }
            }
            MessageRole::SubagentToolCall => {
                feed.push_line(
                    BlockStyle::Tool,
                    format!("⌥ {}", replayed_tool_call(&msg.content)),
                );
            }
        }
        feed.push_line(BlockStyle::Plain, "");
    }
}

/// Announce a JavaScript runtime / learned-skill subsystem the worker
/// containment preflight refused, so the startup banner carries the signal an
/// operator would otherwise only get from `/toggle` or `--print-config`.
///
/// Pushes nothing when both subsystems are live or were never compiled in;
/// [`crate::startup::js_runtime_banner_lines`] owns that decision and the
/// verbatim reason text.
fn push_runtime_availability(
    feed: &mut crate::ui::feed::Feed,
    report: &crate::provider::JsRuntimeReport,
) {
    for line in crate::startup::js_runtime_banner_lines(report) {
        feed.push_line(BlockStyle::Error, line);
    }
}

/// The transcript block for a stored tool result: folded per `tool_output`
/// like the live view. A record without a stored failure flag (written before
/// the flag existed) is a failure only when it is one of mini-agent's own
/// failure renderings.
/// The stored failure flag of a tool result, when the record carries one.
fn persisted_error(msg: &crate::session::SessionMessage) -> Option<bool> {
    match &msg.tool {
        Some(crate::session::PersistedToolMessage::Result { is_error: true, .. }) => Some(true),
        _ => None,
    }
}

fn tool_result_block(
    content: &str,
    stored_error: Option<bool>,
    cfg: &Config,
) -> crate::ui::feed::Block {
    let (name, output) = content.split_once(":\n").unwrap_or(("", content));
    if name == "todo_write" {
        return crate::ui::feed::Block::new(BlockStyle::ToolResult, sanitize_output(output));
    }
    let view = crate::ui::tool_output::tool_result_view(
        output,
        stored_error.unwrap_or_else(|| crate::ui::tool_output::is_legacy_failure_rendering(output)),
        cfg.resolve_tool_output(),
    );
    if view.foldable() {
        crate::ui::feed::Block::foldable(
            BlockStyle::ToolResult,
            view.collapsed,
            view.expanded,
            view.start_expanded,
        )
    } else {
        crate::ui::feed::Block::new(BlockStyle::ToolResult, view.initial())
    }
}

pub fn show_welcome(renderer: &mut Renderer) -> std::io::Result<()> {
    let feed = renderer.feed_mut();
    feed.push_line(
        BlockStyle::Welcome,
        "──────────────────────────────────────────",
    );
    feed.push_line(
        BlockStyle::Welcome,
        format!("  {} Quickstart", crate::product::PUBLIC_NAME),
    );
    feed.push_line(
        BlockStyle::Welcome,
        "──────────────────────────────────────────",
    );
    feed.push_line(BlockStyle::Plain, "");
    feed.push_line(BlockStyle::Tool, "  Pickers:");
    feed.push_line(
        BlockStyle::Plain,
        "    @<path>     File picker / auto-complete paths",
    );
    feed.push_line(
        BlockStyle::Plain,
        "    !<command>  Run a shell command (command/output stored as a user message)",
    );
    feed.push_line(
        BlockStyle::Plain,
        "    .<prompt>   Switch prompt or one-shot .<prompt> <message>",
    );
    feed.push_line(
        BlockStyle::Plain,
        "    .autoconfig Guided configuration prompt",
    );
    feed.push_line(BlockStyle::Plain, "");
    feed.push_line(BlockStyle::Tool, "  Slash Commands:");
    feed.push_line(BlockStyle::Plain, "    /model        Switch model");
    feed.push_line(
        BlockStyle::Plain,
        "    /prompt       List / activate prompts",
    );
    feed.push_line(BlockStyle::Plain, "    /permissions  Change approval mode");
    feed.push_line(BlockStyle::Plain, "    /mode         Change security mode");
    feed.push_line(BlockStyle::Plain, "    /clear        Clear session");
    feed.push_line(BlockStyle::Plain, "    /undo         Undo last exchange");
    feed.push_line(
        BlockStyle::Plain,
        "    /compress     Free context window space",
    );
    feed.push_line(BlockStyle::Plain, "    /help         Show all commands");
    feed.push_line(BlockStyle::Plain, "");
    feed.push_line(BlockStyle::Tool, "  Keybindings:");
    feed.push_line(BlockStyle::Plain, "    Ctrl+G     Open input in $EDITOR");
    feed.push_line(BlockStyle::Plain, "    Ctrl+O     Launch lazygit");
    feed.push_line(
        BlockStyle::Plain,
        "    Ctrl+T     Fold/unfold the latest tool result (/expand n)",
    );
    feed.push_line(
        BlockStyle::Plain,
        "    /command   Command picker (Tab inserts, Enter runs)",
    );
    feed.push_line(
        BlockStyle::Plain,
        "    @query     File picker (Tab/Enter inserts)",
    );
    feed.push_line(
        BlockStyle::Plain,
        format!("  Website: {}", crate::product::WEBSITE_URL),
    );
    feed.push_line(BlockStyle::Plain, "");
    feed.push_line(
        BlockStyle::Welcome,
        "──────────────────────────────────────────",
    );
    feed.push_line(BlockStyle::Plain, "");
    Ok(())
}

/// A stored tool-call summary replayed as one transcript row: a multi-line
/// script shows its first line and a line/char count, like the live view.
fn replayed_tool_call(content: &str) -> String {
    crate::ui::utils::compact_multiline(&sanitize_output(content), 240)
}

/// Spaces a tab expands to. A raw tab moves the cursor to the terminal's next
/// tab stop, which desynchronises the renderer's width accounting.
const TAB_SPACES: &str = "    ";

/// Whether `c` is an invisible Unicode format character that can make text
/// display differently from what it is: the bidi embedding, override and
/// isolate controls (U+202A..U+202E, U+2066..U+2069), the LRM/RLM/ALM marks
/// (U+200E, U+200F, U+061C), the line and paragraph separators
/// (U+2028, U+2029), and the zero-width space, word joiner and BOM
/// (U+200B, U+2060, U+FEFF). A right-to-left override lets a prompt-injected
/// command render reversed ("Trojan Source") in the approval prompt.
///
/// ZWNJ (U+200C) and ZWJ (U+200D) are deliberately kept: Persian, Indic
/// scripts and emoji sequences need them, and they cannot reorder text.
pub fn is_deceptive_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{061c}'
            | '\u{200b}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}'
    )
}

/// Whether [`sanitize_output`] would remove or rewrite `c`: a control
/// character (ESC, a C1 introducer, BEL, `\r`, a tab, `\n`, ...) or a
/// [deceptive format character](is_deceptive_format_char). Fast paths that
/// skip sanitising clean text must use this predicate so they never pass a
/// character the sanitiser would have stripped.
pub fn needs_terminal_sanitizing(c: char) -> bool {
    c.is_control() || is_deceptive_format_char(c)
}

/// Make untrusted text safe to paint: remove every terminal control sequence
/// and control character so model or tool output can never move the cursor,
/// retitle the window, emit hyperlinks or queries, or hide text. Bidi
/// controls and the other [deceptive format
/// characters](is_deceptive_format_char) are removed too, so text can never
/// display reordered.
///
/// Parsing follows ECMA-48: CSI sequences run to their final byte, OSC/DCS/
/// SOS/PM/APC strings run to BEL or ST (and, for display robustness, to the
/// end of the line), `ESC` + intermediates + final is consumed whole, and the
/// 8-bit C1 introducers are treated like their 7-bit forms. `\r\n` becomes
/// `\n`; a lone `\r` becomes a line break rather than silently overwriting (and
/// hiding) what preceded it; a `\r` ending the chunk is dropped because a
/// streamed CRLF may be split across chunks. Tabs expand to spaces.
pub fn sanitize_output(text: &str) -> CompactString {
    sanitize(text, false)
}

/// [`sanitize_output`] for text a person must review before approving it,
/// such as a permission prompt's command: every [deceptive format
/// character](is_deceptive_format_char) is shown as a visible `<U+XXXX>`
/// marker instead of being dropped, so the reviewer sees that the request
/// carried one while the text still displays in its logical order.
pub fn sanitize_for_review(text: &str) -> CompactString {
    sanitize(text, true)
}

/// Text that has been through [`sanitize_output`], with the facts streaming
/// callers need from that pass. Only [`sanitize_delta`] constructs it, so a
/// consumer such as `Feed::append_sanitized` can skip its own control scan.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sanitized {
    text: CompactString,
    has_newline: bool,
    chars: usize,
}

impl Sanitized {
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether the sanitised text contains a line break.
    #[cfg(test)]
    pub fn has_newline(&self) -> bool {
        self.has_newline
    }

    /// Number of `char`s in the sanitised text.
    pub fn char_count(&self) -> usize {
        self.chars
    }
}

impl std::ops::Deref for Sanitized {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

/// [`sanitize_output`] for a streamed delta (a token or reasoning chunk).
/// Clean text, the common case, is checked and measured in one pass and
/// copied once (inline for short tokens).
pub fn sanitize_delta(text: &str) -> Sanitized {
    let mut chars = 0usize;
    let mut has_newline = false;
    let mut clean = true;
    for c in text.chars() {
        chars += 1;
        if c == '\n' {
            has_newline = true;
        } else if needs_terminal_sanitizing(c) {
            clean = false;
            break;
        }
    }
    if clean {
        return Sanitized {
            text: CompactString::from(text),
            has_newline,
            chars,
        };
    }
    let text = sanitize_slow(text, false);
    Sanitized {
        has_newline: text.contains('\n'),
        chars: text.chars().count(),
        text,
    }
}

/// Whether [`sanitize`] would return `text` unchanged: it holds no character
/// other than `\n` that [`needs_terminal_sanitizing`] flags.
pub(crate) fn is_terminal_clean(text: &str) -> bool {
    // Printable ASCII and `\n` are always kept; only other bytes need the
    // per-char check.
    text.bytes()
        .all(|b| (0x20..0x7f).contains(&b) || b == b'\n')
        || !text
            .chars()
            .any(|c| c != '\n' && needs_terminal_sanitizing(c))
}

fn sanitize(text: &str, mark_format_chars: bool) -> CompactString {
    // Fast path: nothing to remove or rewrite, so copy once (inline when short)
    // instead of rebuilding the string char by char.
    if is_terminal_clean(text) {
        return CompactString::from(text);
    }
    sanitize_slow(text, mark_format_chars)
}

fn sanitize_slow(text: &str, mark_format_chars: bool) -> CompactString {
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => result.push('\n'),
            '\r' => match chars.peek() {
                Some('\n') | None => {}
                Some(_) => result.push('\n'),
            },
            '\t' => result.push_str(TAB_SPACES),
            '\x1b' => skip_escape(&mut chars),
            '\u{9b}' => skip_csi(&mut chars),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => {
                skip_control_string(&mut chars);
            }
            // C0 controls, DEL and the remaining C1 controls.
            c if c.is_control() => {}
            c if is_deceptive_format_char(c) => {
                if mark_format_chars {
                    use std::fmt::Write as _;
                    let _ = write!(result, "<U+{:04X}>", u32::from(c));
                }
            }
            c => result.push(c),
        }
    }
    CompactString::from(result)
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

fn in_range(c: char, lo: u8, hi: u8) -> bool {
    (u32::from(lo)..=u32::from(hi)).contains(&u32::from(c))
}

/// Consume the rest of an escape sequence whose `ESC` was just read.
fn skip_escape(chars: &mut Chars<'_>) {
    let Some(&next) = chars.peek() else {
        return;
    };
    match next {
        '[' => {
            chars.next();
            skip_csi(chars);
        }
        ']' | 'P' | 'X' | '^' | '_' => {
            chars.next();
            skip_control_string(chars);
        }
        c if in_range(c, 0x20, 0x2f) => {
            // nF: intermediates, then one final byte (e.g. `ESC ( B`).
            while chars.peek().is_some_and(|&c| in_range(c, 0x20, 0x2f)) {
                chars.next();
            }
            if chars.peek().is_some_and(|&c| in_range(c, 0x30, 0x7e)) {
                chars.next();
            }
        }
        // Two-character Fp/Fe/Fs escapes (`ESC 7`, `ESC M`, `ESC c`, ...).
        c if in_range(c, 0x30, 0x7e) => {
            chars.next();
        }
        // A lone ESC: drop it and keep the following character.
        _ => {}
    }
}

/// Consume CSI parameter and intermediate bytes through the final byte. A
/// character outside the CSI grammar ends the (malformed) sequence and is
/// processed normally.
fn skip_csi(chars: &mut Chars<'_>) {
    while let Some(&c) = chars.peek() {
        if in_range(c, 0x20, 0x3f) {
            chars.next();
        } else if in_range(c, 0x40, 0x7e) {
            chars.next();
            return;
        } else {
            return;
        }
    }
}

/// Consume an OSC/DCS/SOS/PM/APC payload through its terminator: BEL, ST
/// (`ESC \` or U+009C), or a line break, which is kept.
fn skip_control_string(chars: &mut Chars<'_>) {
    while let Some(&c) = chars.peek() {
        match c {
            '\x07' | '\u{9c}' => {
                chars.next();
                return;
            }
            '\x1b' => {
                chars.next();
                if chars.peek() == Some(&'\\') {
                    chars.next();
                }
                return;
            }
            '\n' | '\r' => return,
            _ => {
                chars.next();
            }
        }
    }
}

#[cfg(test)]
mod sanitize_tests {
    use super::{needs_terminal_sanitizing, sanitize_delta, sanitize_for_review, sanitize_output};

    #[test]
    fn clean_text_takes_the_fast_path_without_heap_allocation() {
        assert!(!sanitize_output("plain token").is_heap_allocated());
        assert_eq!(sanitize_output("plain token"), "plain token");
        assert_eq!(sanitize_output("雪 é\nnext"), "雪 é\nnext");
        let long = "x".repeat(100);
        assert_eq!(sanitize_output(&long), long);
    }

    #[test]
    fn sanitized_deltas_report_the_facts_of_the_sanitised_text() {
        let clean = sanitize_delta("雪 a\nb");
        assert_eq!(clean.as_str(), "雪 a\nb");
        assert!(clean.has_newline());
        assert_eq!(clean.char_count(), 5);
        assert!(!sanitize_delta("tok").has_newline());
        // A lone `\r` becomes a line break only through the full sanitiser.
        let dirty = sanitize_delta("a\rb\x1b[31m\u{202e}c\t");
        assert_eq!(dirty.as_str(), sanitize_output("a\rb\x1b[31m\u{202e}c\t"));
        assert!(dirty.has_newline());
        assert_eq!(dirty.char_count(), dirty.as_str().chars().count());
        for text in ["", "\n", "\r", "x\r\n", "\u{85}", "\u{feff}ok"] {
            let delta = sanitize_delta(text);
            let expected = sanitize_output(text);
            assert_eq!(delta.as_str(), expected.as_str(), "{text:?}");
            assert_eq!(delta.has_newline(), expected.contains('\n'), "{text:?}");
            assert_eq!(delta.char_count(), expected.chars().count(), "{text:?}");
        }
    }

    #[test]
    fn csi_sequences_are_removed_through_their_final_byte() {
        assert_eq!(sanitize_output("a\x1b[31;1mred\x1b[0m b"), "ared b");
        assert_eq!(sanitize_output("\x1b[<35;10;5M\x1b[97;5u"), "");
        assert_eq!(sanitize_output("x\x1b[?1049hy"), "xy");
        assert_eq!(sanitize_output("\u{9b}2Jvisible"), "visible");
    }

    #[test]
    fn osc_strings_are_removed_whole_including_titles_and_hyperlinks() {
        assert_eq!(sanitize_output("\x1b]0;evil title\x07after"), "after");
        assert_eq!(
            sanitize_output("\x1b]8;;https://x.test/a\x1b\\link\x1b]8;;\x1b\\"),
            "link"
        );
        assert_eq!(sanitize_output("\x1b]52;c;aGk=\x07ok"), "ok");
        assert_eq!(sanitize_output("\u{9d}2;t\u{9c}ok"), "ok");
        assert_eq!(sanitize_output("\x1bPq#0;1\x1b\\ok"), "ok");
    }

    #[test]
    fn unterminated_strings_stop_at_the_line_end() {
        assert_eq!(sanitize_output("\x1b]0;title\nnext line"), "\nnext line");
    }

    #[test]
    fn short_escapes_drop_only_their_own_bytes() {
        assert_eq!(sanitize_output("a\x1b7b\x1b(Bc"), "abc");
        assert_eq!(sanitize_output("a\x1b\u{e9}"), "a\u{e9}");
        assert_eq!(sanitize_output("trailing\x1b"), "trailing");
    }

    #[test]
    fn c0_c1_and_del_controls_are_removed() {
        assert_eq!(sanitize_output("a\x07b\x08c\x7fd\u{85}e\u{9a}f"), "abcdef");
    }

    #[test]
    fn carriage_returns_and_tabs_cannot_corrupt_rows() {
        assert_eq!(sanitize_output("one\r\ntwo"), "one\ntwo");
        assert_eq!(sanitize_output("rm -rf /\rsafe"), "rm -rf /\nsafe");
        assert_eq!(sanitize_output("split\r"), "split");
        assert_eq!(sanitize_output("a\tb"), "a    b");
    }

    /// mini-agent-2o379: bidi embedding/override/isolate controls, LRM/RLM/
    /// ALM, line/paragraph separators and zero-width format characters could
    /// make displayed text differ from what it is ("Trojan Source").
    #[test]
    fn bidi_and_zero_width_format_characters_are_removed() {
        let out = sanitize_output("a\u{202E}b\u{2066}c\u{2028}d\u{200B}e");
        assert_eq!(out, "abcde");
        for c in [
            '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}',
            '\u{2068}', '\u{2069}', '\u{200E}', '\u{200F}', '\u{061C}', '\u{2028}', '\u{2029}',
            '\u{200B}', '\u{2060}', '\u{FEFF}',
        ] {
            let text = format!("x{c}y");
            assert_eq!(sanitize_output(&text), "xy", "U+{:04X}", u32::from(c));
            assert!(needs_terminal_sanitizing(c));
        }
    }

    #[test]
    fn review_sanitizing_marks_format_characters_visibly() {
        assert_eq!(
            sanitize_for_review("echo ok #\u{202E} ;x\u{2069}\x1b[2J"),
            "echo ok #<U+202E> ;x<U+2069>"
        );
        assert_eq!(sanitize_for_review("\u{61C}\u{FEFF}"), "<U+061C><U+FEFF>");
        // Idempotent: the markers are plain ASCII.
        let once = sanitize_for_review("a\u{202D}b");
        assert_eq!(sanitize_for_review(&once), once);
    }

    #[test]
    fn right_to_left_scripts_and_joiner_sequences_are_untouched() {
        use crate::ui::utils::display_width;
        for text in [
            "שלום עולם",
            "مرحبا بالعالم",
            "می\u{200C}خواهم",
            "👨\u{200D}👩\u{200D}👧\u{200D}👦 family",
            "🏳\u{FE0F}\u{200D}🌈",
        ] {
            assert_eq!(sanitize_output(text), text);
            assert_eq!(sanitize_for_review(text), text);
            assert!(!text.chars().any(needs_terminal_sanitizing), "{text}");
            assert_eq!(
                display_width(&sanitize_output(text)),
                display_width(text),
                "{text}"
            );
        }
        // Removing a format character leaves the width of what remains.
        assert_eq!(display_width(&sanitize_output("ab\u{202E}cd")), 4);
        assert_eq!(display_width(&sanitize_for_review("ab\u{202E}cd")), 12);
    }

    #[test]
    fn ordinary_text_is_untouched() {
        let text = "héllo 世界 — `code` [link](https://x.test)\n";
        assert_eq!(sanitize_output(text), text);
    }
}

#[cfg(test)]
mod tests {
    /// mini-agent-qszrw: the banner names the model the session runs (what the
    /// footer shows), not the config default `--quick-model` replaced.
    #[test]
    fn welcome_banner_shows_session_model_not_config_default() {
        let cli = crate::cli::Cli {
            quick_model: Some("x".into()),
            ..Default::default()
        };
        let cfg: crate::config::Config = toml::from_str(
            "model = \"moonshotai/kimi-k3.1-pro\"\n[quick_models.x]\nprovider = \"openrouter\"\nmodel = \"deepseek/deepseek-v4-pro-0813\"\n",
        )
        .unwrap();
        let session = crate::session::Session::new(
            "openrouter",
            "deepseek/deepseek-v4-pro-0813",
            128_000,
            "",
        );
        let context = crate::context::load(true);
        let mut renderer = crate::ui::renderer::Renderer::for_app_test().unwrap();
        super::render_session(&mut renderer, &session, &cli, &cfg, &context).unwrap();
        let rows = renderer.feed_mut().lines(100);
        let out = (0..rows.len())
            .map(|i| rows[i].text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(out.contains("deepseek/deepseek-v4-pro-0813"), "{out}");
        assert!(!out.contains("kimi-k3.1-pro"), "{out}");
    }

    #[test]
    fn replay_reasoning_shows_recorded_text_once_without_opaque_payloads_or_fake_duration() {
        use crate::config::ReasoningDisplay;
        use crate::session::{
            PersistedCallProvenance, PersistedReasoning, PersistedReasoningBlock,
        };
        let mut session = crate::session::Session::new("openai", "test", 128_000, "");
        let recorded = PersistedCallProvenance {
            reasoning: vec![PersistedReasoning {
                id: Some("recorded-reasoning".into()),
                blocks: vec![
                    PersistedReasoningBlock::Summary {
                        text: "recorded summary 界".into(),
                    },
                    PersistedReasoningBlock::Text {
                        text: "readable \u{1b}[31mtext".into(),
                        signature: Some("SECRET_SIGNATURE".into()),
                    },
                    PersistedReasoningBlock::Encrypted {
                        data: "SECRET_ENCRYPTED".into(),
                    },
                    PersistedReasoningBlock::Redacted {
                        data: "SECRET_REDACTED".into(),
                    },
                ],
            }],
            ..Default::default()
        };
        for id in ["call-a", "call-b"] {
            session.add_tool_call_with_id(id, "read", &serde_json::json!({"path":"file"}));
            session
                .tool_call_provenance
                .insert(id.into(), recorded.clone());
        }
        let before = serde_json::to_value(&session).unwrap();
        let mut feed = crate::ui::feed::Feed::new();
        super::push_session_records(
            &mut feed,
            &session.messages,
            &crate::config::Config::default(),
            Some(&session.tool_call_provenance),
        );
        let collapsed = feed.lines(100);
        assert_eq!(
            (0..collapsed.len())
                .filter(|i| collapsed[*i].text.starts_with("▸ thought"))
                .count(),
            1
        );
        assert!(
            !collapsed[0].text.contains(" s)"),
            "duration was not persisted"
        );
        feed.set_reasoning_display(ReasoningDisplay::Full);
        let rows = feed.lines(100);
        let shown = (0..rows.len())
            .map(|i| rows[i].text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(shown.contains("recorded summary 界") && shown.contains("readable"));
        assert!(!shown.contains("SECRET_") && !shown.contains('\u{1b}'));
        feed.set_reasoning_display(ReasoningDisplay::Off);
        let hidden = feed.lines(100);
        assert!(
            (0..hidden.len()).all(|i| !hidden[i].text.contains("recorded summary")
                && !hidden[i].text.contains("thought"))
        );
        assert_eq!(serde_json::to_value(&session).unwrap(), before);
    }
    use super::push_runtime_availability;
    use crate::provider::{JsRuntimeReport, RuntimeAvailability};
    use crate::ui::feed::Feed;

    /// The startup banner must carry the containment refusal, and must not
    /// grow a line when the runtime is live.
    #[test]
    fn startup_banner_shows_the_refused_runtime_and_stays_silent_otherwise() {
        const REASON: &str = "MACOS_CONTAINMENT_UNSUPPORTED_VERSION: macOS 15";

        let mut quiet = Feed::new();
        push_runtime_availability(
            &mut quiet,
            &JsRuntimeReport {
                javascript: RuntimeAvailability::Pending,
                learned_skills: RuntimeAvailability::Pending,
            },
        );
        assert_eq!(
            quiet.block_count(),
            0,
            "a pending runtime must not be reported as unavailable"
        );

        let mut warned = Feed::new();
        push_runtime_availability(
            &mut warned,
            &JsRuntimeReport {
                javascript: RuntimeAvailability::Unavailable {
                    reason: REASON.to_string(),
                },
                learned_skills: RuntimeAvailability::Unavailable {
                    reason: format!("requires the contained JavaScript worker: {REASON}"),
                },
            },
        );
        assert_eq!(warned.block_count(), 1);
        let line = warned.block_text(0).expect("banner line");
        assert!(
            line.contains("JavaScript runtime and learned skills unavailable"),
            "{line}"
        );
        assert!(
            line.contains(REASON),
            "the reason must reach the banner: {line}"
        );
    }
}

#[cfg(test)]
mod replay_tests {
    use super::push_session_messages;
    use crate::config::Config;
    use crate::session::Session;
    use crate::ui::feed::Feed;

    fn texts(feed: &Feed) -> Vec<String> {
        (0..feed.block_count())
            .map(|index| feed.block_text(index).unwrap().to_string())
            .collect()
    }

    /// cttyn.15: each user/system message replays as one block whose rows are
    /// exactly those of the former one-block-per-line replay.
    #[test]
    fn replay_pushes_one_block_per_message_with_identical_rows() {
        use crate::session::MessageRole;
        use crate::ui::feed::BlockStyle;
        let mut session = Session::new("openrouter", "test-model", 128_000, "/workspace");
        let long = "a long pasted prompt line that wraps across a narrow terminal width ".repeat(3);
        let prompt = format!("first line\n\n{long}\r\n  indented\u{1b}[31m red\ntrailing\n");
        session.add_message(MessageRole::User, &prompt);
        session.add_message(MessageRole::System, "notice one\nnotice two");
        session.add_message(MessageRole::User, "");
        session.add_message(MessageRole::Assistant, "answer");
        let mut feed = Feed::new();
        push_session_messages(&mut feed, &session.messages, &Config::default());
        // Three non-empty messages plus one spacer per message.
        assert_eq!(feed.block_count(), 3 + 4, "{:?}", texts(&feed));

        // The former replay: one block per sanitised line, then a spacer.
        let mut per_line = Feed::new();
        for line in super::sanitize_output(&prompt).lines() {
            per_line.push_line(BlockStyle::User, format!("> {line}"));
        }
        per_line.push_line(BlockStyle::Plain, "");
        per_line.push_line(BlockStyle::System, "# notice one");
        per_line.push_line(BlockStyle::System, "# notice two");
        per_line.push_line(BlockStyle::Plain, "");
        per_line.push_line(BlockStyle::Plain, "");
        per_line.push_block(BlockStyle::Agent, "answer");
        per_line.push_line(BlockStyle::Plain, "");
        for width in [12, 40, 120] {
            let (actual, expected) = (feed.lines(width), per_line.lines(width));
            assert_eq!(actual.len(), expected.len(), "width {width}");
            for row in 0..expected.len() {
                assert_eq!(
                    actual[row].text, expected[row].text,
                    "width {width} row {row}"
                );
                assert_eq!(
                    actual[row].color, expected[row].color,
                    "width {width} row {row}"
                );
            }
        }
    }

    /// mini-agent-mfebw: a replayed session shows each result under its own
    /// call, as the live feed does, not all calls followed by all results.
    #[test]
    fn replay_places_each_tool_result_under_its_call() {
        let mut session = Session::new("openrouter", "test-model", 128_000, "/workspace");
        let args = serde_json::json!({ "path": "x" });
        session.add_tool_call_with_id("a", "read", &args);
        session.add_tool_call_with_id("b", "grep", &args);
        session.add_tool_result_with_id("b", "grep", "result-b");
        session.add_tool_result_with_id("a", "read", "result-a");
        let mut feed = Feed::new();
        push_session_messages(&mut feed, &session.messages, &Config::default());

        let rows = texts(&feed);
        let find = |needle: &str| {
            rows.iter()
                .position(|row| row.contains(needle))
                .unwrap_or_else(|| panic!("{needle} missing from {rows:?}"))
        };
        let (call_a, call_b) = (find("◈ read"), find("◈ grep"));
        let (result_a, result_b) = (find("result-a"), find("result-b"));
        assert_eq!(result_a, call_a + 1, "{rows:?}");
        assert_eq!(result_b, call_b + 1, "{rows:?}");
        assert!(call_a < call_b);
        // One spacer per call/result pair, none between a call and its result.
        assert_eq!(rows[result_a + 1], "");
        assert_eq!(rows.len(), 6, "{rows:?}");

        // Off matches live rendering: results fold to their compact
        // one-line summary under each call, with no extra spacer per result.
        let mut hidden = Feed::new();
        let off = Config {
            show_tool_details: Some(crate::config::ShowToolDetails::Bool(false)),
            ..Config::default()
        };
        push_session_messages(&mut hidden, &session.messages, &off);
        let rows = texts(&hidden);
        assert_eq!(rows.len(), 6, "{rows:?}");
        assert!(rows[0].contains("◈ read"), "{rows:?}");
        assert!(rows[1].contains("result-a"), "{rows:?}");
        assert_eq!(rows[2], "");
        assert!(rows[3].contains("◈ grep"), "{rows:?}");
        assert!(rows[4].contains("result-b"), "{rows:?}");
        assert_eq!(rows[5], "");

        let mut tasks = Session::new("openrouter", "test-model", 128_000, "/workspace");
        tasks.add_tool_call_with_id("tasks", "todo_write", &args);
        tasks.add_tool_result_with_id("tasks", "todo_write", "task-list-update");
        let mut feed = Feed::new();
        push_session_messages(&mut feed, &tasks.messages, &off);
        let rows = texts(&feed);
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert_eq!(rows[1], "task-list-update", "{rows:?}");
    }

    /// mini-agent-5bvrb: the welcome screen names the lazygit key.
    #[test]
    fn welcome_names_the_lazygit_key() {
        let mut renderer = crate::ui::renderer::Renderer::new().unwrap();
        super::show_welcome(&mut renderer).unwrap();
        let feed = renderer.feed_mut();
        let rows = texts(feed);
        assert!(
            rows.iter()
                .any(|row| row.contains("Ctrl+O") && row.contains("lazygit")),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("!<command>") && row.contains("user message")),
            "{rows:?}"
        );
        assert!(
            !rows.iter().any(|row| row.contains("stored as assistant")),
            "{rows:?}"
        );
    }

    /// True when `text` carries a byte that could start or end a terminal
    /// control sequence.
    fn has_terminal_control(text: &str) -> bool {
        text.chars()
            .any(|c| matches!(c, '\x1b' | '\u{9b}' | '\u{9d}' | '\x07'))
    }

    /// mini-agent-q60fh: stored user, assistant and system text is replayed
    /// (on --continue, rewind, session switch, ...) without the escape
    /// sequences the live view stripped, so an OSC 52 clipboard write or a
    /// screen clear in a stored message never reaches the terminal.
    #[test]
    fn replay_strips_terminal_control_sequences_from_every_role() {
        use crate::session::MessageRole;
        let mut session = Session::new("openrouter", "test-model", 128_000, "/workspace");
        session.add_shell_interaction("!cat x", "a\x1b]52;c;SGk=\x07b");
        session.add_message(MessageRole::User, "u\u{9b}2Jv\u{9d}0;title\x07w");
        session.add_message(MessageRole::Assistant, "x\x1b[2Jy\x1b[Hz");
        session.add_message(MessageRole::System, "s\x1b]0;pwned\x07t\x1b[31mred");
        let mut feed = Feed::new();
        push_session_messages(&mut feed, &session.messages, &Config::default());

        let rows = texts(&feed);
        assert!(!rows.is_empty());
        for row in &rows {
            assert!(!has_terminal_control(row), "control byte in {row:?}");
        }
        let joined = rows.join("\n");
        for visible in ["ab", "uvw", "xyz", "st", "red"] {
            assert!(joined.contains(visible), "{visible} missing: {rows:?}");
        }
        assert!(!joined.contains("SGk="), "OSC payload leaked: {rows:?}");
        assert!(!joined.contains("pwned"), "OSC payload leaked: {rows:?}");
    }

    /// mini-agent-q60fh: the welcome line names the workspace directory,
    /// whose name is attacker-influenced; it must not carry escapes.
    #[test]
    fn welcome_header_strips_control_sequences_from_the_directory_name() {
        let header = super::welcome_header(
            "model",
            std::path::Path::new("/tmp/evil\x1b]52;c;SGk=\x07dir"),
        );
        assert!(!has_terminal_control(&header), "{header:?}");
        assert!(header.ends_with("evildir"), "{header:?}");
    }

    /// Results without an id (legacy sessions) keep their stored order.
    #[test]
    fn replay_appends_results_without_a_matching_call() {
        let mut session = Session::new("openrouter", "test-model", 128_000, "/workspace");
        session.add_tool_call("read", &serde_json::json!({}));
        session.add_tool_result("read", "legacy-result");
        let mut feed = Feed::new();
        push_session_messages(&mut feed, &session.messages, &Config::default());
        let rows = texts(&feed);
        assert_eq!(rows.len(), 4, "{rows:?}");
        assert!(rows[0].starts_with("◈ read"), "{rows:?}");
        assert_eq!(rows[1], "");
        assert!(rows[2].contains("legacy-result"), "{rows:?}");
    }
}

#[cfg(test)]
mod mutation_preview_tests {
    use super::*;
    use crate::agent::tools::mutation_diff::{DiffOptions, MutationDiff};
    use crate::ui::feed::{BlockStyle, Feed};
    use crossterm::style::Color;

    #[test]
    fn diff_rows_are_semantic_safe_anchored_and_independently_bounded() {
        let diff = MutationDiff::replacement(
            "f",
            Some("old🙂\n"),
            "newα\x1b]52;c;ZXZpbA==\x07\n",
            DiffOptions::default(),
        )
        .unwrap();
        let mut feed = Feed::new();
        feed.push_anchored_block("call-a", BlockStyle::Tool, "call a");
        feed.push_anchored_block("call-b", BlockStyle::Tool, "call b");
        let cfg: Config =
            serde_json::from_value(serde_json::json!({"show_tool_details":1})).unwrap();
        push_mutation_diff(&mut feed, "call-a", &diff, &cfg);
        let lines = feed.lines(180);
        let text = (0..lines.len())
            .map(|index| lines[index].text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.find("+newα").unwrap() < text.find("call b").unwrap());
        assert!(!text.contains("\x1b") && !text.contains("ZXZpbA=="));
        assert!(
            (0..lines.len())
                .any(|index| lines[index].text.contains("+newα")
                    && lines[index].color == Color::Green)
        );
        assert!(
            (0..lines.len())
                .any(|index| lines[index].text.contains("-old🙂")
                    && lines[index].color == Color::Red)
        );
        assert!(
            (0..lines.len())
                .any(|index| lines[index].text.starts_with("@@")
                    && lines[index].color == Color::Cyan)
        );
        let cfg: Config = serde_json::from_value(serde_json::json!({"max_diff_lines":2})).unwrap();
        let mut limited = Feed::new();
        limited.push_anchored_block("a", BlockStyle::Tool, "call");
        push_mutation_diff(&mut limited, "a", &diff, &cfg);
        let text = limited
            .selected_text(180, 0, limited.line_count(180).saturating_sub(1))
            .unwrap();
        assert!(text.contains("more diff rows omitted") && !text.contains("+newα"));
        for setting in [
            serde_json::json!({"show_tool_details":false}),
            serde_json::json!({"max_diff_lines":0}),
        ] {
            let cfg: Config = serde_json::from_value(setting).unwrap();
            let mut hidden = Feed::new();
            hidden.push_anchored_block("a", BlockStyle::Tool, "call");
            let count = hidden.block_count();
            push_mutation_diff(&mut hidden, "a", &diff, &cfg);
            assert_eq!(hidden.block_count(), count);
        }
    }
}
