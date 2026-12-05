pub(crate) mod cursor;
mod pickers;
pub(crate) mod wrap;

pub use cursor::cursor_to_line_col;
pub use cursor::{
    count_lines, floor_char_boundary, line_col_to_cursor, line_end, line_start, next_char_boundary,
    prev_char_boundary,
};
pub use pickers::Picker;

#[cfg(not(windows))]
use crate::process_creation::StdCommandCreationExt;
use crate::ui::pickers::file::FilePicker;
use crate::ui::pickers::list::ListPicker;
use crate::ui::pickers::models::ModelsPicker;
use crate::ui::pickers::rewind::{RewindOutcome, RewindPicker};
use crate::ui::terminal::TerminalGuard;
use compact_str::CompactString;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[cfg(not(windows))]
const MAX_EDITOR_BYTES: u64 = 4 * 1024 * 1024;

#[cfg(not(windows))]
const MAX_EDITOR_ARTIFACTS: usize = 128;

/// Row labels telling `@agent:<name>` (a delegated child) apart from
/// `/agent <name>` (the main agent's own persona).
#[cfg(feature = "subagents")]
const AGENT_MENTION_READ_LABEL: &str = "read-only sub-agent";
#[cfg(feature = "subagents")]
const AGENT_MENTION_WRITE_LABEL: &str = "write-capable sub-agent";

#[cfg(not(windows))]
struct EditorTemp {
    path: std::path::PathBuf,
    directory: std::path::PathBuf,
    handle: cap_std::fs::Dir,
    identity: crate::fs::CheckedMetadata,
    cleanup_attempted: bool,
}

#[cfg(not(windows))]
#[derive(Debug)]
struct EditorFilesRetained {
    directory: std::path::PathBuf,
    directory_is_current: bool,
}

#[cfg(not(windows))]
impl std::fmt::Display for EditorFilesRetained {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.directory_is_current {
            write!(
                f,
                "editor files retained for recovery in {}",
                self.directory.display()
            )
        } else {
            write!(
                f,
                "editor directory changed; files left untouched (original path: {})",
                self.directory.display()
            )
        }
    }
}

#[cfg(not(windows))]
impl std::error::Error for EditorFilesRetained {}

#[cfg(not(windows))]
impl EditorTemp {
    fn create(contents: &[u8]) -> std::io::Result<Self> {
        if contents.len() as u64 > MAX_EDITOR_BYTES {
            return Err(editor_draft_too_large());
        }
        let directory =
            std::env::temp_dir().join(format!("mini-agent-editor-{}", uuid::Uuid::new_v4()));
        crate::fs::ensure_private_directory(&directory)?;
        let path = directory.join("message.md");
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        let file = options.open(&directory)?;
        let identity = crate::fs::checked_file_metadata(&file)?;
        let temp = Self {
            path,
            directory,
            handle: cap_std::fs::Dir::from_std_file(file),
            identity,
            cleanup_attempted: false,
        };
        temp.validate_directory()?;
        let mut options = cap_std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        use std::io::Write;
        temp.handle
            .open_with("message.md", &options)?
            .write_all(contents)?;
        Ok(temp)
    }

    fn validate_directory(&self) -> std::io::Result<()> {
        crate::fs::ensure_same_file(
            &self.directory,
            &self.identity,
            &crate::fs::checked_path_metadata(&self.directory)?,
        )
    }

    fn read_contents(&self) -> std::io::Result<String> {
        self.validate_directory()?;
        let not_regular = || {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "edited draft must be a regular file, not a symlink or special file",
            )
        };
        if !self.handle.symlink_metadata("message.md")?.is_file() {
            return Err(not_regular());
        }
        let mut options = cap_std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            // A regular file may be replaced between metadata and open.
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
        }
        let file = self.handle.open_with("message.md", &options)?.into_std();
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(not_regular());
        }
        if metadata.len() > MAX_EDITOR_BYTES {
            return Err(editor_draft_too_large());
        }
        let contents = read_editor_text(file)?;
        self.validate_directory()?;
        Ok(contents)
    }

    fn retain(&mut self) -> EditorFilesRetained {
        self.cleanup_attempted = true;
        EditorFilesRetained {
            directory: self.directory.clone(),
            directory_is_current: self.validate_directory().is_ok(),
        }
    }

    fn cleanup(&mut self) -> std::io::Result<()> {
        // One attempt only: a reported failure must not trigger a second,
        // unreported deletion when Drop runs.
        self.cleanup_attempted = true;
        self.validate_directory()?;
        let mut names = Vec::new();
        // Preflight the complete bounded set before removing any recovery data.
        // Never descend into editor-created directories or follow backup links.
        for entry in self.handle.entries()?.take(MAX_EDITOR_ARTIFACTS + 1) {
            let entry = entry?;
            if names.len() == MAX_EDITOR_ARTIFACTS || entry.file_type()?.is_dir() {
                return Err(std::io::Error::other(
                    "editor cleanup requires at most 128 artifacts and no subdirectories",
                ));
            }
            names.push(entry.file_name());
        }
        self.validate_directory()?;
        for name in names {
            self.handle.remove_file(name)?;
        }
        self.validate_directory()?;
        std::fs::remove_dir(&self.directory)
    }
}

#[cfg(not(windows))]
impl Drop for EditorTemp {
    fn drop(&mut self) {
        if !self.cleanup_attempted
            && let Err(error) = self.cleanup()
        {
            tracing::warn!(directory = %self.directory.display(), %error, "editor cleanup incomplete");
        }
    }
}

/// A character key carrying Ctrl or Alt (but not both: Ctrl+Alt is AltGr on
/// Windows and delivers the composed character). Ctrl+H is excluded because
/// it is backspace everywhere in the editor and pickers.
pub(crate) fn is_modifier_chord(key: KeyEvent) -> bool {
    let KeyCode::Char(c) = key.code else {
        return false;
    };
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    ctrl != alt && !(ctrl && matches!(c, 'h' | 'H'))
}

/// Backspace, Ctrl+H, Ctrl+W or Alt+Backspace: keys that delete backwards.
pub(crate) fn is_backward_delete(key: KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Backspace => true,
        KeyCode::Char('\x08') => true,
        KeyCode::Char('h' | 'w') => ctrl,
        _ => false,
    }
}

/// Whether an `@` inserted at byte offset `pos` starts a file mention: at the
/// buffer start or after whitespace, an opening parenthesis or a quote.
pub(crate) fn mention_can_start_at(buffer: &str, pos: usize) -> bool {
    buffer[..pos]
        .chars()
        .next_back()
        .is_none_or(|prev| prev.is_whitespace() || matches!(prev, '(' | '"' | '\'' | '`'))
}

#[cfg(not(windows))]
fn editor_draft_too_large() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("editor draft exceeds the {MAX_EDITOR_BYTES}-byte limit"),
    )
}

