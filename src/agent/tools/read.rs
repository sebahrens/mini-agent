use std::path::Path;

use rig::tool::Tool;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};

use crate::agent::tools::crc::{Crc32, crc32_hex};
use crate::agent::tools::{
    AskSender, PermCheck, ReadArgs, ReadTracker, ToolError, check_perm_bound_path,
    check_perm_canonicalized_path, edit_system,
};
use crate::config::types::EditSystem;

const DEFAULT_MAX_TEXT_SIZE: u64 = 1024 * 1024;

/// Characters of the tool-result backstop reserved for the file header,
/// coaching and continuation notices around a line-mode excerpt.
pub(crate) const READ_RESULT_RESERVE_CHARS: usize = 2_000;
/// Approximate per-line rendering overhead (line number, tag, separator)
/// counted against the character budget.
const READ_LINE_OVERHEAD_CHARS: usize = 20;

/// Number of Unicode scalar values in a valid UTF-8 byte slice, counted
/// without decoding (continuation bytes are skipped).
fn utf8_chars(bytes: &[u8]) -> usize {
    bytes.iter().filter(|byte| (**byte & 0xC0) != 0x80).count()
}

/// Render one selected line, clipping it to `width` characters with a marker
/// that names the exact `character_offset` of the first omitted character.
/// `start_char` is the 1-indexed file character offset of the line's start.
fn clip_line(
    line: &str,
    width: usize,
    line_num: usize,
    start_char: usize,
) -> std::borrow::Cow<'_, str> {
    let Some((cut, _)) = line.char_indices().nth(width) else {
        return std::borrow::Cow::Borrowed(line);
    };
    let total = line.chars().count();
    std::borrow::Cow::Owned(format!(
        "{} … [line {line_num} truncated: {total} chars, showing {width}; continue with character_offset={}]",
        &line[..cut],
        start_char.saturating_add(width)
    ))
}

/// Characters a selected line contributes to the rendered excerpt.
fn clipped_line_chars(line_chars: usize, width: usize) -> usize {
    if line_chars > width {
        width.saturating_add(120)
    } else {
        line_chars
    }
    .saturating_add(READ_LINE_OVERHEAD_CHARS)
}

/// Feed one already-validated slice of line content to the whole-file CRC and,
/// when the line is inside the requested window, to the retained excerpt.
fn absorb(
    chunk: &[u8],
    hashedit: bool,
    file_crc: &mut Crc32,
    selected: bool,
    retained: &mut Vec<u8>,
) {
    if chunk.is_empty() {
        return;
    }
    if hashedit {
        file_crc.update(chunk);
    }
    if selected {
        retained.extend_from_slice(chunk);
    }
}

/// Upper bound for the streaming read buffer.
const READ_BUFFER_BYTES: usize = 256 * 1024;

fn not_utf8(path: &str) -> ToolError {
    ToolError::Msg(format!(
        "Cannot read '{path}' as text because it is not valid UTF-8. Use the shell tool with `strings`, `xxd`, or another binary-aware command to inspect it."
    ))
}

/// The first bytes of a file that sniff as binary, as in grep: a NUL byte in
/// the first 8 KiB of a file without a UTF-16 BOM.
const NUL_SNIFF_BYTES: u64 = 8192;

fn binary_nul(path: &str, utf16_like: bool) -> ToolError {
    if utf16_like {
        ToolError::Msg(format!(
            "Cannot read '{path}' as text: it contains NUL bytes in a pattern typical of UTF-16 text without a byte-order mark. Convert it first (for example `iconv -f UTF-16LE -t UTF-8`) with the shell tool."
        ))
    } else {
        ToolError::Msg(format!(
            "Cannot read '{path}' as text: it contains NUL bytes, so it looks like a binary file. Use the shell tool with `strings`, `xxd`, or another binary-aware command to inspect it."
        ))
    }
}

fn excerpt_cap_exceeded(cap: u64) -> ToolError {
    ToolError::Msg(format!(
        "Requested text window exceeds the {cap} byte read output cap. Re-call with a smaller limit or narrower offset/limit range; for very long lines, use character_offset/character_limit to select bounded Unicode characters. For non-text data use a binary-aware tool."
    ))
}

/// Incremental UTF-8 validation across chunk boundaries. Only the bytes of a
/// possibly incomplete trailing sequence are retained, so validation costs no
/// memory proportional to the line or the file.
#[derive(Default)]
struct Utf8Stream {
    pending: [u8; 4],
    pending_len: usize,
}

impl Utf8Stream {
    fn push(&mut self, mut bytes: &[u8]) -> bool {
        while self.pending_len > 0 {
            if bytes.is_empty() {
                return true;
            }
            if self.pending_len == self.pending.len() {
                return false;
            }
            self.pending[self.pending_len] = bytes[0];
            self.pending_len += 1;
            bytes = &bytes[1..];
            match std::str::from_utf8(&self.pending[..self.pending_len]) {
                Ok(_) => self.pending_len = 0,
                Err(error) if error.error_len().is_none() => {}
                Err(_) => return false,
            }
        }
        match std::str::from_utf8(bytes) {
            Ok(_) => true,
            Err(error) if error.error_len().is_some() => false,
            Err(error) => {
                let tail = &bytes[error.valid_up_to()..];
                if tail.len() > self.pending.len() {
                    return false;
                }
                self.pending[..tail.len()].copy_from_slice(tail);
                self.pending_len = tail.len();
                true
            }
        }
    }

    /// Whether the stream ended on a complete sequence.
    fn finish(&self) -> bool {
        self.pending_len == 0
    }
}

pub struct ReadTool {
    pub permission: Option<PermCheck>,
    pub ask_tx: Option<AskSender>,
    pub max_text_file_size: u64,
    pub max_lines: u64,
    workspace: Option<std::sync::Arc<crate::paths::WorkspaceBinding>>,
    read_tracker: ReadTracker,
    #[cfg(feature = "lsp")]
    lsp: Option<crate::extras::lsp::LspManager>,
}

impl ReadTool {
    /// Start the language server for files this tool reads, so the first edit
    /// does not pay for its handshake.
    #[cfg(feature = "lsp")]
    pub(crate) fn with_lsp(mut self, lsp: Option<crate::extras::lsp::LspManager>) -> Self {
        self.lsp = lsp;
        self
    }

    #[cfg(test)]
    pub fn new(
        permission: Option<PermCheck>,
        ask_tx: Option<AskSender>,
        max_text_file_size: Option<u64>,
        max_lines: u64,
    ) -> Self {
        Self::new_with_tracker(
            permission,
            ask_tx,
            max_text_file_size,
            max_lines,
            ReadTracker::new(true),
        )
    }

    pub(crate) fn new_with_tracker(
        permission: Option<PermCheck>,
        ask_tx: Option<AskSender>,
        max_text_file_size: Option<u64>,
        max_lines: u64,
        read_tracker: ReadTracker,
    ) -> Self {
        ReadTool {
            permission,
            ask_tx,
            max_text_file_size: max_text_file_size.unwrap_or(DEFAULT_MAX_TEXT_SIZE),
            max_lines,
            workspace: None,
            read_tracker,
            #[cfg(feature = "lsp")]
            lsp: None,
        }
    }

    #[cfg(test)]
    pub fn with_workspace_root(mut self, root: std::path::PathBuf) -> Self {
        self.workspace = Some(crate::agent::tools::capture_workspace_binding(root));
        self
    }

    #[cfg(test)]
    pub(crate) fn with_workspace(self, root: impl Into<std::path::PathBuf>) -> Self {
        self.with_workspace_root(root.into())
    }

    pub(crate) fn with_workspace_binding(
        mut self,
        workspace: std::sync::Arc<crate::paths::WorkspaceBinding>,
    ) -> Self {
        self.workspace = Some(workspace);
        self
    }
}

impl Tool for ReadTool {
    const NAME: &'static str = "read";

    type Error = ToolError;
    type Args = ReadArgs;
    type Output = String;

