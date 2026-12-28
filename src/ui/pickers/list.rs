use std::borrow::Cow;
use std::sync::OnceLock;

use super::draw_picker_rows;

/// Slash commands that are always available, regardless of which optional
/// features were compiled in. Feature-gated commands are appended by
/// [`available_commands`].
///
/// Kept in alphabetical order for ease of maintenance.
const BASE_COMMANDS: &[&str] = &[
    "/add",
    "/add-dir",
    "/agent",
    "/bottom",
    "/btw",
    "/clear",
    "/collapse",
    "/compress",
    "/config",
    "/context",
    "/copy",
    "/cost",
    "/cron",
    "/doctor",
    "/drop",
    "/drop-all",
    "/editsys",
    "/effort",
    "/expand",
    "/feedback",
    "/find",
    "/fork",
    "/help",
    "/history",
    "/init",
    "/jobs",
    "/keys",
    "/login",
    "/logout",
    "/memory",
    "/mode",
    "/model",
    "/models",
    "/models-add",
    "/new",
    "/notices",
    "/permissions",
    "/plugins",
    "/prompt",
    "/provider",
    "/queue",
    "/quit",
    "/reasoning",
    "/redo",
    "/regen-prompts",
    "/reload",
    "/regen-themes",
    "/release-notes",
    "/rename",
    "/retry",
    "/review",
    "/rewind",
    "/sandbox",
    "/sessions",
    "/steer",
    "/theme",
    "/toggle",
    "/top",
    "/tutor",
    "/undo",
    "/vim",
    "/welcome",
];

/// Compatibility aliases, `(alias, canonical)`. They still dispatch, and `/help`
/// mentions them next to their command, but completion offers only the
/// canonical name so each command appears once.
pub(crate) const COMMAND_ALIASES: &[(&str, &str)] = &[
    ("/compact", "/compress"),
    ("/exit", "/quit"),
    ("/model-subagent", "/subagent-model"),
    ("/models-subagent", "/subagent-models"),
    ("/thinking", "/reasoning"),
    ("/tutorial", "/welcome"),
];

/// Whether `name` is a hidden compatibility alias.
pub(crate) fn is_command_alias(name: &str) -> bool {
    COMMAND_ALIASES.iter().any(|(alias, _)| *alias == name)
}

/// Build the autocomplete command list, including only the commands whose
/// backing feature was actually compiled in.
///
/// `#[cfg]` cannot be attached to elements of an array literal on stable Rust
/// (that requires the unstable `stmt_expr_attributes` feature), so the
/// feature-gated commands are appended via conditionally-compiled statements
/// instead. Feature blocks are ordered alphabetically by feature name, and the
/// commands within each block are likewise alphabetical. The result is sorted,
/// so ranking ties fall back to name order. Every command `/help` lists must
/// appear here; a test in `crate::ui::slash::help` enforces that.
#[cfg(test)]
pub(crate) fn available_commands() -> Vec<&'static str> {
    static_commands().0.clone()
}

/// The sorted command list and its lowercase forms, built once per process:
/// the slash picker opens on every `/` and borrows these instead of
/// rebuilding and re-sorting the list.
/// The built-in command names completion offers, for "did you mean" hints.
pub(crate) fn suggestion_candidates() -> &'static [&'static str] {
    &static_commands().0
}

fn static_commands() -> &'static (Vec<&'static str>, Vec<String>) {
    static COMMANDS: OnceLock<(Vec<&'static str>, Vec<String>)> = OnceLock::new();
    COMMANDS.get_or_init(|| {
        let commands = build_available_commands();
        let lower = commands.iter().map(|name| name.to_lowercase()).collect();
        (commands, lower)
    })
}

fn build_available_commands() -> Vec<&'static str> {
    let mut cmds: Vec<&'static str> = BASE_COMMANDS.to_vec();

    #[cfg(feature = "agent-skills")]
    cmds.push("/skills");
    #[cfg(feature = "advisor")]
    cmds.push("/advisor");

    #[cfg(feature = "export")]
    {
        cmds.push("/export");
        cmds.push("/import");
        cmds.push("/share");
        cmds.push("/unshare");
    }

    #[cfg(feature = "goal")]
    cmds.push("/goal");

    #[cfg(feature = "git-worktree")]
    {
        cmds.push("/commit");
        cmds.push("/diff");
        cmds.push("/pr");
        cmds.push("/worktree");
        cmds.push("/wt-exit");
        cmds.push("/wt-merge");
        cmds.push("/wt-discard");
    }

    #[cfg(feature = "hooks")]
    cmds.push("/hooks");

    #[cfg(feature = "loop")]
    cmds.push("/loop");

    #[cfg(feature = "mcp")]
    cmds.push("/mcp");

    #[cfg(feature = "remote")]
    cmds.push("/remote");

    #[cfg(feature = "subagents")]
    {
        cmds.push("/subagent-model");
        cmds.push("/subagent-models");
        cmds.push("/tasks");
    }

    cmds.sort_unstable();
    cmds
}