/// Bound bytes consumed even when the file grows after its metadata check.
#[cfg(not(windows))]
fn read_editor_text(reader: impl std::io::Read) -> std::io::Result<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    reader.take(MAX_EDITOR_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_EDITOR_BYTES {
        return Err(editor_draft_too_large());
    }
    String::from_utf8(bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

/// Columns a tab in the draft occupies. The buffer keeps the tab byte for
/// byte; the input box draws it as this many spaces.
const PASTE_TAB_WIDTH: usize = 4;

/// Make pasted text safe for the input buffer: line endings become `\n`
/// (iTerm2 and VTE send pasted newlines as `\r`), tabs are kept (they are
/// expanded only when the prompt is drawn, so the model receives the pasted
/// bytes), and escape sequences and other control characters are dropped so
/// they can neither reach the terminal when the prompt is drawn nor the model.
pub(crate) fn sanitize_paste(data: &str) -> String {
    let mut out = String::with_capacity(data.len());
    let mut chars = data.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                chars.next_if_eq(&'\n');
                out.push('\n');
            }
            '\n' => out.push('\n'),
            '\t' => out.push('\t'),
            '\x1b' => skip_escape_sequence(&mut chars),
            // C1 CSI and OSC introducers start sequences as well.
            '\u{9b}' => skip_csi(&mut chars),
            '\u{9d}' => skip_string_sequence(&mut chars),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn skip_csi(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    // Parameters and intermediates, then one final byte in 0x40..=0x7E.
    for c in chars.by_ref() {
        if ('\u{40}'..='\u{7e}').contains(&c) {
            break;
        }
    }
}

/// OSC/DCS/APC/PM/SOS bodies end with BEL or ST (`ESC \` or U+009C).
fn skip_string_sequence(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(c) = chars.next() {
        match c {
            '\x07' | '\u{9c}' => break,
            '\x1b' => {
                chars.next_if_eq(&'\\');
                break;
            }
            _ => {}
        }
    }
}

fn skip_escape_sequence(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.next() {
        Some('[') => skip_csi(chars),
        Some(']' | 'P' | '_' | '^' | 'X') => skip_string_sequence(chars),
        // Intermediate bytes (e.g. `ESC ( B`) take one more final byte.
        Some(c) if ('\u{20}'..='\u{2f}').contains(&c) => {
            chars.next();
        }
        _ => {}
    }
}

mod vim;

const MAX_KILL_RING: usize = 30;
const MAX_PICKER_PASTE_CHARS: usize = 256;
/// A paste of more than this many lines or characters becomes a chip.
const PASTE_CHIP_LINES: usize = 10;
const PASTE_CHIP_CHARS: usize = 1000;
/// Most chips one draft keeps; further large pastes are inserted verbatim.
const MAX_PASTE_CHIPS: usize = 64;

pub struct InputEditor {
    pub(crate) keybindings: crate::config::keybindings::KeyBindings,
    vim: vim::VimState,
    undo: std::collections::VecDeque<(CompactString, usize)>,
    undo_bytes: usize,
    /// Cursor after the last coalesced single-character insert: the next
    /// plain insert at that offset extends the same undo step.
    undo_run_end: Option<usize>,
    /// Large pastes held outside the buffer: `(chip text, full text)`. The
    /// buffer carries only the chip, which the cursor steps over and Backspace
    /// removes whole; submit and the external editor expand it. Append-only
    /// for a draft, so undo snapshots stay valid.
    pastes: Vec<(CompactString, String)>,
    /// A prompt took the bottom area while a picker was open, so the picker
    /// is not drawn until the prompt closes (set by `refresh_display`).
    pub(crate) picker_hidden: bool,
    pub buffer: CompactString,
    pub cursor: usize,
    /// Text restored after an interrupt (mini-agent-miame): while the buffer
    /// still equals it, the first typed character or paste replaces it.
    restored_draft: Option<CompactString>,
    history: Vec<CompactString>,
    history_pos: Option<usize>,
    draft: Option<CompactString>,
    pub picker: Option<Picker>,
    monochrome: bool,
    accent: Option<crossterm::style::Color>,
    prompt_names: Vec<String>,
    agent_names: Vec<String>,
    /// Live background task id prefixes for the `/tasks ` picker.
    #[cfg(feature = "subagents")]
    task_ids: Vec<String>,
    theme_names: Vec<String>,
    custom_commands: Vec<(String, String)>,
    #[cfg(feature = "mcp")]
    mcp_resources: Vec<String>,
    /// Persona names offered as `@agent:<name>` rows by the `@` picker,
    /// each with its one-line description (shared, built once per refresh).
    #[cfg(feature = "subagents")]
    agent_mentions: Vec<(String, std::sync::Arc<str>)>,
    /// Personas that declare `mode: write` (labelled in the `@agent:` rows).
    #[cfg(feature = "subagents")]
    agent_write_names: Vec<String>,

    #[cfg(feature = "agent-skills")]
    skill_commands: Vec<(String, String)>,
    quick_model_names: Vec<String>,
    live_model_names: Vec<String>,
    current_model: Option<String>,
    /// Text width the input box wraps at, once the renderer has laid it out.
    wrap_width: Option<usize>,
    provider_names: Vec<String>,
    file_workspace: Option<std::sync::Arc<crate::paths::WorkspaceBinding>>,
    /// Source of the current security mode for the `/mode` picker.
    permission: Option<crate::permission::checker::PermCheck>,
    editor: Option<String>,
    kill_ring: Vec<CompactString>,
    yank_pos: Option<usize>,
    yank_len: usize,
    /// Soft-wrap rows of the last buffer laid out for Up/Down, so repeated
    /// row movement over an unchanged draft wraps it once.
    wrap_memo: Option<WrapMemo>,
    /// Wrap layouts computed for row movement (test-only proof of reuse).
    #[cfg(test)]
    wrap_layouts: usize,
}

/// Memoized [`wrap::wrap_rows`] of `text` at `width`. Validated by comparing
/// the buffer itself, which is cheaper than re-wrapping it and cannot be
/// fooled the way a hash could.
struct WrapMemo {
    width: usize,
    text: std::sync::Arc<str>,
    rows: std::sync::Arc<Vec<wrap::VisualRow>>,
}

impl InputEditor {
    pub fn new() -> Self {
        InputEditor {
            keybindings: crate::config::keybindings::KeyBindings::default(),
            vim: vim::VimState::default(),
            undo: std::collections::VecDeque::new(),
            undo_bytes: 0,
            undo_run_end: None,
            pastes: Vec::new(),
            picker_hidden: false,
            buffer: CompactString::new(""),
            restored_draft: None,
            cursor: 0,
            history: Vec::new(),
            history_pos: None,
            draft: None,
            picker: None,
            monochrome: false,
            accent: None,
            prompt_names: Vec::new(),
            agent_names: Vec::new(),
            #[cfg(feature = "subagents")]
            task_ids: Vec::new(),
            theme_names: Vec::new(),
            custom_commands: Vec::new(),
            #[cfg(feature = "mcp")]
            mcp_resources: Vec::new(),
            #[cfg(feature = "subagents")]
            agent_mentions: Vec::new(),
            #[cfg(feature = "subagents")]
            agent_write_names: Vec::new(),

            #[cfg(feature = "agent-skills")]
            skill_commands: Vec::new(),
            quick_model_names: Vec::new(),
            live_model_names: Vec::new(),
            current_model: None,
            wrap_width: None,
            provider_names: Vec::new(),
            file_workspace: None,
            permission: None,
            editor: None,
            kill_ring: Vec::with_capacity(MAX_KILL_RING),
            yank_pos: None,
            yank_len: 0,
            wrap_memo: None,
            #[cfg(test)]
            wrap_layouts: 0,
        }
    }

    /// Wrap layouts computed for Up/Down row movement so far (test-only).
    #[cfg(test)]
    pub(crate) fn wrap_layouts(&self) -> usize {
        self.wrap_layouts
    }

    /// Adopt the renderer's wrap layout of the current frame as the Up/Down
    /// memo, so row movement after a frame wraps and copies nothing. Ignored
    /// unless it describes exactly the current buffer.
    pub(crate) fn adopt_wrap_rows(
        &mut self,
        width: usize,
        text: std::sync::Arc<str>,
        rows: std::sync::Arc<Vec<wrap::VisualRow>>,
    ) {
        if self
            .wrap_memo
            .as_ref()
            .is_some_and(|memo| memo.width == width && std::sync::Arc::ptr_eq(&memo.text, &text))
        {
            return;
        }
        if *text == *self.buffer {
            self.wrap_memo = Some(WrapMemo { width, text, rows });
        }
    }

    /// Make `wrap_memo` hold the buffer's soft-wrap rows at `width`,
    /// wrapping once per distinct (buffer, width).
    fn ensure_wrap_memo(&mut self, width: usize) {
        let fresh = self
            .wrap_memo
            .as_ref()
            .is_some_and(|memo| memo.width == width && *memo.text == *self.buffer);
        if !fresh {
            #[cfg(test)]
            {
                self.wrap_layouts += 1;
            }
            self.wrap_memo = Some(WrapMemo {
                width,
                text: std::sync::Arc::from(self.buffer.as_str()),
                rows: std::sync::Arc::new(wrap::wrap_rows(&self.buffer, width)),
            });
        }
    }

    /// Move the cursor to `pos` (a byte offset), clamped to a char boundary
    /// within the buffer. Used when a mouse click places the cursor.
    pub fn set_cursor(&mut self, pos: usize) {
        let pos = pos.min(self.buffer.len());
        let pos = self.snap_out_of_chip(floor_char_boundary(&self.buffer, pos));
        if pos != self.cursor {
            // A query picker assumes the caret sits at the end of its query.
            self.close_query_picker();
        }
        self.cursor = pos;
        self.yank_pos = None;
    }

    /// Keep `cursor` a valid byte offset on a char boundary so no edit can
    /// slice or remove inside a multi-byte character.
    fn clamp_cursor(&mut self) {
        self.cursor = self.snap_out_of_chip(floor_char_boundary(&self.buffer, self.cursor));
    }

    pub fn clear_buffer(&mut self) {
        self.restored_draft = None;
        self.clear_undo();
        self.pastes.clear();
        self.buffer.clear();
        self.cursor = 0;
        self.history_pos = None;
        self.draft = None;
        self.yank_pos = None;
    }

    /// Ctrl+C on an idle draft: clear the input and close any picker, keeping
    /// the text on the kill ring so Ctrl+Y brings it back.
    pub fn discard_draft(&mut self) {
        let draft = std::mem::take(&mut self.buffer);
        let draft = match self.expand_pastes(&draft) {
            std::borrow::Cow::Owned(full) => CompactString::from(full),
            std::borrow::Cow::Borrowed(_) => draft,
        };
        self.push_kill(draft);
        self.close_query_picker();
        self.clear_buffer();
    }

    /// Replace the input buffer with `text`, cursor at the end. Used by the
    /// rewind flow to drop the chosen user turn back into the box for editing.
    pub fn load_text(&mut self, text: &str) {
        self.restored_draft = None;
        self.clear_undo();
        self.pastes.clear();
        // History text (imported or foreign sessions) is untrusted: strip
        // escape sequences and tabs exactly as for a paste.
        self.buffer = CompactString::new(sanitize_paste(text));
        // `cursor` is a byte offset into `buffer` (sliced as `buffer[..cursor]`
        // and advanced by `len_utf8()` elsewhere), so end-of-buffer is the byte
        // length, not the char count — they differ for multi-byte (e.g. CJK) text.
        self.cursor = self.buffer.len();
        self.history_pos = None;
        self.draft = None;
        self.yank_pos = None;
    }

    pub(crate) fn set_custom_commands(&mut self, commands: Vec<(String, String)>) {
        self.custom_commands = commands;
    }

    #[cfg(feature = "mcp")]
    pub(crate) fn set_mcp_resources(&mut self, resources: Vec<String>) {
        self.mcp_resources = resources;
    }

    /// Persona `(name, description)` pairs for the `@agent:<name>` rows; the
    /// caller passes the same trusted list whose names it gives
    /// [`Self::set_agent_names`]. Descriptions are drawn, never matched.
    #[cfg(feature = "subagents")]
    pub(crate) fn set_agent_mentions(&mut self, entries: Vec<(String, String)>) {
        self.agent_mentions = entries
            .into_iter()
            .map(|(name, description)| (name, description.into()))
            .collect();
    }

    /// Names of the write-capable personas among those given to
    /// [`Self::set_agent_mentions`].
    #[cfg(feature = "subagents")]
    pub(crate) fn set_agent_write_names(&mut self, names: Vec<String>) {
        self.agent_write_names = names;
    }

    pub fn set_quick_model_names(&mut self, names: Vec<String>) {
        self.quick_model_names = names;
    }

    #[cfg(feature = "agent-skills")]
    pub(crate) fn set_skill_commands(&mut self, skills: Vec<(String, String)>) {
        self.skill_commands = skills
            .into_iter()
            .filter(|(name, _)| {
                !self
                    .custom_commands
                    .iter()
                    .any(|(custom, _)| custom == name)
            })
            .collect();
    }
    #[cfg(feature = "agent-skills")]
    pub(crate) fn start_skills_picker(&mut self) {
        let mut picker = ListPicker::new();
        #[cfg(feature = "agent-skills")]
        picker.append_described_items(self.skill_commands.clone());
        picker.set_monochrome(self.monochrome);
        picker.set_accent_color(self.accent);
        picker.activate();
        self.picker = Some(Picker::Command(picker));
    }

    pub fn set_live_model_names(&mut self, names: Vec<String>) {
        self.live_model_names = names;
    }

    /// Text width of the input box, so Up/Down move by soft-wrapped rows.
    pub fn set_wrap_width(&mut self, width: usize) {
        self.wrap_width = Some(width);
    }

    /// The session's current model, marked in the `/model` picker.
    pub fn set_current_model(&mut self, model: Option<String>) {
        self.current_model = model;
    }

    pub fn set_provider_names(&mut self, names: Vec<String>) {
        self.provider_names = names;
    }

    /// Completion is captured from the UI's actual workspace, not process cwd.
    pub(crate) fn set_file_workspace(
        &mut self,
        workspace: std::sync::Arc<crate::paths::WorkspaceBinding>,
    ) {
        if self
            .file_workspace
            .as_ref()
            .is_some_and(|old| !std::sync::Arc::ptr_eq(old, &workspace))
            && let Some(Picker::File(picker)) = &mut self.picker
            && picker.argument_start.is_some()
        {
            picker.deactivate();
        }
        self.file_workspace = Some(workspace);
    }

    /// Share the permission checker so the `/mode` picker can show and
    /// highlight the mode that is current when it opens.
    pub fn set_permission(&mut self, permission: Option<crate::permission::checker::PermCheck>) {
        self.permission = permission;
    }

    pub fn set_editor(&mut self, editor: String) {
        self.editor = Some(editor);
    }

    pub(crate) fn open_config_picker(
        &mut self,
        cfg: &crate::config::Config,
        cli: &crate::cli::Cli,
        target: crate::config::editor::Target,
        key: Option<&str>,
    ) {
        let mut picker = crate::ui::pickers::config::ConfigPicker::new(cfg, cli, target, key);
        picker.list.set_monochrome(self.monochrome);
        self.buffer = picker.draft().into();
        self.cursor = self.buffer.len();
        self.picker = Some(Picker::Config(Box::new(picker)));
    }

    pub fn set_monochrome(&mut self, monochrome: bool) {
        self.monochrome = monochrome;
        if let Some(ref mut picker) = self.picker {
            picker.set_monochrome(monochrome);
        }
    }

    pub fn set_accent_color(&mut self, accent: Option<crossterm::style::Color>) {
        self.accent = accent;
        if let Some(ref mut picker) = self.picker {
            picker.set_accent_color(accent);
        }
    }

    #[cfg(test)]
    pub(crate) fn accent_color(&self) -> Option<crossterm::style::Color> {
        self.accent
    }

    pub fn set_prompt_names(&mut self, names: Vec<String>) {
        self.prompt_names = names;
    }

    pub fn set_agent_names(&mut self, names: Vec<String>) {
        self.agent_names = names;
    }

    /// Short ids of the session's background tasks, offered by the `/tasks `
    /// argument picker next to its verbs.
    #[cfg(feature = "subagents")]
    pub(crate) fn set_task_ids(&mut self, ids: Vec<String>) {
        self.task_ids = ids;
    }

    pub fn set_theme_names(&mut self, names: Vec<String>) {
        self.theme_names = names;
    }

    pub fn load_global_history(&mut self) {
        if let Ok(entries) = crate::session::chat_history::load_history() {
            self.history = entries
                .into_iter()
                .map(|e| CompactString::new(e.content))
                .collect();
            self.history_pos = None;
        }
    }

    pub fn start_file_picker(&mut self) {
        let mut picker = FilePicker::new();
        picker.set_monochrome(self.monochrome);
        picker.set_accent_color(self.accent);
        picker.activate();
        // Persona mentions come first so an empty or short query shows them
        // in the first window, ahead of MCP operands and walked files.
        #[cfg(feature = "subagents")]
        picker.append_virtual_mentions(self.agent_mentions.iter().map(|(name, description)| {
            let kind = if self.agent_write_names.contains(name) {
                AGENT_MENTION_WRITE_LABEL
            } else {
                AGENT_MENTION_READ_LABEL
            };
            (
                std::path::PathBuf::from(format!("@agent:{name}")),
                std::sync::Arc::<str>::from(format!("[{kind}] {description}")),
            )
        }));
        #[cfg(feature = "mcp")]
        // Ordinary file completion removes its opening '@'. An MCP operand
        // retains the explicit resource marker instead of becoming a path.
        picker.append_virtual_items(
            self.mcp_resources
                .iter()
                .map(|operand| std::path::PathBuf::from(format!("@{operand}"))),
        );
        self.picker = Some(Picker::File(picker));
    }

    fn start_add_file_picker(&mut self) -> bool {
        if self.cursor != self.buffer.len() || !self.buffer.starts_with("/add ") {
            return false;
        }
        // Previously completed quoted operands stay unchanged. An unfinished
        // quoted/escaped query remains editor text rather than guessing a span.
        let mut quote = None;
        let mut escaped = false;
        let mut start = 5;
        for (at, c) in self.buffer[5..self.cursor].char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if c == '\\' && !cfg!(windows) {
                escaped = true;
                continue;
            }
            if let Some(q) = quote {
                if c == q {
                    quote = None;
                }
            } else if matches!(c, '\'' | '"') {
                quote = Some(c);
            } else if c.is_whitespace() {
                start = 5 + at + c.len_utf8();
            }
        }
        let query = &self.buffer[start..self.cursor];
        if quote.is_some()
            || (query.contains(['\'', '"']) || (!cfg!(windows) && query.contains('\\')))
            || query.chars().count() > MAX_PICKER_PASTE_CHARS
        {
            return false;
        }
        let mut picker = FilePicker::new();
        picker.set_monochrome(self.monochrome);
        picker.set_accent_color(self.accent);
        picker.activate_for_add(self.file_workspace.clone());
        picker.set_add_argument(start, query);
        self.picker = Some(Picker::File(picker));
        true
    }

    /// Open the `!` picker over previously run shell commands. Stays closed
    /// when there are none, so a first `!command` types like plain text.
    pub fn start_bang_picker(&mut self) {
        let commands = crate::ui::pickers::bang::bang_history(&self.history);
        if commands.is_empty() {
            return;
        }
        let mut picker = ListPicker::new();
        picker.set_monochrome(self.monochrome);
        picker.set_accent_color(self.accent);
        picker.set_items(commands);
        picker.activate();
        self.picker = Some(Picker::Bang(picker));
    }

    /// Open the Ctrl+R reverse history search. The current draft is kept and
    /// restored on Esc; the buffer holds the query meanwhile.
    pub fn start_history_search(&mut self) {
        let (items, full, haystacks) = crate::ui::pickers::history::history_items(&self.history);
        if items.is_empty() {
            return;
        }
        let mut picker = ListPicker::new();
        picker.set_monochrome(self.monochrome);
        picker.set_accent_color(self.accent);
        picker.set_items_with_haystacks(items, haystacks);
        picker.activate();
        let draft = std::mem::take(&mut self.buffer);
        let search = crate::ui::pickers::history::HistorySearch {
            draft,
            cursor: self.cursor,
            full,
        };
        self.cursor = 0;
        self.history_pos = None;
        self.picker = Some(Picker::History(picker, Box::new(search)));
    }

    /// Whether the reverse history search is open.
    pub fn history_search_active(&self) -> bool {
        matches!(&self.picker, Some(Picker::History(p, _)) if p.active)
    }

    /// The search key pressed again: move to the next (older) match.
    pub fn history_search_next(&mut self) {
        if let Some(Picker::History(picker, _)) = &mut self.picker {
            picker.select_next();
        }
    }

    pub fn start_command_picker(&mut self) {
        let mut picker = ListPicker::with_static_commands();
        picker.append_described_items(self.custom_commands.clone());
        #[cfg(feature = "agent-skills")]
        picker.append_described_items(self.skill_commands.clone());
        picker.set_monochrome(self.monochrome);
        picker.set_accent_color(self.accent);
        picker.activate();
        self.picker = Some(Picker::Command(picker));
    }

    /// Open the model picker completing the argument of `prefix`
    /// (`"/model "` or `"/models "`).
    pub fn start_models_picker(&mut self, prefix: &'static str) {
        let mut picker = ModelsPicker::for_command(prefix, self.current_model.clone());
        picker.set_monochrome(self.monochrome);
        picker.set_accent_color(self.accent);
        picker.set_groups(
            if prefix == "/models " {
                self.quick_model_names.clone()
            } else {
                Vec::new()
            },
            self.live_model_names.clone(),
        );
        picker.activate();
        self.picker = Some(Picker::Models(picker));
    }

    pub fn start_provider_picker(&mut self) {
        let mut picker = ListPicker::new();
        picker.set_monochrome(self.monochrome);
        picker.set_accent_color(self.accent);
        if !self.provider_names.is_empty() {
            picker.set_items(self.provider_names.clone());
        }
        picker.activate();
        self.picker = Some(Picker::Prefixed(picker, "/provider "));
    }

    pub fn start_argument_picker<I, S>(&mut self, prefix: &'static str, items: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut picker = ListPicker::new();
        picker.set_monochrome(self.monochrome);
        picker.set_accent_color(self.accent);
        picker.set_items(items.into_iter().map(Into::into).collect());
        picker.activate();
        self.load_text(prefix);
        self.picker = Some(Picker::Prefixed(picker, prefix));
    }

    fn start_argument_picker_with_query<I, S>(
        &mut self,
        prefix: &'static str,
        items: I,
        query: &str,
    ) where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.start_argument_picker(prefix, items);
        if let Some(Picker::Prefixed(picker, _)) = self.picker.as_mut() {
            for character in query.chars() {
                picker.char_input(character);
            }
        }
        self.load_text(&format!("{prefix}{query}"));
    }

    /// The first character typed after `/prompt `, `/model(s) `, `/theme ` or
    /// `/provider ` opens that command's picker and seeds its query.
    fn auto_open_argument_picker(&mut self, c: char) {
        if c == ' ' || self.picker.as_ref().is_some_and(|p| p.active()) {
            return;
        }
        for prefix in ["/prompt ", "/model ", "/models ", "/theme ", "/provider "] {
            if self.buffer.len() != prefix.len() + 1 || !self.buffer.starts_with(prefix) {
                continue;
            }
            match prefix {
                "/prompt " => self.start_prompt_picker(),
                "/theme " => self.start_theme_picker(),
                "/provider " => self.start_provider_picker(),
                _ => self.start_models_picker(prefix),
            }
            match self.picker.as_mut() {
                Some(Picker::Prefixed(picker, _)) => picker.char_input(c),
                Some(Picker::Models(picker)) => picker.char_input(c),
                _ => {}
            }
            return;
        }
    }

    /// Open argument completion for an exact or partially completed slash
    /// command even when the command picker is no longer active (for example,
    /// after paste or history recall). Returns false when Tab should keep its
    /// normal indentation behavior.
    fn try_start_argument_completion(&mut self) -> bool {
        if self.cursor != self.buffer.len() || self.buffer.contains('\n') {
            return false;
        }
        let line = self.buffer.to_string();

        for (command, prefix, items) in [
            ("/prompt", "/prompt ", with_default(&self.prompt_names)),
            ("/agent", "/agent ", with_default(&self.agent_names)),
            ("/theme", "/theme ", with_default(&self.theme_names)),
            ("/provider", "/provider ", self.provider_names.clone()),
            (
                "/subagent-models",
                "/subagent-models ",
                self.quick_model_names.clone(),
            ),
            (
                "/models-subagent",
                "/models-subagent ",
                self.quick_model_names.clone(),
            ),
        ] {
            if let Some(query) = command_argument_query(&line, command) {
                self.start_argument_picker_with_query(prefix, items, query);
                return true;
            }
        }

        for (command, prefix) in [("/models", "/models "), ("/model", "/model ")] {
            if let Some(query) = command_argument_query(&line, command) {
                self.start_models_picker(prefix);
                if let Some(Picker::Models(picker)) = self.picker.as_mut() {
                    for character in query.chars() {
                        picker.char_input(character);
                    }
                }
                self.load_text(&format!("{prefix}{query}"));
                return true;
            }
        }

        #[cfg(feature = "subagents")]
        if let Some(query) = command_argument_query(&line, "/tasks") {
            let items: Vec<String> = ["result", "cancel", "clear"]
                .into_iter()
                .map(str::to_string)
                .chain(self.task_ids.iter().cloned())
                .collect();
            self.start_argument_picker_with_query("/tasks ", items, query);
            return true;
        }

        for command in crate::ui::pickers::handlers::FINITE_ARGUMENT_COMMANDS {
            if let Some(query) = command_argument_query(&line, command) {
                let Some((items, prefix)) =
                    crate::ui::pickers::handlers::argument_picker_spec(command)
                else {
                    continue;
                };
                self.start_argument_picker_with_query(prefix, items.iter().copied(), query);
                return true;
            }
        }
        false
    }

    /// Open the `/rewind` picker over the given `(message_index,
    /// preview)` user turns. No-op when there is nothing to rewind to.
    pub(crate) fn start_rewind_picker(
        &mut self,
        targets: Vec<(usize, String)>,
        binding: crate::ui::pickers::rewind::RewindBinding,
    ) {
        if targets.is_empty() {
            return;
        }
        let mut picker = RewindPicker::new(targets, binding);
        picker.set_monochrome(self.monochrome);
        picker.set_accent_color(self.accent);
        picker.activate();
        self.picker = Some(Picker::Rewind(picker));
        self.history_pos = None;
        self.draft = None;
    }

    /// Take the rewind picker's resolved outcome, if it has one. Also clears the
    /// finished picker so the input box returns to normal.
    pub fn take_rewind_outcome(&mut self) -> Option<RewindOutcome> {
        let outcome = match self.picker.as_mut() {
            Some(Picker::Rewind(p)) => p.take_outcome(),
            _ => None,
        };
        if outcome.is_some() {
            self.picker = None;
        }
        outcome
    }

    pub fn start_prompt_picker(&mut self) {
        let mut picker = ListPicker::new();
        picker.set_monochrome(self.monochrome);
        picker.set_accent_color(self.accent);
        picker.set_items(with_default(&self.prompt_names));
        picker.activate();
        self.picker = Some(Picker::Prefixed(picker, "/prompt "));
    }

    pub fn start_dot_picker(&mut self) {
        let mut picker = ListPicker::new();
        picker.set_monochrome(self.monochrome);
        picker.set_accent_color(self.accent);
        if !self.prompt_names.is_empty() {
            picker.set_items(self.prompt_names.clone());
        }
        picker.activate();
        self.picker = Some(Picker::Prefixed(picker, "."));
    }

    #[cfg(test)]
    pub(crate) fn start_session_picker(
        &mut self,
        catalogue: crate::session::catalogue::Catalogue,
        workspace: std::sync::Arc<crate::paths::WorkspaceBinding>,
        all: bool,
    ) {
        let mut picker =
            crate::ui::pickers::sessions::SessionsPicker::new(catalogue, workspace, all);
        picker.set_monochrome(self.monochrome);
        self.picker = Some(Picker::Sessions(picker));
    }

    /// Open the session picker while its catalogue is read off the UI task.
    pub(crate) fn start_loading_session_picker(
        &mut self,
        workspace: std::sync::Arc<crate::paths::WorkspaceBinding>,
        all: bool,
        query: &str,
    ) {
        let mut picker = crate::ui::pickers::sessions::SessionsPicker::loading(workspace, all);
        picker.paste(query);
        picker.set_monochrome(self.monochrome);
        self.picker = Some(Picker::Sessions(picker));
    }

    pub(crate) fn take_session_outcome(
        &mut self,
    ) -> Option<crate::ui::pickers::sessions::SessionPick> {
        match self.picker.as_mut() {
            Some(Picker::Sessions(picker)) => picker.take_outcome(),
            _ => None,
        }
    }

    pub fn start_theme_picker(&mut self) {
        let mut picker = ListPicker::new();
        picker.set_monochrome(self.monochrome);
        picker.set_accent_color(self.accent);
        picker.set_items(with_default(&self.theme_names));
        picker.activate();
        self.picker = Some(Picker::Prefixed(picker, "/theme "));
    }

    pub fn open_in_editor(&mut self, terminal_guard: &mut TerminalGuard) -> anyhow::Result<()> {
        #[cfg(windows)]
        {
            let _ = terminal_guard;
            anyhow::bail!(
                "opening $EDITOR is unsupported on Windows because no portable editor-command grammar is configured"
            );
        }

        #[cfg(not(windows))]
        self.open_in_editor_unix(terminal_guard)
    }

    #[cfg(not(windows))]
    fn open_in_editor_unix(&mut self, terminal_guard: &mut TerminalGuard) -> anyhow::Result<()> {
        terminal_guard.suspend()?;
        let result = self.edit_buffer();
        terminal_guard.resume()?;
        result
    }

    #[cfg(not(windows))]
    fn edit_buffer(&mut self) -> anyhow::Result<()> {
        use anyhow::Context;

        let editor = self
            .editor
            .clone()
            .or_else(|| std::env::var("EDITOR").ok())
            .unwrap_or_else(|| "editor".to_string());

        let expanded = self.expand_pastes(&self.buffer).into_owned();
        let mut tmp = EditorTemp::create(expanded.as_bytes())?;

        let result = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{} \"$1\"", editor))
            .arg("sh")
            .arg(&tmp.path)
            .status_guarded();

        let contents = tmp
            .read_contents()
            .context("could not read edited draft; original input retained");
        if let Ok(content) = &contents
            && *content != expanded
        {
            self.load_text(content.trim_end());
        }
        let command = result
            .context("could not launch the configured editor")
            .and_then(|exit_status| {
                anyhow::ensure!(
                    exit_status.success(),
                    "configured editor exited with {exit_status}"
                );
                Ok(())
            });
        let read_failed = contents.is_err();
        let result = match (command, contents) {
            (Err(error), Err(read_error)) => Err(error.context(format!("{read_error:#}"))),
            (Err(error), _) => Err(error),
            (Ok(()), contents) => contents.map(|_| ()),
        };
        if read_failed {
            return result.context(tmp.retain());
        }
        if let Err(cleanup_error) = tmp.cleanup() {
            return match result {
                Ok(()) => Err(anyhow::Error::from(cleanup_error)),
                Err(error) => Err(error.context(format!("editor cleanup failed: {cleanup_error}"))),
            }
            .context(tmp.retain());
        }
        result
    }

    /// Mark the current buffer as a prompt restored after an interrupt: the
    /// first typed character or paste replaces it (the old text goes to the
    /// kill ring, so Ctrl+Y recovers it); any other key keeps it editable.
    pub(crate) fn mark_restored_draft(&mut self) {
        self.restored_draft = (!self.buffer.is_empty()).then(|| self.buffer.clone());
    }

    /// Drop a restored draft that the next insertion replaces; always ends
    /// the restored state.
    fn replace_restored_draft(&mut self, inserts: bool) {
        let Some(restored) = self.restored_draft.take() else {
            return;
        };
        if inserts && self.buffer == restored && self.pastes.is_empty() {
            self.push_kill(restored);
            self.clear_buffer();
        }
    }

    pub fn handle_paste(&mut self, data: String) {
        self.replace_restored_draft(!sanitize_paste(&data).is_empty());
        let before = self.undo_snapshot();
        self.handle_paste_inner(data);
        self.record_undo(before);
    }

    fn handle_paste_inner(&mut self, data: String) {
        let data = sanitize_paste(&data);
        if data.is_empty() {
            return;
        }
        // Keep query pickers open only for bounded, single-line text. Larger or
        // control-bearing pastes use the normal atomic buffer path below.
        let picker_accepts_query = self.picker.as_ref().is_some_and(|picker| {
            picker.active()
                && !matches!(picker, Picker::Rewind(_) | Picker::Sessions(_))
                && data.chars().take(MAX_PICKER_PASTE_CHARS + 1).count() <= MAX_PICKER_PASTE_CHARS
                && data.chars().all(|c| !c.is_control())
        });
        if picker_accepts_query {
            let mut rest: &str = &data;
            // The text before the first space extends an open file query as
            // one edit, so the cache is scanned once rather than per char.
            if let Some(Picker::File(picker)) = self.picker.as_mut()
                && picker.active
            {
                let split = rest.find(' ').unwrap_or(rest.len());
                if split > 0 {
                    picker.push_query_str(&rest[..split]);
                    self.buffer.insert_str(self.cursor, &rest[..split]);
                    self.cursor += split;
                    rest = &rest[split..];
                }
            }
            for (i, c) in rest.char_indices() {
                if !self.picker.as_ref().is_some_and(Picker::active) {
                    // A space closes the file picker; the rest is plain text.
                    self.buffer.insert_str(self.cursor, &rest[i..]);
                    self.cursor += rest.len() - i;
                    break;
                }
                let handled =
                    self.handle_picker_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
                debug_assert!(handled, "active query picker must accept printable text");
            }
        } else {
            if self.picker.as_ref().is_some_and(Picker::active) {
                self.picker = None;
            }
            let (data_len, ends_with_at) = (data.len(), data.ends_with('@'));
            let inserted = self.paste_chip_or_text(data);
            self.buffer.insert_str(self.cursor, &inserted);
            self.cursor += inserted.len();
            // A pasted trailing `@` at a mention start opens completion just
            // as typing it would.
            if inserted.len() == data_len
                && ends_with_at
                && self.cursor == self.buffer.len()
                && mention_can_start_at(&self.buffer, self.cursor - 1)
            {
                self.start_file_picker();
            }
        }
        self.history_pos = None;
        self.draft = None;
        self.yank_pos = None;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Option<CompactString> {
        self.replace_restored_draft(
            matches!(key.code, KeyCode::Char(_))
                && key.kind != crossterm::event::KeyEventKind::Release
                && KeyModifiers::SHIFT.contains(key.modifiers)
                && (!self.vim.enabled || self.vim.mode == vim::VimMode::Insert)
                && !self.keybindings.is_explicit_binding(key),
        );
        self.clamp_cursor();
        if self.picker.as_ref().is_some_and(Picker::active) {
            return self.handle_operator_draft_key(key);
        }
        let editor_event = self.keybindings.effective_editor_event(key);
        let before = self.undo_snapshot();
        let action = self.vim.action(key);
        let submitted = if action == vim::VimAction::Pass {
            if self.keybindings.action(key, true)
                == Some(crate::config::keybindings::KeyAction::Undo)
            {
                self.apply_vim_action(vim::VimAction::Undo);
                return None;
            }
            editor_event.and_then(|event| self.handle_editor_key(event))
        } else {
            self.apply_vim_action(action);
            None
        };
        if editor_event.is_some_and(is_backward_delete) {
            self.reopen_command_picker_for_slash_word();
        }
        if submitted.is_some()
            || (action == vim::VimAction::Pass
                && editor_event.is_some_and(|event| {
                    event.code == KeyCode::Enter
                        && !event
                            .modifiers
                            .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
                })
                && self.buffer.is_empty())
        {
            self.clear_undo();
            self.vim.mode = vim::VimMode::Insert;
        } else if action != vim::VimAction::Undo {
            self.record_undo(before);
        }
        submitted
    }

    /// Operator modal drafts use the original editor keys, without Vim or
    /// configured shortcuts that might otherwise consume literal choices.
    pub(crate) fn handle_operator_draft_key(&mut self, key: KeyEvent) -> Option<CompactString> {
        let submitted = self.handle_editor_key(key);
        if is_backward_delete(key) {
            self.reopen_command_picker_for_slash_word();
        }
        self.clear_undo();
        submitted
    }

    pub(crate) fn set_vim_enabled(&mut self, enabled: bool) {
        self.vim.set_enabled(enabled);
        self.clear_undo();
    }

    pub(crate) fn vim_enabled(&self) -> bool {
        self.vim.enabled
    }

    #[cfg(test)]
    pub(crate) fn vim_label(&self) -> &str {
        self.vim.label()
    }

    pub(crate) fn vim_status_label(&self) -> CompactString {
        if self.vim.enabled && self.vim.mode == vim::VimMode::Search {
            format!("{} /{}", self.vim.label(), self.vim.search).into()
        } else {
            self.vim.label().into()
        }
    }

    fn clear_undo(&mut self) {
        self.undo.clear();
        self.undo_bytes = 0;
        self.undo_run_end = None;
    }

    fn undo_snapshot(&mut self) -> Option<(CompactString, usize)> {
        if self.buffer.len() > 2 * 1024 * 1024 {
            self.clear_undo();
            return None;
        }
        Some((self.buffer.clone(), self.cursor))
    }

    fn record_undo(&mut self, before: Option<(CompactString, usize)>) {
        let Some(before) = before else { return };
        if self.buffer.len() > 2 * 1024 * 1024 {
            self.clear_undo();
            return;
        }
        if before.0 == self.buffer {
            return;
        }
        // One undo step per run of typed non-space characters.
        let inserted = self.buffer.len().checked_sub(before.0.len());
        let typed = inserted.is_some_and(|n| {
            n > 0
                && self.cursor == before.1 + n
                && self.buffer.is_char_boundary(before.1)
                && self.buffer[before.1..self.cursor]
                    .chars()
                    .all(|c| !c.is_whitespace())
                && self.buffer[..before.1] == before.0[..before.1]
                && self.buffer[self.cursor..] == before.0[before.1..]
        });
        let extends_run = typed && self.undo_run_end == Some(before.1);
        self.undo_run_end = typed.then_some(self.cursor);
        if extends_run {
            return;
        }
        self.undo_bytes += before.0.len();
        self.undo.push_back(before);
        while self.undo.len() > 32 || self.undo_bytes > 2 * 1024 * 1024 {
            if let Some((text, _)) = self.undo.pop_front() {
                self.undo_bytes -= text.len();
            }
        }
    }

    fn apply_vim_action(&mut self, action: vim::VimAction) {
        use vim::VimAction;
        match action {
            VimAction::Move { motion, count } => self.vim_move(motion, count),
            VimAction::Operate {
                operator,
                motion,
                count,
            } => self.vim_operate(operator, motion, count),
            VimAction::Put { after, count } => self.vim_put(after, count),
            VimAction::Open { above } => self.vim_open(above),
            VimAction::Replace { ch, count } => self.vim_replace(ch, count),
            VimAction::ToggleCase { count } => self.vim_toggle_case(count),
            VimAction::Repeat => self.vim_repeat(),
            VimAction::InsertAfter => self.cursor = self.next_boundary(self.cursor),
            VimAction::InsertLineStart => self.cursor = line_start(&self.buffer, self.cursor),
            VimAction::InsertLineEnd => self.cursor = line_end(&self.buffer, self.cursor),
            VimAction::Undo => {
                self.undo_run_end = None;
                if let Some((text, cursor)) = self.undo.pop_back() {
                    self.undo_bytes -= text.len();
                    self.buffer = text;
                    self.cursor = cursor;
                    self.close_query_picker();
                    self.history_pos = None;
                    self.draft = None;
                }
            }
            VimAction::BeginSearch => self.vim.search_origin = self.cursor,
            VimAction::Find => {
                if let Some(query) = &self.vim.last_search
                    && let Some(cursor) = vim::find_literal(&self.buffer, self.cursor, query)
                {
                    self.cursor = cursor;
                }
            }
            VimAction::CancelSearch => self.cursor = self.vim.search_origin,
            VimAction::Pass | VimAction::Consume => {}
        }
        self.clamp_cursor();
        self.yank_pos = None;
    }

    /// After deleting back to a bare `/command` word (for example out of an
    /// argument picker), offer slash completion again, seeded with the word.
    pub(crate) fn reopen_command_picker_for_slash_word(&mut self) {
        if self.picker.as_ref().is_some_and(Picker::active)
            || self.cursor != self.buffer.len()
            || !self.buffer.starts_with('/')
            || self.buffer.chars().any(char::is_whitespace)
        {
            return;
        }
        let query: String = self.buffer[1..].to_string();
        self.start_command_picker();
        if let Some(Picker::Command(picker)) = self.picker.as_mut() {
            for c in query.chars() {
                picker.char_input(c);
            }
        }
    }

    /// `text` with every paste chip replaced by the text it stands for.
    fn expand_pastes<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        let mut out = std::borrow::Cow::Borrowed(text);
        for (chip, full) in &self.pastes {
            if out.contains(chip.as_str()) {
                out = std::borrow::Cow::Owned(out.replace(chip.as_str(), full));
            }
        }
        out
    }

    /// The chip to put in the buffer for pasted `data`, or `data` itself when
    /// it is small or the draft already holds the most chips.
    fn paste_chip_or_text(&mut self, data: String) -> CompactString {
        let lines = data.lines().count();
        let chars = data.chars().count();
        if (lines <= PASTE_CHIP_LINES && chars <= PASTE_CHIP_CHARS)
            || self.pastes.len() >= MAX_PASTE_CHIPS
        {
            return CompactString::from(data);
        }
        let id = self.pastes.len() + 1;
        let chip: CompactString = if lines > 1 {
            format!("[Pasted text #{id} +{lines} lines]").into()
        } else {
            format!("[Pasted text #{id} {chars} chars]").into()
        };
        self.pastes.push((chip.clone(), data));
        chip
    }

    /// Start of the chip that ends exactly at `pos`.
    fn chip_before(&self, pos: usize) -> Option<usize> {
        let head = self.buffer.get(..pos)?;
        self.pastes
            .iter()
            .find(|(chip, _)| head.ends_with(chip.as_str()))
            .map(|(chip, _)| pos - chip.len())
    }

    /// End of the chip that starts exactly at `pos`.
    fn chip_after(&self, pos: usize) -> Option<usize> {
        let tail = self.buffer.get(pos..)?;
        self.pastes
            .iter()
            .find(|(chip, _)| tail.starts_with(chip.as_str()))
            .map(|(chip, _)| pos + chip.len())
    }

    /// Move `pos` to the start of a chip it falls strictly inside.
    fn snap_out_of_chip(&self, pos: usize) -> usize {
        for (chip, _) in &self.pastes {
            for (start, _) in self.buffer.match_indices(chip.as_str()) {
                if start < pos && pos < start + chip.len() {
                    return start;
                }
            }
        }
        pos
    }

    /// Previous cursor stop: a whole chip or one grapheme cluster.
    fn prev_boundary(&self, pos: usize) -> usize {
        self.chip_before(pos)
            .unwrap_or_else(|| prev_char_boundary(&self.buffer, pos))
    }

    /// Next cursor stop: a whole chip or one grapheme cluster.
    fn next_boundary(&self, pos: usize) -> usize {
        self.chip_after(pos)
            .unwrap_or_else(|| next_char_boundary(&self.buffer, pos))
    }

    /// Remove the grapheme cluster before the cursor (Backspace).
    fn delete_prev_grapheme(&mut self) {
        if self.cursor > 0 {
            let start = self.prev_boundary(self.cursor);
            self.buffer.replace_range(start..self.cursor, "");
            self.cursor = start;
        }
    }

    /// Remove the grapheme cluster at the cursor (Delete, Ctrl+D, Vim `x`).
    fn delete_next_grapheme(&mut self) {
        if self.cursor < self.buffer.len() {
            let end = self.next_boundary(self.cursor);
            self.buffer.replace_range(self.cursor..end, "");
        }
    }

    fn handle_editor_key(&mut self, key: KeyEvent) -> Option<CompactString> {
        self.clamp_cursor();
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        if ctrl {
            match key.code {
                // Start/end of the current line; idempotent at the edge.
                KeyCode::Char('a') => {
                    self.cursor = line_start(&self.buffer, self.cursor);
                    self.yank_pos = None;
                    return None;
                }
                KeyCode::Char('e') => {
                    self.cursor = line_end(&self.buffer, self.cursor);
                    self.yank_pos = None;
                    return None;
                }
                KeyCode::Char('b') => {
                    if self.cursor > 0 {
                        self.cursor = self.prev_boundary(self.cursor);
                    }
                    self.yank_pos = None;
                    return None;
                }
                KeyCode::Char('f') => {
                    if self.cursor < self.buffer.len() {
                        self.cursor = self.next_boundary(self.cursor);
                    }
                    self.yank_pos = None;
                    return None;
                }
                KeyCode::Char('p') => {
                    return self.cursor_up();
                }
                KeyCode::Char('n') => {
                    return self.cursor_down();
                }
                KeyCode::Char('w') => {
                    let deleted = self.delete_prev_word();
                    if !deleted.is_empty() {
                        self.push_kill(deleted);
                    }
                    self.yank_pos = None;
                    return None;
                }
                KeyCode::Char('u') => {
                    // Kill to the start of the current line; at the line start
                    // join with the previous line, as readline does.
                    let start = line_start(&self.buffer, self.cursor);
                    if self.cursor > start {
                        let deleted: CompactString = self.buffer[start..self.cursor].into();
                        self.buffer.replace_range(start..self.cursor, "");
                        self.cursor = start;
                        self.push_kill(deleted);
                    } else if self.cursor > 0 {
                        self.buffer.replace_range(self.cursor - 1..self.cursor, "");
                        self.cursor -= 1;
                    }
                    self.yank_pos = None;
                    return None;
                }
                KeyCode::Char('k') => {
                    // Kill to the end of the current line; at the line end
                    // join with the next line.
                    let end = line_end(&self.buffer, self.cursor);
                    if self.cursor < end {
                        let deleted: CompactString = self.buffer[self.cursor..end].into();
                        self.buffer.replace_range(self.cursor..end, "");
                        self.push_kill(deleted);
                    } else if self.cursor < self.buffer.len() {
                        self.buffer.replace_range(self.cursor..self.cursor + 1, "");
                    }
                    self.yank_pos = None;
                    return None;
                }
                KeyCode::Char('d') => {
                    self.delete_next_grapheme();
                    self.yank_pos = None;
                    return None;
                }
                KeyCode::Char('y') => {
                    if self.kill_ring.is_empty() {
                        return None;
                    }
                    let pos = self.yank_pos.unwrap_or(0);
                    let text = &self.kill_ring[pos];
                    self.buffer.insert_str(self.cursor, text);
                    self.yank_len = text.len();
                    self.cursor += text.len();
                    self.yank_pos = Some(pos);
                    return None;
                }
                _ => {}
            }
        }

        // Word motion also on Ctrl+Left/Right, the common non-Emacs binding.
        if ctrl && !alt {
            match key.code {
                KeyCode::Left => {
                    self.cursor = self.prev_word_start();
                    self.yank_pos = None;
                    return None;
                }
                KeyCode::Right => {
                    self.cursor = self.next_word_end();
                    self.yank_pos = None;
                    return None;
                }
                _ => {}
            }
        }

        if alt {
            match key.code {
                // Terminals send Option/Alt+arrows either as `ESC b`/`ESC f`
                // or as CSI `1;3D`/`1;3C`; both move by word.
                KeyCode::Char('b') | KeyCode::Left => {
                    self.cursor = self.prev_word_start();
                    self.yank_pos = None;
                    return None;
                }
                KeyCode::Char('f') | KeyCode::Right => {
                    self.cursor = self.next_word_end();
                    self.yank_pos = None;
                    return None;
                }
                KeyCode::Backspace => {
                    let deleted = self.delete_prev_word();
                    if !deleted.is_empty() {
                        self.push_kill(deleted);
                    }
                    self.yank_pos = None;
                    return None;
                }
                KeyCode::Char('d') => {
                    let deleted = self.delete_next_word();
                    if !deleted.is_empty() {
                        self.push_kill(deleted);
                    }
                    self.yank_pos = None;
                    return None;
                }
                KeyCode::Char('y') => {
                    if let Some(pos) = self.yank_pos
                        && self.kill_ring.len() > 1
                    {
                        // Byte offsets throughout: `yank_len` is the byte
                        // length of the previously yanked text.
                        let start = self.cursor.saturating_sub(self.yank_len);
                        if start <= self.cursor
                            && self.buffer.is_char_boundary(start)
                            && self.buffer.is_char_boundary(self.cursor)
                        {
                            let before = &self.buffer[..start];
                            let after = &self.buffer[self.cursor..];
                            let mut new_buf = String::with_capacity(before.len() + after.len());
                            new_buf.push_str(before);
                            new_buf.push_str(after);
                            self.buffer = CompactString::new(&new_buf);
                            self.cursor = start;
                        }
                        let new_pos = if pos == 0 {
                            self.kill_ring.len() - 1
                        } else {
                            pos - 1
                        };
                        self.yank_pos = Some(new_pos);
                        let text = &self.kill_ring[new_pos];
                        self.buffer.insert_str(self.cursor, text);
                        self.yank_len = text.len();
                        self.cursor += text.len();
                    }
                    return None;
                }
                _ => {}
            }
        }

        // An unbound Ctrl or Alt chord must not type its base letter: with
        // Option-as-Meta on macOS, Option+L (`@` on a German layout) arrives
        // as Alt+l. Ctrl+Alt together is AltGr on Windows and carries the
        // composed character, so it still inserts. Ctrl+H stays backspace.
        // Ctrl+J is the classic LF newline every terminal can send. A pasted
        // '\n' is coalesced into a paste upstream (see `PasteBurst`), so a
        // lone Ctrl+J that reaches here is a deliberate newline gesture.
        if key.code == KeyCode::Char('j') && key.modifiers == KeyModifiers::CONTROL {
            if self.picker.as_ref().is_some_and(|p| p.active()) {
                return None;
            }
            self.buffer.insert(self.cursor, '\n');
            self.cursor += 1;
            return None;
        }
        if is_modifier_chord(key) {
            return None;
        }

        match key.code {
            KeyCode::Enter
                if key.modifiers.contains(KeyModifiers::SHIFT)
                    || key.modifiers.contains(KeyModifiers::ALT) =>
            {
                if self.picker.as_ref().is_some_and(|p| p.active()) {
                    return None;
                }
                self.buffer.insert(self.cursor, '\n');
                self.cursor += 1;
                None
            }
            // Backslash-Enter: a trailing `\` before the cursor turns Enter into
            // a newline (the backslash is consumed), for terminals that cannot
            // report Shift+Enter. A doubled `\\` is left alone and submits.
            KeyCode::Enter
                if key.modifiers.is_empty()
                    && self.buffer[..self.cursor].ends_with('\\')
                    && !self.buffer[..self.cursor].ends_with("\\\\")
                    && !self.picker.as_ref().is_some_and(|p| p.active()) =>
            {
                self.cursor -= 1;
                self.buffer.remove(self.cursor);
                self.buffer.insert(self.cursor, '\n');
                self.cursor += 1;
                None
            }
            KeyCode::Enter => {
                if self.picker.as_ref().is_some_and(|p| p.active()) {
                    return None;
                }
                let text = match self.expand_pastes(&self.buffer) {
                    std::borrow::Cow::Owned(full) => CompactString::from(full),
                    std::borrow::Cow::Borrowed(_) => self.buffer.clone(),
                };
                let is_blank = text.trim().is_empty();
                if !is_blank && !crate::ui::slash::config::is_command(&text) {
                    self.history.push(text.clone());
                }
                self.history_pos = None;
                self.draft = None;
                self.pastes.clear();
                self.buffer.clear();
                self.cursor = 0;
                self.yank_pos = None;
                // Whitespace-only input (e.g. Tab's two spaces) is not sent.
                if is_blank { None } else { Some(text) }
            }
            KeyCode::Char(c)
                if c == '\x08' || (c == 'h' && key.modifiers.contains(KeyModifiers::CONTROL)) =>
            {
                self.delete_prev_grapheme();
                None
            }
            KeyCode::Char('?') if self.buffer.is_empty() => Some("/help keys".into()),
            KeyCode::Char(c) => {
                if c == '@' && mention_can_start_at(&self.buffer, self.cursor) {
                    self.start_file_picker();
                }
                if c == '/' && self.cursor == 0 {
                    self.start_command_picker();
                }
                if c == '!' && self.buffer.is_empty() {
                    self.buffer.insert(0, c);
                    self.cursor = c.len_utf8();
                    self.start_bang_picker();
                    self.history_pos = None;
                    self.draft = None;
                    self.yank_pos = None;
                    return None;
                }
                if c == '.' && self.cursor == 0 {
                    self.buffer.insert(self.cursor, c);
                    self.cursor += c.len_utf8();
                    self.start_dot_picker();
                    self.yank_pos = None;
                    return None;
                }
                self.buffer.insert(self.cursor, c);
                self.cursor += c.len_utf8();
                self.history_pos = None;
                self.draft = None;
                self.yank_pos = None;
                if c == ' ' && self.buffer.as_str() == "/add " {
                    self.start_add_file_picker();
                }

                self.auto_open_argument_picker(c);

                None
            }
            KeyCode::Backspace => {
                self.delete_prev_grapheme();
                self.yank_pos = None;
                None
            }
            KeyCode::Delete => {
                self.delete_next_grapheme();
                self.yank_pos = None;
                None
            }
            KeyCode::Left => {
                if self.cursor > 0 {
                    self.cursor = self.prev_boundary(self.cursor);
                }
                self.yank_pos = None;
                None
            }
            KeyCode::Right => {
                if self.cursor < self.buffer.len() {
                    self.cursor = self.next_boundary(self.cursor);
                }
                self.yank_pos = None;
                None
            }
            KeyCode::Up => {
                self.yank_pos = None;
                self.cursor_up()
            }
            KeyCode::Down => {
                self.yank_pos = None;
                self.cursor_down()
            }
            KeyCode::Home => {
                self.cursor = line_start(&self.buffer, self.cursor);
                self.yank_pos = None;
                None
            }
            KeyCode::End => {
                self.cursor = line_end(&self.buffer, self.cursor);
                self.yank_pos = None;
                None
            }
            KeyCode::Tab => {
                if self.start_add_file_picker() || self.try_start_argument_completion() {
                    return None;
                }
                self.buffer.insert_str(self.cursor, "  ");
                self.cursor += 2;
                self.yank_pos = None;
                None
            }
            _ => None,
        }
    }

    fn history_up(&mut self) -> Option<CompactString> {
        let hist_len = self.history.len();
        if hist_len == 0 || self.history_pos == Some(0) {
            return None;
        }
        if self.history_pos.is_none() {
            self.draft = Some(self.buffer.clone());
        }
        let pos = match self.history_pos {
            Some(p) if p > 0 => p - 1,
            Some(_) => unreachable!(),
            None => hist_len - 1,
        };
        self.history_pos = Some(pos);
        self.buffer = self.history[pos].clone();
        // Like shells: the caret lands at the end, ready to append.
        self.cursor = self.buffer.len();
        None
    }

    fn history_down(&mut self) -> Option<CompactString> {
        match self.history_pos {
            Some(pos) if pos + 1 < self.history.len() => {
                let new_pos = pos + 1;
                self.history_pos = Some(new_pos);
                self.buffer = self.history[new_pos].clone();
                self.cursor = self.buffer.len();
            }
            Some(_) => {
                self.history_pos = None;
                if let Some(draft) = self.draft.take() {
                    self.buffer = draft.clone();
                    self.cursor = self.buffer.len();
                } else {
                    self.buffer.clear();
                    self.cursor = 0;
                }
            }
            None => {}
        }
        None
    }

    /// Move one visual row up or down when the input soft-wraps. Returns
    /// `false` at the first/last row so the caller falls back to history.
    fn move_visual_row(&mut self, down: bool) -> Option<bool> {
        let width = self.wrap_width?;
        let cursor = self.cursor;
        self.ensure_wrap_memo(width);
        let rows = std::sync::Arc::clone(&self.wrap_memo.as_ref().expect("wrapped above").rows);
        let rows = &*rows;
        let (row, column) = wrap::cursor_position(&self.buffer, rows, cursor);
        let target = if down {
            row + 1
        } else {
            match row.checked_sub(1) {
                Some(target) => target,
                None => return Some(false),
            }
        };
        if target >= rows.len() {
            return Some(false);
        }
        self.cursor = wrap::offset_in_row(&self.buffer, rows, target, column);
        Some(true)
    }

    fn cursor_up(&mut self) -> Option<CompactString> {
        match self.move_visual_row(false) {
            Some(true) => return None,
            Some(false) => return self.history_up(),
            None => {}
        }
        let (line, col) = cursor_to_line_col(&self.buffer, self.cursor);
        if line > 0 {
            let line_len =
                line_end(&self.buffer, self.cursor) - line_start(&self.buffer, self.cursor);
            let target = line_col_to_cursor(
                &self.buffer,
                line - 1,
                if col >= line_len { usize::MAX } else { col },
            );
            self.cursor = target;
            None
        } else {
            self.history_up()
        }
    }

    fn cursor_down(&mut self) -> Option<CompactString> {
        match self.move_visual_row(true) {
            Some(true) => return None,
            Some(false) => return self.history_down(),
            None => {}
        }
        let (line, col) = cursor_to_line_col(&self.buffer, self.cursor);
        let total = count_lines(&self.buffer);
        if line + 1 < total {
            let line_len =
                line_end(&self.buffer, self.cursor) - line_start(&self.buffer, self.cursor);
            let target = line_col_to_cursor(
                &self.buffer,
                line + 1,
                if col >= line_len { usize::MAX } else { col },
            );
            self.cursor = target;
            None
        } else {
            self.history_down()
        }
    }

    /// Hand back inputs queued during a run that ended without running them:
    /// joined into the draft when the editor is empty (returns `true`),
    /// otherwise pushed to the input history (returns `false`).
    pub(crate) fn recover_queued_inputs(&mut self, texts: &[String]) -> bool {
        if self.buffer.is_empty() && self.pastes.is_empty() {
            self.load_text(&texts.join("\n"));
            return true;
        }
        for text in texts {
            if text.trim().is_empty() {
                continue;
            }
            // History only: the kill ring keeps its order, so Ctrl+Y still
            // yanks the user's own latest draft first.
            if !crate::ui::slash::config::is_command(text) {
                self.history.push(CompactString::from(text.as_str()));
            }
        }
        false
    }

    fn push_kill(&mut self, text: CompactString) {
        if text.is_empty() {
            return;
        }
        if self.kill_ring.first() == Some(&text) {
            return;
        }
        self.kill_ring.insert(0, text);
        if self.kill_ring.len() > MAX_KILL_RING {
            self.kill_ring.pop();
        }
    }

    fn prev_word_start(&self) -> usize {
        if self.cursor == 0 {
            return 0;
        }
        let pairs: Vec<(usize, char)> = self.buffer.char_indices().collect();
        if pairs.is_empty() {
            return 0;
        }
        let char_idx = pairs
            .iter()
            .position(|&(bi, _)| bi >= self.cursor)
            .unwrap_or(pairs.len());
        let mut pos = char_idx;
        while pos > 0 && pairs[pos - 1].1.is_whitespace() {
            pos -= 1;
        }
        while pos > 0 && !pairs[pos - 1].1.is_whitespace() {
            pos -= 1;
        }
        if pos < pairs.len() {
            pairs[pos].0
        } else {
            self.buffer.len()
        }
    }

    fn next_word_end(&self) -> usize {
        let pairs: Vec<(usize, char)> = self.buffer.char_indices().collect();
        let len = pairs.len();
        if len == 0 {
            return 0;
        }
        let char_idx = pairs
            .iter()
            .position(|&(bi, _)| bi >= self.cursor)
            .unwrap_or(len);
        let mut pos = char_idx;
        while pos < len && pairs[pos].1.is_whitespace() {
            pos += 1;
        }
        while pos < len && !pairs[pos].1.is_whitespace() {
            pos += 1;
        }
        if pos < len {
            pairs[pos].0
        } else {
            self.buffer.len()
        }
    }

    fn delete_prev_word(&mut self) -> CompactString {
        if self.cursor == 0 || self.buffer.is_empty() {
            return CompactString::new("");
        }
        let start = self.prev_word_start();
        let deleted: CompactString = self.buffer[start..self.cursor].into();
        let before = &self.buffer[..start];
        let after = &self.buffer[self.cursor..];
        let mut new_buf = String::with_capacity(before.len() + after.len());
        new_buf.push_str(before);
        new_buf.push_str(after);
        self.buffer = CompactString::new(&new_buf);
        self.cursor = start;
        deleted
    }

    fn delete_next_word(&mut self) -> CompactString {
        if self.cursor >= self.buffer.len() {
            return CompactString::new("");
        }
        let end = self.next_word_end();
        let deleted: CompactString = self.buffer[self.cursor..end].into();
        let before = &self.buffer[..self.cursor];
        let after = &self.buffer[end..];
        let mut new_buf = String::with_capacity(before.len() + after.len());
        new_buf.push_str(before);
        new_buf.push_str(after);
        self.buffer = CompactString::new(&new_buf);
        deleted
    }
}