    fn description(&self) -> String {
        let text = match edit_system() {
            EditSystem::Similarity => format!(
                "Read a UTF-8 text file with right-aligned 'N| content' line numbers. Defaults to the first {} lines. Files larger than {} bytes require an explicit offset or limit; the selected text must fit within that byte cap. Use a smaller line window for large files.",
                self.max_lines, self.max_text_file_size
            ),
            EditSystem::Hashedit => format!(
                "Read a UTF-8 text file with CRC-32 tagged lines for tag-based editing. Each line is prefixed with 'N|TAG' where TAG is an 8-char hex CRC-32 of the line content. Use these tags with the edit tool for CAS-guarded edits. Defaults to the first {} lines. Files larger than {} bytes require an explicit offset or limit; the selected text must fit within that byte cap.",
                self.max_lines, self.max_text_file_size
            ),
        };
        // Image and PDF-document delivery exists only in multimodal builds.
        #[cfg(feature = "multimodal")]
        let image_note = "PNG, JPEG, GIF and WebP images are returned as image blocks when the captured model/transport supports them (images over 5 MiB, 8000 px per side, 2000 px on the long edge or 1 MiB are downscaled to at most 2000 px and re-encoded, and the summary names both sizes; pass full_resolution:true to keep the original pixels); line offset/limit do not apply and an image read never authorizes a text overwrite. ";
        #[cfg(not(feature = "multimodal"))]
        let image_note = "";
        #[cfg(feature = "multimodal")]
        let pdf_media_note = "pages without a text layer that paint images (scans) come back as image blocks, at most 4 per call and only when the captured model accepts images (the result maps image N to its page and names the pages to continue with); otherwise they are reported as scanned. Pages that have text but also paint figures say so; pass visual:true with pages to attach those pages as images or a document as well. When the captured transport and model take PDF documents (Anthropic, OpenAI Responses, Gemini; catalogued vision models only) all pages without a text layer, scans and vector figures alike, come back instead as one PDF document block holding only those pages, with the text mapping document pages to source pages (documents over 6 MiB, encrypted files or failed extraction fall back to page images).";
        #[cfg(not(feature = "multimodal"))]
        let pdf_media_note = "pages without a text layer are reported as scanned.";
        format!(
            "{text} One result is bounded by a {} character budget; a longer line-mode read stops early and names the next offset. Lines longer than {} characters are clipped with a marker naming the character_offset that continues them (hashedit tags still cover the full line). For very long lines or tool-output spills, use character_offset/character_limit (1-indexed Unicode characters, not bytes or lines); do not combine with line offset/limit. {}.ipynb files default to bounded virtual cell views showing source, stream text, text/plain results and error tracebacks (outputs at most 4 KiB per output cell and the whole view at most 64 KiB, so choose offset/limit to reach later cells; PNG and JPEG outputs of the cells in the window come back as at most 4 image blocks mapped by a line such as 'image 2 = cell 7 output 1' when the model accepts images; other rich outputs are labelled by mime type); offset/limit then address virtual lines. Set raw_notebook:true for raw JSON, raw CRC tags or full-overwrite authorization. PDF files return their extracted text layer with page markers; select pages with pages (at most 20 per call, required above 20 pages); {}",
            super::limits::current().max_result_chars,
            super::limits::current().max_read_line_chars,
            image_note,
            pdf_media_note
        )
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path to the file (relative or absolute)" },
                "offset": { "type": "integer", "description": "Line number to start from (1-indexed)" },
                "limit": { "type": "integer", "minimum": 1, "description": "Maximum number of lines to read" },
                "character_offset": { "type": "integer", "minimum": 1, "description": "1-indexed Unicode character offset for a bounded text slice, including inside very long lines. Cannot combine with line offset/limit." },
                "character_limit": { "type": "integer", "minimum": 1, "description": "Maximum Unicode characters for a text slice (default 16000); output byte cap still applies. Partial slices never authorize a text overwrite." },
                "pages": { "type": "string", "description": "PDF only: 1-indexed pages to extract, e.g. \"1-5\" or \"2,4,7-9\" (at most 20 per call; required for PDFs over 20 pages)" },
                "visual": { "type": "boolean", "description": "PDF only: also attach the selected pages as images or a document even when they have a text layer, to see figures, charts and image-only tables (within the 20-page and 4-image limits)", "default": false },
                "full_resolution": { "type": "boolean", "description": "Images only: keep the original pixels instead of downscaling to at most 2000 px / about 1 MiB", "default": false },
                "raw_notebook": { "type": "boolean", "description": "For .ipynb: read raw JSON instead of virtual cell/source/output lines; required for raw hashedit or full-file overwrite authorization", "default": false }
            },
            "required": ["path"]
        })
    }

    async fn call(&self, args: ReadArgs) -> Result<String, ToolError> {
        self.call_with_extensions(args, &rig::tool::ToolCallExtensions::new())
            .await
    }
    async fn call_with_extensions(
        &self,
        args: ReadArgs,
        extensions: &rig::tool::ToolCallExtensions,
    ) -> Result<String, ToolError> {
        Ok(self.call_structured(args, extensions).await?.output)
    }
    async fn call_structured(
        &self,
        args: ReadArgs,
        extensions: &rig::tool::ToolCallExtensions,
    ) -> Result<rig::tool::ToolReturn<String>, ToolError> {
        let mut notice = None;
        #[cfg(feature = "multimodal")]
        let mut image = None;
        #[cfg(feature = "lsp")]
        let prewarm_path = args.path.clone();
        let output = self
            .read_inner(
                args,
                extensions,
                &mut notice,
                #[cfg(feature = "multimodal")]
                &mut image,
            )
            .await?;
        #[cfg(feature = "lsp")]
        if let (Some(lsp), Some(workspace)) = (&self.lsp, &self.workspace) {
            lsp.prewarm(&workspace.root().join(&prewarm_path)).await;
        }
        #[cfg(feature = "multimodal")]
        let notice = notice.map(|notice| {
            if image.is_some() {
                notice.for_image_result()
            } else {
                notice
            }
        });
        let result = match notice {
            Some(notice) => notice.read_result(output),
            None => rig::tool::ToolReturn::success(output),
        };
        #[cfg(feature = "multimodal")]
        let result = if let Some(image) = image {
            rig::tool::ToolReturn {
                output: image.output(&result.output),
                ..result
            }
        } else {
            result
        };
        Ok(result)
    }
}

/// Inspect an image and downscale it when it exceeds the size limits.
#[cfg(feature = "multimodal")]
async fn fit_for_model(
    bytes: Vec<u8>,
    full_resolution: bool,
) -> Result<(Vec<u8>, super::read_image::ImageMetadata, Option<String>), ToolError> {
    match super::read_image::inspect(&bytes) {
        Ok(Some(info)) => {
            // Within the hard limits: still shrink what exceeds the useful
            // resolution, unless the caller asked for the pixels.
            if full_resolution
                || !super::image_fit::exceeds_target(
                    info.format,
                    info.width,
                    info.height,
                    info.bytes,
                )
            {
                return Ok((bytes, info, None));
            }
            let fitted = crate::agent::runner::spawn_blocking_scoped({
                let bytes = bytes.clone();
                move || super::image_fit::fit_to_target(&bytes)
            })
            .await
            .map_err(|_| ToolError::Msg("Image resize job failed".into()))?;
            match fitted {
                Some(fitted) => {
                    let note = format!(
                        "{}; pass full_resolution:true to keep the original pixels",
                        fitted.note()
                    );
                    match super::read_image::inspect(&fitted.data) {
                        Ok(Some(info)) => Ok((fitted.data, info, Some(note))),
                        _ => Ok((bytes, info, None)),
                    }
                }
                None => Ok((bytes, info, None)),
            }
        }
        Ok(None) => Err(ToolError::Msg(
            "Image signature changed during the read".into(),
        )),
        Err(_) => {
            let fitted = crate::agent::runner::spawn_blocking_scoped(move || {
                super::image_fit::fit(
                    &bytes,
                    super::read_image::MAX_IMAGE_BYTES,
                    super::read_image::MAX_IMAGE_SIDE,
                )
            })
            .await
            .map_err(|_| ToolError::Msg("Image resize job failed".into()))?
            .map_err(ToolError::Msg)?;
            let note = fitted.note();
            let info = super::read_image::inspect(&fitted.data)
                .map_err(|message| ToolError::Msg(message.into()))?
                .ok_or_else(|| ToolError::Msg("Resized image is invalid".into()))?;
            Ok((fitted.data, info, Some(note)))
        }
    }
}

impl ReadTool {
    /// The connected client's text for a workspace-bound regular file, when the
    /// client file seam is open and the client has the file. Called only after
    /// the authority checks; `None` means read the file from disk.
    async fn client_text(
        &self,
        workspace: Option<&std::sync::Arc<crate::paths::WorkspaceBinding>>,
        relative: &Path,
        metadata: &std::fs::Metadata,
    ) -> Option<String> {
        let client = self.read_tracker.client_fs.as_ref()?;
        let workspace = workspace?;
        if !metadata.is_file() {
            return None;
        }
        super::client_fs::read_client_text(
            client,
            &super::client_fs::client_path(workspace, relative),
        )
        .await
    }