/// Reserve builtins even when their optional feature is disabled, so a
/// template never silently changes meaning after a feature/build switch.
pub(crate) fn reserved_command(name: &str) -> bool {
    let slash = format!("/{name}");
    BASE_COMMANDS.contains(&slash.as_str())
        || COMMAND_ALIASES.iter().any(|(alias, _)| *alias == slash)
        || [
            "/skills",
            "/advisor",
            "/export",
            "/import",
            "/share",
            "/unshare",
            "/goal",
            "/worktree",
            "/wt-exit",
            "/wt-merge",
            "/wt-discard",
            "/hooks",
            "/loop",
            "/mcp",
            "/remote",
            "/subagent-model",
            "/subagent-models",
            "/tasks",
            "/diff",
            "/commit",
            "/pr",
        ]
        .contains(&slash.as_str())
}

/// Rank how `name` matches a lowercase `query`, lower is better, or `None` when
/// it does not contain the query. A leading `/` is ignored so `/re` and `re`
/// rank the same: exact name, then prefix, then a match starting at a word
/// boundary, then any other substring.
#[cfg(test)]
pub(crate) fn match_rank(name: &str, query_lower: &str) -> Option<u8> {
    match_rank_lower(
        without_command_slash(&name.to_lowercase()),
        without_command_slash(query_lower),
    )
}

fn without_command_slash(text: &str) -> &str {
    text.strip_prefix('/').unwrap_or(text)
}

fn match_rank_lower(text: &str, query: &str) -> Option<u8> {
    if query.is_empty() {
        return Some(0);
    }
    if text == query {
        return Some(0);
    }
    if text.starts_with(query) {
        return Some(1);
    }
    let position = text.find(query)?;
    let at_boundary = text[..position]
        .chars()
        .next_back()
        .is_some_and(|previous| matches!(previous, '-' | '_' | '.' | ' ' | ':' | '/'));
    Some(if at_boundary { 2 } else { 3 })
}

pub struct ListPicker {
    pub active: bool,
    pub query: String,
    pub cursor: usize,
    /// Index into `items` of each matching entry, best first (at most 50).
    match_indices: Vec<usize>,
    pub selected: usize,
    items: Vec<Cow<'static, str>>,
    /// Lowercase form of each entry of `items`, computed when items are set.
    items_lower: Vec<Cow<'static, str>>,
    /// Widest item name in characters (the description column), computed
    /// when items are set.
    name_width: usize,
    /// One-line description per entry of `items`, shown after the name;
    /// empty when the list has none. Filtering only looks at the names.
    descriptions: Vec<String>,
    /// Optional longer text per entry (one line, original case) that the
    /// query is matched against instead of the name, for example the whole
    /// history entry behind a 200-character preview. Empty when unused.
    haystacks: Vec<String>,
    /// Lowercase form of `haystacks`.
    haystacks_lower: Vec<String>,
    /// The entry marked `(current)` and highlighted while the query is empty.
    current: Option<String>,
    monochrome: bool,
    accent: Option<crossterm::style::Color>,
}

impl ListPicker {
    pub fn new() -> Self {
        ListPicker {
            active: false,
            query: String::new(),
            cursor: 0,
            match_indices: Vec::new(),
            selected: 0,
            items: Vec::new(),
            items_lower: Vec::new(),
            name_width: 0,
            descriptions: Vec::new(),
            haystacks: Vec::new(),
            haystacks_lower: Vec::new(),
            current: None,
            monochrome: false,
            accent: None,
        }
    }

    pub fn with_static_commands() -> Self {
        let (commands, lower) = static_commands();
        let mut picker = ListPicker::new();
        picker.items = commands.iter().map(|name| Cow::Borrowed(*name)).collect();
        picker.items_lower = lower
            .iter()
            .map(|name| Cow::Borrowed(name.as_str()))
            .collect();
        picker.name_width = width_of(&picker.items);
        picker
    }

    pub(crate) fn append_described_items(&mut self, entries: Vec<(String, String)>) {
        self.descriptions.resize(self.items.len(), String::new());
        for (name, description) in entries {
            if !self.items.iter().any(|item| *item == name) {
                self.items_lower.push(Cow::Owned(name.to_lowercase()));
                self.name_width = self.name_width.max(name.chars().count());
                self.items.push(Cow::Owned(name));
                self.descriptions.push(description);
            }
        }
    }

    fn set_names(&mut self, items: Vec<String>) {
        self.items_lower = items
            .iter()
            .map(|name| Cow::Owned(name.to_lowercase()))
            .collect();
        self.items = items.into_iter().map(Cow::Owned).collect();
        self.name_width = width_of(&self.items);
    }