fn with_default(names: &[String]) -> Vec<String> {
    std::iter::once("default".to_string())
        .chain(
            names
                .iter()
                .filter(|name| name.as_str() != "default")
                .cloned(),
        )
        .collect()
}

fn command_argument_query<'a>(line: &'a str, command: &str) -> Option<&'a str> {
    if line == command {
        return Some("");
    }
    line.strip_prefix(command)?.strip_prefix(' ')
}

#[cfg(all(test, unix))]
mod editor_temp_tests {
    use super::EditorTemp;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn editor_results_preserve_drafts_and_report_launch_exit_and_read_failures() {
        let cases: &[(&str, &str, &[&str])] = &[
            ("true", "original draft  \n", &[]),
            (
                "/nonexistent-mini-agent-editor",
                "original draft  \n",
                &["127"],
            ),
            ("sh -c 'exit 7' sh", "original draft  \n", &["7"]),
            (
                "sh -c 'printf edited > \"$1\"; exit 9' sh",
                "edited",
                &["9"],
            ),
            ("sh -c 'printf edited > \"$1\"' sh", "edited", &[]),
            (
                "sh -c 'printf replaced > \"$1.new\"; mv \"$1.new\" \"$1\"' sh",
                "replaced",
                &[],
            ),
            (
                "sh -c 'rm \"$1\"' sh",
                "original draft  \n",
                &["could not read edited draft", "original input retained"],
            ),
            (
                "sh -c 'rm \"$1\"; exit 7' sh",
                "original draft  \n",
                &["could not read edited draft", "exited with", "7"],
            ),
            (
                "sh -c 'printf \"\\377\" > \"$1\"' sh",
                "original draft  \n",
                &["could not read edited draft", "utf-8"],
            ),
            (
                "sh -c 'rm \"$1\"; mkfifo \"$1\"' sh",
                "original draft  \n",
                &["regular file"],
            ),
            (
                "sh -c 'rm \"$1\"; ln -s /etc/hosts \"$1\"' sh",
                "original draft  \n",
                &["regular file"],
            ),
            (
                "sh -c 'dd if=/dev/zero of=\"$1\" bs=1 count=0 seek=4194305 2>/dev/null' sh",
                "original draft  \n",
                &["4194304-byte limit"],
            ),
            (
                "sh -c 'printf edited > \"$1\"; mkdir \"$1.d\"' sh",
                "edited",
                &["no subdirectories", "retained for recovery"],
            ),
            (
                "sh -c 'printf edited > \"$1\"; mkdir \"$1.d\"; exit 7' sh",
                "edited",
                &[
                    "no subdirectories",
                    "retained for recovery",
                    "exited with",
                    "7",
                ],
            ),
        ];
        for &(command, expected, errors) in cases {
            let record = std::env::temp_dir().join(format!("editor-test-{}", uuid::Uuid::new_v4()));
            let mut input = super::InputEditor::new();
            input.load_text("original draft  \n");
            // Every real editor invocation writes a sibling backup. Record its
            // directory independently so success also proves full cleanup.
            input.set_editor(format!(
                "printf '%s' \"$1\" > '{}'; cp \"$1\" \"$1~\"; {command}",
                record.to_str().unwrap().replace('\'', "'\\''")
            ));
            let result = input.edit_buffer();
            let draft = std::path::PathBuf::from(std::fs::read_to_string(&record).unwrap());
            std::fs::remove_file(record).unwrap();
            let directory = draft.parent().unwrap();
            let retained = result
                .as_ref()
                .err()
                .and_then(|e| e.downcast_ref::<super::EditorFilesRetained>());
            let backup = std::fs::read(draft.with_file_name("message.md~"));
            let directory_exists = directory.exists();
            // Only fixture-owned paths; remove retained data even if a later
            // assertion fails while testing a deliberately broken version.
            if directory_exists {
                std::fs::remove_dir_all(directory).unwrap();
            }
            let should_retain = errors.iter().any(|e| {
                matches!(
                    *e,
                    "could not read edited draft"
                        | "regular file"
                        | "4194304-byte limit"
                        | "retained for recovery"
                )
            });
            assert_eq!(retained.is_some(), should_retain, "{command}: {result:?}");
            assert_eq!(directory_exists, should_retain, "{command}");
            if let Some(retained) = retained {
                assert!(retained.directory_is_current);
                assert_eq!(retained.directory, directory);
                assert_eq!(backup.unwrap(), b"original draft  \n");
            }
            assert_eq!(input.buffer.as_str(), expected, "{command}");
            if errors.is_empty() {
                result.unwrap();
            } else {
                let error = format!("{:#}", result.unwrap_err());
                for expected in errors {
                    assert!(error.contains(expected), "{command}: {error}");
                }
            }
        }
    }