    async fn read_inner(
        &self,
        args: ReadArgs,
        extensions: &rig::tool::ToolCallExtensions,
        notice: &mut Option<crate::context::instructions::ContextNotice>,
        #[cfg(feature = "multimodal")] image: &mut Option<super::read_image::ImageRead>,
    ) -> Result<String, ToolError> {
        let notebook_view =
            !args.raw_notebook && super::notebook::is_notebook(Path::new(&args.path));
        let character_window = args.character_offset.is_some() || args.character_limit.is_some();
        if character_window
            && (args.offset.is_some()
                || args.limit.is_some()
                || notebook_view
                || args.character_offset == Some(0)
                || args.character_limit == Some(0))
        {
            return Err(ToolError::Msg("Character reads require positive character_offset/character_limit, cannot combine with line offset/limit, and require raw_notebook:true for notebook JSON".into()));
        }
        let limit = args.limit.unwrap_or(self.max_lines as usize);
        let limit = if notebook_view {
            limit.min(self.max_lines as usize)
        } else {
            limit
        };
        if limit == 0 {
            return Err(ToolError::Msg(r#"read limit must be at least 1 line. Example: {"path":"src/main.rs","offset":1,"limit":100}"#.into()));
        }
        crate::agent::tools::validate_workspace_binding(self.workspace.as_ref())?;
        let target = crate::agent::tools::resolve_tool_target(self.workspace.as_ref(), &args.path);
        let requested = target.requested;
        let path = requested.to_string_lossy().into_owned();
        crate::agent::tools::precheck_perm_path_deny(&self.permission, "read", &path)?;
        let relative = target.bound_relative.as_deref().unwrap_or(Path::new(""));
        let bound_workspace = target.bound_relative.as_ref().and(self.workspace.as_ref());
        let capability_file = bound_workspace
            .map(|workspace| {
                (if notebook_view {
                    workspace.open_regular_relative(relative)
                } else {
                    workspace.open_relative(relative)
                })
                .map_err(|error| {
                    crate::agent::tools::bound_open_error_for(
                        Some("read"),
                        workspace,
                        relative,
                        error,
                    )
                })
            })
            .transpose()?;
        let offset = args.offset.unwrap_or(1).saturating_sub(1);
        tracing::debug!(
            "tool read start: path={}, offset={}, limit={}",
            path,
            offset,
            limit,
        );
        let (resolved, coaching) = if let Some(workspace) = bound_workspace {
            (
                None,
                check_perm_bound_path(&self.permission, &self.ask_tx, "read", workspace, relative)
                    .await?,
            )
        } else {
            let resolved = tokio::fs::canonicalize(&requested).await.map_err(|error| {
                crate::agent::tools::missing_path_error("read", &requested, error)
            })?;
            let coaching = check_perm_canonicalized_path(
                &self.permission,
                &self.ask_tx,
                "read",
                &resolved.to_string_lossy(),
            )
            .await?;
            (Some(resolved), coaching)
        };
        // A directory gets a next step instead of a raw `Is a directory` or
        // "not a regular file" error (mini-agent-sskdu.84).
        let names_directory = match (&capability_file, &resolved) {
            (Some(file), _) => file.metadata().is_ok_and(|metadata| metadata.is_dir()),
            (None, Some(resolved)) => tokio::fs::metadata(resolved)
                .await
                .is_ok_and(|metadata| metadata.is_dir()),
            (None, None) => false,
        };
        if names_directory {
            return Err(crate::agent::tools::missing_path_error(
                "read",
                &requested,
                std::io::Error::from(std::io::ErrorKind::IsADirectory),
            ));
        }
        let spill_file = resolved.as_deref().and_then(|resolved| {
            self.permission.as_ref().and_then(|permission| {
                permission
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .open_tool_output_file(resolved)
            })
        });
        if let Some(instructions) = &self.read_tracker.instructions {
            let instruction_target = if bound_workspace.is_some() {
                relative
            } else {
                resolved.as_deref().unwrap_or(&requested)
            };
            *notice = instructions.notice(instruction_target, extensions).await?;
        }
        let file = if let Some(file) = capability_file {
            tokio::fs::File::from_std(file)
        } else if let Some(file) = spill_file {
            tokio::fs::File::from_std(file?)
        } else {
            crate::fs::open_stable_file(
                resolved
                    .as_deref()
                    .expect("ambient read must resolve an external path"),
            )
            .await?
        };
        let permission_path = resolved
            .as_deref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        let metadata = file.metadata().await?;

        if notebook_view {
            use tokio::io::AsyncReadExt;
            let cap = super::notebook::notebook_byte_limit(self.max_text_file_size);
            if !metadata.is_file() {
                return Err(ToolError::Msg("Notebook view requires a regular notebook file; use raw_notebook:true for raw line windows".into()));
            }
            if metadata.len() > cap {
                return Err(ToolError::Msg(format!(
                    "Notebook is {} bytes, larger than the {cap} byte notebook view limit ([tool_limits] notebook_max_bytes); use raw_notebook:true with offset/limit or character_offset/character_limit for raw windows",
                    metadata.len()
                )));
            }
            let mut bytes = Vec::with_capacity(metadata.len() as usize);
            file.take(cap.saturating_add(1))
                .read_to_end(&mut bytes)
                .await?;
            if bytes.len() as u64 > cap {
                return Err(ToolError::Msg(
                    "Notebook grew beyond the raw-file cap".into(),
                ));
            }
            let render_path = path.clone();
            // PNG/JPEG outputs of the cells in the window go to the model as
            // images when it accepts them.
            #[cfg(feature = "multimodal")]
            let max_images = if self
                .read_tracker
                .image_support
                .check(super::read_image::ImageFormat::Png)
                .is_ok()
            {
                super::pdf_text::MAX_PDF_IMAGES_PER_READ
            } else {
                0
            };
            #[cfg(not(feature = "multimodal"))]
            let max_images = 0;
            let view = crate::agent::runner::spawn_blocking_scoped(move || {
                super::notebook::view_with_images(
                    &bytes,
                    &render_path,
                    offset,
                    limit,
                    cap,
                    max_images,
                )
            })
            .await
            .map_err(|_| ToolError::Msg("Notebook view job failed".into()))??;
            if let Some(blocked) = self.read_tracker.check_notebook_view(
                &permission_path,
                offset,
                limit,
                &metadata,
                view.crc,
            ) {
                return Err(ToolError::Msg(blocked));
            }
            self.read_tracker.record_notebook_view(
                &permission_path,
                offset,
                limit,
                &metadata,
                view.crc,
            );
            #[cfg(feature = "multimodal")]
            {
                use base64::Engine;
                let mut encoded = Vec::new();
                for output in view.images {
                    // An output that cannot be fitted (corrupt payload) keeps
                    // its text line only.
                    if let Ok((data, info, _)) = fit_for_model(output.bytes, false).await {
                        encoded.push((
                            info.format.mime(),
                            base64::engine::general_purpose::STANDARD.encode(&data),
                        ));
                    }
                }
                if !encoded.is_empty() {
                    let (mime, data) = encoded.remove(0);
                    *image = Some(super::read_image::ImageRead {
                        mime,
                        data,
                        more: encoded,
                        document: None,
                    });
                }
            }
            return Ok(match coaching {
                Some(coaching) => format!("{coaching}\n\n{}", view.text),
                None => view.text,
            });
        }

        // tokio::fs::File costs one blocking-pool hop per buffer fill, so a large
        // buffer cuts a 1 MiB read from ~128 hops to ~4. Small files keep a
        // small buffer; one spare byte lets the EOF probe reuse the same fill.
        let buffer = usize::try_from(metadata.len().saturating_add(1))
            .unwrap_or(READ_BUFFER_BYTES)
            .clamp(8 * 1024, READ_BUFFER_BYTES);
        let mut reader = BufReader::with_capacity(buffer, file);
        #[cfg(not(feature = "multimodal"))]
        if super::read_image::ImageFormat::from_magic(reader.fill_buf().await?).is_some() {
            return Err(ToolError::Msg(
                "Image reads require the multimodal feature".into(),
            ));
        }
        #[cfg(feature = "multimodal")]
        if let Some(format) = super::read_image::ImageFormat::from_magic(reader.fill_buf().await?) {
            use base64::Engine;
            use tokio::io::AsyncReadExt;
            self.read_tracker
                .image_support
                .check(format)
                .map_err(|message| ToolError::Msg(message.into()))?;
            if args.offset.is_some() || args.limit.is_some() || character_window {
                return Err(ToolError::Msg(
                    "Image reads do not accept text offset/limit or character_offset/character_limit; read the whole image".into(),
                ));
            }
            // Oversized images are downscaled rather than refused; only the
            // encoded input read for that is bounded here.
            let cap = super::image_fit::MAX_FIT_INPUT_BYTES;
            if !metadata.is_file() || metadata.len() > cap as u64 {
                return Err(ToolError::Msg(format!(
                    "Image reads require a regular file no larger than {} MiB",
                    cap / (1024 * 1024)
                )));
            }
            let mut bytes = Vec::with_capacity(metadata.len() as usize);
            reader
                .take((cap + 1) as u64)
                .read_to_end(&mut bytes)
                .await?;
            if bytes.len() > cap {
                return Err(ToolError::Msg("Image grew beyond the input limit".into()));
            }
            let (bytes, info, note) = fit_for_model(bytes, args.full_resolution).await?;
            self.read_tracker.untrack_read_path(&permission_path);
            let summary = format!(
                "Image: {path} ({}; {} x {}; {} bytes{})",
                info.format.mime(),
                info.width,
                info.height,
                info.bytes,
                note.map(|note| format!("; {note}")).unwrap_or_default()
            );
            *image = Some(super::read_image::ImageRead {
                document: None,
                mime: info.format.mime(),
                data: base64::engine::general_purpose::STANDARD.encode(&bytes),
                more: Vec::new(),
            });
            return Ok(match coaching {
                Some(coaching) => format!("{coaching}\n\n{summary}"),
                None => summary,
            });
        }
        let pdf = super::pdf_text::is_pdf(reader.fill_buf().await?);
        if args.pages.is_some() && !pdf {
            return Err(ToolError::Msg(
                "pages applies only to PDF files; use offset/limit for text files".into(),
            ));
        }
        if pdf {
            use tokio::io::AsyncReadExt;
            if args.offset.is_some() || args.limit.is_some() || character_window {
                return Err(ToolError::Msg(
                    "PDF reads select pages with pages (for example \"1-5\"), not offset/limit or character_offset/character_limit".into(),
                ));
            }
            let cap = super::pdf_text::MAX_PDF_BYTES;
            if !metadata.is_file() || metadata.len() > cap {
                return Err(ToolError::Msg(format!(
                    "PDF reads require a regular file no larger than {} MiB",
                    cap / (1024 * 1024)
                )));
            }
            let pdf_key = super::pdf_text::DocumentKey {
                path: permission_path.clone(),
                len: metadata.len(),
                modified: metadata.modified().ok(),
            };
            let cached_pdf = self.read_tracker.pdf_cache.get(&pdf_key);
            let bytes = if cached_pdf.is_some() {
                None
            } else {
                let mut bytes = Vec::with_capacity(metadata.len() as usize);
                reader.take(cap + 1).read_to_end(&mut bytes).await?;
                if bytes.len() as u64 > cap {
                    return Err(ToolError::Msg("PDF grew beyond the read limit".into()));
                }
                Some(bytes)
            };
            let pdf_cache = std::sync::Arc::clone(&self.read_tracker.pdf_cache);
            let budget = super::limits::current()
                .max_result_chars
                .saturating_sub(READ_RESULT_RESERVE_CHARS);
            let render_path = path.clone();
            let pages = args.pages.clone();
            let visual = args.visual;
            // Scanned pages (images, no text layer) are handed over as page
            // images when the captured model can take images.
            #[cfg(feature = "multimodal")]
            let max_images = if self
                .read_tracker
                .image_support
                .check(super::read_image::ImageFormat::Png)
                .is_ok()
            {
                super::pdf_text::MAX_PDF_IMAGES_PER_READ
            } else {
                0
            };
            #[cfg(not(feature = "multimodal"))]
            let max_images = 0;
            // Pages without a text layer go to the model as one provider-native
            // PDF document block when the transport and model are known to
            // take one; otherwise (or if the pages cannot be extracted) as
            // lifted page images.
            #[cfg(feature = "multimodal")]
            let native_pdf = self.read_tracker.image_support.native_pdf();
            #[cfg(not(feature = "multimodal"))]
            let native_pdf = false;
            let rendered = crate::agent::runner::spawn_blocking_scoped(move || {
                super::pdf_text::render_cached(
                    &pdf_cache,
                    pdf_key,
                    cached_pdf,
                    bytes.as_deref(),
                    &render_path,
                    pages.as_deref(),
                    budget,
                    max_images,
                    (native_pdf, visual),
                )
            })
            .await
            .map_err(|_| ToolError::Msg("PDF text extraction job failed".into()))?
            .map_err(ToolError::Msg)?;
            #[cfg(feature = "multimodal")]
            {
                use base64::Engine;
                let mut encoded = Vec::new();
                for page_image in rendered.images {
                    let (data, info, _) = fit_for_model(page_image.data, false).await?;
                    encoded.push((
                        info.format.mime(),
                        base64::engine::general_purpose::STANDARD.encode(&data),
                    ));
                }
                if let Some(document) = rendered.document {
                    *image = Some(super::read_image::ImageRead::pdf_document(
                        base64::engine::general_purpose::STANDARD.encode(&document),
                    ));
                } else if !encoded.is_empty() {
                    let (mime, data) = encoded.remove(0);
                    *image = Some(super::read_image::ImageRead {
                        mime,
                        data,
                        more: encoded,
                        document: None,
                    });
                }
            }
            let text = rendered.text;
            // Extracted text never authorizes an overwrite of the PDF.
            self.read_tracker.untrack_read_path(&permission_path);
            return Ok(match coaching {
                Some(coaching) => format!("{coaching}\n\n{text}"),
                None => text,
            });
        }
        // A BOM-marked UTF-16 file is decoded whole (bounded) and served as
        // UTF-8 text; the edit tool writes it back in its own encoding.
        let utf16_bom = metadata.is_file()
            && matches!(
                reader.fill_buf().await?,
                [0xFF, 0xFE, ..] | [0xFE, 0xFF, ..]
            );
        // A UTF-8 BOM is not text: it is skipped here (so line 1, its hashedit
        // tag and the file CRC cover only real content), reported in a note,
        // and re-attached by edit and write.
        let mut utf8_bom = false;
        let (mut reader, text_len, decoded_from): (
            std::pin::Pin<Box<dyn tokio::io::AsyncBufRead + Send>>,
            u64,
            Option<&'static str>,
        ) = if utf16_bom {
            let cap = self.max_text_file_size.saturating_mul(2).saturating_add(2);
            if metadata.len() > cap {
                return Err(ToolError::Msg(format!(
                    "'{path}' is UTF-16 text of {} bytes, above the {cap}-byte cap for decoding it in one read.",
                    metadata.len()
                )));
            }
            let mut raw = Vec::with_capacity(metadata.len() as usize);
            (&mut reader)
                .take(cap.saturating_add(1))
                .read_to_end(&mut raw)
                .await?;
            match super::text_encoding::decode_utf16_bom(&raw) {
                Some(Ok((text, encoding))) => {
                    let len = text.len() as u64;
                    (
                        Box::pin(std::io::Cursor::new(text.into_bytes())),
                        len,
                        Some(encoding.label()),
                    )
                }
                _ => return Err(not_utf8(&path)),
            }
        } else if let Some(text) = self.client_text(bound_workspace, relative, &metadata).await {
            // The editor holds this file: serve its live text (unsaved changes
            // included). The path already passed the workspace, symlink and
            // permission checks above; the client only supplies its text.
            let text = match text.strip_prefix('\u{feff}') {
                Some(rest) => {
                    utf8_bom = true;
                    rest.to_string()
                }
                None => text,
            };
            let len = text.len() as u64;
            (Box::pin(std::io::Cursor::new(text.into_bytes())), len, None)
        } else {
            let mut len = metadata.len();
            if metadata.is_file()
                && reader
                    .fill_buf()
                    .await?
                    .starts_with(&super::text_encoding::UTF8_BOM)
            {
                reader.consume(super::text_encoding::UTF8_BOM.len());
                len = len.saturating_sub(super::text_encoding::UTF8_BOM.len() as u64);
                utf8_bom = true;
            }
            (Box::pin(reader), len, None)
        };
        if character_window {
            if !metadata.is_file() {
                return Err(ToolError::Msg(
                    "Character windows require a regular UTF-8 text file".into(),
                ));
            }
            let start = args.character_offset.unwrap_or(1).saturating_sub(1);
            let count = args.character_limit.unwrap_or(16_000);
            let mut bounded_reader = (&mut reader).take(text_len);
            let mut head = Vec::new();
            if !utf16_bom {
                // The requested window may finish before the binary bytes or
                // start after them. Inspect the prefix before selecting it.
                (&mut bounded_reader)
                    .take(NUL_SNIFF_BYTES)
                    .read_to_end(&mut head)
                    .await?;
                let nuls = head.iter().filter(|byte| **byte == 0).count();
                if nuls > 0 {
                    return Err(binary_nul(&path, nuls * 4 >= head.len()));
                }
            }
            let window = read_character_window(
                std::io::Cursor::new(head).chain(bounded_reader),
                start,
                count,
                self.max_text_file_size,
                &path,
            )
            .await?;
            let crc = super::crc::crc32(window.text.as_bytes());
            if let Some(blocked) = self.read_tracker.check_character_window(
                &permission_path,
                start,
                count,
                &metadata,
                crc,
            ) {
                return Err(ToolError::Msg(blocked));
            }
            self.read_tracker.record_character_window(
                &permission_path,
                start,
                count,
                &metadata,
                crc,
            );
            let returned = window.text.chars().count();
            let mut text = format!(
                "Characters {}-{} (1-indexed Unicode characters; partial text, no line/CRC edit authorization):\n{}",
                if returned == 0 {
                    0
                } else {
                    start.saturating_add(1)
                },
                if returned == 0 {
                    0
                } else {
                    start.saturating_add(returned)
                },
                window.text,
            );
            if window.more {
                text.push_str(&format!(
                    "\n[more text; continue with character_offset={}, character_limit={count}]",
                    start.saturating_add(returned).saturating_add(1)
                ));
            } else {
                text.push_str("\n[EOF]");
            }
            return Ok(match coaching {
                Some(coaching) => format!("{coaching}\n\n{text}"),
                None => text,
            });
        }
        let file_size = text_len;
        let explicitly_bounded = args.offset.is_some() || args.limit.is_some();
        if file_size > self.max_text_file_size && !explicitly_bounded {
            tracing::debug!(
                "tool read requires a bounded window: path={}, size={}, max={}",
                path,
                file_size,
                self.max_text_file_size,
            );
            return Err(ToolError::Msg(format!(
                "File too large ({} bytes) for an unbounded read. The read output cap is {} bytes; re-call with an explicit offset and/or limit to select a smaller line window.",
                file_size, self.max_text_file_size
            )));
        }
        let es = edit_system();
        let oversized = file_size > self.max_text_file_size;
        let scan_to_eof = !oversized || es == EditSystem::Hashedit;
        let hashedit = es == EditSystem::Hashedit;
        let requested_end = offset.saturating_add(limit);
        // The final `[tool_limits] max_result_chars` backstop applies to the
        // rendered excerpt: selection stops before the first line that would
        // exceed it, and the notice names the exact next offset.
        let tool_limits = super::limits::current();
        let char_budget = tool_limits
            .max_result_chars
            .saturating_sub(READ_RESULT_RESERVE_CHARS);
        let clip_width = tool_limits
            .max_read_line_chars
            .min(char_budget.saturating_sub(200))
            .max(1);
        let mut selection_end = requested_end;
        let mut budget_stop: Option<usize> = None;
        let mut excerpt_chars = 0_usize;
        let mut file_chars = 0_usize;
        let mut excerpt_starts: Vec<usize> = Vec::with_capacity(limit.min(256));
        let mut excerpt_lines: Vec<String> = Vec::with_capacity(limit.min(256));
        let mut excerpt_bytes = 0_u64;
        let mut total_lines = 0_usize;
        let mut has_more_lines = false;
        let mut file_crc = Crc32::new();
        let mut served_content_crc = Crc32::new();
        let mut utf8 = Utf8Stream::default();
        // Invalid UTF-8 is decoded with replacement characters (never for
        // data that looks binary); edit and write stay fail-closed on it.
        let mut file_invalid_bytes = 0_u64;
        let mut window_invalid_bytes = 0_u64;
        let mut saw_nul = false;
        let mut sniffed_nul = false;
        let mut sniffed_utf16_like = false;
        let mut sniffed_bytes = 0_u64;
        let mut scanned_bytes = 0_u64;
        // Lines are consumed in bounded chunks: an unselected or oversized line
        // is scanned without ever being retained, so a single arbitrarily long
        // line cannot allocate proportionally to its length in the parent.
        // Scanning is also bounded by the size observed when the file was
        // opened, so a file growing under the read cannot extend it without end.
        let mut scan_budget = file_size;
        let mut grew_during_read = false;

        'lines: loop {
            let line_index = total_lines;
            let selected = line_index >= offset && line_index < selection_end;
            let line_start_char = file_chars.saturating_add(1);
            let separator_bytes = u64::from(!excerpt_lines.is_empty());
            let mut retained: Vec<u8> = Vec::new();
            let mut held_cr = false;
            let mut saw_bytes = false;
            let mut terminated = false;

            loop {
                if scan_budget == 0 {
                    if !reader.fill_buf().await?.is_empty() {
                        grew_during_read = true;
                    }
                    break;
                }
                let available = reader.fill_buf().await?;
                if available.is_empty() {
                    break;
                }
                let visible = available.len().min(scan_budget as usize);
                let available = &available[..visible];
                let (body, consumed, ends_line) =
                    match available.iter().position(|byte| *byte == b'\n') {
                        Some(position) => (&available[..position], position + 1, true),
                        None => (available, available.len(), false),
                    };
                scanned_bytes = scanned_bytes.saturating_add(body.len() as u64);
                if !utf8.push(body) {
                    file_invalid_bytes = file_invalid_bytes.saturating_add(
                        body.utf8_chunks()
                            .map(|chunk| chunk.invalid().len() as u64)
                            .sum::<u64>()
                            .max(1),
                    );
                    utf8 = Utf8Stream::default();
                }
                if file_invalid_bytes > 0 && body.contains(&0) {
                    saw_nul = true;
                }
                if sniffed_bytes < NUL_SNIFF_BYTES {
                    let take = ((NUL_SNIFF_BYTES - sniffed_bytes) as usize).min(body.len());
                    let head = &body[..take];
                    let nuls = head.iter().filter(|byte| **byte == 0).count() as u64;
                    if nuls > 0 {
                        sniffed_nul = true;
                        // Alternating NULs: at least a quarter of the sniffed bytes.
                        if nuls * 4 >= take as u64 {
                            sniffed_utf16_like = true;
                        }
                    }
                    sniffed_bytes += take as u64 + 1;
                    if sniffed_nul && !utf16_bom && file_invalid_bytes == 0 {
                        return Err(binary_nul(&path, sniffed_utf16_like));
                    }
                }
                // A carriage return at the end of a chunk is held back until the
                // next byte decides whether it belongs to a CRLF terminator.
                if !body.is_empty() {
                    let mut chunk = body;
                    if held_cr {
                        absorb(b"\r", hashedit, &mut file_crc, selected, &mut retained);
                        held_cr = false;
                    }
                    if chunk.last() == Some(&b'\r') {
                        held_cr = true;
                        chunk = &chunk[..chunk.len() - 1];
                    }
                    absorb(chunk, hashedit, &mut file_crc, selected, &mut retained);
                }
                file_chars = file_chars.saturating_add(utf8_chars(&available[..consumed]));
                reader.consume(consumed);
                scan_budget = scan_budget.saturating_sub(consumed as u64);
                saw_bytes = true;
                if selected
                    && excerpt_bytes
                        .saturating_add(separator_bytes)
                        .saturating_add(retained.len() as u64)
                        > self.max_text_file_size
                {
                    return Err(excerpt_cap_exceeded(self.max_text_file_size));
                }
                if ends_line {
                    terminated = true;
                    break;
                }
            }

            if !saw_bytes {
                break 'lines;
            }
            if terminated {
                // A carriage return immediately before the newline is part of
                // the terminator: the held byte is simply dropped, belonging to
                // neither the CRC nor the excerpt.
                if hashedit {
                    file_crc.update(b"\n");
                }
            } else if held_cr {
                absorb(b"\r", hashedit, &mut file_crc, selected, &mut retained);
            }

            // A multi-byte sequence never spans a newline, so an incomplete
            // sequence at the end of a line is invalid rather than pending.
            if !utf8.finish() {
                file_invalid_bytes = file_invalid_bytes.saturating_add(1);
                utf8 = Utf8Stream::default();
            }
            if saw_nul || file_invalid_bytes.saturating_mul(2) > scanned_bytes {
                return Err(not_utf8(&path));
            }

            total_lines += 1;
            let selected = selected && {
                let rendered = clipped_line_chars(utf8_chars(&retained), clip_width);
                if !excerpt_lines.is_empty() && excerpt_chars.saturating_add(rendered) > char_budget
                {
                    budget_stop = Some(line_index);
                    selection_end = line_index;
                    false
                } else {
                    excerpt_chars = excerpt_chars.saturating_add(rendered);
                    true
                }
            };
            if selected {
                window_invalid_bytes = window_invalid_bytes.saturating_add(
                    retained
                        .utf8_chunks()
                        .map(|chunk| chunk.invalid().len() as u64)
                        .sum::<u64>(),
                );
                let line = String::from_utf8_lossy(&retained).into_owned();
                excerpt_starts.push(line_start_char);
                excerpt_bytes = excerpt_bytes
                    .saturating_add(separator_bytes)
                    .saturating_add(line.len() as u64);
                served_content_crc.update(&(line.len() as u64).to_le_bytes());
                served_content_crc.update(line.as_bytes());
                excerpt_lines.push(line);
            }

            if !scan_to_eof && total_lines > requested_end {
                has_more_lines = true;
                break 'lines;
            }
        }

        if grew_during_read {
            has_more_lines = true;
            if hashedit {
                return Err(ToolError::Msg(format!(
                    "'{path}' grew while it was being read, so the whole-file CRC would not describe the file on disk. Read it again to obtain a current CRC."
                )));
            }
        }

        let served_content_crc = served_content_crc.finalize();
        if let Some(msg) = self.read_tracker.check_read(
            &permission_path,
            offset,
            limit,
            &metadata,
            served_content_crc,
        ) {
            tracing::debug!("tool read blocked (repeated): path={}", path);
            return Err(ToolError::Msg(msg));
        }

        let start = offset.min(total_lines);
        let end = start.saturating_add(excerpt_lines.len());
        let line_num_width = line_number_width(total_lines.max(end));

        let excerpt: String = match es {
            EditSystem::Hashedit => {
                // Annotate each line with CRC-32 tag
                excerpt_lines
                    .iter()
                    .enumerate()
                    .map(|(i, line)| {
                        let line_num = start + i + 1;
                        // The tag always covers the complete line, so a
                        // clipped display still authorizes the same edit.
                        let tag = crc32_hex(line.as_bytes());
                        format!(
                            "{:>width$}|{} {}",
                            line_num,
                            tag,
                            clip_line(line, clip_width, line_num, excerpt_starts[i]),
                            width = line_num_width
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            EditSystem::Similarity => {
                let clipped: Vec<std::borrow::Cow<'_, str>> = excerpt_lines
                    .iter()
                    .enumerate()
                    .map(|(i, line)| clip_line(line, clip_width, start + i + 1, excerpt_starts[i]))
                    .collect();
                numbered_excerpt(&clipped, start, line_num_width)
            }
        };

        let total_lines_label = if has_more_lines {
            format!("at least {total_lines} lines total")
        } else {
            format!("{total_lines} lines total")
        };

        let requested_line = offset.saturating_add(1);
        let past_eof = excerpt_lines.is_empty() && offset >= total_lines;
        let info = match (es, past_eof, total_lines) {
            (EditSystem::Hashedit, true, 0) => format!(
                "File: {} (0 lines total; empty file) [CRC: {}]",
                path,
                file_crc.finalize_hex(),
            ),
            (EditSystem::Hashedit, true, _) => format!(
                "File: {} ({} lines total; requested offset {} is past EOF at line {}) [CRC: {}]",
                path,
                total_lines,
                requested_line,
                total_lines,
                file_crc.finalize_hex(),
            ),
            (EditSystem::Hashedit, false, _) => {
                format!(
                    "File: {} ({}, lines {}-{}) [CRC: {}]\n\n{}",
                    path,
                    total_lines_label,
                    display_start(start, total_lines),
                    end,
                    file_crc.finalize_hex(),
                    excerpt
                )
            }
            (EditSystem::Similarity, true, 0) => {
                format!("File: {} (0 lines total; empty file)", path)
            }
            (EditSystem::Similarity, true, _) => format!(
                "File: {} ({} lines total; requested offset {} is past EOF at line {})",
                path, total_lines, requested_line, total_lines,
            ),
            (EditSystem::Similarity, false, _) => {
                format!(
                    "File: {} ({}, showing lines {}-{})\n\n{}",
                    path,
                    total_lines_label,
                    display_start(start, total_lines),
                    end,
                    excerpt
                )
            }
        };

        let info = if let Some(stop) = budget_stop {
            format!(
                "{}\n\n[truncated after {} lines — the output reached the {} character tool-result budget ([tool_limits] max_result_chars); re-call with offset {} and a bounded limit to continue]",
                info,
                end - start,
                tool_limits.max_result_chars,
                stop + 1,
            )
        } else if has_more_lines {
            format!(
                "{}\n\n[truncated after {} lines — more lines are available; re-call with offset {} and a bounded limit to continue]",
                info,
                end - start,
                end + 1,
            )
        } else if end < total_lines {
            let remaining = total_lines - end;
            format!(
                "{}\n\n[truncated after {} lines — {} more lines (lines {}-{}); re-call with offset/limit to see more]",
                info,
                end - start,
                remaining,
                end + 1,
                total_lines,
            )
        } else {
            info
        };

        let info = if window_invalid_bytes > 0 {
            format!(
                "{info}\n\n[warning: {window_invalid_bytes} invalid UTF-8 byte(s) replaced with U+FFFD in this window; the file is not valid UTF-8, so edit and write are unavailable for it]"
            )
        } else if file_invalid_bytes > 0 {
            format!(
                "{info}\n\n[warning: this file contains invalid UTF-8 outside this window; edit and write are unavailable for it]"
            )
        } else {
            info
        };
        let info = match decoded_from {
            Some(encoding) => format!(
                "{info}\n\n[decoded from {encoding}; edit writes changes back in this encoding]"
            ),
            None => info,
        };
        let info = if utf8_bom {
            format!("{info}\n\n[file starts with a UTF-8 BOM; edit and write preserve it]")
        } else {
            info
        };
        let info = match coaching {
            Some(msg) => format!("{}\n\n{}", msg, info),
            None => info,
        };

        tracing::debug!(
            "tool read done: path={}, total_lines={}, returned_lines={}",
            path,
            total_lines,
            end - start,
        );
        let any_clipped = excerpt_lines
            .iter()
            .any(|line| line.chars().nth(clip_width).is_some());
        if any_clipped {
            self.read_tracker.record_clipped_read(
                &permission_path,
                offset,
                limit,
                &metadata,
                served_content_crc,
            );
        } else {
            self.read_tracker.record_read(
                &permission_path,
                offset,
                limit,
                &metadata,
                served_content_crc,
            );
        }
        Ok(info)
    }
}

/// A bounded character slice. Decoder memory is constant even for a single huge line;
/// only selected text is retained, under the same output-byte ceiling as line reads.
struct CharacterWindow {
    text: String,
    more: bool,
}

async fn read_character_window<R: AsyncRead + Unpin>(
    mut reader: R,
    offset: usize,
    limit: usize,
    byte_cap: u64,
    path: &str,
) -> Result<CharacterWindow, ToolError> {
    let mut buffer = vec![0_u8; 8 * 1024];
    let mut pending = Vec::with_capacity(buffer.len() + 4);
    let mut text = String::new();
    let mut position = 0_usize;
    let mut retained = 0_usize;
    loop {
        let read = reader.read(&mut buffer).await?;
        pending.extend_from_slice(&buffer[..read]);
        let (valid, invalid) = match std::str::from_utf8(&pending) {
            Ok(_) => (pending.len(), false),
            Err(error) => (error.valid_up_to(), error.error_len().is_some()),
        };
        let decoded = std::str::from_utf8(&pending[..valid]).expect("validated UTF-8 prefix");
        for ch in decoded.chars() {
            if position >= offset {
                if retained >= limit
                    || (text.len() as u64).saturating_add(ch.len_utf8() as u64) > byte_cap
                {
                    if retained == 0 {
                        return Err(excerpt_cap_exceeded(byte_cap));
                    }
                    return Ok(CharacterWindow { text, more: true });
                }
                text.push(ch);
                retained += 1;
            }
            position = position.saturating_add(1);
        }
        if invalid || (read == 0 && valid != pending.len()) {
            return Err(not_utf8(path));
        }
        if read == 0 {
            return Ok(CharacterWindow { text, more: false });
        }
        pending.drain(..valid);
    }
}

fn display_start(start: usize, total_lines: usize) -> usize {
    if total_lines == 0 { 0 } else { start + 1 }
}

fn line_number_width(total_lines: usize) -> usize {
    total_lines.max(1).to_string().len().max(3)
}

fn numbered_excerpt<S: AsRef<str>>(lines: &[S], start: usize, width: usize) -> String {
    lines
        .iter()
        .enumerate()
        .map(|(i, line)| {
            format!(
                "{:>width$}| {}",
                start + i + 1,
                line.as_ref(),
                width = width
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn character_window_recovers_middle_of_a_single_line_private_spill_and_keeps_access_scoped()
     {
        use crate::agent::tools::ReadTracker;
        use crate::permission::checker::PermissionChecker;
        use crate::permission::{PermissionConfigs, SecurityMode};
        use std::sync::{Arc, Mutex};
        let root = crate::tests::OwnedTestDirectory::new("character-spill");
        let workspace = root.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let _environment = crate::tests::ScopedProcessEnv::set(&[
            ("MINI_AGENT_DATA_DIR", Some(root.path().into())),
            ("MINI_AGENT_CONFIG_DIR", Some(root.path().into())),
            ("MINI_AGENT_STATE_DIR", Some(root.path().into())),
        ]);
        let complete = format!(
            "{}{}MIDDLE_EVIDENCE{}",
            "H".repeat(2_000),
            "M".repeat(15_000),
            "T".repeat(20_000)
        );
        let path = crate::session::storage::save_tool_output("active-character", "mcp", &complete)
            .unwrap();
        let other =
            crate::session::storage::save_tool_output("other-character", "mcp", &complete).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), complete);
        let preview = crate::session::format_truncated_tool_output(
            &complete,
            complete.chars().count(),
            &path,
        );
        assert!(!preview.contains("MIDDLE_EVIDENCE"));
        assert!(preview.contains("full output saved to:"));
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::default(),
            SecurityMode::Standard,
            Some(workspace),
            None,
        )
        .unwrap();
        checker
            .bind_tool_output_session("active-character")
            .unwrap();
        let permission = Arc::new(Mutex::new(checker));
        let tracker = ReadTracker::new(true);
        let tool =
            ReadTool::new_with_tracker(Some(permission), None, Some(128), 100, tracker.clone());
        let args = |path: &std::path::Path| ReadArgs {
            path: path.to_string_lossy().into_owned(),
            character_offset: Some(17_001),
            character_limit: Some(15),
            ..Default::default()
        };
        let line = tool
            .call(ReadArgs {
                path: path.to_string_lossy().into_owned(),
                offset: Some(1),
                limit: Some(1),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(line.to_string().contains("byte read output cap"));
        let output = tool.call(args(&path)).await.unwrap();
        assert!(
            output.contains("Characters 17001-17015 (1-indexed Unicode characters"),
            "{output}"
        );
        assert!(output.contains("MIDDLE_EVIDENCE"), "{output}");
        assert!(output.contains("character_offset=17016"), "{output}");
        assert!(!tracker.permits_full_overwrite(
            &path.to_string_lossy(),
            &std::fs::metadata(&path).unwrap(),
            crate::agent::tools::crc::crc32(complete.as_bytes()),
            1
        ));
        let repeated = tool.call(args(&path)).await.unwrap_err().to_string();
        assert!(repeated.contains("characters 17001-17015"), "{repeated}");
        assert!(
            tool.call(args(&other)).await.is_err(),
            "another session is not authorized"
        );
        let small = crate::session::storage::save_tool_output("active-character", "small", "SHORT")
            .unwrap();
        let output = tool
            .call(ReadArgs {
                path: small.to_string_lossy().into_owned(),
                character_offset: Some(1),
                character_limit: Some(100),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(output.contains("SHORT") && output.contains("[EOF]"));
        let small_metadata = std::fs::metadata(&small).unwrap();
        let small_crc = crate::agent::tools::crc::crc32(b"SHORT");
        assert!(
            !tracker.permits_full_overwrite(
                &small.to_string_lossy(),
                &small_metadata,
                small_crc,
                1
            ),
            "even an EOF-reaching character slice is not a raw line read"
        );
        assert!(
            tracker
                .check_read(&small.to_string_lossy(), 0, 100, &small_metadata, small_crc)
                .is_none(),
            "character and line windows must not collide"
        );
        let changed = complete.replace("MIDDLE_EVIDENCE", "CHANGED_WINDOW!");
        std::fs::write(&path, &changed).unwrap();
        assert!(
            tool.call(args(&path))
                .await
                .unwrap()
                .contains("CHANGED_WINDOW!")
        );
    }

    #[tokio::test]
    async fn character_window_is_unicode_correct_byte_bounded_and_explicit_about_eof() {
        use super::read_character_window;
        let content = format!("{}🦀é中\nlast", "x".repeat(8_191));
        let window = read_character_window(
            std::io::Cursor::new(content.as_bytes()),
            8_191,
            4,
            100,
            "fixture",
        )
        .await
        .unwrap();
        assert_eq!(window.text, "🦀é中\n");
        assert!(window.more);
        let window = read_character_window(
            std::io::Cursor::new("🦀é中".as_bytes()),
            0,
            100,
            5,
            "fixture",
        )
        .await
        .unwrap();
        assert_eq!(window.text, "🦀");
        assert!(window.more);
        let window = read_character_window(std::io::Cursor::new("abc"), 100, 10, 10, "fixture")
            .await
            .unwrap();
        assert!(window.text.is_empty());
        assert!(!window.more);
        assert!(
            read_character_window(std::io::Cursor::new([0xff]), 0, 1, 100, "fixture")
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn character_windows_reject_ambiguous_or_zero_ranges_before_access() {
        let tool = ReadTool::new(None, None, None, 100);
        for value in [
            serde_json::json!({"path":"missing", "character_offset":0}),
            serde_json::json!({"path":"missing", "character_limit":0}),
            serde_json::json!({"path":"missing", "character_offset":1, "offset":1}),
            serde_json::json!({"path":"missing", "character_offset":1, "limit":1}),
            serde_json::json!({"path":"missing.ipynb", "character_offset":1}),
        ] {
            let error = tool
                .call(serde_json::from_value(value).unwrap())
                .await
                .unwrap_err()
                .to_string();
            assert!(
                error.starts_with("Character reads require positive"),
                "{error}"
            );
        }
    }

    #[tokio::test]
    async fn zero_read_limit_is_rejected_before_path_or_permission_effects() {
        use super::*;
        let tool = ReadTool::new(None, None, None, 100);
        let error = tool
            .call(crate::agent::tools::ReadArgs {
                pages: None,
                raw_notebook: false,
                visual: false,
                full_resolution: false,
                character_offset: None,
                character_limit: None,
                path: "missing-file".into(),
                offset: Some(1),
                limit: Some(0),
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("read limit must be at least 1"));
        assert!(error.contains(r#"{"path":"src/main.rs","offset":1,"limit":100}"#));
        assert!(!error.contains("No such file"));
        let tool = ReadTool::new(None, None, None, 0);
        assert!(
            tool.call(crate::agent::tools::ReadArgs {
                pages: None,
                raw_notebook: false,
                visual: false,
                full_resolution: false,
                character_offset: None,
                character_limit: None,
                path: "missing-file".into(),
                offset: None,
                limit: None
            })
            .await
            .unwrap_err()
            .to_string()
            .contains("read limit")
        );
    }

    use super::{display_start, line_number_width, numbered_excerpt};

    use rig::tool::Tool;

    use super::ReadTool;
    use crate::agent::tools::ReadArgs;

    #[test]
    fn display_start_handles_empty_file() {
        assert_eq!(display_start(0, 0), 0);
    }

    #[test]
    fn line_numbers_are_at_least_three_characters_and_expand_for_large_files() {
        assert_eq!(line_number_width(0), 3);
        assert_eq!(line_number_width(99), 3);
        assert_eq!(line_number_width(1_000), 4);
        assert_eq!(line_number_width(100_000), 6);
    }

    #[test]
    fn similarity_excerpt_has_right_aligned_absolute_line_numbers() {
        let lines = vec!["ninety-nine".to_string(), "one hundred".to_string()];
        assert_eq!(
            numbered_excerpt(&lines, 98, 3),
            " 99| ninety-nine\n100| one hundred"
        );
    }

    #[tokio::test]
    async fn offset_past_eof_reports_eof_without_an_inverted_line_range() {
        let path =
            std::env::temp_dir().join(format!("mini-agent-read-past-eof-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, "one\ntwo\n").unwrap();

        let output = ReadTool::new(None, None, None, 100)
            .call(ReadArgs {
                pages: None,
                raw_notebook: false,
                visual: false,
                full_resolution: false,
                character_offset: None,
                character_limit: None,
                path: path.to_string_lossy().into_owned(),
                offset: Some(6),
                limit: Some(2),
            })
            .await
            .unwrap();

        assert!(
            output.contains("requested offset 6 is past EOF at line 2"),
            "{output}"
        );
        assert!(!output.contains("lines 6-2"), "{output}");
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn explicit_line_window_reads_a_file_larger_than_the_byte_cap() {
        let path = std::env::temp_dir().join(format!(
            "mini-agent-read-large-window-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, "zero\none\ntwo\nthree\nfour\nfive\n").unwrap();
        let tool = ReadTool::new(None, None, Some(12), 100);

        let output = tool
            .call(ReadArgs {
                pages: None,
                raw_notebook: false,
                visual: false,
                full_resolution: false,
                character_offset: None,
                character_limit: None,
                path: path.to_string_lossy().into_owned(),
                offset: Some(3),
                limit: Some(2),
            })
            .await
            .expect("bounded large-file read should succeed");

        assert!(output.contains("two"), "{output}");
        assert!(output.contains("three"), "{output}");
        assert!(!output.contains("four"), "{output}");
        assert!(output.contains("more lines are available"), "{output}");
        assert!(output.contains("offset 5"), "{output}");
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn oversized_unbounded_read_explains_how_to_select_a_window() {
        let path = std::env::temp_dir().join(format!(
            "mini-agent-read-large-unbounded-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, "one\ntwo\nthree\n").unwrap();
        let tool = ReadTool::new(None, None, Some(4), 100);

        let error = tool
            .call(ReadArgs {
                pages: None,
                raw_notebook: false,
                visual: false,
                full_resolution: false,
                character_offset: None,
                character_limit: None,
                path: path.to_string_lossy().into_owned(),
                offset: None,
                limit: None,
            })
            .await
            .expect_err("unbounded large-file read should retain the safety cap")
            .to_string();

        assert!(error.contains("explicit offset and/or limit"), "{error}");
        std::fs::remove_file(path).unwrap();
    }

    // mini-agent-nvnkx.25
    #[tokio::test]
    async fn nul_bytes_in_valid_utf8_are_binary_unless_utf16_bom() {
        let dir =
            std::env::temp_dir().join(format!("mini-agent-read-nul-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let tool = ReadTool::new(None, None, None, 100);
        let args = |path: &std::path::Path| ReadArgs {
            pages: None,
            raw_notebook: false,
            visual: false,
            full_resolution: false,
            character_offset: None,
            character_limit: None,
            path: path.to_string_lossy().into_owned(),
            offset: None,
            limit: None,
        };
        let interleaved = dir.join("utf16-no-bom");
        std::fs::write(&interleaved, b"a\0b\0c\0\n").unwrap();
        let error = tool.call(args(&interleaved)).await.unwrap_err().to_string();
        assert!(error.contains("NUL") && error.contains("iconv"), "{error}");
        let zeros = dir.join("zeros");
        std::fs::write(&zeros, vec![0u8; 64 * 1024]).unwrap();
        let error = tool.call(args(&zeros)).await.unwrap_err().to_string();
        assert!(error.contains("NUL"), "{error}");
        let bom = dir.join("utf16-bom");
        std::fs::write(&bom, b"\xFF\xFEh\0i\0\n\0").unwrap();
        assert!(tool.call(args(&bom)).await.unwrap().contains("hi"));
        let latin1 = dir.join("latin1");
        std::fs::write(&latin1, b"caf\xe9 au lait\nsecond line\n").unwrap();
        let shown = tool.call(args(&latin1)).await.unwrap();
        assert!(shown.contains("invalid UTF-8"), "{shown}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn character_window_sniffs_for_binary_nuls_even_outside_the_window() {
        let dir = crate::tests::OwnedTestDirectory::new("character-window-binary");
        let binary = dir.path().join("binary.txt");
        std::fs::write(&binary, b"head\0tail").unwrap();
        let tool = ReadTool::new(None, None, None, 100);
        let args = |path: &std::path::Path, start| ReadArgs {
            pages: None,
            raw_notebook: false,
            visual: false,
            full_resolution: false,
            character_offset: Some(start),
            character_limit: Some(2),
            path: path.to_string_lossy().into_owned(),
            offset: None,
            limit: None,
        };
        for start in [1, 6] {
            let error = tool
                .call(args(&binary, start))
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("NUL"), "{error}");
        }

        let utf16 = dir.path().join("utf16.txt");
        std::fs::write(&utf16, b"\xFF\xFEh\0i\0\n\0").unwrap();
        let shown = tool.call(args(&utf16, 1)).await.unwrap();
        assert!(shown.contains("\nhi\n"), "{shown}");
    }

    #[tokio::test]
    async fn invalid_utf8_returns_binary_aware_guidance() {
        let path = std::env::temp_dir().join(format!(
            "mini-agent-read-invalid-utf8-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, [b'o', b'k', 0, 0xff, 0, 0xfe, b'\n']).unwrap();
        let tool = ReadTool::new(None, None, None, 100);

        let error = tool
            .call(ReadArgs {
                pages: None,
                raw_notebook: false,
                visual: false,
                full_resolution: false,
                character_offset: None,
                character_limit: None,
                path: path.to_string_lossy().into_owned(),
                offset: None,
                limit: None,
            })
            .await
            .expect_err("non-UTF-8 input must be rejected")
            .to_string();

        assert!(error.contains("not valid UTF-8"), "{error}");
        assert!(error.contains("strings"), "{error}");
        assert!(error.contains("xxd"), "{error}");
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn stray_invalid_bytes_are_replaced_with_a_visible_warning_and_edit_stays_closed() {
        let temp = crate::tests::support::temp::TempDir::new("read-lossy");
        let path = temp.path().join("latin1.txt");
        let mut bytes = b"first line\ncaf".to_vec();
        bytes.push(0xe9);
        bytes.extend_from_slice(b" cr\xc3\xa8me\nthird\n");
        std::fs::write(&path, &bytes).unwrap();
        let tool = ReadTool::new(None, None, None, 100);
        let args = |offset, limit| ReadArgs {
            pages: None,
            raw_notebook: false,
            visual: false,
            full_resolution: false,
            character_offset: None,
            character_limit: None,
            path: path.to_string_lossy().into_owned(),
            offset,
            limit,
        };
        let whole = tool.call(args(None, None)).await.unwrap();
        assert!(whole.contains("caf\u{fffd} crème"), "{whole}");
        assert!(
            whole.contains("1 invalid UTF-8 byte(s) replaced"),
            "{whole}"
        );
        assert!(whole.contains("edit and write are unavailable"), "{whole}");
        // A window that excludes the bad byte still says the file has some.
        let window = tool.call(args(Some(3), Some(1))).await.unwrap();
        assert!(window.contains("third"), "{window}");
        assert!(
            window.contains("invalid UTF-8 outside this window"),
            "{window}"
        );
        // The file itself is untouched; edit/write refusal is covered by the
        // edit tool's own invalid-UTF-8 tests.
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_swap_after_permission_check_is_rejected() {
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::{Arc, Mutex};

        use crate::permission::ask::UserDecision;
        use crate::permission::checker::PermissionChecker;
        use crate::permission::{PermissionConfigs, SecurityMode};

        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let temp = std::env::temp_dir().join(format!(
            "mini-agent_read_toctou_test_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&temp).unwrap();

        let checked_target = temp.join("checked.txt");
        let swapped_target = temp.join("swapped.txt");
        let link = temp.join("input.txt");
        std::fs::write(&checked_target, "checked contents\n").unwrap();
        std::fs::write(&swapped_target, "swapped contents\n").unwrap();
        std::os::unix::fs::symlink(&checked_target, &link).unwrap();

        let checker = PermissionChecker::new(
            &PermissionConfigs::default(),
            SecurityMode::Restrictive,
            Some(PathBuf::from(&temp)),
            Some(vec!["restrictive".to_string()]),
        )
        .expect("valid permission test configuration");
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let tool = ReadTool::new(Some(Arc::new(Mutex::new(checker))), Some(ask_tx), None, 100);

        let call = tool.call(ReadArgs {
            pages: None,
            raw_notebook: false,
            visual: false,
            full_resolution: false,
            character_offset: None,
            character_limit: None,
            path: link.to_string_lossy().into_owned(),
            offset: None,
            limit: None,
        });
        let swap = async {
            let request = ask_rx
                .recv()
                .await
                .expect("permission request")
                .into_permission();
            assert_eq!(
                PathBuf::from(&request.input),
                std::fs::canonicalize(&checked_target).unwrap()
            );
            std::fs::remove_file(&checked_target).unwrap();
            std::os::unix::fs::symlink(&swapped_target, &checked_target).unwrap();
            request.reply.send(UserDecision::AllowOnce).unwrap();
        };

        let (result, ()) = tokio::join!(call, swap);
        let error = result.expect_err("read must reject a swapped permission-checked target");
        assert!(error.to_string().contains("Path changed"));

        std::fs::remove_dir_all(temp).unwrap();
    }

    // mini-agent-33lax: the refusal is returned to the model, so it must not
    // also be logged at warn (which reached the terminal under the TUI).
    #[tokio::test]
    async fn oversized_unbounded_read_refusal_logs_below_warn() {
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::layer::SubscriberExt;

        struct Levels(Arc<Mutex<Vec<(tracing::Level, String)>>>);
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Levels {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _ctx: tracing_subscriber::layer::Context<'_, S>,
            ) {
                struct Message(String);
                impl tracing::field::Visit for Message {
                    fn record_debug(
                        &mut self,
                        field: &tracing::field::Field,
                        value: &dyn std::fmt::Debug,
                    ) {
                        if field.name() == "message" {
                            self.0 = format!("{value:?}");
                        }
                    }
                }
                let mut message = Message(String::new());
                event.record(&mut message);
                self.0
                    .lock()
                    .unwrap()
                    .push((*event.metadata().level(), message.0));
            }
        }

        let path = std::env::temp_dir().join(format!(
            "mini-agent-read-large-log-level-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, "zero\none\ntwo\nthree\n").unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(Levels(Arc::clone(&events)));
        let _guard = tracing::subscriber::set_default(subscriber);

        let error = ReadTool::new(None, None, Some(4), 100)
            .call(ReadArgs {
                pages: None,
                path: path.to_string_lossy().into_owned(),
                offset: None,
                limit: None,
                raw_notebook: false,
                visual: false,
                full_resolution: false,
                character_offset: None,
                character_limit: None,
            })
            .await
            .unwrap_err();
        std::fs::remove_file(path).unwrap();

        assert!(error.to_string().contains("unbounded read"), "{error}");
        let events = events.lock().unwrap();
        // Only the negative assertion is made: tracing caches callsite
        // interest process-wide, so parallel tests installing their own
        // thread-local subscribers can make the debug record itself racy.
        assert!(
            events
                .iter()
                .all(|(level, _)| *level > tracing::Level::WARN),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn large_buffered_read_spans_many_fills_with_exact_window_and_total() {
        let path =
            std::env::temp_dir().join(format!("mini-agent-read-large-{}", uuid::Uuid::new_v4()));
        // ~600 KiB: more than two 256 KiB buffer fills, lines straddling fills.
        let text: String = (0..20_000)
            .map(|n| format!("line {n:05} {:-<20}\n", ""))
            .collect();
        std::fs::write(&path, &text).unwrap();
        let output = ReadTool::new(None, None, None, 100)
            .call(ReadArgs {
                pages: None,
                raw_notebook: false,
                visual: false,
                full_resolution: false,
                character_offset: None,
                character_limit: None,
                path: path.to_string_lossy().into_owned(),
                offset: Some(19_998),
                limit: Some(2),
            })
            .await
            .unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(output.contains("line 19997 "), "{output}");
        assert!(output.contains("line 19998 "), "{output}");
        assert!(!output.contains("line 19996 "), "{output}");
    }

    fn read_args(path: &std::path::Path) -> ReadArgs {
        ReadArgs {
            pages: None,
            raw_notebook: false,
            visual: false,
            full_resolution: false,
            character_offset: None,
            character_limit: None,
            path: path.to_string_lossy().into_owned(),
            offset: None,
            limit: None,
        }
    }

    #[tokio::test]
    async fn wide_line_read_stops_at_the_result_backstop_with_an_exact_next_offset() {
        let dir = crate::tests::support::temp::TempDir::new("read-backstop");
        let path = dir.path().join("wide.txt");
        let line = "w".repeat(600);
        let body: String = (0..2000).map(|_| format!("{line}\n")).collect();
        std::fs::write(&path, &body).unwrap();
        let backstop = crate::agent::tools::limits::DEFAULT_MAX_RESULT_CHARS;

        let output = ReadTool::new(None, None, Some(4 * 1024 * 1024), 2000)
            .call(read_args(&path))
            .await
            .unwrap();

        assert!(output.chars().count() <= backstop, "{}", output.len());
        let marker = "tool-result budget ([tool_limits] max_result_chars); re-call with offset ";
        let next = output
            .split(marker)
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|n| n.parse::<usize>().ok())
            .expect("explicit next offset");
        assert!(
            output.contains(&format!("showing lines 1-{}", next - 1)),
            "{output:.200}"
        );
        let resumed = ReadTool::new(None, None, Some(4 * 1024 * 1024), 2000)
            .call(ReadArgs {
                offset: Some(next),
                limit: Some(3),
                ..read_args(&path)
            })
            .await
            .unwrap();
        assert!(
            resumed.contains(&format!("showing lines {next}-{}", next + 2)),
            "{resumed:.200}"
        );
    }

    #[tokio::test]
    async fn single_huge_line_is_clipped_with_a_character_offset_continuation() {
        let dir = crate::tests::support::temp::TempDir::new("read-backstop");
        let path = dir.path().join("one-line.min.js");
        std::fs::write(&path, format!("ab\n{}\n", "é".repeat(300_000))).unwrap();

        let output = ReadTool::new(None, None, Some(4 * 1024 * 1024), 2000)
            .call(ReadArgs {
                offset: Some(2),
                limit: Some(1),
                ..read_args(&path)
            })
            .await
            .unwrap();

        let backstop = crate::agent::tools::limits::DEFAULT_MAX_RESULT_CHARS;
        assert!(
            output.chars().count() <= backstop,
            "{}",
            output.chars().count()
        );
        // Line 2 starts at character 4 ("a", "b", "\n" precede it).
        let shown = output
            .split("chars, showing ")
            .nth(1)
            .and_then(|rest| rest.split(';').next())
            .and_then(|n| n.parse::<usize>().ok())
            .expect("clip width");
        assert!(
            output.contains(&format!(
                "[line 2 truncated: 300000 chars, showing {shown}; continue with character_offset={}]",
                4 + shown
            )),
            "{}",
            &output[output.len() - 300..]
        );
    }

    /// mini-agent-xm2o6: a single 500 KB line is clipped to the configured
    /// width with a character_offset marker; the hashedit tag still covers
    /// the complete line, so tag-based edits remain valid.
    #[tokio::test]
    async fn long_line_is_clipped_to_line_width_and_keeps_a_full_line_hashedit_tag() {
        let dir = crate::tests::support::temp::TempDir::new("read-line-clip");
        let path = dir.path().join("bundle.min.js");
        let line = "x".repeat(500_000);
        std::fs::write(&path, format!("{line}\n")).unwrap();
        let width = crate::agent::tools::limits::DEFAULT_MAX_READ_LINE_CHARS;
        let read = || async {
            ReadTool::new(None, None, None, 2000)
                .call(read_args(&path))
                .await
                .unwrap()
        };

        let output = read().await;
        let marker = format!(
            "[line 1 truncated: 500000 chars, showing {width}; continue with character_offset={}]",
            width + 1
        );
        assert!(output.contains(&marker), "{output:.300}");
        assert!(output.chars().count() <= width + 400, "{}", output.len());
        let resumed = ReadTool::new(None, None, None, 2000)
            .call(ReadArgs {
                character_offset: Some(width + 1),
                character_limit: Some(10),
                ..read_args(&path)
            })
            .await
            .unwrap();
        assert!(resumed.contains(&format!("Characters {}-{}", width + 1, width + 10)));

        assert!(crate::agent::tools::set_edit_system(
            crate::config::types::EditSystem::Hashedit
        ));
        let tagged = read().await;
        crate::agent::tools::set_edit_system(crate::config::types::EditSystem::Similarity);
        let tag = crate::agent::tools::crc::crc32_hex(line.as_bytes());
        assert!(tagged.contains(&format!("  1|{tag} ")), "{tagged:.300}");
        assert!(tagged.contains(&marker), "{tagged:.300}");
    }

    /// mini-agent-3vutj: a read in which a line was clipped never authorizes
    /// an overwrite; an unclipped complete read still does.
    #[tokio::test]
    async fn clipped_line_read_does_not_authorize_overwrite() {
        let dir = crate::tests::support::temp::TempDir::new("read-clip-overwrite");
        let dir_path = dir.path().canonicalize().unwrap();
        let width = crate::agent::tools::limits::DEFAULT_MAX_READ_LINE_CHARS;
        let long = dir_path.join("a.txt");
        let content = "x".repeat(width + 3000);
        std::fs::write(&long, &content).unwrap();
        let short = dir_path.join("b.txt");
        std::fs::write(&short, "short\n").unwrap();
        let tracker = crate::agent::tools::ReadTracker::new(true);
        let tool = ReadTool::new_with_tracker(None, None, None, 2000, tracker.clone());
        let output = tool.call(read_args(&long)).await.unwrap();
        assert!(output.contains("truncated"), "{output:.200}");
        let (long_crc, _) =
            crate::agent::tools::write::full_text_fingerprint(content.as_bytes()).unwrap();
        assert!(!tracker.permits_full_overwrite(
            &long.to_string_lossy(),
            &std::fs::metadata(&long).unwrap(),
            long_crc,
            1
        ));
        // A repeat of the same window is still deduplicated.
        assert!(tool.call(read_args(&long)).await.is_err());
        tool.call(read_args(&short)).await.unwrap();
        let (served, _) = crate::agent::tools::write::full_text_fingerprint(b"short\n").unwrap();
        assert!(tracker.permits_full_overwrite(
            &short.to_string_lossy(),
            &std::fs::metadata(&short).unwrap(),
            served,
            1
        ));
    }

    /// mini-agent-qsttm: notebooks have their own size limit, so a 3 MiB
    /// notebook dominated by an image output reads in the virtual view under
    /// the default 1 MiB text cap.
    #[tokio::test]
    async fn three_mib_notebook_with_image_output_reads_in_virtual_view() {
        let dir = crate::tests::support::temp::TempDir::new("read-big-notebook");
        let path = dir.path().join("plots.ipynb");
        let notebook = serde_json::json!({
            "nbformat":4,"nbformat_minor":5,"metadata":{},
            "cells":[{"cell_type":"code","id":"plot","source":"plt.plot(x)","metadata":{},
                      "execution_count":1,"outputs":[{"output_type":"display_data","metadata":{},
                      "data":{"image/png":"A".repeat(3 * 1024 * 1024),"text/plain":"<Figure>"}}]}]
        })
        .to_string();
        assert!(notebook.len() > 3 * 1024 * 1024);
        std::fs::write(&path, notebook).unwrap();
        let output = ReadTool::new(None, None, None, 2000)
            .call(read_args(&path))
            .await
            .unwrap();
        assert!(output.contains("Notebook cell view:"), "{output}");
        assert!(output.contains("plt.plot(x)"), "{output}");
        assert!(output.contains("[image/png output omitted]"), "{output}");
        assert!(output.len() < 4096, "{}", output.len());
    }

    /// mini-agent-yjixs: PDFs return their text layer with page markers,
    /// large documents require pages, and scanned PDFs say so.
    #[tokio::test]
    async fn pdf_reads_extract_selected_pages_and_guide_large_or_scanned_documents() {
        use crate::agent::tools::pdf_text::test_pdf::{Content, build};
        let dir = crate::tests::support::temp::TempDir::new("read-pdf");
        let pages: Vec<Content> = (1..=25)
            .map(|n| Content::Deflated(format!("BT /F1 12 Tf 72 720 Td (Text of page {n}) Tj ET")))
            .collect();
        let path = dir.path().join("spec.pdf");
        std::fs::write(&path, build(&pages, false)).unwrap();
        let read = |pages: Option<&str>| {
            let args = ReadArgs {
                pages: pages.map(str::to_owned),
                ..read_args(&path)
            };
            async move { ReadTool::new(None, None, None, 2000).call(args).await }
        };

        let selected = read(Some("1-5")).await.unwrap();
        assert!(
            selected.contains("(25 pages; extracted text layer of page(s) 1-5;"),
            "{selected}"
        );
        assert!(
            selected.contains("--- page 1 ---\nText of page 1"),
            "{selected}"
        );
        assert!(
            selected.contains("--- page 5 ---\nText of page 5"),
            "{selected}"
        );
        assert!(!selected.contains("page 6"), "{selected}");

        let guidance = read(None).await.unwrap_err().to_string();
        assert!(guidance.contains("is a PDF with 25 pages"), "{guidance}");
        assert!(guidance.contains("pages:\"1-20\""), "{guidance}");
        assert!(!guidance.contains("UTF-8"), "{guidance}");
        assert!(read(Some("1-21")).await.is_err());

        let scanned = dir.path().join("scan.pdf");
        let image_object = crate::agent::tools::pdf_text::test_pdf::first_extra_object(1);
        std::fs::write(
            &scanned,
            crate::agent::tools::pdf_text::test_pdf::build_with(
                &[Content::Plain("q 612 0 0 792 0 0 cm /Im0 Do Q".into())],
                false,
                &format!("/XObject << /Im0 {image_object} 0 R >>"),
                vec![b"<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\x00\nendstream".to_vec()],
            ),
        )
        .unwrap();
        let output = ReadTool::new(None, None, None, 2000)
            .call(read_args(&scanned))
            .await
            .unwrap();
        assert!(
            output.contains("no text could be extracted from page(s) 1"),
            "{output}"
        );
        assert!(output.contains("probably scanned images"), "{output}");
        assert!(output.contains("pdftoppm -png"), "{output}");

        let text = dir.path().join("notes.txt");
        std::fs::write(&text, "plain\n").unwrap();
        let error = ReadTool::new(None, None, None, 2000)
            .call(ReadArgs {
                pages: Some("1".into()),
                ..read_args(&text)
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("pages applies only to PDF files"), "{error}");
    }

    #[tokio::test]
    async fn reads_under_the_backstop_are_unchanged() {
        let dir = crate::tests::support::temp::TempDir::new("read-backstop");
        let path = dir.path().join("small.txt");
        std::fs::write(&path, "one\ntwo\n").unwrap();
        let output = ReadTool::new(None, None, None, 100)
            .call(read_args(&path))
            .await
            .unwrap();
        assert!(output.ends_with("  1| one\n  2| two"), "{output}");
        assert!(!output.contains("truncated"), "{output}");
    }
}
