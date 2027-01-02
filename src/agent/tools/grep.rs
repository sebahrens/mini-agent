use std::collections::BTreeMap;
use std::io::{BufRead, Read};
use std::ops::{ControlFlow, Range};
use std::path::Path;

use regex::{Regex, RegexBuilder};
use rig::tool::Tool;

use super::find_files::{BoundDirectory, BoundFile};
use crate::agent::tools::{
    AskSender, GrepArgs, PermCheck, ToolError, check_perm, check_perm_bound_path, check_perm_path,
    combine_coaching,
};
const MAX_OUTPUT_LINE_CHARS: usize = 500;
const MAX_SEARCH_FILE_BYTES: u64 = 10 * 1024 * 1024;
const BINARY_SNIFF_BYTES: u64 = 8 * 1024;
const MAX_MULTILINE_MATCHES: usize = 100_000;
/// Longest line a streamed search holds in memory for regex evaluation.
pub(crate) const STREAM_MAX_LINE_BYTES: usize = 1024 * 1024;

struct GrepSearchResult {
    file_count: usize,
    skipped: SkippedFiles,
    skipped_directories: String,
    /// First path a work limit left unsearched.
    stop_path: Option<std::path::PathBuf>,
    files_with_matches: usize,
    results: Vec<String>,
    emitted_results: usize,
    /// Result lines (or files) produced before `offset` skipping.
    seen_results: usize,
    limit_hit: bool,
    work_limit_hit: bool,
    skipped_long_lines: usize,
}

/// Files a search could not inspect. They are reported instead of being
/// silently treated as match-free.
#[derive(Clone, Copy, Default)]
struct SkippedFiles {
    /// Larger than the per-file search limit (including files that grew).
    large: usize,
    /// A NUL byte in the first 8 KiB.
    binary: usize,
    /// The read failed.
    unreadable: usize,
}

impl SkippedFiles {
    fn total(self) -> usize {
        self.large + self.binary + self.unreadable
    }

    /// One-line footer for a directory search; empty when nothing was skipped.
    fn notice(self) -> String {
        if self.total() == 0 {
            return String::new();
        }
        let mut parts = Vec::new();
        if self.large > 0 {
            parts.push(format!(
                "{} larger than the {} MiB per-file search limit (only multiline and UTF-16 searches need the whole file in memory)",
                self.large,
                MAX_SEARCH_FILE_BYTES / (1024 * 1024)
            ));
        }
        if self.binary > 0 {
            parts.push(format!(
                "{} binary (NUL byte in the first 8 KiB, not BOM-marked UTF-16)",
                self.binary
            ));
        }
        if self.unreadable > 0 {
            parts.push(format!("{} unreadable", self.unreadable));
        }
        format!(
            "\n[skipped {} files not searched: {}; absence of a match does not cover them — inspect them with read offset/limit or a binary-aware shell command]",
            self.total(),
            parts.join(", ")
        )
    }

    /// Error for an explicitly named file the search could not inspect.
    fn explicit_file_error(self, path: &Path, len: u64, multiline: bool) -> Option<ToolError> {
        let path = path.display();
        if self.large > 0 {
            let limit = MAX_SEARCH_FILE_BYTES / (1024 * 1024);
            if multiline {
                return Some(ToolError::Msg(format!(
                    "grep did not search '{path}': it is {len} bytes, larger than the {limit} MiB per-file limit, and multiline needs the whole file in memory; retry without multiline (large text files are searched line by line)."
                )));
            }
            return Some(ToolError::Msg(format!(
                "grep did not search '{path}': it is {len} bytes, larger than the {limit} MiB per-file limit, and UTF-16 files need the whole file in memory. Use read with offset/limit, or a shell command such as `iconv` and `grep -n`."
            )));
        }
        if self.binary > 0 {
            return Some(ToolError::Msg(format!(
                "grep did not search '{path}': it looks binary (NUL byte in the first 8 KiB and not valid UTF-16 with a byte-order mark). Use a binary-aware shell command such as `strings` or `iconv` before searching."
            )));
        }
        if self.unreadable > 0 {
            return Some(ToolError::Msg(format!(
                "grep did not search '{path}': the file could not be read."
            )));
        }
        None
    }
}

#[derive(Clone, Copy)]
struct GrepSearchOptions {
    max_results: usize,
    /// Result lines (or matching files in files_only/count mode) to skip.
    offset: usize,
    context: usize,
    files_only: bool,
    count: bool,
    multiline: bool,
}

pub(crate) fn truncate_output_line(line: &str, match_range: Option<Range<usize>>) -> String {
    let total_chars = line.chars().count();
    if total_chars <= MAX_OUTPUT_LINE_CHARS {
        return line.to_string();
    }

    let (mut start_char, mut end_char) = if let Some(range) = match_range {
        let match_start = line[..range.start].chars().count();
        let match_end = match_start + line[range].chars().count();
        let match_chars = match_end.saturating_sub(match_start);

        if match_chars >= MAX_OUTPUT_LINE_CHARS {
            (match_start, match_start + MAX_OUTPUT_LINE_CHARS)
        } else {
            let surrounding = MAX_OUTPUT_LINE_CHARS - match_chars;
            let start = match_start.saturating_sub(surrounding / 2);
            let end =
                (match_end + surrounding.saturating_sub(match_start - start)).min(total_chars);
            (start, end)
        }
    } else {
        (0, MAX_OUTPUT_LINE_CHARS)
    };

    if end_char - start_char < MAX_OUTPUT_LINE_CHARS {
        start_char = start_char.saturating_sub(MAX_OUTPUT_LINE_CHARS - (end_char - start_char));
    }
    end_char = (start_char + MAX_OUTPUT_LINE_CHARS).min(total_chars);

    let start_byte = line
        .char_indices()
        .nth(start_char)
        .map_or(line.len(), |(index, _)| index);
    let end_byte = line
        .char_indices()
        .nth(end_char)
        .map_or(line.len(), |(index, _)| index);
    let mut output = String::with_capacity(end_byte - start_byte + 6);
    if start_char > 0 {
        output.push('…');
    }
    output.push_str(&line[start_byte..end_byte]);
    if end_char < total_chars {
        output.push('…');
    }
    output
}

pub struct GrepTool {
    pub permission: Option<PermCheck>,
    pub ask_tx: Option<AskSender>,
    pub max_results: u64,
    workspace: Option<std::sync::Arc<crate::paths::WorkspaceBinding>>,
    /// Append the "use `task`" hint to broad results; set only when the
    /// owning agent registers a `task` tool.
    task_hint: bool,
}

impl GrepTool {
    pub fn new(permission: Option<PermCheck>, ask_tx: Option<AskSender>, max_results: u64) -> Self {
        GrepTool {
            permission,
            ask_tx,
            // A zero cap would report "No matches found." for a matching tree.
            max_results: max_results.max(1),
            workspace: None,
            task_hint: false,
        }
    }

    pub(crate) fn with_task_hint(mut self, enabled: bool) -> Self {
        self.task_hint = enabled;
        self
    }

    pub(crate) fn with_workspace_binding(
        mut self,
        workspace: std::sync::Arc<crate::paths::WorkspaceBinding>,
    ) -> Self {
        self.workspace = Some(workspace);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_workspace(self, root: impl Into<std::path::PathBuf>) -> Self {
        self.with_workspace_binding(crate::agent::tools::capture_workspace_binding(root.into()))
    }

    pub(crate) fn glob_to_regex(glob: &str) -> String {
        let mut re = String::with_capacity(glob.len() * 2);
        let chars: Vec<char> = glob.chars().collect();
        let mut index = 0;
        let mut brace_depth = 0_usize;
        while index < chars.len() {
            let c = chars[index];
            match c {
                '.' => re.push_str("\\."),
                '*' if chars.get(index + 1) == Some(&'*') => {
                    if chars.get(index + 2) == Some(&'/') {
                        re.push_str("(?:.*/)?");
                        index += 2;
                    } else {
                        re.push_str(".*");
                        index += 1;
                    }
                }
                '*' => re.push_str("[^/]*"),
                '?' => re.push_str("[^/]"),
                '{' => {
                    brace_depth += 1;
                    re.push_str("(?:");
                }
                '}' => {
                    brace_depth = brace_depth.saturating_sub(1);
                    re.push(')');
                }
                ',' if brace_depth > 0 => re.push('|'),
                '(' | ')' | '[' | ']' | '+' | '^' | '$' | '|' | '\\' => {
                    re.push('\\');
                    re.push(c);
                }
                _ => re.push(c),
            }
            index += 1;
        }
        re
    }

    pub(crate) fn compile_include_glob(glob: &str) -> Result<(Regex, bool), ToolError> {
        let mut depth = 0_usize;
        for character in glob.chars() {
            match character {
                '{' => depth += 1,
                '}' if depth == 0 => {
                    return Err(ToolError::Msg(format!(
                        "Invalid include glob '{glob}': unmatched closing brace"
                    )));
                }
                '}' => depth -= 1,
                _ => {}
            }
        }
        if depth != 0 {
            return Err(ToolError::Msg(format!(
                "Invalid include glob '{glob}': unclosed brace"
            )));
        }
        let pattern = format!("^(?:{})$", Self::glob_to_regex(glob));
        let regex = Regex::new(&pattern)
            .map_err(|error| ToolError::Msg(format!("Invalid include glob '{glob}': {error}")))?;
        Ok((regex, glob.contains('/')))
    }

    pub(crate) fn is_binary(data: &[u8]) -> bool {
        data.iter().take(8192).any(|&b| b == 0)
    }

    /// Reads a text file into the caller-owned `buf` (cleared first), reusing its
    /// allocation across files. Returns `false` for binary or oversized input,
    /// in which case `buf` holds no usable content.
    pub(crate) fn read_non_binary<R: Read>(
        reader: &mut R,
        buf: &mut Vec<u8>,
        capacity: usize,
    ) -> std::io::Result<bool> {
        buf.clear();
        buf.reserve(capacity.min(MAX_SEARCH_FILE_BYTES as usize));
        reader.by_ref().take(BINARY_SNIFF_BYTES).read_to_end(buf)?;
        // A UTF-16 BOM is checked before the NUL sniff: such files are full of
        // NUL bytes but are text that read and edit already support.
        let utf16_bom = matches!(buf.as_slice(), [0xFF, 0xFE, ..] | [0xFE, 0xFF, ..]);
        if !utf16_bom && Self::is_binary(buf) {
            return Ok(false);
        }
        reader
            .take(MAX_SEARCH_FILE_BYTES + 1 - buf.len() as u64)
            .read_to_end(buf)?;
        if buf.len() as u64 > MAX_SEARCH_FILE_BYTES {
            return Ok(false);
        }
        if utf16_bom {
            match super::text_encoding::decode_utf16_bom(buf) {
                Some(Ok((text, _))) => {
                    *buf = text.into_bytes();
                }
                // Invalid UTF-16 (odd length, unpaired surrogate) is not text:
                // with NUL bytes it counts as binary, as before.
                _ if Self::is_binary(buf) => return Ok(false),
                _ => {}
            }
        } else if buf.starts_with(&super::text_encoding::UTF8_BOM) {
            buf.drain(..super::text_encoding::UTF8_BOM.len());
        }
        Ok(true)
    }
}

/// True when a per-line match implies a whole-buffer match, so a failed
/// `is_match` on the buffer may skip the file. Conservative: any anchor
/// character or escape disables the prefilter.
fn prefilter_is_line_safe(pattern: &str) -> bool {
    !(pattern.contains(['^', '$']) || ["\\A", "\\z", "\\Z"].iter().any(|a| pattern.contains(a)))
}

struct MatchedLines {
    lines: Vec<usize>,
    ranges: BTreeMap<usize, Range<usize>>,
    count: usize,
    limit_hit: bool,
}

fn matched_source_lines(
    content: &str,
    lines: &[&str],
    re: &Regex,
    multiline: bool,
) -> MatchedLines {
    if !multiline {
        let mut matches = Vec::new();
        let mut ranges = BTreeMap::new();
        for (index, line) in lines.iter().enumerate() {
            if let Some(found) = re.find(line) {
                matches.push(index);
                ranges.insert(index, found.range());
            }
        }
        return MatchedLines {
            count: matches.len(),
            lines: matches,
            ranges,
            limit_hit: false,
        };
    }
    let mut ranges = BTreeMap::new();
    let mut starts = vec![0];
    starts.extend(content.match_indices('\n').map(|(offset, _)| offset + 1));
    starts.truncate(lines.len());
    let mut count = 0;
    let mut budget_hit = false;
    'matches: for found in re.find_iter(content) {
        if count == MAX_MULTILINE_MATCHES {
            budget_hit = true;
            break;
        }
        count += 1;
        if starts.is_empty() {
            continue;
        }
        let first = starts
            .partition_point(|&start| start <= found.start())
            .saturating_sub(1);
        let last_byte = if found.is_empty() {
            found.start()
        } else {
            found.end() - 1
        };
        let last = starts
            .partition_point(|&start| start <= last_byte)
            .saturating_sub(1);
        for index in first..=last {
            if ranges.len() == MAX_MULTILINE_MATCHES && !ranges.contains_key(&index) {
                budget_hit = true;
                break 'matches;
            }
            let start = found
                .start()
                .saturating_sub(starts[index])
                .min(lines[index].len());
            let end = found
                .end()
                .saturating_sub(starts[index])
                .min(lines[index].len());
            ranges.entry(index).or_insert(start..end);
        }
    }
    MatchedLines {
        lines: ranges.keys().copied().collect(),
        ranges,
        count,
        limit_hit: budget_hit,
    }
}

pub(crate) enum LineRead {
    Eof,
    /// A complete line (with its newline when present) is in the buffer.
    Line,
    /// The byte budget ended before the line did.
    Partial,
}