    #[test]
    fn editor_byte_limits_bound_reads_and_reject_oversized_input() {
        use super::{MAX_EDITOR_BYTES, read_editor_text};
        use std::io::Cursor;

        for length in [0, MAX_EDITOR_BYTES, MAX_EDITOR_BYTES + 4096] {
            let mut reader = Cursor::new(vec![b'x'; length as usize]);
            let result = read_editor_text(&mut reader);
            if length <= MAX_EDITOR_BYTES {
                assert_eq!(result.unwrap().len() as u64, length);
            } else {
                assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidData);
            }
            // The content reader must cap consumption independently of the
            // file's earlier metadata: files can grow after that check.
            assert_eq!(reader.position(), length.min(MAX_EDITOR_BYTES + 1));
        }

        let mut input = super::InputEditor::new();
        let original = "x".repeat(MAX_EDITOR_BYTES as usize + 1);
        input.load_text(&original);
        input.set_editor("sh -c 'printf changed > \"$1\"' sh".into());
        let error = input.edit_buffer().unwrap_err();
        assert!(error.to_string().contains("byte limit"));
        assert_eq!(input.buffer.as_str(), original);
    }

    #[test]
    fn editor_temp_is_private_and_removed_on_drop() {
        let target = std::env::temp_dir().join(format!("editor-test-{}", uuid::Uuid::new_v4()));
        std::fs::write(&target, b"foreign data").unwrap();
        let temp = EditorTemp::create(b"secret draft").unwrap();
        let path = temp.path.clone();
        let directory = temp.directory.clone();
        std::fs::write(directory.join("message.md~"), b"editor backup").unwrap();
        std::os::unix::fs::symlink(&target, directory.join("linked-backup")).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        drop(temp);
        let foreign_contents = std::fs::read(&target);
        std::fs::remove_file(target).unwrap();
        assert!(!path.exists());
        assert!(!directory.exists());
        assert_eq!(foreign_contents.unwrap(), b"foreign data");
    }

    #[test]
    fn cleanup_budget_preflights_before_deleting_recovery_data() {
        for count in [super::MAX_EDITOR_ARTIFACTS, super::MAX_EDITOR_ARTIFACTS + 1] {
            let mut temp = EditorTemp::create(b"original draft").unwrap();
            let directory = temp.directory.clone();
            for i in 1..count {
                std::fs::write(directory.join(format!("backup-{i}")), b"backup").unwrap();
            }
            let result = temp.cleanup();
            drop(temp);
            if count == super::MAX_EDITOR_ARTIFACTS {
                result.unwrap();
                assert!(!directory.exists());
            } else {
                let remaining = std::fs::read_dir(&directory).unwrap().count();
                let draft = std::fs::read(directory.join("message.md")).unwrap();
                std::fs::remove_dir_all(directory).unwrap();
                assert!(result.is_err());
                assert_eq!(
                    remaining, count,
                    "preflight refusal must preserve all artifacts"
                );
                assert_eq!(draft, b"original draft");
            }
        }
    }

    #[test]
    fn replaced_editor_root_is_neither_read_nor_cleaned() {
        for symlink in [false, true] {
            let temp = EditorTemp::create(b"owned draft").unwrap();
            let directory = temp.directory.clone();
            let saved = directory.with_extension("saved");
            let foreign = directory.with_extension("foreign");
            std::fs::rename(&directory, &saved).unwrap();
            std::fs::create_dir(&foreign).unwrap();
            std::fs::write(foreign.join("message.md"), b"foreign draft").unwrap();
            if symlink {
                std::os::unix::fs::symlink(&foreign, &directory).unwrap();
            } else {
                std::fs::rename(&foreign, &directory).unwrap();
            }
            let read_result = temp.read_contents();
            drop(temp);
            let foreign_contents = std::fs::read(if symlink {
                foreign.join("message.md")
            } else {
                directory.join("message.md")
            });
            let owned_contents = std::fs::read(saved.join("message.md"));
            // Clean fixture-owned paths before assertions, including on the
            // intentionally broken implementation used by the negative control.
            let _ = std::fs::remove_dir_all(&directory);
            let _ = std::fs::remove_dir_all(&foreign);
            std::fs::remove_dir_all(&saved).unwrap();
            assert!(read_result.is_err(), "replacement must not become input");
            assert_eq!(foreign_contents.unwrap(), b"foreign draft");
            assert_eq!(owned_contents.unwrap(), b"owned draft");
        }
    }
}

