use unicode_segmentation::UnicodeSegmentation;

/// Largest char boundary at or below `idx` (clamped to the string length).
pub fn floor_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Start of the Unicode scalar before `idx`. Picker queries are edited one
/// char at a time, so they pair this with `String::remove`.
pub fn prev_scalar_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.saturating_sub(1);
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// End of the Unicode scalar at `idx`.
pub fn next_scalar_boundary(s: &str, idx: usize) -> usize {
    let len = s.len();
    let mut i = (idx + 1).min(len);
    while i < len && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Start of the extended grapheme cluster that ends at or before `idx`.
/// ZWJ emoji sequences, flags, skin-tone modifiers and base letters with
/// combining marks are one unit, so the cursor never stops inside one.
pub fn prev_char_boundary(s: &str, idx: usize) -> usize {
    if idx > s.len() {
        // A stale offset past the end lands on the end, as one char step back
        // from it always did.
        return s.len();
    }
    let idx = floor_char_boundary(s, idx);
    match s[..idx].graphemes(true).next_back() {
        Some(cluster) => idx - cluster.len(),
        None => 0,
    }
}

/// End of the extended grapheme cluster that starts at or after `idx`.
pub fn next_char_boundary(s: &str, idx: usize) -> usize {
    let idx = floor_char_boundary(s, idx);
    match s[idx..].graphemes(true).next() {
        Some(cluster) => idx + cluster.len(),
        None => s.len(),
    }
}

pub fn cursor_to_line_col(buffer: &str, cursor: usize) -> (usize, usize) {
    let prefix = &buffer[..floor_char_boundary(buffer, cursor)];
    let start = line_start(prefix, prefix.len());
    let line = count_lines(&prefix[..start]) - 1;
    let col = prefix[start..].graphemes(true).count();
    (line, col)
}

pub fn line_col_to_cursor(buffer: &str, target_line: usize, target_col: usize) -> usize {
    let mut start = 0;
    for (index, line) in buffer.split('\n').enumerate() {
        if index == target_line {
            return start
                + line
                    .grapheme_indices(true)
                    .nth(target_col)
                    .map_or(line.len(), |(offset, _)| offset);
        }
        start += line.len() + 1;
    }
    buffer.len()
}

pub fn count_lines(buffer: &str) -> usize {
    buffer.chars().filter(|&c| c == '\n').count() + 1
}

pub fn line_start(buffer: &str, cursor: usize) -> usize {
    buffer[..floor_char_boundary(buffer, cursor)]
        .rfind('\n')
        .map_or(0, |index| index + 1)
}

pub fn line_end(buffer: &str, cursor: usize) -> usize {
    let start = line_start(buffer, cursor);
    buffer[start..]
        .find('\n')
        .map(|pos| start + pos)
        .unwrap_or(buffer.len())
}