/// Read one line into `line`, keeping at most `cap` bytes of it (the rest is consumed and
/// dropped) and charging every consumed byte to `budget`.
pub(crate) fn read_capped_line<R: BufRead>(
    reader: &mut R,
    line: &mut Vec<u8>,
    cap: usize,
    budget: &mut u64,
) -> std::io::Result<LineRead> {
    line.clear();
    let mut consumed_any = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(if consumed_any {
                LineRead::Line
            } else {
                LineRead::Eof
            });
        }
        let allowed = (*budget).min(available.len() as u64) as usize;
        if allowed == 0 {
            return Ok(LineRead::Partial);
        }
        let chunk = &available[..allowed];
        let newline = chunk.iter().position(|&byte| byte == b'\n');
        let take = newline.map_or(chunk.len(), |index| index + 1);
        let room = cap.saturating_sub(line.len());
        line.extend_from_slice(&chunk[..take.min(room)]);
        if take > room && newline.is_some() {
            // Keep the newline so the line still ends where the file's line ends.
            line.push(b'\n');
        }
        reader.consume(take);
        *budget -= take as u64;
        consumed_any = true;
        if newline.is_some() {
            return Ok(LineRead::Line);
        }
    }
}

/// What a grep call searches: a pinned directory tree, or one pinned regular
/// file named explicitly as `path`.
enum SearchTarget {
    Directory(BoundDirectory),
    File(BoundFile),
}

struct GrepSearch {
    re: Regex,
    include_re: Option<(Regex, bool)>,
    options: GrepSearchOptions,
    file_count: usize,
    skipped: SkippedFiles,
    files_with_matches: usize,
    results: Vec<String>,
    emitted_results: usize,
    seen_results: usize,
    limit_hit: bool,
    work_limit_hit: bool,
    skipped_long_lines: usize,
    remaining_bytes: u64,
    stop_path: Option<std::path::PathBuf>,
    /// Reused across files so each read reuses one allocation.
    read_buffer: Vec<u8>,
}

impl GrepSearch {
    fn new(re: Regex, include_re: Option<(Regex, bool)>, options: GrepSearchOptions) -> Self {
        Self {
            re,
            include_re,
            options,
            file_count: 0,
            skipped: SkippedFiles::default(),
            files_with_matches: 0,
            results: Vec::with_capacity(options.max_results.min(64)),
            emitted_results: 0,
            seen_results: 0,
            limit_hit: false,
            work_limit_hit: false,
            skipped_long_lines: 0,
            remaining_bytes: super::limits::current().search_max_bytes,
            stop_path: None,
            read_buffer: Vec::with_capacity(64 * 1024),
        }
    }

    /// Count one produced result; `true` while it falls before `offset` and
    /// must be skipped rather than emitted.
    fn skip_result(seen_results: &mut usize, offset: usize) -> bool {
        *seen_results += 1;
        *seen_results <= offset
    }

    /// Search one file. `include_root` anchors path-aware include globs.
    /// Returns `Break` once the result or work limit stops the search.
    fn visit(&mut self, entry: BoundFile, include_root: &Path) -> ControlFlow<()> {
        let options = self.options;
        // At the result cap, later files are still searched: only a file that
        // really yields a result proves the output is truncated.
        let at_limit = self.emitted_results >= options.max_results;

        // The walker already applies the include glob for a directory walk
        // (see `search_target`), before a matching file is even opened; this
        // check additionally covers an explicitly named single-file target,
        // which bypasses the walker entirely.
        if let Some((re_include, path_aware)) = &self.include_re {
            let candidate = if *path_aware {
                entry
                    .path
                    .strip_prefix(include_root)
                    .unwrap_or(&entry.path)
                    .to_string_lossy()
                    .replace('\\', "/")
            } else {
                entry.file_name.to_string_lossy().into_owned()
            };
            if !re_include.is_match(&candidate) {
                return ControlFlow::Continue(());
            }
        }

        if entry.metadata.len() > MAX_SEARCH_FILE_BYTES {
            if options.multiline {
                self.skipped.large += 1;
                return ControlFlow::Continue(());
            }
            return self.visit_streaming(entry, at_limit);
        }

        let capacity = entry.metadata.len() as usize;
        let initial_budget = self.remaining_bytes;
        // Bind the read itself, not only the earlier metadata length: the file
        // may grow while its descriptor remains open.
        let mut bounded = (&entry.file).take(initial_budget);
        let read = GrepTool::read_non_binary(&mut bounded, &mut self.read_buffer, capacity);
        self.remaining_bytes = bounded.limit();
        if self.remaining_bytes == 0
            && !entry
                .file
                .metadata()
                .is_ok_and(|metadata| metadata.len() == initial_budget)
        {
            self.work_limit_hit = true;
            // The final file may be only a prefix; never search that prefix.
            self.stop_path.get_or_insert_with(|| entry.path.clone());
            return ControlFlow::Break(());
        }
        match read {
            Ok(true) => {}
            Ok(false) if GrepTool::is_binary(&self.read_buffer) => {
                self.skipped.binary += 1;
                return ControlFlow::Continue(());
            }
            Ok(false) => {
                self.skipped.large += 1;
                return ControlFlow::Continue(());
            }
            Err(_) => {
                self.skipped.unreadable += 1;
                return ControlFlow::Continue(());
            }
        }
        self.file_count += 1;
        let re = &self.re;
        let content = String::from_utf8_lossy(&self.read_buffer);
        // Whole-buffer rejection of files with no match, without splitting
        // lines. Per-line search is only a subset of whole-buffer matches when
        // the pattern has no anchors (line-relative `^`/`$` differ from
        // buffer-relative ones, and `\r` is stripped by `lines()`).
        if (options.multiline || prefilter_is_line_safe(re.as_str())) && !re.is_match(&content) {
            return ControlFlow::Continue(());
        }
        let lines: Vec<&str> = content.lines().collect();
        let total = lines.len();

        let MatchedLines {
            lines: match_lines,
            ranges: match_ranges,
            count: match_count,
            limit_hit: match_budget_hit,
        } = matched_source_lines(&content, &lines, re, options.multiline);
        self.work_limit_hit |= match_budget_hit;

        if match_lines.is_empty() {
            return ControlFlow::Continue(());
        }
        if at_limit {
            self.limit_hit = true;
            return ControlFlow::Break(());
        }
        self.files_with_matches += 1;
        let path_str = entry.path.to_string_lossy().to_string();

        if options.files_only {
            if Self::skip_result(&mut self.seen_results, options.offset) {
                return ControlFlow::Continue(());
            }
            self.results.push(path_str);
            self.emitted_results += 1;
            return ControlFlow::Continue(());
        }
        if options.count {
            if Self::skip_result(&mut self.seen_results, options.offset) {
                return ControlFlow::Continue(());
            }
            self.results.push(format!("{}:{}", path_str, match_count));
            self.emitted_results += 1;
            return ControlFlow::Continue(());
        }

        if options.context == 0 {
            for (match_index, &matched_line) in match_lines.iter().enumerate() {
                if Self::skip_result(&mut self.seen_results, options.offset) {
                    continue;
                }
                let matched = match_ranges.get(&matched_line).cloned();
                let displayed = truncate_output_line(lines[matched_line], matched);
                self.results
                    .push(format!("{}:{}:{}", path_str, matched_line + 1, displayed));
                self.emitted_results += 1;
                if self.emitted_results >= options.max_results {
                    self.limit_hit = match_index + 1 < match_lines.len();
                    break;
                }
            }
        } else {
            let mut shown = vec![false; total];
            let mut filled_until = 0;
            for &matched_line in &match_lines {
                let start = matched_line
                    .saturating_sub(options.context)
                    .max(filled_until);
                let end = matched_line
                    .saturating_add(1)
                    .saturating_add(options.context)
                    .min(total);
                for shown_line in &mut shown[start..end] {
                    *shown_line = true;
                }
                filled_until = end;
            }

            let mut index = 0;
            while index < total && self.emitted_results < options.max_results {
                if !shown[index] {
                    index += 1;
                    continue;
                }

                let mut separator_pending = !self.results.is_empty();
                while index < total && shown[index] && self.emitted_results < options.max_results {
                    if Self::skip_result(&mut self.seen_results, options.offset) {
                        index += 1;
                        continue;
                    }
                    if separator_pending {
                        self.results.push("--".to_string());
                        separator_pending = false;
                    }
                    let is_match = match_lines.binary_search(&index).is_ok();
                    let separator = if is_match { ':' } else { '-' };
                    let matched = match_ranges.get(&index).cloned();
                    let displayed = truncate_output_line(lines[index], matched);
                    self.results.push(format!(
                        "{}:{}{}{}",
                        path_str,
                        index + 1,
                        separator,
                        displayed
                    ));
                    self.emitted_results += 1;
                    index += 1;
                }
            }

            if self.emitted_results >= options.max_results
                && index < total
                && shown[index..].iter().any(|&is_shown| is_shown)
            {
                self.limit_hit = true;
            }
        }

        if self.limit_hit {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }

    /// Search a text file above the in-memory cap line by line. Memory stays bounded by one line
    /// (clipped at `STREAM_MAX_LINE_BYTES`) plus `context` preceding lines. Bytes read count
    /// against the call's byte budget; when it runs out the matches found so far are kept and the
    /// search is flagged as partial.
    fn visit_streaming(&mut self, entry: BoundFile, at_limit: bool) -> ControlFlow<()> {
        let options = self.options;
        let initial_budget = self.remaining_bytes;
        let mut line_budget = initial_budget;
        let mut bounded = (&entry.file).take(initial_budget);
        // Take cannot distinguish its limit from EOF. Check the same open
        // descriptor at the boundary without reading another byte.
        let mut exact_eof = None;
        let mut at_exact_eof = || {
            *exact_eof.get_or_insert_with(|| {
                entry
                    .file
                    .metadata()
                    .is_ok_and(|metadata| metadata.len() == initial_budget)
            })
        };
        let mut sniff = Vec::with_capacity(BINARY_SNIFF_BYTES as usize);
        let sniffed = (&mut bounded)
            .take(BINARY_SNIFF_BYTES)
            .read_to_end(&mut sniff);
        self.remaining_bytes = bounded.limit();
        match sniffed {
            Ok(_) => {}
            Err(_) => {
                self.skipped.unreadable += 1;
                return ControlFlow::Continue(());
            }
        }
        if matches!(sniff.as_slice(), [0xFF, 0xFE, ..] | [0xFE, 0xFF, ..]) {
            // Decoding UTF-16 needs the whole file.
            self.skipped.large += 1;
            return ControlFlow::Continue(());
        }
        if GrepTool::is_binary(&sniff) {
            self.skipped.binary += 1;
            return ControlFlow::Continue(());
        }
        self.file_count += 1;
        let path_str = entry.path.to_string_lossy().to_string();
        let mut reader = std::io::BufReader::with_capacity(
            64 * 1024,
            std::io::Cursor::new(sniff).chain(&mut bounded),
        );

        let context = options.context;
        let mut ring: std::collections::VecDeque<(usize, String)> =
            std::collections::VecDeque::with_capacity(context.min(64));
        let mut trailing = 0_usize;
        let mut last_shown: Option<usize> = None;
        let mut match_count = 0_usize;
        let mut line = Vec::new();
        let mut line_number = 0_usize;
        let mut file_flow = ControlFlow::Continue(());

        loop {
            if line_budget == 0 {
                if at_exact_eof() {
                    break;
                }
                self.work_limit_hit = true;
                self.stop_path.get_or_insert_with(|| entry.path.clone());
                file_flow = ControlFlow::Break(());
                break;
            }
            let before_line = line_budget;
            let read = read_capped_line(
                &mut reader,
                &mut line,
                STREAM_MAX_LINE_BYTES,
                &mut line_budget,
            );
            // A capped reader can look like EOF halfway through a line.
            let read = match read {
                Ok(LineRead::Line)
                    if line_budget == 0 && !line.ends_with(b"\n") && !at_exact_eof() =>
                {
                    Ok(LineRead::Partial)
                }
                read => read,
            };
            match read {
                Ok(LineRead::Eof) => break,
                Ok(LineRead::Partial) => {
                    // The budget ended inside this line: it is not searched.
                    self.work_limit_hit = true;
                    self.stop_path.get_or_insert_with(|| entry.path.clone());
                    file_flow = ControlFlow::Break(());
                    break;
                }
                Ok(LineRead::Line) => {}
                Err(_) => {
                    self.skipped.unreadable += 1;
                    break;
                }
            }
            line_number += 1;
            let bytes = line
                .strip_suffix(b"\r\n")
                .or_else(|| line.strip_suffix(b"\n"))
                .unwrap_or(&line);
            let bytes = if line_number == 1 {
                super::text_encoding::strip_utf8_bom(bytes).0
            } else {
                bytes
            };
            let text = String::from_utf8_lossy(bytes);
            let found = if before_line - line_budget > line.len() as u64 {
                // A retained prefix is context only. Regexes such as `x$`
                // could match its artificial end and miss the real suffix.
                self.skipped_long_lines += 1;
                None
            } else {
                self.re.find(&text).map(|found| found.range())
            };

            if options.files_only || options.count {
                if found.is_some() {
                    match_count += 1;
                    if options.files_only {
                        break;
                    }
                }
                continue;
            }

            if let Some(range) = found {
                match_count += 1;
                if match_count == 1 {
                    if at_limit {
                        self.limit_hit = true;
                        return ControlFlow::Break(());
                    }
                    self.files_with_matches += 1;
                }
                // Preceding context not yet shown, then the match itself.
                while let Some((number, context_line)) = ring.pop_front() {
                    if self
                        .emit_stream_line(
                            &path_str,
                            number,
                            '-',
                            &context_line,
                            None,
                            &mut last_shown,
                        )
                        .is_break()
                    {
                        return ControlFlow::Break(());
                    }
                }
                if self
                    .emit_stream_line(
                        &path_str,
                        line_number,
                        ':',
                        &text,
                        Some(range),
                        &mut last_shown,
                    )
                    .is_break()
                {
                    return ControlFlow::Break(());
                }
                trailing = context;
            } else if trailing > 0 {
                trailing -= 1;
                if self
                    .emit_stream_line(&path_str, line_number, '-', &text, None, &mut last_shown)
                    .is_break()
                {
                    return ControlFlow::Break(());
                }
            } else if context > 0 {
                if ring.len() == context {
                    ring.pop_front();
                }
                ring.push_back((line_number, text.into_owned()));
            }
        }
        drop(reader);
        self.remaining_bytes = bounded.limit();

        if (options.files_only || options.count) && match_count > 0 {
            if at_limit {
                self.limit_hit = true;
                return ControlFlow::Break(());
            }
            self.files_with_matches += 1;
            if !Self::skip_result(&mut self.seen_results, options.offset) {
                self.results.push(if options.files_only {
                    path_str
                } else {
                    format!("{path_str}:{match_count}")
                });
                self.emitted_results += 1;
            }
        }
        file_flow
    }

    /// Emit one streamed result line, honouring `offset` and the result cap. `Break` once a line
    /// beyond the cap proves the output truncated.
    fn emit_stream_line(
        &mut self,
        path_str: &str,
        number: usize,
        separator: char,
        text: &str,
        matched: Option<Range<usize>>,
        last_shown: &mut Option<usize>,
    ) -> ControlFlow<()> {
        let contiguous = *last_shown == Some(number.wrapping_sub(1));
        *last_shown = Some(number);
        if self.emitted_results >= self.options.max_results {
            self.limit_hit = true;
            return ControlFlow::Break(());
        }
        if Self::skip_result(&mut self.seen_results, self.options.offset) {
            return ControlFlow::Continue(());
        }
        if !contiguous && !self.results.is_empty() {
            self.results.push("--".to_string());
        }
        let displayed = truncate_output_line(text, matched);
        self.results
            .push(format!("{path_str}:{number}{separator}{displayed}"));
        self.emitted_results += 1;
        ControlFlow::Continue(())
    }

    fn finish(
        self,
        walker_work_limit_hit: bool,
        skipped_directories: String,
        walker_stop_path: Option<std::path::PathBuf>,
    ) -> GrepSearchResult {
        GrepSearchResult {
            file_count: self.file_count,
            skipped: self.skipped,
            skipped_directories,
            stop_path: self.stop_path.or(walker_stop_path),
            files_with_matches: self.files_with_matches,
            results: self.results,
            emitted_results: self.emitted_results,
            seen_results: self.seen_results,
            limit_hit: self.limit_hit,
            work_limit_hit: self.work_limit_hit || walker_work_limit_hit,
            skipped_long_lines: self.skipped_long_lines,
        }
    }
}

fn search_target(
    target: SearchTarget,
    re: Regex,
    include_re: Option<(Regex, bool)>,
    options: GrepSearchOptions,
    cancellation: Option<crate::agent::runner::AgentWorkCancellation>,
) -> Result<GrepSearchResult, ToolError> {
    // Cloned so the walker's own name-only filter can own a copy while
    // `GrepSearch` still keeps the original for the per-file check below
    // (needed for an explicitly named single-file target, which never goes
    // through the walker).
    let walker_include_re = include_re.clone();
    let limits = super::limits::current();
    let mut search = GrepSearch::new(re, include_re, options);
    match target {
        SearchTarget::Directory(bound_directory) => {
            let include_root = bound_directory.approved_root().to_path_buf();
            let ignore_mode = bound_directory.ignore_mode();
            let mut walker = bound_directory
                .walker()?
                .with_search_limits(limits.search_max_entries, limits.search_max_depth)
                .with_cancellation(cancellation);
            // The include glob is evaluated on the name before a file is
            // opened, so excluded files cost no open, fstat or read.
            if let Some((re_include, path_aware)) = walker_include_re {
                walker = walker.with_file_filter(Box::new(move |relative_path, file_name| {
                    if path_aware {
                        re_include.is_match(&relative_path.to_string_lossy().replace('\\', "/"))
                    } else {
                        re_include.is_match(&file_name.to_string_lossy())
                    }
                }));
            }
            for entry in walker.by_ref() {
                if search.visit(entry, &include_root).is_break() {
                    break;
                }
            }
            if walker.cancelled() {
                return Err(ToolError::Msg("grep cancelled".into()));
            }
            Ok(search.finish(
                walker.work_limit_hit(),
                format!(
                    "{}{}{}",
                    walker.skipped_directories().notice(),
                    walker.unopened().notice(),
                    ignore_mode.notice(&include_root)
                ),
                walker.stop_path().map(Path::to_path_buf),
            ))
        }
        SearchTarget::File(entry) => {
            // An explicitly named file is searched even when an ignore rule
            // or skip-directory rule would omit it from a walk, matching the
            // explicit-directory exception. Include globs, the size cap and
            // binary detection still apply; include globs match the file name.
            if cancellation
                .as_ref()
                .is_some_and(|cancellation| cancellation.is_cancelled())
            {
                return Err(ToolError::Msg("grep cancelled".into()));
            }
            let include_root = entry
                .path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default();
            let path = entry.path.clone();
            let len = entry.metadata.len();
            let options = search.options;
            let _ = search.visit(entry, &include_root);
            if let Some(error) = search
                .skipped
                .explicit_file_error(&path, len, options.multiline)
            {
                return Err(error);
            }
            Ok(search.finish(false, String::new(), None))
        }
    }
}

fn bound_regular_file(path: &Path, file: std::fs::File) -> Result<BoundFile, ToolError> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(ToolError::Msg(format!(
            "Path changed after permission check: {}",
            path.display()
        )));
    }
    Ok(BoundFile {
        path: path.to_path_buf(),
        file_name: path.file_name().unwrap_or(path.as_os_str()).to_os_string(),
        file,
        metadata,
    })
}