#[cfg(all(test, feature = "agent-skills"))]
mod skill_completion_tests {
    use super::*;
    #[test]
    fn skill_names_reach_command_picker_and_templates_keep_precedence() {
        let mut editor = InputEditor::new();
        editor.set_custom_commands(vec![("/shared".into(), "template".into())]);
        editor.set_skill_commands(vec![
            ("/reviewer".into(), "project .claude — review code".into()),
            ("/shared".into(), "skill shadow".into()),
        ]);
        editor.start_skills_picker();
        let Some(Picker::Command(picker)) = &editor.picker else {
            panic!("skill command picker required");
        };
        assert_eq!(picker.selected_name(), Some("/reviewer"));
        assert_eq!(editor.skill_commands.len(), 1);
        editor.start_command_picker();
        let Some(Picker::Command(picker)) = &mut editor.picker else {
            panic!("ordinary command picker required");
        };
        for c in "reviewer".chars() {
            picker.char_input(c);
        }
        assert_eq!(picker.selected_name(), Some("/reviewer"));
    }
}

#[cfg(test)]
mod busy67_editor_tests {
    use super::*;
    #[test]
    fn pasting_into_an_open_file_picker_extends_the_query_in_one_edit() {
        let mut editor = InputEditor::new();
        editor.handle_paste("see @".into());
        assert!(matches!(editor.picker, Some(Picker::File(_))));
        crate::ui::pickers::file::take_filter_counts();
        editor.handle_paste("src/ui tail".into());
        let (_, rescans) = crate::ui::pickers::file::take_filter_counts();
        // One rescan for the pasted path; the space then closes the picker
        // and the rest is plain text.
        assert_eq!(rescans, 1);
        assert_eq!(editor.buffer, "see @src/ui tail");
        assert_eq!(editor.cursor, editor.buffer.len());
        assert!(editor.picker.as_ref().is_none_or(|p| !p.active()));
    }
    #[test]
    fn empty_question_is_host_help_but_nonempty_and_paste_are_literal() {
        let mut editor = InputEditor::new();
        assert_eq!(
            editor
                .handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE))
                .as_deref(),
            Some("/help keys")
        );
        assert!(editor.buffer.is_empty() && editor.history.is_empty());
        editor.handle_paste("?".into());
        assert_eq!(editor.buffer, "?");
        assert!(
            editor
                .handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE))
                .is_none()
        );
        assert_eq!(editor.buffer, "??");
    }
    #[test]
    fn add_tab_inserts_one_quoted_unicode_operand_and_never_submits() {
        let mut editor = InputEditor::new();
        editor.handle_paste("/add 雪".into());
        assert!(
            editor
                .handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
                .is_none()
        );
        let Some(Picker::File(picker)) = editor.picker.as_mut() else {
            panic!("file argument picker missing")
        };
        assert_eq!(picker.argument_start, Some(5));
        picker.test_set_cache(vec![std::path::PathBuf::from("雪 file.txt")]);
        picker.set_add_argument(5, "雪");
        assert!(editor.handle_picker_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        assert_eq!(
            crate::ui::slash::split_args(&editor.buffer).unwrap(),
            vec!["/add", "雪 file.txt"]
        );
        assert!(editor.history.is_empty());
        assert!(!editor.picker.as_ref().unwrap().active());
        assert_eq!(editor.cursor, editor.buffer.len());
    }
}