    pub fn set_monochrome(&mut self, monochrome: bool) {
        self.monochrome = monochrome;
    }

    pub fn set_accent_color(&mut self, accent: Option<crossterm::style::Color>) {
        self.accent = accent;
    }

    #[cfg(test)]
    pub(crate) fn is_monochrome(&self) -> bool {
        self.monochrome
    }

    pub fn set_items(&mut self, items: Vec<String>) {
        self.set_names(items);
        self.descriptions.clear();
        self.haystacks.clear();
        self.haystacks_lower.clear();
    }

    /// Set display `items` (previews) that are matched through the longer
    /// `haystacks` text (same length and order). A match that lies beyond
    /// the preview is shown as a window around it.
    pub(crate) fn set_items_with_haystacks(&mut self, items: Vec<String>, haystacks: Vec<String>) {
        debug_assert_eq!(items.len(), haystacks.len());
        self.set_items(items);
        self.haystacks_lower = haystacks.iter().map(|text| text.to_lowercase()).collect();
        self.haystacks = haystacks;
    }

    /// Index into the items set by the caller of the highlighted match.
    pub(crate) fn selected_item_index(&self) -> Option<usize> {
        self.match_indices.get(self.selected).copied()
    }

    /// Set `(name, description)` entries. Names are matched and inserted;
    /// descriptions are only drawn.
    pub fn set_described_items(&mut self, entries: Vec<(String, String)>) {
        let (items, descriptions) = entries.into_iter().unzip();
        self.set_names(items);
        self.descriptions = descriptions;
    }

    /// Mark `name` as the current value: it is labelled `(current)` and
    /// highlighted whenever the query is empty.
    pub fn set_current(&mut self, name: Option<String>) {
        self.current = name;
    }

    /// The rows the overlay draws for `matches`: the bare name, or for
    /// described lists the padded name, its description and a `(current)`
    /// marker on the current entry.
    #[cfg(test)]
    pub(crate) fn display_rows(&self) -> Vec<String> {
        (0..self.len())
            .map(|index| self.display_row(index).into_owned())
            .collect()
    }

