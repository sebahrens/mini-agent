//! Input-only modal state; no session, permission or transcript mutations.
//!
//! Normal mode is a small command parser: `[count] [operator] [count]
//! motion`, where the operators are `d`, `c` and `y` and the motions are
//! `h j k l w e b 0 ^ $ gg G f F t T` plus the text objects `iw` and `aw`.
//! `x X D C p P o O r ~ u .` are single commands. The parser only yields
//! typed [`VimAction`]s; [`InputEditor`] applies them to the buffer.

use super::{
    InputEditor, count_lines, cursor_to_line_col, line_col_to_cursor, line_end, line_start,
    next_char_boundary, prev_char_boundary,
};
use compact_str::CompactString;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;

/// Largest repeat count accepted; bounds the work of `99999999w`.
const MAX_COUNT: usize = 10_000;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum VimMode {
    #[default]
    Insert,
    Normal,
    Search,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Operator {
    Delete,
    Change,
    Yank,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Motion {
    Left,
    Right,
    Up,
    Down,
    WordNext,
    WordEnd,
    WordPrevious,
    LineStart,
    FirstNonBlank,
    LineEnd,
    /// Zero-based line index; `usize::MAX` is the last line.
    GotoLine(usize),
    Find {
        ch: char,
        forward: bool,
        till: bool,
    },
    /// The doubled operator (`dd`, `cc`, `yy`): `count` whole lines.
    Line,
    InnerWord,
    AroundWord,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Stage {
    #[default]
    None,
    G,
    Find {
        forward: bool,
        till: bool,
    },
    Replace,
    Object {
        around: bool,
    },
}

#[derive(Clone, Copy, Debug, Default)]
struct Pending {
    count: Option<usize>,
    operator: Option<Operator>,
    operator_count: Option<usize>,
    stage: Stage,
}

impl Pending {
    fn is_idle(&self) -> bool {
        self.count.is_none()
            && self.operator.is_none()
            && self.operator_count.is_none()
            && self.stage == Stage::None
    }

    fn total_count(&self) -> usize {
        self.count
            .unwrap_or(1)
            .saturating_mul(self.operator_count.unwrap_or(1))
            .clamp(1, MAX_COUNT)
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct VimState {
    pub enabled: bool,
    pub mode: VimMode,
    pending: Pending,
    pub search: CompactString,
    pub last_search: Option<CompactString>,
    pub search_origin: usize,
    /// Keys of the change being typed (`cw` + text + Esc), and the last
    /// complete one that `.` replays.
    recording: Vec<KeyEvent>,
    edited: bool,
    last_change: Vec<KeyEvent>,
    replaying: bool,
    /// Text of the last delete or yank and whether it was whole lines.
    register: Option<(CompactString, bool)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum VimAction {
    Pass,
    Consume,
    Move {
        motion: Motion,
        count: usize,
    },
    Operate {
        operator: Operator,
        motion: Motion,
        count: usize,
    },
    Put {
        after: bool,
        count: usize,
    },
    Open {
        above: bool,
    },
    Replace {
        ch: char,
        count: usize,
    },
    ToggleCase {
        count: usize,
    },
    Repeat,
    Undo,
    InsertAfter,
    InsertLineStart,
    InsertLineEnd,
    BeginSearch,
    Find,
    CancelSearch,
}

impl VimAction {
    fn edits(self) -> bool {
        match self {
            VimAction::Operate { operator, .. } => operator != Operator::Yank,
            VimAction::Put { .. }
            | VimAction::Open { .. }
            | VimAction::Replace { .. }
            | VimAction::ToggleCase { .. }
            | VimAction::InsertAfter
            | VimAction::InsertLineStart
            | VimAction::InsertLineEnd => true,
            _ => false,
        }
    }
}

impl VimState {
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.mode = VimMode::Insert;
        self.pending = Pending::default();
        self.recording.clear();
        self.last_change.clear();
        self.search.clear();
    }

    pub fn label(&self) -> &'static str {
        if !self.enabled {
            return "";
        }
        match self.mode {
            VimMode::Insert => "vim:INSERT",
            VimMode::Normal => "vim:NORMAL",
            VimMode::Search => "vim:SEARCH",
        }
    }

    pub fn action(&mut self, key: KeyEvent) -> VimAction {
        if !self.enabled {
            return VimAction::Pass;
        }
        if self.mode == VimMode::Search {
            return match key.code {
                KeyCode::Esc => {
                    self.mode = VimMode::Normal;
                    VimAction::CancelSearch
                }
                KeyCode::Enter => {
                    self.mode = VimMode::Normal;
                    if !self.search.is_empty() {
                        self.last_search = Some(self.search.clone());
                    }
                    VimAction::Find
                }
                KeyCode::Backspace => {
                    self.search.pop();
                    VimAction::Consume
                }
                KeyCode::Char(c)
                    if !c.is_control()
                        && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT)
                        && self.search.len() + c.len_utf8() <= 256 =>
                {
                    self.search.push(c);
                    VimAction::Consume
                }
                _ => VimAction::Consume,
            };
        }
        if self.mode == VimMode::Insert {
            if key.code == KeyCode::Esc {
                self.record(key);
                self.mode = VimMode::Normal;
                self.pending = Pending::default();
                self.finish_change();
                return VimAction::Consume;
            }
            self.record(key);
            return VimAction::Pass;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            self.pending = Pending::default();
            return VimAction::Pass;
        }
        if self.pending.is_idle() && !self.replaying {
            self.recording.clear();
            self.edited = false;
        }
        self.record(key);
        let action = self.normal(key);
        if action.edits() || self.mode == VimMode::Insert {
            self.edited = true;
        }
        if self.pending.is_idle() && self.mode == VimMode::Normal {
            self.finish_change();
        }
        action
    }

    fn record(&mut self, key: KeyEvent) {
        if !self.replaying && self.recording.len() < 4096 {
            self.recording.push(key);
        }
    }

    /// A command finished in Normal mode: keep it for `.` if it edited.
    fn finish_change(&mut self) {
        if !self.replaying && self.edited && !self.recording.is_empty() {
            self.last_change = std::mem::take(&mut self.recording);
        }
        self.recording.clear();
        self.edited = false;
    }

    fn cancel(&mut self) -> VimAction {
        self.pending = Pending::default();
        VimAction::Consume
    }

    /// Complete a motion: a plain move, or the operand of a pending operator.
    fn motion(&mut self, motion: Motion) -> VimAction {
        let count = self.pending.total_count();
        self.motion_with(motion, count)
    }

    fn motion_with(&mut self, motion: Motion, count: usize) -> VimAction {
        let operator = self.pending.operator;
        self.pending = Pending::default();
        match operator {
            Some(operator) => {
                if operator == Operator::Change {
                    self.mode = VimMode::Insert;
                }
                VimAction::Operate {
                    operator,
                    motion,
                    count,
                }
            }
            None => VimAction::Move { motion, count },
        }
    }

    fn operate(&mut self, operator: Operator, motion: Motion) -> VimAction {
        let count = self.pending.total_count();
        self.pending = Pending::default();
        if operator == Operator::Change {
            self.mode = VimMode::Insert;
        }
        VimAction::Operate {
            operator,
            motion,
            count,
        }
    }

    fn normal(&mut self, key: KeyEvent) -> VimAction {
        match self.pending.stage {
            Stage::None => {}
            Stage::G => {
                return if key.code == KeyCode::Char('g') {
                    let line = self
                        .pending
                        .count
                        .or(self.pending.operator_count)
                        .map_or(0, |n| n.saturating_sub(1));
                    self.motion_with(Motion::GotoLine(line), 1)
                } else {
                    self.cancel()
                };
            }
            Stage::Find { forward, till } => {
                return match key.code {
                    KeyCode::Char(ch) => self.motion(Motion::Find { ch, forward, till }),
                    _ => self.cancel(),
                };
            }
            Stage::Replace => {
                return match key.code {
                    KeyCode::Char(ch) if !ch.is_control() => {
                        let count = self.pending.total_count();
                        self.pending = Pending::default();
                        VimAction::Replace { ch, count }
                    }
                    _ => self.cancel(),
                };
            }
            Stage::Object { around } => {
                return match key.code {
                    KeyCode::Char('w') => self.motion(if around {
                        Motion::AroundWord
                    } else {
                        Motion::InnerWord
                    }),
                    _ => self.cancel(),
                };
            }
        }
        let has_operator = self.pending.operator.is_some();
        match key.code {
            KeyCode::Esc => self.cancel(),
            KeyCode::Char(digit @ '0'..='9')
                if digit != '0'
                    || (if has_operator {
                        self.pending.operator_count.is_some()
                    } else {
                        self.pending.count.is_some()
                    }) =>
            {
                let digit = digit as usize - '0' as usize;
                let slot = if has_operator {
                    &mut self.pending.operator_count
                } else {
                    &mut self.pending.count
                };
                *slot = Some(
                    slot.unwrap_or(0)
                        .saturating_mul(10)
                        .saturating_add(digit)
                        .min(MAX_COUNT),
                );
                VimAction::Consume
            }
            KeyCode::Char(c @ ('d' | 'c' | 'y')) => {
                let operator = match c {
                    'd' => Operator::Delete,
                    'c' => Operator::Change,
                    _ => Operator::Yank,
                };
                match self.pending.operator {
                    None => {
                        self.pending.operator = Some(operator);
                        VimAction::Consume
                    }
                    Some(pending) if pending == operator => self.motion(Motion::Line),
                    Some(_) => self.cancel(),
                }
            }
            KeyCode::Char('h') => self.motion(Motion::Left),
            KeyCode::Char('l') => self.motion(Motion::Right),
            KeyCode::Char('k') => self.motion(Motion::Up),
            KeyCode::Char('j') => self.motion(Motion::Down),
            KeyCode::Char('w') => self.motion(Motion::WordNext),
            KeyCode::Char('e') => self.motion(Motion::WordEnd),
            KeyCode::Char('b') => self.motion(Motion::WordPrevious),
            KeyCode::Char('0') => self.motion(Motion::LineStart),
            KeyCode::Char('^') => self.motion(Motion::FirstNonBlank),
            KeyCode::Char('$') => self.motion(Motion::LineEnd),
            KeyCode::Char('G') => {
                let line = self
                    .pending
                    .count
                    .or(self.pending.operator_count)
                    .map_or(usize::MAX, |n| n.saturating_sub(1));
                self.motion_with(Motion::GotoLine(line), 1)
            }
            KeyCode::Char('g') => {
                self.pending.stage = Stage::G;
                VimAction::Consume
            }
            KeyCode::Char(c @ ('f' | 'F' | 't' | 'T')) => {
                self.pending.stage = Stage::Find {
                    forward: c.is_ascii_lowercase(),
                    till: matches!(c, 't' | 'T'),
                };
                VimAction::Consume
            }
            KeyCode::Char(c @ ('i' | 'a')) if has_operator => {
                self.pending.stage = Stage::Object { around: c == 'a' };
                VimAction::Consume
            }
            _ if has_operator => self.cancel(),
            KeyCode::Char('x') => self.operate(Operator::Delete, Motion::Right),
            KeyCode::Char('X') => self.operate(Operator::Delete, Motion::Left),
            KeyCode::Char('D') => self.operate(Operator::Delete, Motion::LineEnd),
            KeyCode::Char('C') => self.operate(Operator::Change, Motion::LineEnd),
            KeyCode::Char('p') | KeyCode::Char('P') => {
                let after = key.code == KeyCode::Char('p');
                let count = self.pending.total_count();
                self.pending = Pending::default();
                VimAction::Put { after, count }
            }
            KeyCode::Char('o') | KeyCode::Char('O') => {
                self.pending = Pending::default();
                self.mode = VimMode::Insert;
                VimAction::Open {
                    above: key.code == KeyCode::Char('O'),
                }
            }
            KeyCode::Char('r') => {
                self.pending.stage = Stage::Replace;
                VimAction::Consume
            }
            KeyCode::Char('~') => {
                let count = self.pending.total_count();
                self.pending = Pending::default();
                VimAction::ToggleCase { count }
            }
            KeyCode::Char('.') => {
                self.pending = Pending::default();
                if self.replaying || self.last_change.is_empty() {
                    VimAction::Consume
                } else {
                    VimAction::Repeat
                }
            }
            KeyCode::Char('u') => {
                self.pending = Pending::default();
                VimAction::Undo
            }
            KeyCode::Char('i') => {
                self.pending = Pending::default();
                self.mode = VimMode::Insert;
                VimAction::Consume
            }
            KeyCode::Char('a') => {
                self.pending = Pending::default();
                self.mode = VimMode::Insert;
                VimAction::InsertAfter
            }
            KeyCode::Char('I') => {
                self.pending = Pending::default();
                self.mode = VimMode::Insert;
                VimAction::InsertLineStart
            }
            KeyCode::Char('A') => {
                self.pending = Pending::default();
                self.mode = VimMode::Insert;
                VimAction::InsertLineEnd
            }
            KeyCode::Char('/') => {
                self.pending = Pending::default();
                self.search.clear();
                self.mode = VimMode::Search;
                VimAction::BeginSearch
            }
            KeyCode::Char('n') => {
                self.pending = Pending::default();
                VimAction::Find
            }
            KeyCode::Enter
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::Backspace
            | KeyCode::Delete => {
                self.pending = Pending::default();
                VimAction::Pass
            }
            _ => self.cancel(),
        }
    }
}

pub(super) fn next_word_start(text: &str, cursor: usize) -> usize {
    let mut iter = text[cursor..].grapheme_indices(true).peekable();
    let Some((_, first)) = iter.peek().copied() else {
        return text.len();
    };
    let kind = cluster_kind(first);
    while iter
        .peek()
        .is_some_and(|(_, cluster)| cluster_kind(cluster) == kind)
    {
        iter.next();
    }
    while iter
        .peek()
        .is_some_and(|(_, cluster)| cluster_kind(cluster) == 0)
    {
        iter.next();
    }
    iter.peek()
        .map_or(text.len(), |(offset, _)| cursor + offset)
}

pub(super) fn previous_word_start(text: &str, cursor: usize) -> usize {
    let mut iter = text[..cursor].grapheme_indices(true).rev().peekable();
    while iter
        .peek()
        .is_some_and(|(_, cluster)| cluster_kind(cluster) == 0)
    {
        iter.next();
    }
    let Some((mut start, first)) = iter.next() else {
        return 0;
    };
    let kind = cluster_kind(first);
    while let Some((offset, cluster)) = iter.peek().copied() {
        if cluster_kind(cluster) != kind {
            break;
        }
        start = offset;
        iter.next();
    }
    start
}

fn cluster_kind(cluster: &str) -> u8 {
    let c = cluster.chars().next().expect("nonempty grapheme");
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

pub(super) fn find_literal(text: &str, cursor: usize, query: &str) -> Option<usize> {
    if query.is_empty() {
        return None;
    }
    let after = next_char_boundary(text, cursor);
    let found = text[after..]
        .find(query)
        .map(|offset| after + offset)
        .or_else(|| text.find(query))?;
    // A literal can start inside a composed character. Resolve just that
    // boundary, even when the match is near the end of a large draft.
    let mut boundary = unicode_segmentation::GraphemeCursor::new(found, text.len(), true);
    if boundary.is_boundary(text, 0).ok()? {
        Some(found)
    } else {
        boundary.prev_boundary(text, 0).ok()?
    }
}

/// Start of the last grapheme of the word at or after the one following
/// `cursor` (Vim `e`); `cursor` when there is none.
pub(super) fn word_end(text: &str, cursor: usize) -> usize {
    let Some(current) = text[cursor..].graphemes(true).next() else {
        return text.len();
    };
    let after = cursor + current.len();
    let mut iter = text[after..].grapheme_indices(true).peekable();
    while iter
        .peek()
        .is_some_and(|(_, cluster)| cluster_kind(cluster) == 0)
    {
        iter.next();
    }
    let Some((first, cluster)) = iter.next() else {
        return cursor;
    };
    let kind = cluster_kind(cluster);
    let mut last = first;
    while let Some((offset, cluster)) = iter.peek().copied() {
        if cluster_kind(cluster) != kind {
            break;
        }
        last = offset;
        iter.next();
    }
    after + last
}

/// First non-blank position of the line holding `cursor` (its end when the
/// line is blank).
pub(super) fn first_non_blank(text: &str, cursor: usize) -> usize {
    let start = line_start(text, cursor);
    let end = line_end(text, cursor);
    text[start..end]
        .grapheme_indices(true)
        .find(|(_, cluster)| cluster_kind(cluster) != 0)
        .map_or(end, |(offset, _)| start + offset)
}

/// The `count`-th grapheme containing `ch` after (or before) `cursor`
/// on its line, or the grapheme next to it for `till`.
pub(super) fn find_char(
    text: &str,
    cursor: usize,
    ch: char,
    forward: bool,
    till: bool,
    count: usize,
) -> Option<usize> {
    let start = line_start(text, cursor);
    let end = line_end(text, cursor);
    let skip = count.saturating_sub(1);
    if forward {
        let from = next_char_boundary(&text[..end], cursor);
        let (offset, _) = text[from..end]
            .grapheme_indices(true)
            .filter(|(_, cluster)| cluster.contains(ch))
            .nth(skip)?;
        let at = from + offset;
        Some(if till {
            prev_char_boundary(text, at)
        } else {
            at
        })
    } else {
        let (offset, cluster) = text[start..cursor]
            .grapheme_indices(true)
            .rev()
            .filter(|(_, cluster)| cluster.contains(ch))
            .nth(skip)?;
        let at = start + offset;
        Some(if till { at + cluster.len() } else { at })
    }
}

/// Range of the word under `cursor` (`iw`), plus surrounding blanks
/// (`aw`). Runs never cross a line break.
pub(super) fn word_object(text: &str, cursor: usize, around: bool) -> (usize, usize) {
    let Some(current) = text[cursor..]
        .graphemes(true)
        .next()
        .filter(|cluster| !cluster.ends_with('\n'))
    else {
        return (cursor, cursor);
    };
    let kind = cluster_kind(current);
    let same = |cluster: &&str| !cluster.ends_with('\n') && cluster_kind(cluster) == kind;
    let mut start = cursor
        - text[..cursor]
            .graphemes(true)
            .rev()
            .take_while(same)
            .map(str::len)
            .sum::<usize>();
    let mut end = cursor
        + text[cursor..]
            .graphemes(true)
            .take_while(same)
            .map(str::len)
            .sum::<usize>();
    if around {
        let blank = |cluster: &&str| !cluster.ends_with('\n') && cluster_kind(cluster) == 0;
        if kind == 0 {
            // Blanks plus the word after them.
            let word_kind = text[end..]
                .graphemes(true)
                .next()
                .filter(|cluster| !cluster.ends_with('\n'))
                .map(cluster_kind);
            if let Some(word_kind) = word_kind {
                end += text[end..]
                    .graphemes(true)
                    .take_while(|cluster| {
                        !cluster.ends_with('\n') && cluster_kind(cluster) == word_kind
                    })
                    .map(str::len)
                    .sum::<usize>();
            }
        } else {
            let before = end;
            end += text[end..]
                .graphemes(true)
                .take_while(blank)
                .map(str::len)
                .sum::<usize>();
            if end == before {
                start -= text[..start]
                    .graphemes(true)
                    .rev()
                    .take_while(blank)
                    .map(str::len)
                    .sum::<usize>();
            }
        }
    }
    (start, end)
}

/// End of the word run starting at `cursor` (exclusive), for `cw`.
fn run_end(text: &str, cursor: usize) -> usize {
    let Some(first) = text[cursor..].graphemes(true).next() else {
        return cursor;
    };
    let kind = cluster_kind(first);
    cursor
        + text[cursor..]
            .graphemes(true)
            .take_while(|cluster| cluster_kind(cluster) == kind)
            .map(str::len)
            .sum::<usize>()
}

impl InputEditor {
    fn line_index(&self, pos: usize) -> usize {
        cursor_to_line_col(&self.buffer, pos).0
    }

    fn line_start_of(&self, line: usize) -> usize {
        line_col_to_cursor(&self.buffer, line, 0)
    }

    /// Where `motion` repeated `count` times lands from the cursor; `None`
    /// when it cannot move (for example `f` without a match). With
    /// `operand`, motions do not cross line breaks.
    fn vim_target(&self, motion: Motion, count: usize, operand: bool) -> Option<usize> {
        let buffer = self.buffer.as_str();
        let mut pos = self.cursor;
        match motion {
            Motion::Left => {
                for _ in 0..count {
                    if pos == 0 || (operand && pos == line_start(buffer, pos)) {
                        break;
                    }
                    pos = self.prev_boundary(pos);
                }
            }
            Motion::Right => {
                for _ in 0..count {
                    if pos >= buffer.len() || (operand && buffer.as_bytes()[pos] == b'\n') {
                        break;
                    }
                    pos = self.next_boundary(pos);
                }
            }
            Motion::Up | Motion::Down => {
                let (line, col) = cursor_to_line_col(buffer, pos);
                let last = count_lines(buffer) - 1;
                let line = if motion == Motion::Up {
                    line.saturating_sub(count)
                } else {
                    line.saturating_add(count).min(last)
                };
                pos = line_col_to_cursor(buffer, line, col);
            }
            Motion::WordNext => {
                for _ in 0..count {
                    if pos >= buffer.len() {
                        break;
                    }
                    pos = next_word_start(buffer, pos);
                }
                if operand {
                    pos = pos.min(line_end(buffer, self.cursor));
                }
            }
            Motion::WordEnd => {
                for _ in 0..count {
                    pos = word_end(buffer, pos);
                }
            }
            Motion::WordPrevious => {
                for _ in 0..count {
                    pos = previous_word_start(buffer, pos);
                }
            }
            Motion::LineStart => pos = line_start(buffer, pos),
            Motion::FirstNonBlank => pos = first_non_blank(buffer, pos),
            Motion::LineEnd => {
                let (line, _) = cursor_to_line_col(buffer, pos);
                let last = count_lines(buffer) - 1;
                let target = (line + count - 1).min(last);
                pos = line_end(buffer, line_col_to_cursor(buffer, target, 0));
            }
            Motion::GotoLine(line) => {
                let line = line.min(count_lines(buffer) - 1);
                pos = line_col_to_cursor(buffer, line, 0);
            }
            Motion::Find { ch, forward, till } => {
                pos = find_char(buffer, pos, ch, forward, till, count)?;
            }
            Motion::Line | Motion::InnerWord | Motion::AroundWord => return None,
        }
        Some(pos)
    }

    /// `(start, end, whole lines)` an operator acts on. Whole-line spans run
    /// from the first line's start to the last line's end, newline excluded.
    fn vim_span(
        &self,
        operator: Operator,
        motion: Motion,
        count: usize,
    ) -> Option<(usize, usize, bool)> {
        let buffer = self.buffer.as_str();
        let lines = |a: usize, b: usize| {
            let (first, last) = (a.min(b), a.max(b));
            let start = self.line_start_of(first);
            let end = line_end(buffer, self.line_start_of(last));
            Some((start, end, true))
        };
        let here = self.line_index(self.cursor);
        match motion {
            Motion::Line => lines(here, (here + count - 1).min(count_lines(buffer) - 1)),
            Motion::Up | Motion::Down | Motion::GotoLine(_) => {
                let target = self.vim_target(motion, count, true)?;
                let there = self.line_index(target);
                (there != here || matches!(motion, Motion::GotoLine(_))).then_some(())?;
                lines(here, there)
            }
            Motion::InnerWord | Motion::AroundWord => {
                let (start, end) = word_object(buffer, self.cursor, motion == Motion::AroundWord);
                Some((start, end, false))
            }
            Motion::WordNext
                if operator == Operator::Change
                    && buffer[self.cursor..]
                        .graphemes(true)
                        .next()
                        .is_some_and(|cluster| cluster_kind(cluster) != 0) =>
            {
                // `cw` changes to the end of the word, like `ce`.
                let mut end = run_end(buffer, self.cursor);
                for _ in 1..count {
                    let at = end
                        + buffer[end..]
                            .graphemes(true)
                            .take_while(|cluster| cluster_kind(cluster) == 0)
                            .map(str::len)
                            .sum::<usize>();
                    end = run_end(buffer, at);
                }
                Some((self.cursor, end, false))
            }
            _ => {
                let target = self.vim_target(motion, count, true)?;
                let (mut start, mut end) = (self.cursor.min(target), self.cursor.max(target));
                let inclusive =
                    matches!(motion, Motion::WordEnd | Motion::Find { forward: true, .. });
                if inclusive && end < buffer.len() {
                    end = self.next_boundary(end);
                }
                if start > end {
                    start = end;
                }
                Some((start, end, false))
            }
        }
    }

    pub(super) fn vim_move(&mut self, motion: Motion, count: usize) {
        if let Some(target) = self.vim_target(motion, count, false) {
            self.cursor = target;
        }
    }

    pub(super) fn vim_operate(&mut self, operator: Operator, motion: Motion, count: usize) {
        let Some((start, end, linewise)) = self.vim_span(operator, motion, count) else {
            if operator == Operator::Change {
                self.vim.mode = VimMode::Normal;
            }
            return;
        };
        let text: CompactString = self.buffer[start..end].into();
        if operator == Operator::Yank {
            if !text.is_empty() || linewise {
                self.set_register(text, linewise);
            }
            return;
        }
        if linewise && operator == Operator::Delete {
            // Take one line break with the lines so none is left behind.
            if end < self.buffer.len() {
                self.buffer.replace_range(start..end + 1, "");
                self.cursor = start.min(self.buffer.len());
            } else if start > 0 {
                self.buffer.replace_range(start - 1..end, "");
                self.cursor = line_start(&self.buffer, start - 1);
            } else {
                self.buffer.replace_range(start..end, "");
                self.cursor = 0;
            }
        } else {
            self.buffer.replace_range(start..end, "");
            self.cursor = start;
        }
        if !text.is_empty() || linewise {
            self.set_register(text, linewise);
        }
    }

    fn set_register(&mut self, text: CompactString, linewise: bool) {
        self.vim.register = Some((text.clone(), linewise));
        self.push_kill(text);
    }

    pub(super) fn vim_put(&mut self, after: bool, count: usize) {
        let (text, linewise) = match (&self.vim.register, self.kill_ring.first()) {
            (Some((text, linewise)), Some(top)) if text == top => (text.clone(), *linewise),
            (_, Some(top)) => (top.clone(), false),
            _ => return,
        };
        let count = count.clamp(1, 100);
        if linewise {
            let block = vec![text.as_str(); count].join("\n");
            if after {
                let at = line_end(&self.buffer, self.cursor);
                self.buffer.insert_str(at, &format!("\n{block}"));
                self.cursor = at + 1;
            } else {
                let at = line_start(&self.buffer, self.cursor);
                self.buffer.insert_str(at, &format!("{block}\n"));
                self.cursor = at;
            }
        } else {
            let at = if after && self.cursor < line_end(&self.buffer, self.cursor) {
                self.next_boundary(self.cursor)
            } else {
                self.cursor
            };
            let block = text.repeat(count);
            self.buffer.insert_str(at, &block);
            self.cursor = self.prev_boundary(at + block.len());
        }
    }

    pub(super) fn vim_open(&mut self, above: bool) {
        if above {
            let at = line_start(&self.buffer, self.cursor);
            self.buffer.insert(at, '\n');
            self.cursor = at;
        } else {
            let at = line_end(&self.buffer, self.cursor);
            self.buffer.insert(at, '\n');
            self.cursor = at + 1;
        }
    }

    pub(super) fn vim_replace(&mut self, ch: char, count: usize) {
        let end = line_end(&self.buffer, self.cursor);
        let mut at = self.cursor;
        for _ in 0..count {
            if at >= end {
                return;
            }
            at = self.next_boundary(at);
        }
        if at > end {
            return;
        }
        let replacement: String = std::iter::repeat_n(ch, count).collect();
        let first = self.cursor;
        self.buffer.replace_range(first..at, &replacement);
        self.cursor = first + replacement.len() - ch.len_utf8();
    }

    pub(super) fn vim_toggle_case(&mut self, count: usize) {
        let end = line_end(&self.buffer, self.cursor);
        let mut toggled = String::new();
        let mut consumed = 0;
        for cluster in self.buffer[self.cursor..end].graphemes(true).take(count) {
            for c in cluster.chars() {
                if c.is_lowercase() {
                    toggled.extend(c.to_uppercase());
                } else if c.is_uppercase() {
                    toggled.extend(c.to_lowercase());
                } else {
                    toggled.push(c);
                }
            }
            consumed += cluster.len();
        }
        self.buffer
            .replace_range(self.cursor..self.cursor + consumed, &toggled);
        self.cursor += toggled.len();
    }

    /// Replay the last change (`.`). Submitting keys are skipped so a
    /// replayed insert can never send the draft.
    pub(super) fn vim_repeat(&mut self) {
        let keys = self.vim.last_change.clone();
        self.vim.replaying = true;
        for key in keys {
            self.clamp_cursor();
            let action = self.vim.action(key);
            if action == VimAction::Pass {
                let submits = key.code == KeyCode::Enter
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT);
                if !submits && let Some(event) = self.keybindings.effective_editor_event(key) {
                    let _ = self.handle_editor_key(event);
                }
            } else {
                self.apply_vim_action(action);
            }
        }
        self.vim.replaying = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    #[test]
    fn keys73_vim_modes_require_escape_and_complete_delete_operator() {
        let mut state = VimState::default();
        state.set_enabled(true);
        assert_eq!(state.action(key('h')), VimAction::Pass);
        assert_eq!(
            state.action(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            VimAction::Consume
        );
        assert_eq!(state.label(), "vim:NORMAL");
        assert_eq!(
            state.action(key('h')),
            VimAction::Move {
                motion: Motion::Left,
                count: 1
            }
        );
        assert_eq!(state.action(key('d')), VimAction::Consume);
        assert_eq!(
            state.action(key('h')),
            VimAction::Operate {
                operator: Operator::Delete,
                motion: Motion::Left,
                count: 1,
            }
        );
        assert_eq!(state.action(key('d')), VimAction::Consume);
        assert_eq!(
            state.action(key('d')),
            VimAction::Operate {
                operator: Operator::Delete,
                motion: Motion::Line,
                count: 1,
            }
        );
        assert_eq!(state.action(key('i')), VimAction::Consume);
        assert_eq!(state.label(), "vim:INSERT");
    }

    #[test]
    fn keys73_vim_unicode_words_and_literal_search_keep_byte_boundaries() {
        let text = "雪猫 foo.bar 雪猫";
        let word = next_word_start(text, 0);
        assert_eq!(&text[word..], "foo.bar 雪猫");
        let punct = next_word_start(text, word);
        assert_eq!(&text[punct..], ".bar 雪猫");
        assert_eq!(previous_word_start(text, word), 0);
        assert_eq!(
            find_literal(text, 0, "雪猫"),
            Some(text.rfind("雪猫").unwrap())
        );
        assert_eq!(
            find_literal(text, text.rfind("雪猫").unwrap(), "雪猫"),
            Some(0)
        );
        assert_eq!(find_literal(text, 0, "missing"), None);
        // Wrapping also finds a match spanning the current caret.
        assert_eq!(find_literal("abc", 1, "abc"), Some(0));
        for cursor in [0, word, punct, text.len()] {
            assert!(text.is_char_boundary(next_word_start(text, cursor)));
        }
    }

    #[test]
    fn literal_search_resolves_adjacent_and_interior_matches_after_a_long_prefix() {
        let prefix = "a".repeat(64 * 1024);
        let text = format!("{prefix}xy\u{301}👨‍👩‍👧");
        assert_eq!(
            find_literal(&text, prefix.len(), "y"),
            Some(prefix.len() + 1)
        );
        assert_eq!(
            find_literal(&text, prefix.len(), "\u{301}"),
            Some(prefix.len() + 1)
        );
        assert_eq!(find_literal(&text, prefix.len(), "👧"), text.find('👨'));
    }

    #[test]
    fn vim_vertical_movement_keeps_grapheme_columns() {
        let family = "👨‍👩‍👧";
        let mut editor = InputEditor::new();
        editor.load_text(&format!("ab\n{family}z"));
        editor.set_vim_enabled(true);
        let _ = editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        editor.cursor = 1;

        let _ = editor.handle_key(key('j'));
        assert_eq!(editor.cursor, "ab\n".len() + family.len());
        let _ = editor.handle_key(key('k'));
        assert_eq!(editor.cursor, 1);
    }

    #[test]
    fn logical_vertical_movement_preserves_end_of_line_after_a_grapheme() {
        let mut editor = InputEditor::new();
        let accented = "e\u{301}";
        editor.load_text(&format!("{accented}\nlonger"));
        editor.cursor = accented.len();
        let _ = editor.cursor_down();
        assert_eq!(editor.cursor, editor.buffer.len());
        let _ = editor.cursor_up();
        assert_eq!(editor.cursor, accented.len());
    }

    #[test]
    fn vim_word_motions_and_objects_keep_composed_letters_intact() {
        let accented = "e\u{301}";
        let text = format!("{accented} tail");
        let mut editor = InputEditor::new();
        editor.load_text(&text);
        editor.set_vim_enabled(true);
        let _ = editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        editor.cursor = 0;

        let _ = editor.handle_key(key('w'));
        assert_eq!(editor.cursor, accented.len() + 1);
        let _ = editor.handle_key(key('b'));
        assert_eq!(editor.cursor, 0);
        for c in ['d', 'i', 'w'] {
            let _ = editor.handle_key(key(c));
        }
        assert_eq!(editor.buffer.as_str(), " tail");
    }

    #[test]
    fn vim_word_object_keeps_a_long_run_of_regional_indicators_intact() {
        let flags = "🇨🇭".repeat(1024);
        let text = format!("x {flags} y");
        let start = "x ".len();
        let cursor = start + "🇨🇭".len() * 900;
        assert_eq!(
            word_object(&text, cursor, false),
            (start, start + flags.len())
        );
        assert_eq!(
            word_object(&text, cursor, true),
            (start, start + flags.len() + 1)
        );
    }

    #[test]
    fn ordinary_word_gestures_do_not_split_whitespace_graphemes() {
        let prefix = "a \u{301}";
        let mut editor = InputEditor::new();
        editor.load_text(&format!("{prefix}b"));
        let _ = editor.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(editor.cursor, prefix.len());
        let _ = editor.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(editor.buffer.as_str(), "b");
        assert_eq!(editor.cursor, 0);
    }

    #[test]
    fn vim_find_and_till_choose_whole_graphemes() {
        let accent = '\u{301}';
        let text = "xe\u{301}z";
        let after_accent = "xe\u{301}".len();
        let query = accent.to_string();
        assert_eq!(find_literal(text, 0, &query), Some(1));
        assert_eq!(find_char(text, 0, accent, true, false, 1), Some(1));
        assert_eq!(find_char(text, 0, accent, true, true, 1), Some(0));
        assert_eq!(find_char(text, 0, 'z', true, true, 1), Some(1));
        assert_eq!(
            find_char(text, after_accent, 'e', false, true, 1),
            Some(after_accent)
        );
    }

    #[test]
    fn vim_toggle_case_counts_graphemes_and_stays_on_the_line() {
        let mut editor = InputEditor::new();
        editor.load_text("e\u{301}ß\nx");
        editor.cursor = 0;
        editor.vim_toggle_case(1);
        assert_eq!(editor.buffer.as_str(), "E\u{301}ß\nx");
        assert_eq!(editor.cursor, "E\u{301}".len());
        editor.vim_toggle_case(2);
        assert_eq!(editor.buffer.as_str(), "E\u{301}SS\nx");
        assert_eq!(editor.cursor, "E\u{301}SS".len());

        editor.load_text("K\nx");
        editor.cursor = 0;
        editor.vim_toggle_case(3);
        assert_eq!(editor.buffer.as_str(), "k\nx");
        assert_eq!(editor.cursor, 1);
    }

    #[test]
    fn keys73_vim_search_is_bounded_and_escape_cancels() {
        let mut state = VimState::default();
        state.set_enabled(true);
        state.mode = VimMode::Normal;
        assert_eq!(state.action(key('/')), VimAction::BeginSearch);
        for _ in 0..200 {
            state.action(key('雪'));
        }
        assert!(state.search.len() <= 256);
        assert_eq!(
            state.action(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            VimAction::CancelSearch
        );
        assert_eq!(state.last_search, None);
        state.set_enabled(false);
        assert_eq!(state.label(), "");
        assert_eq!(state.action(key('d')), VimAction::Pass);
    }
}