#[cfg(test)]
mod settings_history_tests {
    use super::*;
    #[test]
    fn config68_secret_settings_are_not_recalled_but_ordinary_history_is() {
        let mut input = InputEditor::new();
        input.load_text("/config api_keys {provider='secret-settings-value'}");
        assert!(input.handle_key(KeyCode::Enter.into()).is_some());
        assert!(input.history.is_empty());
        input.load_text("ordinary prompt");
        input.handle_key(KeyCode::Enter.into());
        assert_eq!(input.history.len(), 1);
        input.open_config_picker(
            &crate::config::Config::default(),
            &crate::cli::Cli::default(),
            crate::config::editor::Target::Project,
            Some("sandbox"),
        );
        assert!(input.handle_picker_key(KeyCode::Enter.into()));
        assert_eq!(input.buffer, "/config --project sandbox true");
        assert!(!input.picker.as_ref().unwrap().active());
    }

    #[test]
    fn queued_inputs_return_to_an_empty_editor_or_to_history() {
        let texts = vec!["first".to_string(), "second".to_string()];
        let mut empty = InputEditor::new();
        assert!(empty.recover_queued_inputs(&texts));
        assert_eq!(empty.buffer, "first\nsecond");
        let mut busy = InputEditor::new();
        busy.load_text("draft");
        assert!(!busy.recover_queued_inputs(&texts));
        assert_eq!(busy.buffer, "draft");
        assert_eq!(busy.history.len(), 2);
        assert!(busy.kill_ring.is_empty());
    }