/// Deny rules that would hide `path` (or prune a directory containing it)
/// during a walk also refuse it as an explicit single-file target. `stop` is
/// the first ancestor that is not checked (the workspace root for bound
/// targets); external targets check every ancestor.
fn file_hidden_by_deny_filter(
    filter: Option<&super::find_files::PathFilter>,
    path: &Path,
    stop: Option<&Path>,
) -> bool {
    let Some(filter) = filter else {
        return false;
    };
    if filter(path, false) {
        return true;
    }
    path.ancestors()
        .skip(1)
        .take_while(|ancestor| stop.is_none_or(|stop| *ancestor != stop))
        .filter(|ancestor| ancestor.parent().is_some())
        .any(|ancestor| filter(ancestor, true))
}

fn denied_file_error(path: &Path) -> ToolError {
    ToolError::Msg(format!(
        "Permission denied: '{}' is excluded from search by a deny rule",
        path.display()
    ))
}

impl Tool for GrepTool {
    const NAME: &'static str = "grep";

    type Error = ToolError;
    type Args = GrepArgs;
    type Output = String;

    fn description(&self) -> String {
        let skip_dirs = crate::agent::tools::skip_dirs_phrase();
        format!(
            "Search file contents using a regex pattern (Rust regex syntax). Returns at most {} result lines and truncates each displayed source line to {} characters around its match. A call may lower the configured result cap; multiline enables whole-file matching with dot matching newlines. Text files larger than 10 MiB are searched line by line within the call's byte budget (multiline and UTF-16 files above 10 MiB are skipped, as are binary files): a directory search appends a `[skipped N files not searched: ...]` line counting skipped files, and naming such a file as `path` returns an error instead of an empty result. A call visits at most {} directory entries, depth {} and {} MiB of file bytes; a partial result names the first unsearched path. Respects .gitignore by default (the result counts ignored entries it skipped; pass no_ignore=true to search them too). Skips VCS metadata, {skip_dirs}, naming skipped ones in a notice; pass such a directory as path to search it. `path` may name a single file to search only that file.",
            self.max_results,
            MAX_OUTPUT_LINE_CHARS,
            super::limits::current().search_max_entries,
            super::limits::current().search_max_depth,
            super::limits::current().search_max_bytes / (1024 * 1024)
        )
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Regex pattern to search for (Rust regex syntax; inline flags such as (?i) are supported)"
                },
                "path": {
                    "type": "string",
                    "description": "Directory to search in, or a single file to search (defaults to current working directory)"
                },
                "include": {
                    "type": "string",
                    "description": "Optional path-aware file glob (e.g. '*.rs', 'src/*.rs', '**/*.{ts,tsx}')"
                },
                "context_lines": {
                    "type": "integer",
                    "description": "Number of context lines to show before and after each match (like grep -C)"
                },
                "case_insensitive": {
                    "type": "boolean",
                    "description": "Match the pattern without regard to case (default false)"
                },
                "files_only": {
                    "type": "boolean",
                    "description": "Return only paths of files containing a match (default false)"
                },
                "max_results": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": self.max_results,
                    "description": "Lower the configured result-line or matching-file cap for this call"
                },
                "multiline": {
                    "type": "boolean",
                    "default": false,
                    "description": "Match across source lines, including newlines with dot; output includes touched lines, count counts non-overlapping matches"
                },
                "count": {
                    "type": "boolean",
                    "description": "Return each matching path and its match count (default false)"
                },
                "no_ignore": {
                    "type": "boolean",
                    "default": false,
                    "description": "Also search files hidden by .gitignore/.ignore (default false)"
                },
                "offset": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Skip this many result lines (matching files in files_only/count mode) to page past a truncated result; the truncation notice names the next offset. Results follow directory-walk order, stable while the tree is unchanged"
                }
            },
            "required": ["pattern"]
        })
    }

    async fn call(&self, args: GrepArgs) -> Result<String, ToolError> {
        tracing::debug!(
            "tool grep start: pattern={}, path={}, include={:?}",
            args.pattern,
            args.path.as_deref().unwrap_or("."),
            args.include,
        );
        if args.files_only && args.count {
            return Err(ToolError::Msg(
                "grep files_only and count modes are mutually exclusive".to_string(),
            ));
        }
        if args.max_results == Some(0) {
            return Err(ToolError::Msg(
                "grep max_results must be at least 1. Example: {\"pattern\":\"TODO\",\"max_results\":50}"
                    .to_string(),
            ));
        }
        // A request above the configured cap is served at the cap and says so.
        let cap_note = args
            .max_results
            .filter(|limit| *limit > self.max_results)
            .map(|limit| {
                format!(
                    "[max_results {limit} exceeds the cap {}; showing up to {}]",
                    self.max_results, self.max_results
                )
            });
        let max_results = args
            .max_results
            .map_or(self.max_results, |limit| limit.min(self.max_results));
        let re = RegexBuilder::new(&args.pattern)
            .case_insensitive(args.case_insensitive)
            .dot_matches_new_line(args.multiline)
            .build()
            .map_err(|e| ToolError::Msg(format!("Invalid regex pattern: {}", e)))?;
        // Arguments are validated before any permission effect, so a prompt is
        // never raised for a call that fails on its own arguments.
        let coaching = check_perm(&self.permission, &self.ask_tx, "grep", &args.pattern).await?;

        let requested_path = args.path.as_deref().unwrap_or(".");
        if requested_path.is_empty() {
            return Err(ToolError::Msg("Search path cannot be empty".to_string()));
        }
        crate::agent::tools::validate_workspace_binding(self.workspace.as_ref())?;
        let target =
            crate::agent::tools::resolve_tool_target(self.workspace.as_ref(), requested_path);
        let search_path = target.requested;
        crate::agent::tools::precheck_perm_path_deny(
            &self.permission,
            "grep",
            &search_path.to_string_lossy(),
        )?;
        let (target, path_coaching) = if let Some(relative) = target.bound_relative.as_deref()
            && let Some(workspace) = &self.workspace
        {
            let logical = workspace.logical_relative_path(relative)?;
            let hidden = crate::agent::tools::walk_deny_filter(
                &self.permission,
                "grep",
                Some(workspace.root()),
            );
            let target = match workspace.open_relative_directory_file(relative) {
                Ok(directory) => SearchTarget::Directory(
                    BoundDirectory::from_file(&logical, directory)?
                        .with_hidden_filter(hidden)
                        .with_include_ignored(args.no_ignore),
                ),
                // A regular file named as `path` is searched on its own
                // rather than failing with a raw "Not a directory".
                Err(_) if crate::agent::tools::names_regular_file(&logical) => {
                    if file_hidden_by_deny_filter(hidden.as_ref(), &logical, Some(workspace.root()))
                    {
                        return Err(denied_file_error(&logical));
                    }
                    let file = workspace.open_relative(relative).map_err(|error| {
                        crate::agent::tools::bound_open_error(workspace, relative, error)
                    })?;
                    SearchTarget::File(bound_regular_file(&logical, file)?)
                }
                Err(error) => {
                    return Err(crate::agent::tools::bound_open_error_for(
                        Some("grep"),
                        workspace,
                        relative,
                        error,
                    ));
                }
            };
            let coaching =
                check_perm_bound_path(&self.permission, &self.ask_tx, "grep", workspace, relative)
                    .await?;
            (target, coaching)
        } else {
            let traversal_root = tokio::fs::canonicalize(&search_path)
                .await
                .map_err(|error| {
                    crate::agent::tools::missing_path_error("grep", &search_path, error)
                })?;
            let authorized_metadata = crate::fs::stable_path_metadata(&traversal_root).await?;
            let hidden = crate::agent::tools::walk_deny_filter(&self.permission, "grep", None);
            let target = if authorized_metadata.is_file() {
                if file_hidden_by_deny_filter(hidden.as_ref(), &traversal_root, None) {
                    return Err(denied_file_error(&traversal_root));
                }
                // Pin the exact authorized file before an interactive
                // permission wait can race a pathname replacement.
                let file = crate::fs::open_stable_file(&traversal_root)
                    .await?
                    .into_std()
                    .await;
                let opened = crate::fs::checked_file_metadata(&file)?;
                crate::fs::ensure_same_file(&traversal_root, &authorized_metadata, &opened)?;
                SearchTarget::File(bound_regular_file(&traversal_root, file)?)
            } else {
                SearchTarget::Directory(
                    BoundDirectory::open(&traversal_root, &authorized_metadata)?
                        .with_hidden_filter(hidden)
                        .with_include_ignored(args.no_ignore),
                )
            };
            let coaching = check_perm_path(
                &self.permission,
                &self.ask_tx,
                "grep",
                &traversal_root.to_string_lossy(),
            )
            .await?;
            (target, coaching)
        };
        let coaching = combine_coaching(combine_coaching(coaching, path_coaching), cap_note);
        let context = args.context_lines.unwrap_or(0);

        let include_re = args
            .include
            .as_deref()
            .filter(|glob| !glob.is_empty())
            .map(Self::compile_include_glob)
            .transpose()?;

        let max_results = usize::try_from(max_results).unwrap_or(usize::MAX);
        let offset = args
            .offset
            .map_or(0, |offset| usize::try_from(offset).unwrap_or(usize::MAX));
        let multiline = args.multiline;
        let files_only = args.files_only;
        let count = args.count;
        let cancellation = crate::agent::runner::current_work_cancellation();
        let search = crate::agent::runner::spawn_blocking_scoped(move || {
            search_target(
                target,
                re,
                include_re,
                GrepSearchOptions {
                    max_results,
                    offset,
                    context,
                    files_only,
                    count,
                    multiline,
                },
                cancellation,
            )
        })
        .await
        .map_err(|error| ToolError::Msg(format!("grep directory walker failed: {error}")))??;
        let GrepSearchResult {
            file_count,
            skipped,
            skipped_directories,
            stop_path,
            files_with_matches,
            results: all_results,
            emitted_results,
            seen_results,
            limit_hit,
            work_limit_hit,
            skipped_long_lines,
        } = search;
        let work_notice = if work_limit_hit {
            let limits = super::limits::current();
            format!(
                "\n[search work limit reached ({} directory entries, depth {}, {} MiB read bytes ([tool_limits] search_max_entries/search_max_depth/search_max_bytes), or 100000 multiline matches/touched lines per file); results cover only visited complete files and inspected matches{} — narrow the path or pattern]",
                limits.search_max_entries,
                limits.search_max_depth,
                limits.search_max_bytes / (1024 * 1024),
                stop_path
                    .map(|path| format!(
                        "; first unsearched path: {} (search it and the paths after it separately)",
                        path.display()
                    ))
                    .unwrap_or_default()
            )
        } else {
            String::new()
        };
        let skipped_notice = skipped.notice();
        let long_line_notice = if skipped_long_lines > 0 {
            format!(
                "\n[skipped {skipped_long_lines} overlong lines during streaming search (line limit: {} MiB); matches on those lines are unknown]",
                STREAM_MAX_LINE_BYTES / (1024 * 1024)
            )
        } else {
            String::new()
        };
        let work_notice =
            format!("{skipped_notice}{skipped_directories}{long_line_notice}{work_notice}");
        if all_results.is_empty() && offset > 0 && seen_results > 0 {
            let msg = format!(
                "No results at offset {offset}: this search produced {seen_results} results in total; use a smaller offset.{work_notice}"
            );
            return Ok(match coaching {
                Some(c) => format!("{}\n\n{}", c, msg),
                None => msg,
            });
        }
        if all_results.is_empty() {
            let msg = format!("No matches found.{work_notice}");
            return Ok(match coaching {
                Some(c) => format!("{}\n\n{}", c, msg),
                None => msg,
            });
        }

        let total = emitted_results;
        let truncated = limit_hit;
        let result_label = if args.files_only || args.count {
            "matching files"
        } else {
            "results"
        };
        let truncation_detail = if args.files_only || args.count {
            "additional matching files may exist"
        } else {
            "unknown number of additional matches"
        };
        let window = if offset > 0 {
            format!(
                "{}-{} after offset {offset}, ",
                offset.saturating_add(1),
                offset.saturating_add(total)
            )
        } else {
            String::new()
        };
        let result = if truncated {
            format!(
                "{} {} ({}showing first {}, searched {} files):\n{}\n\n[truncated after {} {} — {}; continue with offset={} (same pattern, path and options), or narrow the pattern or restrict to a path]",
                total,
                result_label,
                window,
                max_results,
                file_count,
                all_results.join("\n"),
                max_results,
                result_label,
                truncation_detail,
                offset.saturating_add(total),
            )
        } else {
            format!(
                "{} {} ({}searched {} files):\n{}",
                total,
                result_label,
                window,
                file_count,
                all_results.join("\n")
            )
        };

        let result = format!("{result}{work_notice}");

        // Add a "consider task" hint when results span multiple files and the
        // count is non-trivial. The agent sees this at the moment it decides
        // its next action, which is the highest-leverage point in the loop.
        // Suppressed when truncated, since the truncation hint already steers
        // the agent toward narrowing or task.
        let result = if self.task_hint
            && !args.files_only
            && !args.count
            && !truncated
            && total >= 10
            && files_with_matches >= 2
        {
            format!(
                "{}\n\n[{} matches across {} files; for cross-file enumeration or synthesis, `task` returns a verified summary in one call]",
                result, total, files_with_matches,
            )
        } else {
            result
        };

        tracing::debug!(
            "tool grep done: files_searched={}, files_with_matches={}, total_matches={}, truncated={}",
            file_count,
            files_with_matches,
            total,
            truncated,
        );

        Ok(match coaching {
            Some(c) => format!("{}\n\n{}", c, result),
            None => result,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::*;
    use crate::permission::ask::UserDecision;
    use crate::permission::checker::PermissionChecker;
    use crate::permission::{Action, PermissionConfig, PermissionConfigs, SecurityMode, ToolPerm};

    use crate::tests::support::temp::TempDir;

    // mini-agent-sskdu.91: the "use task" hint only appears when the owning
    // agent registers a task tool.
    #[tokio::test]
    async fn task_hint_appears_only_when_enabled() {
        let temp = TempDir::new("grep-task-hint");
        for file in ["a.txt", "b.txt"] {
            std::fs::write(temp.path().join(file), "needle\n".repeat(6)).unwrap();
        }
        let args = || -> GrepArgs {
            serde_json::from_value(serde_json::json!({ "pattern": "needle" })).unwrap()
        };
        let plain = GrepTool::new(None, None, 100).with_workspace(temp.path());
        let output = plain.call(args()).await.unwrap();
        assert!(
            output.contains("12 matches") || output.contains("needle"),
            "{output}"
        );
        assert!(!output.contains("`task`"), "{output}");
        let hinted = GrepTool::new(None, None, 100)
            .with_task_hint(true)
            .with_workspace(temp.path());
        let output = hinted.call(args()).await.unwrap();
        assert!(
            output.contains("`task` returns a verified summary"),
            "{output}"
        );
    }

    fn restrictive_permission_allowing_pattern() -> PermCheck {
        let config = PermissionConfig {
            grep: Some(ToolPerm::Granular(
                [("needle".to_string(), Action::Allow)].into(),
            )),
            ..PermissionConfig::default()
        };
        Arc::new(Mutex::new(
            PermissionChecker::new(
                &PermissionConfigs::from(config),
                SecurityMode::Restrictive,
                Some(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))),
                Some(vec!["restrictive".to_string()]),
            )
            .expect("valid permission test configuration"),
        ))
    }

    fn standard_permission(working_dir: &Path) -> PermCheck {
        Arc::new(Mutex::new(
            PermissionChecker::new(
                &PermissionConfigs::default(),
                SecurityMode::Standard,
                Some(working_dir.to_path_buf()),
                Some(vec!["standard".to_string()]),
            )
            .expect("valid permission test configuration"),
        ))
    }

    #[tokio::test]
    async fn cancelled_turn_keeps_real_grep_read_owned_until_it_finishes() {
        let directory = TempDir::new("owned-read");
        std::fs::write(directory.path().join("match.txt"), "needle\n")
            .expect("failed to create grep fixture");
        let path = directory.path().to_string_lossy().into_owned();
        let (scope, read_started, release_read) =
            crate::agent::runner::AgentWorkScope::new_with_blocking_test_gate();
        let cancellation = scope.cancellation_handle();

        let call = tokio::spawn({
            let scope = Arc::clone(&scope);
            async move {
                scope
                    .run(async move {
                        GrepTool::new(None, None, 10)
                            .call(GrepArgs {
                                no_ignore: false,
                                offset: None,
                                max_results: None,
                                multiline: false,
                                pattern: "needle".to_owned(),
                                path: Some(path),
                                include: None,
                                context_lines: None,
                                case_insensitive: false,
                                files_only: false,
                                count: false,
                            })
                            .await
                    })
                    .await
            }
        });

        tokio::task::spawn_blocking(move || {
            read_started
                .recv_timeout(Duration::from_secs(1))
                .expect("real GrepTool file read should enter the scoped blocking pool");
        })
        .await
        .unwrap();
        cancellation.cancel();
        call.abort();
        assert!(call.await.unwrap_err().is_cancelled());
        assert_eq!(
            scope.active_children(),
            1,
            "turn settlement must retain the in-flight GrepTool file read"
        );

        release_read.release();
        tokio::time::timeout(Duration::from_secs(1), scope.wait_idle())
            .await
            .expect("GrepTool read should release its turn ownership after completion");
        assert_eq!(scope.active_children(), 0);
    }

    #[test]
    fn glob_to_regex_escapes_literal_regex_metacharacters() {
        for (glob, literal_match, regex_only_match) in [
            ("test(1).rs", "test(1).rs", "test1.rs"),
            ("file[1].js", "file[1].js", "file1.js"),
            ("prefix+.js", "prefix+.js", "prefixx.js"),
            ("cash^$|\\.txt", "cash^$|\\.txt", "cash.txt"),
        ] {
            let pattern = format!("^(?:{})$", GrepTool::glob_to_regex(glob));
            let regex = Regex::new(&pattern).expect("glob must produce a valid regex");

            assert!(
                regex.is_match(literal_match),
                "{glob:?} must match literally"
            );
            assert!(
                !regex.is_match(regex_only_match),
                "{glob:?} must not treat literal characters as regex syntax"
            );
        }
    }

    async fn call_answering_path_permission(
        permission: PermCheck,
        args: GrepArgs,
        expected_path: &Path,
        decision: UserDecision,
    ) -> Result<String, ToolError> {
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let tool = GrepTool::new(Some(permission), Some(ask_tx), 10);
        let call = tool.call(args);
        let respond = async {
            let request = tokio::time::timeout(Duration::from_secs(1), ask_rx.recv())
                .await
                .expect("grep did not request path permission")
                .expect("grep permission channel closed")
                .into_permission();
            assert_eq!(request.tool.as_str(), "grep");
            assert_eq!(
                PathBuf::from(request.input.as_str()),
                expected_path.to_path_buf()
            );
            request
                .reply
                .send(decision)
                .expect("grep dropped the permission reply");
        };

        let (result, ()) = tokio::join!(call, respond);
        result
    }

    /// Approve `root` with the AllowAlways scope the tool offered, then
    /// report whether each later search root is granted without a prompt.
    async fn allow_always_then_probe(
        workspace: &Path,
        root: &Path,
        probes: &[&Path],
    ) -> Vec<(PathBuf, bool)> {
        let permission = standard_permission(workspace);
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let tool = GrepTool::new(Some(permission.clone()), Some(ask_tx), 10);
        let call = tool.call(grep_args("needle", Some(root.to_str().unwrap()), None));
        let canonical_root = std::fs::canonicalize(root).unwrap();
        let respond = async {
            let request = tokio::time::timeout(Duration::from_secs(1), ask_rx.recv())
                .await
                .expect("grep did not request path permission")
                .expect("grep permission channel closed")
                .into_permission();
            assert_eq!(PathBuf::from(request.input.as_str()), canonical_root);
            let pattern = request
                .suggested_pattern
                .clone()
                .expect("grep must offer a literal tree scope");
            assert!(
                !request.additional_allow_patterns.is_empty(),
                "grep must also offer the exact root scope"
            );
            request
                .reply
                .send(UserDecision::AllowAlways(pattern))
                .expect("grep dropped the permission reply");
        };
        let (result, ()) = tokio::join!(call, respond);
        result.expect("approved grep must run");

        let mut checker = permission.lock().unwrap();
        probes
            .iter()
            .map(|probe| {
                let canonical = std::fs::canonicalize(probe).unwrap();
                let allowed = checker.check_path("grep", canonical.to_str().unwrap())
                    == crate::permission::checker::CheckResult::Allowed;
                (probe.to_path_buf(), allowed)
            })
            .collect()
    }

    #[tokio::test]
    async fn grep_allow_always_scope_is_literal_tree_not_prefix() {
        let container = TempDir::new("allow-always-tree");
        let workspace = container.path().join("workspace");
        let other = container.path().join("other");
        let nested = other.join("nested");
        let prefix_sibling = container.path().join("other-secrets");
        for dir in [&workspace, &nested, &prefix_sibling] {
            std::fs::create_dir_all(dir).unwrap();
        }

        let results =
            allow_always_then_probe(&workspace, &other, &[&other, &nested, &prefix_sibling]).await;
        assert_eq!(
            results,
            vec![
                (other.clone(), true),
                (nested.clone(), true),
                (prefix_sibling.clone(), false),
            ]
        );
    }

    #[tokio::test]
    async fn grep_allow_always_scope_handles_whitespace_in_root() {
        let container = TempDir::new("allow-always-space");
        let workspace = container.path().join("workspace");
        let spaced = container.path().join("my dir");
        let nested = spaced.join("nested");
        let token_prefix = container.path().join("my");
        let token_sibling = container.path().join("myother");
        for dir in [&workspace, &nested, &token_prefix, &token_sibling] {
            std::fs::create_dir_all(dir).unwrap();
        }

        let results = allow_always_then_probe(
            &workspace,
            &spaced,
            &[&spaced, &nested, &token_prefix, &token_sibling],
        )
        .await;
        assert_eq!(
            results,
            vec![
                (spaced.clone(), true),
                (nested.clone(), true),
                (token_prefix.clone(), false),
                (token_sibling.clone(), false),
            ]
        );
    }

    #[tokio::test]
    async fn grep_external_path_permission_prompts_before_traversal() {
        let external = TempDir::new("restrictive-external");
        let canonical_external = std::fs::canonicalize(external.path()).unwrap();
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let tool = GrepTool::new(
            Some(restrictive_permission_allowing_pattern()),
            Some(ask_tx),
            10,
        );

        let call = tool.call(GrepArgs {
            no_ignore: false,
            offset: None,
            max_results: None,
            multiline: false,
            pattern: "needle".to_string(),
            path: Some(external.path().to_string_lossy().into_owned()),
            include: None,
            context_lines: None,
            case_insensitive: false,
            files_only: false,
            count: false,
        });
        let respond = async {
            let request = tokio::time::timeout(Duration::from_secs(1), ask_rx.recv())
                .await
                .expect("grep did not request path permission")
                .expect("grep permission channel closed")
                .into_permission();
            assert_eq!(request.tool.as_str(), "grep");
            assert_eq!(PathBuf::from(request.input.as_str()), canonical_external);
            request
                .reply
                .send(UserDecision::Deny)
                .expect("grep dropped the permission reply");
        };

        let (result, ()) = tokio::join!(call, respond);
        assert!(matches!(
            result,
            Err(ToolError::Msg(ref msg)) if msg == "Permission denied by user"
        ));
    }

    fn grep_args(pattern: &str, path: Option<&str>, include: Option<&str>) -> GrepArgs {
        GrepArgs {
            no_ignore: false,
            offset: None,
            max_results: None,
            multiline: false,
            pattern: pattern.to_string(),
            path: path.map(str::to_string),
            include: include.map(str::to_string),
            context_lines: None,
            case_insensitive: false,
            files_only: false,
            count: false,
        }
    }

    // Fixtures live in an injected temp workspace, never the process working
    // directory: the crate root is a git checkout, and a fixture left there by
    // a failed or killed run could be committed (mini-agent-863fb).
    #[tokio::test]
    async fn grep_external_path_permission_keeps_local_relative_searches() {
        let workspace = TempDir::new("local-relative");
        std::fs::create_dir_all(workspace.path().join("nested")).unwrap();
        let marker = "grep_local_relative_marker";
        std::fs::write(workspace.path().join("nested").join("marker.txt"), marker).unwrap();

        let found = GrepTool::new(Some(standard_permission(workspace.path())), None, 10)
            .with_workspace(workspace.path())
            .call(grep_args(marker, Some("nested"), None))
            .await
            .unwrap();
        assert!(found.contains(marker), "{found}");

        // Without a workspace binding a relative root resolves against the
        // process working directory. Search an existing source directory for
        // this test's own text instead of creating a fixture there.
        let cwd = std::env::current_dir().unwrap();
        let found = GrepTool::new(Some(standard_permission(&cwd)), None, 10)
            .call(grep_args(marker, Some("src/agent/tools"), Some("grep.rs")))
            .await
            .unwrap();
        assert!(found.contains("grep.rs"), "{found}");
    }

    #[tokio::test]
    async fn grep_external_path_permission_uses_canonical_absolute_root() {
        let container = TempDir::new("absolute-external");
        let workspace = container.path().join("workspace");
        let external = container.path().join("external");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let canonical_external = std::fs::canonicalize(&external).unwrap();

        let result = call_answering_path_permission(
            standard_permission(&workspace),
            GrepArgs {
                no_ignore: false,
                offset: None,
                max_results: None,
                multiline: false,
                pattern: "needle".to_string(),
                path: Some(external.to_string_lossy().into_owned()),
                include: None,
                context_lines: None,
                case_insensitive: false,
                files_only: false,
                count: false,
            },
            &canonical_external,
            UserDecision::Deny,
        )
        .await;

        assert!(matches!(
            result,
            Err(ToolError::Msg(ref msg)) if msg == "Permission denied by user"
        ));
    }

    #[tokio::test]
    async fn grep_external_path_permission_policy_deny_prevents_traversal() {
        let container = TempDir::new("policy-deny");
        let workspace = container.path().join("workspace");
        let external = container.path().join("external");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let marker = "policy_deny_must_not_be_returned";
        std::fs::write(external.join("secret.txt"), marker).unwrap();
        let canonical_external = std::fs::canonicalize(&external).unwrap();
        let config = PermissionConfig {
            grep: Some(ToolPerm::Granular(
                [(
                    canonical_external.to_string_lossy().into_owned(),
                    Action::Deny,
                )]
                .into(),
            )),
            ..PermissionConfig::default()
        };
        let permission = Arc::new(Mutex::new(
            PermissionChecker::new(
                &PermissionConfigs::from(config),
                SecurityMode::Standard,
                Some(workspace),
                Some(vec!["standard".to_string()]),
            )
            .expect("valid permission test configuration"),
        ));

        let result = GrepTool::new(Some(permission), None, 10)
            .call(GrepArgs {
                no_ignore: false,
                offset: None,
                max_results: None,
                multiline: false,
                pattern: marker.to_string(),
                path: Some(external.to_string_lossy().into_owned()),
                include: None,
                context_lines: None,
                case_insensitive: false,
                files_only: false,
                count: false,
            })
            .await;

        assert!(matches!(
            result,
            Err(ToolError::Msg(ref msg)) if msg.starts_with("Permission denied: Blocked by deny rule")
        ));
    }

    #[tokio::test]
    async fn grep_external_path_permission_resolves_traversal_before_asking() {
        let container = TempDir::new("traversal-external");
        let workspace = container.path().join("workspace");
        let external = container.path().join("external");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let requested = workspace.join("..").join("external");
        let canonical_external = std::fs::canonicalize(&external).unwrap();

        let result = call_answering_path_permission(
            standard_permission(&workspace),
            GrepArgs {
                no_ignore: false,
                offset: None,
                max_results: None,
                multiline: false,
                pattern: "needle".to_string(),
                path: Some(requested.to_string_lossy().into_owned()),
                include: None,
                context_lines: None,
                case_insensitive: false,
                files_only: false,
                count: false,
            },
            &canonical_external,
            UserDecision::Deny,
        )
        .await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn grep_external_path_permission_expands_tilde_before_asking() {
        let home = PathBuf::from(crate::fs::expand_tilde("~"));
        assert_ne!(home, PathBuf::from("~"), "test requires a home directory");
        let workspace = TempDir::new("tilde-workspace");
        let canonical_home = std::fs::canonicalize(&home).unwrap();

        let result = call_answering_path_permission(
            standard_permission(workspace.path()),
            GrepArgs {
                no_ignore: false,
                offset: None,
                max_results: None,
                multiline: false,
                pattern: "needle".to_string(),
                path: Some("~".to_string()),
                include: None,
                context_lines: None,
                case_insensitive: false,
                files_only: false,
                count: false,
            },
            &canonical_home,
            UserDecision::Deny,
        )
        .await;

        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn grep_external_path_permission_resolves_symlink_escape_before_asking() {
        let container = TempDir::new("symlink-external");
        let workspace = container.path().join("workspace");
        let external = container.path().join("external");
        let link = workspace.join("escaped");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        std::os::unix::fs::symlink(&external, &link).unwrap();
        let canonical_external = std::fs::canonicalize(&external).unwrap();

        let result = call_answering_path_permission(
            standard_permission(&workspace),
            GrepArgs {
                no_ignore: false,
                offset: None,
                max_results: None,
                multiline: false,
                pattern: "needle".to_string(),
                path: Some(link.to_string_lossy().into_owned()),
                include: None,
                context_lines: None,
                case_insensitive: false,
                files_only: false,
                count: false,
            },
            &canonical_external,
            UserDecision::Deny,
        )
        .await;

        assert!(result.is_err());
    }

    /// mini-agent-vs169: entries the walker cannot open are reported, not
    /// treated as match-free.
    #[cfg(unix)]
    #[tokio::test]
    async fn grep_reports_files_and_directories_it_could_not_open() {
        use std::os::unix::fs::PermissionsExt;
        let directory = TempDir::new("unopenable");
        let root = directory.path().canonicalize().unwrap();
        std::fs::write(root.join("secret.txt"), "needle\n").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/x.txt"), "needle\n").unwrap();
        std::fs::set_permissions(
            root.join("secret.txt"),
            std::fs::Permissions::from_mode(0o000),
        )
        .unwrap();
        std::fs::set_permissions(root.join("sub"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let can_open = std::fs::File::open(root.join("secret.txt")).is_ok();
        let output = GrepTool::new(None, None, 50)
            .with_workspace(&root)
            .call(grep_args("needle", None, None))
            .await
            .unwrap();
        // Restore so the temp dir can be removed.
        std::fs::set_permissions(root.join("sub"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(
            root.join("secret.txt"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        if can_open {
            return; // running as root: permissions are not enforced
        }
        assert!(
            output.contains("could not open 2 files or directories"),
            "{output}"
        );
        assert!(
            output.contains("secret.txt") && output.contains("sub"),
            "{output}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn grep_external_path_permission_binds_walker_to_authorized_symlink_target() {
        let container = TempDir::new("symlink-binding");
        let workspace = container.path().join("workspace");
        let authorized = container.path().join("authorized");
        let swapped = container.path().join("swapped");
        let link = workspace.join("root");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&authorized).unwrap();
        std::fs::create_dir_all(&swapped).unwrap();
        std::fs::write(
            authorized.join("authorized.txt"),
            "authorized_binding_marker",
        )
        .unwrap();
        std::fs::write(swapped.join("swapped.txt"), "swapped_binding_marker").unwrap();
        std::os::unix::fs::symlink(&authorized, &link).unwrap();
        let canonical_authorized = std::fs::canonicalize(&authorized).unwrap();
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let tool = GrepTool::new(Some(standard_permission(&workspace)), Some(ask_tx), 10);

        let call = tool.call(GrepArgs {
            no_ignore: false,
            offset: None,
            max_results: None,
            multiline: false,
            pattern: "binding_marker".to_string(),
            path: Some(link.to_string_lossy().into_owned()),
            include: None,
            context_lines: None,
            case_insensitive: false,
            files_only: false,
            count: false,
        });
        let swap = async {
            let request = ask_rx
                .recv()
                .await
                .expect("permission request")
                .into_permission();
            assert_eq!(PathBuf::from(request.input.as_str()), canonical_authorized);
            std::fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink(&swapped, &link).unwrap();
            request.reply.send(UserDecision::AllowOnce).unwrap();
        };

        let (result, ()) = tokio::join!(call, swap);
        let output = result.unwrap();
        assert!(output.contains("authorized_binding_marker"));
        assert!(!output.contains("swapped_binding_marker"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn grep_external_path_permission_retains_authorized_root_on_replacement() {
        let container = TempDir::new("root-replacement");
        let workspace = container.path().join("workspace");
        let authorized = container.path().join("authorized");
        let moved = container.path().join("moved");
        let swapped = container.path().join("swapped");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&authorized).unwrap();
        std::fs::create_dir_all(&swapped).unwrap();
        std::fs::write(swapped.join("secret.txt"), "must_not_be_returned").unwrap();
        let canonical_authorized = std::fs::canonicalize(&authorized).unwrap();
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let tool = GrepTool::new(Some(standard_permission(&workspace)), Some(ask_tx), 10);

        let call = tool.call(GrepArgs {
            no_ignore: false,
            offset: None,
            max_results: None,
            multiline: false,
            pattern: "must_not_be_returned".to_string(),
            path: Some(authorized.to_string_lossy().into_owned()),
            include: None,
            context_lines: None,
            case_insensitive: false,
            files_only: false,
            count: false,
        });
        let replace = async {
            let request = ask_rx
                .recv()
                .await
                .expect("permission request")
                .into_permission();
            assert_eq!(PathBuf::from(request.input.as_str()), canonical_authorized);
            std::fs::rename(&authorized, &moved).unwrap();
            std::os::unix::fs::symlink(&swapped, &authorized).unwrap();
            request.reply.send(UserDecision::AllowOnce).unwrap();
        };

        let (result, ()) = tokio::join!(call, replace);
        let output = result.expect("descriptor-bound grep must retain the authorized root");
        assert!(output.contains("No matches found"));
        assert!(!output.contains("must_not_be_returned"));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn bound_file_reads_never_observe_an_aba_root_replacement() {
        let container = TempDir::new("aba-root-replacement");
        let authorized = container.path().join("authorized");
        let moved = container.path().join("moved");
        let replacement = container.path().join("replacement");
        std::fs::create_dir_all(&authorized).unwrap();
        std::fs::create_dir_all(&replacement).unwrap();
        std::fs::write(authorized.join("one.txt"), "approved marker one").unwrap();
        std::fs::write(authorized.join("two.txt"), "approved marker two").unwrap();
        let secret = "aba_unique_secret_marker";
        std::fs::write(replacement.join("secret.txt"), secret).unwrap();

        let approved_metadata = crate::fs::checked_path_metadata(&authorized).unwrap();
        let bound = BoundDirectory::open(&authorized, &approved_metadata).unwrap();
        std::fs::rename(&authorized, &moved).unwrap();
        std::fs::rename(&replacement, &authorized).unwrap();

        let mut walker = bound.walker().unwrap();
        let mut first = walker.next().expect("approved directory has two files");
        let mut contents = String::new();
        first.file.read_to_string(&mut contents).unwrap();

        std::fs::rename(&authorized, &replacement).unwrap();
        std::fs::rename(&moved, &authorized).unwrap();
        for mut entry in walker {
            entry.file.read_to_string(&mut contents).unwrap();
        }

        assert!(contents.contains("approved marker one"));
        assert!(contents.contains("approved marker two"));
        assert!(!contents.contains(secret));
    }

    #[tokio::test]
    async fn grep_external_path_permission_pattern_cannot_widen_root() {
        let container = TempDir::new("pattern-root");
        let workspace = container.path().join("workspace");
        let external = container.path().join("external");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let marker = "pattern_must_not_escape_marker";
        std::fs::write(external.join("secret.txt"), marker).unwrap();

        let output = GrepTool::new(Some(standard_permission(&workspace)), None, 10)
            .call(GrepArgs {
                no_ignore: false,
                offset: None,
                max_results: None,
                multiline: false,
                pattern: marker.to_string(),
                path: Some(workspace.to_string_lossy().into_owned()),
                include: None,
                context_lines: None,
                case_insensitive: false,
                files_only: false,
                count: false,
            })
            .await
            .unwrap();

        assert_eq!(output, "No matches found.");
    }

    #[tokio::test]
    async fn grep_external_path_permission_omitted_root_searches_cwd() {
        let workspace = TempDir::new("omitted-root");
        let marker = "grep_omitted_root_marker";
        std::fs::write(workspace.path().join("marker.txt"), marker).unwrap();

        let found = GrepTool::new(Some(standard_permission(workspace.path())), None, 10)
            .with_workspace(workspace.path())
            .call(grep_args(marker, None, None))
            .await
            .unwrap();
        assert!(found.contains("marker.txt"), "{found}");

        // Unbound: the omitted root is the process working directory (the
        // crate root under `cargo test`), which already contains this source.
        let cwd = std::env::current_dir().unwrap();
        let found = GrepTool::new(Some(standard_permission(&cwd)), None, 10)
            .call(grep_args(marker, None, Some("grep.rs")))
            .await
            .unwrap();
        assert!(found.contains("grep.rs"), "{found}");
    }

    #[tokio::test]
    async fn grep_external_path_permission_rejects_empty_root_before_asking() {
        let cwd = std::env::current_dir().unwrap();
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let tool = GrepTool::new(Some(standard_permission(&cwd)), Some(ask_tx), 10);

        let result = tool
            .call(GrepArgs {
                no_ignore: false,
                offset: None,
                max_results: None,
                multiline: false,
                pattern: "needle".to_string(),
                path: Some(String::new()),
                include: None,
                context_lines: None,
                case_insensitive: false,
                files_only: false,
                count: false,
            })
            .await;

        assert!(matches!(
            result,
            Err(ToolError::Msg(ref msg)) if msg == "Search path cannot be empty"
        ));
        assert!(ask_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn grep_external_path_permission_fails_closed_on_permission_channel_failure() {
        let container = TempDir::new("closed-permission-channel");
        let workspace = container.path().join("workspace");
        let external = container.path().join("external");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let marker = "closed_permission_channel_marker";
        std::fs::write(external.join("secret.txt"), marker).unwrap();
        let (ask_tx, ask_rx) = tokio::sync::mpsc::channel(1);
        drop(ask_rx);
        let tool = GrepTool::new(Some(standard_permission(&workspace)), Some(ask_tx), 10);

        let result = tool
            .call(GrepArgs {
                no_ignore: false,
                offset: None,
                max_results: None,
                multiline: false,
                pattern: marker.to_string(),
                path: Some(external.to_string_lossy().into_owned()),
                include: None,
                context_lines: None,
                case_insensitive: false,
                files_only: false,
                count: false,
            })
            .await;

        assert!(matches!(
            result,
            Err(ToolError::Msg(ref msg)) if msg == "Permission system unavailable"
        ));
    }

    #[tokio::test]
    async fn reports_unknown_additional_matches_when_limit_is_hit() {
        let dir = TempDir::new("truncated");
        std::fs::write(dir.path().join("matches.txt"), "needle\nneedle\nneedle\n")
            .expect("failed to write grep test file");
        let tool = GrepTool::new(None, None, 2);

        let output = tool
            .call(GrepArgs {
                no_ignore: false,
                offset: None,
                max_results: None,
                multiline: false,
                pattern: "needle".to_string(),
                path: Some(dir.path().to_string_lossy().into_owned()),
                include: None,
                context_lines: None,
                case_insensitive: false,
                files_only: false,
                count: false,
            })
            .await
            .expect("grep failed");

        assert!(output.contains("unknown number of additional matches"));
        assert!(!output.contains("0 more matches"));
    }

    #[tokio::test]
    async fn does_not_report_truncation_when_walker_is_exhausted_at_limit() {
        let dir = TempDir::new("exact-limit");
        std::fs::write(dir.path().join("matches.txt"), "needle\nneedle\n")
            .expect("failed to write grep test file");
        let tool = GrepTool::new(None, None, 2);

        let output = tool
            .call(GrepArgs {
                no_ignore: false,
                offset: None,
                max_results: None,
                multiline: false,
                pattern: "needle".to_string(),
                path: Some(dir.path().to_string_lossy().into_owned()),
                include: None,
                context_lines: None,
                case_insensitive: false,
                files_only: false,
                count: false,
            })
            .await
            .expect("grep failed");

        assert!(!output.contains("[truncated after"));
        assert!(output.starts_with("2 results (searched 1 files):"));
    }

    /// mini-agent-3z44m: later files that merely exist (or do not match) do
    /// not make an exactly-filled result look truncated; a later match does.
    #[tokio::test]
    async fn exact_cap_followed_by_non_matching_file_is_not_truncated() {
        let tool = GrepTool::new(None, None, 2);
        let run = |dir: &TempDir| {
            let args = GrepArgs {
                no_ignore: false,
                offset: None,
                max_results: None,
                multiline: false,
                pattern: "needle".to_string(),
                path: Some(dir.path().to_string_lossy().into_owned()),
                include: None,
                context_lines: None,
                case_insensitive: false,
                files_only: false,
                count: false,
            };
            tool.call(args)
        };
        let dir = TempDir::new("exact-limit-later-file");
        std::fs::write(dir.path().join("a.txt"), "needle\nneedle\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "nothing here\n").unwrap();
        std::fs::write(dir.path().join("c.bin"), b"\0\0needle").unwrap();
        let output = run(&dir).await.unwrap();
        assert!(!output.contains("[truncated after"), "{output}");

        std::fs::write(dir.path().join("d.txt"), "needle\n").unwrap();
        let output = run(&dir).await.unwrap();
        assert!(output.contains("[truncated after 2"), "{output}");
    }

    #[tokio::test]
    async fn truncates_long_match_lines_around_the_match_on_character_boundaries() {
        let dir = TempDir::new("long-match-line");
        let long_line = format!("{}needle{}", "α".repeat(800), "β".repeat(800));
        std::fs::write(dir.path().join("minified.js"), &long_line)
            .expect("failed to write grep test file");

        let output = GrepTool::new(None, None, 10)
            .call(GrepArgs {
                no_ignore: false,
                offset: None,
                max_results: None,
                multiline: false,
                pattern: "needle".to_string(),
                path: Some(dir.path().to_string_lossy().into_owned()),
                include: None,
                context_lines: None,
                case_insensitive: false,
                files_only: false,
                count: false,
            })
            .await
            .expect("grep failed");

        let result_line = output
            .lines()
            .find(|line| line.contains("minified.js:"))
            .expect("grep result line");
        let displayed = result_line
            .rsplit_once(":1:")
            .map(|(_, content)| content)
            .expect("path:line:content format");
        assert!(displayed.contains("needle"), "{displayed}");
        assert!(displayed.starts_with('…'), "{displayed}");
        assert!(displayed.ends_with('…'), "{displayed}");
        assert_eq!(displayed.chars().count(), MAX_OUTPUT_LINE_CHARS + 2);
        assert!(!output.contains(&long_line));
    }

    #[tokio::test]
    async fn truncates_long_context_lines_as_well_as_matches() {
        let dir = TempDir::new("long-context-line");
        let context_line = "x".repeat(1_000);
        std::fs::write(
            dir.path().join("context.txt"),
            format!("{context_line}\nneedle\n"),
        )
        .expect("failed to write grep test file");

        let output = GrepTool::new(None, None, 10)
            .call(GrepArgs {
                no_ignore: false,
                offset: None,
                max_results: None,
                multiline: false,
                pattern: "needle".to_string(),
                path: Some(dir.path().to_string_lossy().into_owned()),
                include: None,
                context_lines: Some(1),
                case_insensitive: false,
                files_only: false,
                count: false,
            })
            .await
            .expect("grep failed");

        assert!(!output.contains(&context_line));
        let context_result = output
            .lines()
            .find(|line| line.contains("context.txt:1-"))
            .expect("context result line");
        assert!(context_result.ends_with('…'), "{context_result}");
    }

    #[test]
    fn prefilter_is_disabled_for_anchored_patterns() {
        assert!(prefilter_is_line_safe("foo.*bar"));
        assert!(prefilter_is_line_safe(r"fn\s+\w+"));
        for anchored in ["^foo", "foo$", r"\Afoo", r"foo\z", r"foo\Z", "[^a]x"] {
            assert!(!prefilter_is_line_safe(anchored), "{anchored}");
        }
    }

    #[tokio::test]
    async fn prefilter_keeps_line_anchored_and_crlf_matches() {
        let dir = TempDir::new("grep-prefilter");
        std::fs::write(dir.path().join("a.txt"), "first\r\nsecond end\r\nthird\r\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "nothing here\n").unwrap();
        for (pattern, expected) in [
            ("^second", "a.txt:2:second end"),
            ("end$", "a.txt:2:second end"),
            ("second", "a.txt:2:second end"),
        ] {
            let mut args = ergonomic_args(dir.path(), None);
            args.pattern = pattern.to_string();
            let output = GrepTool::new(None, None, 10).call(args).await.unwrap();
            assert!(output.contains(expected), "{pattern}: {output}");
            assert!(!output.contains("b.txt"), "{pattern}: {output}");
        }
        let mut args = ergonomic_args(dir.path(), None);
        args.pattern = "first\\nsecond".to_string();
        let output = GrepTool::new(None, None, 10).call(args).await.unwrap();
        assert_eq!(output, "No matches found.");
    }

    #[test]
    fn description_discloses_result_and_file_size_limits() {
        let description = GrepTool::new(None, None, 37).description();
        assert!(description.contains("at most 37 result lines"));
        assert!(description.contains("500 characters"));
        assert!(description.contains("10 MiB"));
    }

    fn ergonomic_args(path: &Path, include: Option<&str>) -> GrepArgs {
        GrepArgs {
            no_ignore: false,
            offset: None,
            max_results: None,
            multiline: false,
            pattern: "needle".to_string(),
            path: Some(path.to_string_lossy().into_owned()),
            include: include.map(str::to_string),
            context_lines: None,
            case_insensitive: false,
            files_only: false,
            count: false,
        }
    }

    #[tokio::test]
    async fn empty_include_matches_omitted_and_null_for_directory_and_file() {
        let dir = TempDir::new("empty-include");
        let file = dir.path().join("match.txt");
        std::fs::write(&file, "needle\n").unwrap();
        let tool = GrepTool::new(None, None, 10);

        for path in [dir.path(), file.as_path()] {
            let omitted = serde_json::json!({ "pattern": "needle", "path": path });
            let output = tool
                .call(serde_json::from_value(omitted.clone()).unwrap())
                .await
                .unwrap();
            assert!(output.contains("match.txt:1:needle"), "{output}");

            for include in [serde_json::Value::Null, serde_json::json!("")] {
                let mut explicit = omitted.clone();
                explicit["include"] = include;
                let explicit_output = tool
                    .call(serde_json::from_value(explicit).unwrap())
                    .await
                    .unwrap();
                assert_eq!(explicit_output, output, "search path {}", path.display());
            }
        }
    }

    #[tokio::test]
    async fn path_aware_include_globs_match_root_and_nested_files() {
        let dir = TempDir::new("path-aware-include");
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("root.rs"), "Needle\n").unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "Needle\n").unwrap();
        std::fs::write(dir.path().join("src/lib.txt"), "Needle\n").unwrap();

        let mut args = ergonomic_args(dir.path(), Some("**/*.rs"));
        args.case_insensitive = true;
        let output = GrepTool::new(None, None, 10)
            .call(args)
            .await
            .unwrap()
            .replace('\\', "/");
        assert!(output.contains("root.rs"), "{output}");
        assert!(output.contains("src/lib.rs"), "{output}");
        assert!(!output.contains("lib.txt"), "{output}");

        let mut args = ergonomic_args(dir.path(), Some("src/*.rs"));
        args.case_insensitive = true;
        let output = GrepTool::new(None, None, 10)
            .call(args)
            .await
            .unwrap()
            .replace('\\', "/");
        assert!(!output.contains("root.rs"), "{output}");
        assert!(output.contains("src/lib.rs"), "{output}");
    }

    #[tokio::test]
    async fn invalid_include_glob_is_an_explicit_error() {
        let dir = TempDir::new("invalid-include");
        let error = GrepTool::new(None, None, 10)
            .call(ergonomic_args(dir.path(), Some("*.{rs,txt")))
            .await
            .expect_err("malformed glob must not become match-all")
            .to_string();
        assert!(error.contains("Invalid include glob"), "{error}");
        assert!(error.contains("unclosed brace"), "{error}");
    }

    #[tokio::test]
    async fn files_only_and_count_modes_return_compact_file_results() {
        let dir = TempDir::new("compact-modes");
        std::fs::write(dir.path().join("two.txt"), "needle\nneedle again\n").unwrap();

        let mut files_only = ergonomic_args(dir.path(), None);
        files_only.files_only = true;
        let output = GrepTool::new(None, None, 10)
            .call(files_only)
            .await
            .unwrap();
        assert_eq!(output.matches("two.txt").count(), 1, "{output}");
        assert!(!output.contains("needle again"), "{output}");

        let mut count = ergonomic_args(dir.path(), None);
        count.count = true;
        let output = GrepTool::new(None, None, 10).call(count).await.unwrap();
        assert!(
            output.lines().any(|line| line.ends_with("two.txt:2")),
            "{output}"
        );
    }

    #[tokio::test]
    async fn context_output_uses_path_colon_line_and_separators_do_not_consume_limit() {
        let dir = TempDir::new("context-format");
        std::fs::write(dir.path().join("context.txt"), "before\nneedle\nafter\n").unwrap();
        let mut args = ergonomic_args(dir.path(), None);
        args.context_lines = Some(1);

        let output = GrepTool::new(None, None, 3).call(args).await.unwrap();
        assert!(
            output
                .lines()
                .any(|line| line.contains("context.txt:1-before")),
            "{output}"
        );
        assert!(
            output
                .lines()
                .any(|line| line.contains("context.txt:2:needle")),
            "{output}"
        );
        assert!(
            output
                .lines()
                .any(|line| line.contains("context.txt:3-after")),
            "{output}"
        );
        assert!(output.starts_with("3 results"), "{output}");
    }

    fn standard_permission_with(working_dir: &Path, config: PermissionConfig) -> PermCheck {
        Arc::new(Mutex::new(
            PermissionChecker::new(
                &PermissionConfigs::from(config),
                SecurityMode::Standard,
                Some(working_dir.to_path_buf()),
                None,
            )
            .expect("valid permission test configuration"),
        ))
    }

    // mini-agent-06im2: authorising the walk root must not expose files the
    // user denied to `read`, whether the walk is bound to the workspace,
    // addressed by absolute path, or rooted outside the workspace.
    #[tokio::test]
    async fn grep_skips_files_matching_read_deny_rules() {
        let container = TempDir::new("read-deny");
        let container_path = container.path().canonicalize().unwrap();
        let workspace = container_path.join("workspace");
        let external = container_path.join("external");
        for root in [&workspace, &external] {
            std::fs::create_dir_all(root.join("config/secrets")).unwrap();
            std::fs::write(root.join("config/secrets/key.txt"), "TOKEN=hunter2\n").unwrap();
            std::fs::write(root.join("config/app.txt"), "TOKEN=public\n").unwrap();
        }
        let config = PermissionConfig {
            read: Some(ToolPerm::Granular(
                [
                    ("config/secrets/**".to_string(), Action::Deny),
                    (
                        format!("{}/config/secrets/**", external.display()),
                        Action::Deny,
                    ),
                ]
                .into(),
            )),
            external_directory: Some(
                [
                    (external.display().to_string(), Action::Allow),
                    (format!("{}/**", external.display()), Action::Allow),
                ]
                .into(),
            ),
            ..PermissionConfig::default()
        };
        let permission = standard_permission_with(&workspace, config);
        let tool = GrepTool::new(Some(permission), None, 50).with_workspace(&workspace);

        let workspace_absolute = workspace.to_string_lossy().into_owned();
        let external_absolute = external.to_string_lossy().into_owned();
        for path in [
            None,
            Some("."),
            Some("config"),
            Some(workspace_absolute.as_str()),
            Some(external_absolute.as_str()),
        ] {
            let found = tool.call(grep_args("TOKEN", path, None)).await.unwrap();
            assert!(found.contains("TOKEN=public"), "{path:?}: {found}");
            assert!(!found.contains("hunter2"), "{path:?}: {found}");
            assert!(!found.contains("key.txt"), "{path:?}: {found}");
        }

        let mut files_only = grep_args("TOKEN", None, None);
        files_only.files_only = true;
        let found = tool.call(files_only).await.unwrap();
        assert!(!found.contains("key.txt"), "{found}");

        // Searching inside the denied tree finds nothing rather than
        // leaking its contents.
        let found = tool
            .call(grep_args("TOKEN", Some("config/secrets"), None))
            .await
            .unwrap();
        assert!(!found.contains("hunter2"), "{found}");
    }

    #[tokio::test]
    async fn grep_skips_directories_matching_grep_deny_rules() {
        let workspace = TempDir::new("grep-dir-deny");
        let root = workspace.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("vendor/nested")).unwrap();
        std::fs::write(root.join("vendor/nested/lib.txt"), "MARKER vendored\n").unwrap();
        std::fs::write(root.join("main.txt"), "MARKER main\n").unwrap();
        // `vendor` names only the directory: its files are hidden solely
        // because the denied directory is pruned from the walk.
        let config = PermissionConfig {
            grep: Some(ToolPerm::Granular(
                [("vendor".to_string(), Action::Deny)].into(),
            )),
            ..PermissionConfig::default()
        };
        let tool = GrepTool::new(Some(standard_permission_with(&root, config)), None, 50)
            .with_workspace(&root);
        let found = tool.call(grep_args("MARKER", None, None)).await.unwrap();
        assert!(found.contains("MARKER main"), "{found}");
        assert!(!found.contains("vendored"), "{found}");

        // The directory itself stays denied as a search root.
        let denied = tool
            .call(grep_args("MARKER", Some("vendor"), None))
            .await
            .unwrap_err();
        assert!(denied.to_string().contains("Permission denied"), "{denied}");
    }

    // mini-agent-10dje: a regular file passed as `path` is searched on its
    // own instead of failing with `Not a directory (os error 20)`.
    #[tokio::test]
    async fn grep_searches_a_single_workspace_file_named_as_path() {
        let workspace = TempDir::new("single-file");
        let root = workspace.path().canonicalize().unwrap();
        std::fs::write(root.join(".gitignore"), "target\n.beads/\nbeads.log\n").unwrap();
        std::fs::write(root.join("other.txt"), "beads elsewhere\n").unwrap();
        let tool = GrepTool::new(Some(standard_permission(&root)), None, 50).with_workspace(&root);

        let found = tool
            .call(grep_args("beads", Some(".gitignore"), None))
            .await
            .unwrap();
        let expected_path = root.join(".gitignore").to_string_lossy().into_owned();
        assert_eq!(
            found,
            format!(
                "2 results (searched 1 files):\n{expected_path}:2:.beads/\n{expected_path}:3:beads.log"
            )
        );
        assert!(!found.contains("elsewhere"), "{found}");

        let mut count = grep_args("beads", Some("./.gitignore"), None);
        count.count = true;
        assert_eq!(
            tool.call(count).await.unwrap(),
            format!("1 matching files (searched 1 files):\n{expected_path}:2")
        );

        let mut context = grep_args("^\\.beads", Some(".gitignore"), None);
        context.context_lines = Some(1);
        assert_eq!(
            tool.call(context).await.unwrap(),
            format!(
                "3 results (searched 1 files):\n{expected_path}:1-target\n{expected_path}:2:.beads/\n{expected_path}:3-beads.log"
            )
        );

        // Include globs still filter the explicit file by its name.
        let filtered = tool
            .call(grep_args("beads", Some(".gitignore"), Some("*.rs")))
            .await
            .unwrap();
        assert_eq!(filtered, "No matches found.");
    }

    #[tokio::test]
    async fn grep_single_file_searches_ignored_file_but_keeps_size_and_binary_rules() {
        let workspace = TempDir::new("single-file-rules");
        let root = workspace.path().canonicalize().unwrap();
        std::fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(root.join("ignored.txt"), "needle ignored\n").unwrap();
        std::fs::write(root.join("binary.bin"), b"needle\0binary").unwrap();
        // A text file over the old cap, with no match: streamed, not skipped.
        std::fs::write(
            root.join("large.txt"),
            "filler line\n".repeat(MAX_SEARCH_FILE_BYTES as usize / 12 + 1),
        )
        .unwrap();
        let tool = GrepTool::new(None, None, 50).with_workspace(&root);

        // The walk skips the ignored file; naming it explicitly searches it.
        let walked = tool.call(grep_args("needle", None, None)).await.unwrap();
        assert!(!walked.contains("needle ignored"), "{walked}");
        let explicit = tool
            .call(grep_args("needle", Some("ignored.txt"), None))
            .await
            .unwrap();
        assert!(
            explicit.contains("ignored.txt:1:needle ignored"),
            "{explicit}"
        );

        // mini-agent-u790d: an explicitly named file the search cannot
        // inspect is an error naming the limit, never "No matches found.".
        // Large text is streamed; multiline needs the whole file.
        let streamed = tool
            .call(grep_args("needle", Some("large.txt"), None))
            .await
            .unwrap();
        assert_eq!(streamed, "No matches found.");
        let mut multiline = grep_args("needle", Some("large.txt"), None);
        multiline.multiline = true;
        let large = tool.call(multiline).await.unwrap_err().to_string();
        assert!(
            large.contains("multiline needs the whole file in memory; retry without multiline"),
            "{large}"
        );
        let binary = tool
            .call(grep_args("needle", Some("binary.bin"), None))
            .await
            .unwrap_err()
            .to_string();
        assert!(binary.contains("looks binary"), "{binary}");

        // A directory search reports what it skipped in a footer.
        assert!(
            walked.contains("[skipped 1 files not searched: 1 binary (NUL byte in the first 8 KiB, not BOM-marked UTF-16);"),
            "{walked}"
        );
        let none = tool
            .call(grep_args("absent-token", None, None))
            .await
            .unwrap();
        assert!(
            none.starts_with("No matches found.\n[skipped 1 files"),
            "{none}"
        );
    }

    #[tokio::test]
    async fn grep_searches_a_single_external_file_by_absolute_path() {
        let directory = TempDir::new("single-external");
        let root = directory.path().canonicalize().unwrap();
        let file = root.join("notes.md");
        std::fs::write(&file, "alpha\nneedle one\nbeta\nneedle two\n").unwrap();
        std::fs::write(root.join("sibling.md"), "needle sibling\n").unwrap();
        let file_arg = file.to_string_lossy().into_owned();

        let found = GrepTool::new(None, None, 50)
            .call(grep_args("needle", Some(&file_arg), None))
            .await
            .unwrap();
        assert_eq!(
            found,
            format!(
                "2 results (searched 1 files):\n{file_arg}:2:needle one\n{file_arg}:4:needle two"
            )
        );

        // The external file goes through the same path permission prompt as
        // an external directory root, keyed by its canonical path.
        let permission = standard_permission(Path::new(env!("CARGO_MANIFEST_DIR")));
        let denied = call_answering_path_permission(
            permission,
            grep_args("needle", Some(&file_arg), None),
            &file,
            UserDecision::Deny,
        )
        .await
        .unwrap_err();
        assert!(denied.to_string().contains("denied"), "{denied}");
    }

    #[tokio::test]
    async fn grep_single_file_honors_read_and_grep_deny_rules() {
        let workspace = TempDir::new("single-file-deny");
        let root = workspace.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("config/secrets")).unwrap();
        std::fs::create_dir_all(root.join("vendor/nested")).unwrap();
        std::fs::write(root.join("config/secrets/key.txt"), "TOKEN=hunter2\n").unwrap();
        std::fs::write(root.join("vendor/nested/lib.txt"), "TOKEN=vendored\n").unwrap();
        std::fs::write(root.join("config/app.txt"), "TOKEN=public\n").unwrap();
        let config = PermissionConfig {
            read: Some(ToolPerm::Granular(
                [("config/secrets/**".to_string(), Action::Deny)].into(),
            )),
            grep: Some(ToolPerm::Granular(
                [("vendor".to_string(), Action::Deny)].into(),
            )),
            ..PermissionConfig::default()
        };
        let tool = GrepTool::new(Some(standard_permission_with(&root, config)), None, 50)
            .with_workspace(&root);

        let allowed = tool
            .call(grep_args("TOKEN", Some("config/app.txt"), None))
            .await
            .unwrap();
        assert!(allowed.contains("TOKEN=public"), "{allowed}");

        let absolute_secret = root
            .join("config/secrets/key.txt")
            .to_string_lossy()
            .into_owned();
        for path in [
            "config/secrets/key.txt",
            absolute_secret.as_str(),
            "vendor/nested/lib.txt",
        ] {
            let denied = tool
                .call(grep_args("TOKEN", Some(path), None))
                .await
                .unwrap_err()
                .to_string();
            assert!(denied.contains("Permission denied"), "{path}: {denied}");
            assert!(!denied.contains("hunter2"), "{path}: {denied}");
            assert!(!denied.contains("vendored"), "{path}: {denied}");
        }
    }

    /// 200000 lines of 64 bytes (12.8 MB, above the in-memory cap) with `needle` on each of
    /// `needle_lines` (1-based).
    fn write_big_log(path: &Path, needle_lines: &[usize]) {
        use std::io::Write;
        let mut out = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
        for number in 1..=200_000_usize {
            let tag = if needle_lines.contains(&number) {
                "needle"
            } else {
                "filler"
            };
            writeln!(out, "{number:07} {tag} {}", "x".repeat(64 - 17)).unwrap();
        }
        out.flush().unwrap();
        assert!(std::fs::metadata(path).unwrap().len() > MAX_SEARCH_FILE_BYTES);
    }

    #[tokio::test]
    async fn grep_skips_a_leading_utf8_bom_in_buffered_and_streamed_files() {
        use std::io::Write;

        let workspace = TempDir::new("grep-utf8-bom");
        let root = workspace.path().canonicalize().unwrap();
        let source = "\u{feff}needle\n\u{feff}needle\n";
        std::fs::write(root.join("small.txt"), source).unwrap();
        let mut large = std::fs::File::create(root.join("large.txt")).unwrap();
        large.write_all(source.as_bytes()).unwrap();
        let block = format!("{}\n", "x".repeat(4095)).repeat(16);
        for _ in 0..=MAX_SEARCH_FILE_BYTES / block.len() as u64 {
            large.write_all(block.as_bytes()).unwrap();
        }
        drop(large);

        let tool = GrepTool::new(None, None, 50).with_workspace(&root);
        for name in ["small.txt", "large.txt"] {
            let first = tool
                .call(grep_args("^needle$", Some(name), None))
                .await
                .unwrap();
            assert!(first.contains(&format!("{name}:1:needle")), "{first}");
            assert!(!first.contains(&format!("{name}:2:")), "{first}");

            let interior = tool
                .call(grep_args("^\u{feff}needle$", Some(name), None))
                .await
                .unwrap();
            assert!(
                interior.contains(&format!("{name}:2:\u{feff}needle")),
                "{interior}"
            );
            assert!(!interior.contains(&format!("{name}:1:")), "{interior}");
        }
    }

    #[tokio::test]
    async fn grep_streams_single_file_over_the_old_cap() {
        let workspace = TempDir::new("stream-big");
        let root = workspace.path().canonicalize().unwrap();
        write_big_log(&root.join("big.log"), &[190_000]);
        let tool = GrepTool::new(None, None, 50).with_workspace(&root);

        let output = tool
            .call(grep_args("needle", Some("big.log"), None))
            .await
            .unwrap();
        assert!(output.contains("big.log:190000:0190000 needle"), "{output}");
        assert!(!output.contains("larger than"), "{output}");

        // Directory walks stream too, and the other modes agree.
        let mut count = grep_args("needle", None, None);
        count.count = true;
        let counted = tool.call(count).await.unwrap();
        assert!(counted.contains("big.log:1"), "{counted}");
        let mut files = grep_args("needle", None, None);
        files.files_only = true;
        let listed = tool.call(files).await.unwrap();
        assert!(listed.contains("big.log"), "{listed}");
        assert_eq!(
            tool.call(grep_args("absent-token", Some("big.log"), None))
                .await
                .unwrap(),
            "No matches found."
        );
    }

    #[tokio::test]
    async fn grep_streaming_honours_context_and_max_results() {
        let workspace = TempDir::new("stream-context");
        let root = workspace.path().canonicalize().unwrap();
        write_big_log(&root.join("big.log"), &[150_000, 150_002, 190_000]);
        let tool = GrepTool::new(None, None, 50).with_workspace(&root);

        let mut args = grep_args("needle", Some("big.log"), None);
        args.context_lines = Some(1);
        let output = tool.call(args).await.unwrap();
        let lines: Vec<&str> = output.lines().collect();
        let position = |needle: &str| lines.iter().position(|line| line.contains(needle));
        for expected in [
            "big.log:149999-",
            "big.log:150000:",
            "big.log:150001-",
            "big.log:150002:",
            "big.log:150003-",
            "big.log:189999-",
            "big.log:190000:",
            "big.log:190001-",
        ] {
            assert!(position(expected).is_some(), "{expected} in {output}");
        }
        // Overlapping context windows merge; distant ones are separated.
        assert_eq!(
            lines.iter().filter(|line| **line == "--").count(),
            1,
            "{output}"
        );
        assert!(position("big.log:150003-") < position("--"));

        let mut capped = grep_args("needle", Some("big.log"), None);
        capped.max_results = Some(2);
        let truncated = tool.call(capped).await.unwrap();
        assert!(truncated.contains("150000:"), "{truncated}");
        assert!(truncated.contains("150002:"), "{truncated}");
        assert!(!truncated.contains("190000:"), "{truncated}");
        assert!(truncated.contains("[truncated after 2"), "{truncated}");

        let mut paged = grep_args("needle", Some("big.log"), None);
        paged.offset = Some(2);
        let rest = tool.call(paged).await.unwrap();
        assert!(
            rest.contains("190000:") && !rest.contains("150000:"),
            "{rest}"
        );
    }

    #[tokio::test]
    async fn grep_large_file_multiline_is_refused_with_explanation() {
        let workspace = TempDir::new("stream-multiline");
        let root = workspace.path().canonicalize().unwrap();
        write_big_log(&root.join("big.log"), &[10]);
        let tool = GrepTool::new(None, None, 50).with_workspace(&root);
        let mut args = grep_args("needle", Some("big.log"), None);
        args.multiline = true;
        let error = tool.call(args).await.unwrap_err().to_string();
        assert!(
            error.contains("multiline needs the whole file in memory; retry without multiline"),
            "{error}"
        );
    }

    #[test]
    fn grep_large_file_respects_search_max_bytes() {
        let workspace = TempDir::new("stream-budget");
        let root = workspace.path().canonicalize().unwrap();
        let path = root.join("big.log");
        write_big_log(&path, &[100, 190_000]);
        let options = GrepSearchOptions {
            max_results: 50,
            offset: 0,
            context: 0,
            files_only: false,
            count: false,
            multiline: false,
        };
        let mut search = GrepSearch::new(Regex::new("needle").unwrap(), None, options);
        search.remaining_bytes = 1024 * 1024;
        let entry = bound_regular_file(&path, std::fs::File::open(&path).unwrap()).unwrap();
        assert!(search.visit(entry, &root).is_break());
        assert!(search.work_limit_hit);
        assert_eq!(search.stop_path.as_deref(), Some(path.as_path()));
        // The prefix that fit in the budget is searched; nothing past it is.
        assert!(search.results.iter().any(|line| line.contains(":100:")));
        assert!(!search.results.iter().any(|line| line.contains(":190000:")));
    }

    #[test]
    fn grep_streaming_searches_each_budgeted_byte_once() {
        use std::io::Write;

        let workspace = TempDir::new("stream-sniff-budget");
        let root = workspace.path().canonicalize().unwrap();
        let path = root.join("big.log");
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(b"needle\nneedle is a longer line\n")
            .unwrap();
        file.set_len(MAX_SEARCH_FILE_BYTES + 1).unwrap();
        drop(file);

        let options = GrepSearchOptions {
            max_results: 50,
            offset: 0,
            context: 0,
            files_only: false,
            count: false,
            multiline: false,
        };
        let mut search = GrepSearch::new(Regex::new("^needle$").unwrap(), None, options);
        // Shorter than the sniff window. Contains the first whole line and
        // enough of the second to look like a match if treated as EOF.
        search.remaining_bytes = b"needle\nneedle".len() as u64;
        let entry = bound_regular_file(&path, std::fs::File::open(&path).unwrap()).unwrap();
        assert!(search.visit(entry, &root).is_break());
        assert!(search.work_limit_hit);
        assert_eq!(search.remaining_bytes, 0);
        assert_eq!(search.results, [format!("{}:1:needle", path.display())]);
    }

    #[tokio::test]
    async fn grep_streaming_reports_long_lines_without_matching_their_clipped_prefix() {
        use std::io::Write;

        let workspace = TempDir::new("stream-long-line");
        let root = workspace.path().canonicalize().unwrap();
        let path = root.join("big.log");
        let mut file = std::fs::File::create(&path).unwrap();
        let chunk = [b'x'; 8192];
        for _ in 0..MAX_SEARCH_FILE_BYTES / chunk.len() as u64 {
            file.write_all(&chunk).unwrap();
        }
        file.write_all(b"tail\nneedle\n").unwrap();
        drop(file);

        let tool = GrepTool::new(None, None, 50).with_workspace(&root);
        let shown = tool
            .call(grep_args("x$|needle", Some("big.log"), None))
            .await
            .unwrap();
        assert!(shown.contains("big.log:2:needle"), "{shown}");
        assert!(!shown.contains("big.log:1:"), "{shown}");
        assert!(shown.contains("skipped 1 overlong lines"), "{shown}");
    }

    #[test]
    fn grep_streaming_preserves_a_literal_carriage_return_at_eof() {
        let workspace = TempDir::new("stream-final-cr");
        let root = workspace.path().canonicalize().unwrap();
        let path = root.join("log.txt");
        std::fs::write(&path, b"record\r\nrecord\r").unwrap();
        let options = GrepSearchOptions {
            max_results: 50,
            offset: 0,
            context: 0,
            files_only: false,
            count: false,
            multiline: false,
        };
        for (pattern, expected_line) in [(r"^record$", 1), (r"^record\r$", 2)] {
            let mut search = GrepSearch::new(Regex::new(pattern).unwrap(), None, options);
            let entry = bound_regular_file(&path, std::fs::File::open(&path).unwrap()).unwrap();
            assert!(search.visit_streaming(entry, false).is_continue());
            assert_eq!(search.results.len(), 1);
            assert!(search.results[0].contains(&format!(":{expected_line}:record")));
        }
    }

    #[test]
    fn grep_distinguishes_exact_eof_from_budget_truncation() {
        let workspace = TempDir::new("stream-exact-eof");
        let root = workspace.path().canonicalize().unwrap();
        let path = root.join("log.txt");
        let options = GrepSearchOptions {
            max_results: 50,
            offset: 0,
            context: 0,
            files_only: false,
            count: false,
            multiline: false,
        };
        let needle = Regex::new("^needle$").unwrap();
        for (contents, budget, work_limit_hit, streaming_matches, in_memory_matches) in [
            ("", 0, false, 0, 0),
            ("needle", 6, false, 1, 1),
            ("needle\n", 7, false, 1, 1),
            ("needle suffix\n", 6, true, 0, 0),
            ("needle\nnext line", 7, true, 1, 0),
        ] {
            std::fs::write(&path, contents).unwrap();
            for (streaming, matches) in [(false, in_memory_matches), (true, streaming_matches)] {
                let mut search = GrepSearch::new(needle.clone(), None, options);
                search.remaining_bytes = budget;
                let entry = bound_regular_file(&path, std::fs::File::open(&path).unwrap()).unwrap();
                let flow = if streaming {
                    search.visit_streaming(entry, false)
                } else {
                    search.visit(entry, &root)
                };
                assert_eq!(
                    search.remaining_bytes, 0,
                    "{contents:?}, streaming={streaming}"
                );
                assert_eq!(
                    flow.is_break(),
                    work_limit_hit,
                    "{contents:?}, streaming={streaming}"
                );
                assert_eq!(
                    search.work_limit_hit, work_limit_hit,
                    "{contents:?}, streaming={streaming}"
                );
                assert_eq!(
                    search.results.len(),
                    matches,
                    "{contents:?}, streaming={streaming}"
                );
            }
        }
    }
}

#[cfg(test)]
mod discovery_root_deny_tests {
    use super::*;
    use crate::permission::checker::PermissionChecker;
    use crate::permission::{Action, PermissionConfig, PermissionConfigs, SecurityMode, ToolPerm};
    use std::sync::{Arc, Mutex};

    fn fixture_permission(root: &std::path::Path) -> crate::agent::tools::PermCheck {
        let config = PermissionConfigs::from(PermissionConfig {
            read: Some(ToolPerm::Granular(
                [("private".to_owned(), Action::Deny)].into(),
            )),
            ..PermissionConfig::default()
        });
        Arc::new(Mutex::new(
            PermissionChecker::new(
                &config,
                SecurityMode::Standard,
                Some(root.to_path_buf()),
                None,
            )
            .unwrap(),
        ))
    }

    #[tokio::test]
    async fn explicit_directory_must_not_bypass_pruned_read_deny() {
        let root = crate::tests::OwnedTestDirectory::new("continuation-denied-root");
        std::fs::create_dir_all(root.path().join("private/sub")).unwrap();
        std::fs::write(root.path().join("private/sub/data.txt"), "fixture-needle\n").unwrap();
        std::fs::write(root.path().join("public.txt"), "fixture-needle\n").unwrap();
        let tool = GrepTool::new(Some(fixture_permission(root.path())), None, 100)
            .with_workspace(root.path());
        let args = |path: &str| {
            serde_json::from_value::<crate::agent::tools::GrepArgs>(
                serde_json::json!({"pattern":"fixture-needle", "path":path}),
            )
            .unwrap()
        };
        let control = tool.call(args(".")).await.unwrap();
        assert!(
            control.contains("public.txt:"),
            "allowed sibling disappeared: {control}"
        );
        assert!(
            !control.contains("data.txt:"),
            "root search must prune the read-denied directory: {control}"
        );
        let paths = [
            "private".to_owned(),
            "private/sub".to_owned(),
            root.path().join("private").to_string_lossy().into_owned(),
            root.path()
                .join("private/sub")
                .to_string_lossy()
                .into_owned(),
        ];
        for path in &paths {
            match tool.call(args(path)).await {
                Err(_) => {}
                Ok(output) => assert!(
                    !output.contains("data.txt:"),
                    "explicit directory bypassed the same read deny: {output}"
                ),
            }
        }
    }
    #[tokio::test]
    async fn find_and_list_explicit_directory_obey_pruned_read_deny() {
        use crate::agent::tools::{FindFilesArgs, FindFilesTool, ListDirArgs, ListDirTool};
        let root = crate::tests::OwnedTestDirectory::new("continuation-denied-metadata-root");
        std::fs::create_dir_all(root.path().join("private/sub")).unwrap();
        std::fs::write(root.path().join("private/sub/data.txt"), "fixture-needle\n").unwrap();
        std::fs::write(root.path().join("public.txt"), "fixture-needle\n").unwrap();
        let permission = fixture_permission(root.path());
        let find =
            FindFilesTool::new(Some(permission.clone()), None, 100).with_workspace(root.path());
        let list = ListDirTool::new(Some(permission), None, Some(100)).with_workspace(root.path());
        let find_args = |path: &str| {
            serde_json::from_value::<FindFilesArgs>(
                serde_json::json!({"pattern":"data.txt", "path":path}),
            )
            .unwrap()
        };
        let list_args = |path: &str| {
            serde_json::from_value::<ListDirArgs>(serde_json::json!({"path":path, "depth":3}))
                .unwrap()
        };
        let find_control = find.call(find_args(".")).await.unwrap();
        let list_control = list.call(list_args(".")).await.unwrap();
        assert!(!find_control.contains("data.txt"), "{find_control}");
        assert!(!list_control.contains("data.txt"), "{list_control}");
        assert!(list_control.contains("public.txt"), "{list_control}");
        let paths = [
            "private".to_owned(),
            "private/sub".to_owned(),
            root.path().join("private").to_string_lossy().into_owned(),
            root.path()
                .join("private/sub")
                .to_string_lossy()
                .into_owned(),
        ];
        for path in &paths {
            if let Ok(output) = find.call(find_args(path)).await {
                assert!(
                    !output.contains("data.txt"),
                    "find_files explicit-root bypass: {output}"
                );
            }
            if let Ok(output) = list.call(list_args(path)).await {
                assert!(
                    !output.contains("data.txt"),
                    "list_dir explicit-root bypass: {output}"
                );
            }
        }
    }
}