    /// The drawn row for `matches[index]`; only visible rows are formatted.
    pub(crate) fn display_row(&self, index: usize) -> Cow<'_, str> {
        let item = self.match_indices[index];
        let name: &str = &self.items[item];
        if !self.haystacks.is_empty()
            && !self.query.is_empty()
            && let Some(window) = self.match_window(item)
        {
            return Cow::Owned(window);
        }
        if self.descriptions.is_empty() {
            return Cow::Borrowed(name);
        }
        let description = self
            .descriptions
            .get(item)
            .map(String::as_str)
            .unwrap_or("");
        let marker = if self.current.as_deref() == Some(name) {
            "  (current)"
        } else {
            ""
        };
        let width = self.name_width;
        Cow::Owned(format!("{name:<width$}  {description}{marker}"))
    }

    /// A one-line window of the entry around the query when the match lies
    /// past the end of the item's preview; `None` when the preview shows it.
    fn match_window(&self, item: usize) -> Option<String> {
        const BEFORE: usize = 40;
        const SHOWN: usize = 160;
        let lower = self.haystacks_lower.get(item)?;
        let position = lower.find(&self.query.to_lowercase())?;
        let at = lower[..position].chars().count();
        let preview_chars = self.items[item].trim_end_matches('…').chars().count();
        if at + self.query.chars().count() <= preview_chars {
            return None;
        }
        let from = at.saturating_sub(BEFORE);
        let window: String = self.haystacks[item]
            .chars()
            .skip(from)
            .take(SHOWN)
            .collect();
        Some(format!("…{window}…"))
    }

    pub fn activate(&mut self) {
        self.active = true;
        self.query.clear();
        self.cursor = 0;
        self.match_indices.clear();
        self.selected = 0;
        self.filter();
    }

    pub fn deactivate(&mut self) {
        self.active = false;
    }

    pub fn char_input(&mut self, c: char) {
        let byte_pos = self
            .query
            .char_indices()
            .nth(self.cursor)
            .map(|(i, _)| i)
            .unwrap_or(self.query.len());
        self.query.insert(byte_pos, c);
        self.cursor += 1;
        self.filter();
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 && !self.query.is_empty() {
            self.cursor -= 1;
            let byte_pos = self
                .query
                .char_indices()
                .nth(self.cursor)
                .map(|(i, _)| i)
                .unwrap_or(self.query.len());
            self.query.remove(byte_pos);
            self.filter();
        }
    }

    pub fn delete(&mut self) {
        if self.cursor < self.query.chars().count() {
            let byte_pos = self
                .query
                .char_indices()
                .nth(self.cursor)
                .map(|(i, _)| i)
                .unwrap_or(self.query.len());
            self.query.remove(byte_pos);
            self.filter();
        }
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.query.chars().count());
    }

    fn filter(&mut self) {
        const MAX_MATCHES: usize = 50;
        let query_lower = self.query.to_lowercase();
        let command_names = self.haystacks_lower.is_empty();
        let query = if command_names {
            without_command_slash(&query_lower)
        } else {
            &query_lower
        };
        if query.is_empty() {
            // Every name ranks 0: the caller's order is the answer.
            self.match_indices = (0..self.items_lower.len()).take(MAX_MATCHES).collect();
        } else {
            let mut ranked: Vec<(u8, usize)> = (0..self.items_lower.len())
                .filter_map(|index| {
                    let text = if command_names {
                        without_command_slash(&self.items_lower[index])
                    } else {
                        &self.haystacks_lower[index]
                    };
                    match_rank_lower(text, query).map(|rank| (rank, index))
                })
                .collect();
            if ranked.len() > MAX_MATCHES {
                ranked.select_nth_unstable(MAX_MATCHES);
                ranked.truncate(MAX_MATCHES);
            }
            // The index breaks ties in the caller's order.
            ranked.sort_unstable();
            self.match_indices = ranked.into_iter().map(|(_, index)| index).collect();
        }
        self.selected = if self.query.is_empty() {
            self.current
                .as_ref()
                .and_then(|current| {
                    self.match_indices
                        .iter()
                        .position(|index| self.items[*index] == current.as_str())
                })
                .unwrap_or(0)
        } else {
            0
        };
    }

    /// Number of matching entries (at most 50).
    pub fn len(&self) -> usize {
        self.match_indices.len()
    }

    pub fn is_empty(&self) -> bool {
        self.match_indices.is_empty()
    }

    /// The matching names, best first.
    pub fn matches(&self) -> impl Iterator<Item = &str> + '_ {
        self.match_indices.iter().map(|index| &*self.items[*index])
    }

    /// Position of `name` among the matches.
    pub(crate) fn position_of(&self, name: &str) -> Option<usize> {
        self.matches().position(|m| m == name)
    }

    /// The matching names collected, for tests.
    #[cfg(test)]
    pub(crate) fn match_names(&self) -> Vec<&str> {
        self.matches().collect()
    }

    pub fn select_next(&mut self) {
        if !self.is_empty() {
            self.selected = (self.selected + 1) % self.len();
        }
    }

    pub fn select_prev(&mut self) {
        if !self.is_empty() {
            self.selected = if self.selected == 0 {
                self.len() - 1
            } else {
                self.selected - 1
            };
        }
    }

    pub fn selected_name(&self) -> Option<&str> {
        self.match_indices
            .get(self.selected)
            .map(|index| &*self.items[*index])
    }

    /// [`Self::draw`] with a dim one-line `hint` on the row above the list
    /// (argument pickers: what Enter and Tab do). No hint when the list is empty.
    pub fn draw_with_hint(
        &self,
        mut out: &mut dyn std::io::Write,
        cols: u16,
        floor_row: u16,
        hint: &str,
    ) -> std::io::Result<()> {
        if !self.active {
            return Ok(());
        }
        if self.is_empty() || floor_row < 2 {
            return self.draw(out, cols, None, floor_row);
        }
        draw_picker_rows(
            out,
            cols,
            self.len(),
            |index| self.display_row(index),
            self.selected,
            self.monochrome,
            self.accent,
            None,
            floor_row,
            1,
        )?;
        let window = super::picker_window(floor_row, 1, self.len(), self.selected);
        let Some(row) = window.top_row.checked_sub(1) else {
            return Ok(());
        };
        let text = crate::ui::utils::display_prefix(hint, cols.saturating_sub(2) as usize);
        crossterm::queue!(
            &mut out,
            crossterm::cursor::MoveTo(0, row),
            crossterm::terminal::Clear(crossterm::terminal::ClearType::CurrentLine),
            crossterm::style::SetAttribute(crossterm::style::Attribute::Dim),
            crossterm::style::Print(format!("  {text}")),
            crossterm::style::SetAttribute(crossterm::style::Attribute::NormalIntensity),
        )?;
        out.flush()
    }

    pub fn draw(
        &self,
        out: &mut dyn std::io::Write,
        cols: u16,
        empty_message: Option<&str>,
        floor_row: u16,
    ) -> std::io::Result<()> {
        if !self.active {
            return Ok(());
        }
        draw_picker_rows(
            out,
            cols,
            self.len(),
            |index| self.display_row(index),
            self.selected,
            self.monochrome,
            self.accent,
            empty_message,
            floor_row,
            0,
        )
    }
}

fn width_of(items: &[Cow<'static, str>]) -> usize {
    items
        .iter()
        .map(|name| name.chars().count())
        .max()
        .unwrap_or(0)
}