    fn press(input: &mut InputEditor, code: KeyCode) -> Option<CompactString> {
        input.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn restored(text: &str) -> InputEditor {
        let mut input = InputEditor::new();
        input.load_text(text);
        input.mark_restored_draft();
        input
    }

    #[test]
    fn restored_draft_is_replaced_by_first_typed_char() {
        let mut input = restored("old prompt");
        press(&mut input, KeyCode::Char('x'));
        assert_eq!(input.buffer, "x");
        assert_eq!(
            input.kill_ring.first().map(|s| s.as_str()),
            Some("old prompt")
        );
        press(&mut input, KeyCode::Char('y'));
        assert_eq!(input.buffer, "xy", "only the first key replaces");
    }

    #[test]
    fn restored_draft_survives_cursor_and_edit_keys() {
        let mut input = restored("old prompt");
        press(&mut input, KeyCode::Left);
        press(&mut input, KeyCode::Backspace);
        assert_eq!(input.buffer, "old promt");
        press(&mut input, KeyCode::Char('z'));
        assert!(input.buffer.contains('z') && input.buffer.starts_with("old prom"));
        assert!(input.kill_ring.is_empty());
    }

    #[test]
    fn restored_draft_enter_resubmits_unchanged() {
        let mut input = restored("old prompt");
        assert_eq!(
            press(&mut input, KeyCode::Enter).as_deref(),
            Some("old prompt")
        );
    }

    #[test]
    fn paste_replaces_restored_draft() {
        let mut input = restored("old prompt");
        input.handle_paste("fresh".into());
        assert_eq!(input.buffer, "fresh");
        assert_eq!(
            input.kill_ring.first().map(|s| s.as_str()),
            Some("old prompt")
        );
    }

    #[test]
    fn restored_draft_stays_when_a_control_key_comes_first() {
        let mut input = restored("old prompt");
        input.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
        press(&mut input, KeyCode::Char('!'));
        assert_eq!(input.buffer, "old prompt!");
    }

    #[test]
    fn load_text_strips_escape_sequences_and_keeps_tabs() {
        // mini-agent-x894j: history text must not reach the terminal raw.
        let mut input = InputEditor::new();
        input.load_text("a\x1b]52;c;ZXZpbA==\x07b\tc\nnext");
        assert!(!input.buffer.contains('\x1b'));
        // Tabs are kept; only drawing expands them (mini-agent-nvnkx.87).
        assert!(input.buffer.contains('\t'));
        assert!(input.buffer.starts_with('a') && input.buffer.ends_with("c\nnext"));
        assert_eq!(input.cursor, input.buffer.len());
    }

    #[test]
    fn clearing_a_multiline_draft_works_from_any_cursor_and_ctrl_y_restores_it() {
        let mut input = InputEditor::new();
        input.load_text("first line\nsecond line\nthird");
        input.set_cursor(14);
        input.discard_draft();
        assert_eq!(input.buffer, "");
        input.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL));
        assert_eq!(input.buffer, "first line\nsecond line\nthird");
    }
}
