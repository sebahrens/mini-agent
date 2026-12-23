use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::OnceLock;

#[cfg(all(windows, feature = "mcp"))]
pub(crate) mod windows_mcp_publication;
#[cfg(target_os = "linux")]
mod workspace_spelling;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BoundedUtf8Read {
    Content(String),
    Oversized,
    InvalidUtf8,
}

pub(crate) fn read_utf8_bounded_status(
    reader: impl Read,
    max_bytes: usize,
) -> io::Result<BoundedUtf8Read> {
    let mut bytes = Vec::with_capacity(max_bytes.min(8 * 1024).saturating_add(1));
    reader
        .take(max_bytes.saturating_add(1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > max_bytes {
        return Ok(BoundedUtf8Read::Oversized);
    }
    Ok(match String::from_utf8(bytes) {
        Ok(content) => BoundedUtf8Read::Content(content),
        Err(_) => BoundedUtf8Read::InvalidUtf8,
    })
}

/// Read at most `limit` bytes of UTF-8 text: `Some((text, truncated))`, or
/// `None` when the prefix is not valid UTF-8. A multi-byte character split by
/// the limit is dropped rather than making the whole prefix invalid.
pub(crate) fn read_utf8_prefix(
    reader: impl Read,
    limit: usize,
) -> io::Result<Option<(String, bool)>> {
    let mut bytes = Vec::with_capacity(limit.min(8 * 1024).saturating_add(1));
    reader
        .take(limit.saturating_add(1) as u64)
        .read_to_end(&mut bytes)?;
    let truncated = bytes.len() > limit;
    bytes.truncate(limit);
    match String::from_utf8(bytes) {
        Ok(text) => Ok(Some((text, truncated))),
        Err(error) => {
            let utf8 = error.utf8_error();
            // Only an incomplete character at the cut is tolerated.
            if truncated && utf8.error_len().is_none() {
                let valid = utf8.valid_up_to();
                let mut bytes = error.into_bytes();
                bytes.truncate(valid);
                Ok(String::from_utf8(bytes).ok().map(|text| (text, true)))
            } else {
                Ok(None)
            }
        }
    }
}

/// A canonical workspace directory plus the filesystem identity captured when
/// an ACP session was created.  Keeping the pathname alone is insufficient:
/// an attacker could rename the directory and replace it with a symlink (or a
/// different directory) while a long-lived session is still active.
#[derive(Debug)]
pub(crate) struct WorkspaceBinding {
    root: PathBuf,
    #[cfg(target_os = "linux")]
    spelling: workspace_spelling::WorkspaceSpelling,
    directory: std::fs::File,
    capability: cap_std::fs::Dir,
    /// Physical identity only: the held `directory` descriptor is the retained
    /// object, so no further duplicate descriptor is kept.
    identity: crate::fs::FileIdentity,
    /// Per-binding `validate` calls (any thread), for "validated once per effect" tests.
    #[cfg(test)]
    validations: std::sync::atomic::AtomicUsize,
}

/// `(previews, markdown files seen, scan capped)` from
/// [`WorkspaceBinding::read_relative_recent_first_lines`].
#[cfg(feature = "memory")]
pub(crate) type RecentFirstLines = (Vec<(String, String, bool)>, usize, bool);

/// Definition files read from one layer, plus the names skipped past the file limit.
pub(crate) type DefinitionLayer = (Vec<(String, Result<String, String>)>, Vec<String>);

impl WorkspaceBinding {
    /// Bounded compatibility data, never a persisted workspace capability.
    /// Check the path size before canonicalization or any owned encoding, and
    /// validate the binding after folding in the already-retained identity.
    pub(crate) fn compatibility_fingerprint(&self) -> Result<[u8; 32], String> {
        use sha2::{Digest, Sha256};
        const MAX_ROOT_ENCODING_BYTES: usize = 4 * 1024 * 1024;
        let mut hash = Sha256::new();
        hash.update(b"mini-agent.workspace-compatibility.v1\0");
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let bytes = self.root.as_os_str().as_bytes();
            if bytes.len() > MAX_ROOT_ENCODING_BYTES {
                return Err("workspace path exceeds compatibility limits".into());
            }
            hash.update(b"unix-path\0");
            hash.update(bytes);
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            // Iterating the borrowed encoding does not allocate a Vec/String.
            if self
                .root
                .as_os_str()
                .encode_wide()
                .take(MAX_ROOT_ENCODING_BYTES / 2 + 1)
                .count()
                > MAX_ROOT_ENCODING_BYTES / 2
            {
                return Err("workspace path exceeds compatibility limits".into());
            }
            hash.update(b"windows-path\0");
            for unit in self.root.as_os_str().encode_wide() {
                hash.update(unit.to_le_bytes());
            }
        }
        // `identity` is the immutable captured value, so one validation after
        // it is folded in establishes the same fact as a bracketing pair.
        hash.update(self.identity.fingerprint());
        self.validate()?;
        Ok(hash.finalize().into())
    }

    pub(crate) fn capture(path: &Path) -> io::Result<Self> {
        let root = std::fs::canonicalize(path)?;
        if root.parent().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "filesystem root cannot be used as a workspace",
            ));
        }
        let capability = cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
        #[cfg(not(windows))]
        let directory = std::fs::File::open(&root)?;
        #[cfg(windows)]
        let directory = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
            };
            std::fs::OpenOptions::new()
                .read(true)
                // Excluding FILE_SHARE_DELETE pins the directory name while
                // the ACP session's binding is alive.
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(&root)?
        };
        let (metadata, identity) = crate::fs::file_identity(&directory)?;
        let capability_file = capability.try_clone()?.into_std_file();
        let (_, capability_identity) = crate::fs::file_identity(&capability_file)?;
        crate::fs::ensure_same_identity(&root, &identity, &capability_identity)?;
        if !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workspace path is not a directory",
            ));
        }
        #[cfg(target_os = "linux")]
        let spelling = workspace_spelling::WorkspaceSpelling::capture(path, &root)?;
        Ok(Self {
            root,
            #[cfg(target_os = "linux")]
            spelling,
            directory,
            capability,
            identity,
            #[cfg(test)]
            validations: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    /// Duplicate this exact retained directory capability without reopening its
    /// pathname. Partial failure drops every already-created owned duplicate.
    #[cfg(any(test, feature = "mcp"))]
    pub(crate) fn try_clone(&self) -> io::Result<Self> {
        self.try_clone_with(|capability, _directory| capability.try_clone())
    }

    #[cfg(any(test, feature = "mcp"))]
    fn try_clone_with(
        &self,
        duplicate: impl FnOnce(&cap_std::fs::Dir, &std::fs::File) -> io::Result<cap_std::fs::Dir>,
    ) -> io::Result<Self> {
        self.validate().map_err(io::Error::other)?;
        let directory = self.directory.try_clone()?;
        let capability = duplicate(&self.capability, &directory)?;
        let clone = Self {
            root: self.root.clone(),
            #[cfg(target_os = "linux")]
            spelling: self.spelling.clone(),
            directory,
            capability,
            identity: self.identity,
            #[cfg(test)]
            validations: std::sync::atomic::AtomicUsize::new(0),
        };
        self.validate().map_err(io::Error::other)?;
        clone.validate().map_err(io::Error::other)?;
        Ok(clone)
    }

    /// Validate the retained application-private root without creating it or
    /// repairing mode/ACL. This is distinct from ordinary public workspaces.
    pub(crate) fn validate_private_root(&self) -> io::Result<()> {
        self.validate().map_err(io::Error::other)?;
        crate::fs::validate_private_directory(&self.directory)?;
        self.validate().map_err(io::Error::other)
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn spelled_root(&self) -> &Path {
        self.spelling.path()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn spelling_links(&self) -> &[workspace_spelling::WorkspaceLink] {
        self.spelling.links()
    }

    pub(crate) fn logical_relative_path(&self, path: &Path) -> io::Result<PathBuf> {
        self.normalize_relative(path)
            .map(|relative| self.root.join(relative))
    }

    pub(crate) fn open_relative(&self, path: &Path) -> io::Result<std::fs::File> {
        let path = self.normalize_relative(path)?;
        let (parent, name) = self.open_parent(&path, false)?;
        open_file_no_follow(&parent, &name)
    }

    /// Open a retained-capability regular file without following links or
    /// blocking on a FIFO swapped into its name.
    pub(crate) fn open_regular_relative(&self, path: &Path) -> io::Result<std::fs::File> {
        let path = self.normalize_relative(path)?;
        let (parent, name) = self.open_parent(&path, false)?;
        open_file_no_follow_impl(&parent, &name, true)
    }

    /// Return the workspace-relative prefix of `path` whose final component is
    /// a symbolic link (or Windows reparse point), if any.
    ///
    /// Bound-workspace opens deliberately refuse to follow links, so callers
    /// use this after a failed open to explain the refusal instead of
    /// surfacing a raw `ELOOP`/`ENOTDIR`. Lookup is diagnostic only: it walks
    /// the retained capability without following links and never grants
    /// access.
    pub(crate) fn symlink_component(&self, path: &Path) -> Option<PathBuf> {
        let path = self.normalize_relative(path).ok()?;
        let mut directory = open_dir_no_follow(&self.capability, OsStr::new(".")).ok()?;
        let mut prefix = PathBuf::new();
        for component in path.components() {
            let std::path::Component::Normal(name) = component else {
                continue;
            };
            prefix.push(name);
            let metadata = directory.symlink_metadata(name).ok()?;
            if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
                return Some(prefix);
            }
            if !metadata.is_dir() {
                return None;
            }
            directory = open_dir_no_follow(&directory, name).ok()?;
        }
        None
    }

    pub(crate) fn open_dir_relative(&self, path: &Path) -> io::Result<cap_std::fs::Dir> {
        let path = self.normalize_relative(path)?;
        self.open_directory_path(&path, false)
    }

    pub(crate) fn open_relative_directory_file(&self, path: &Path) -> io::Result<std::fs::File> {
        self.open_dir_relative(path)
            .map(cap_std::fs::Dir::into_std_file)
    }

    #[cfg(test)]
    pub(crate) fn read_relative_dir_files(
        &self,
        path: &Path,
        extension: &str,
    ) -> io::Result<Vec<(String, String)>> {
        let directory = self.open_dir_relative(path)?;
        let mut files = Vec::new();
        for entry in directory.read_dir(".")? {
            let entry = entry?;
            let name = entry.file_name();
            let candidate = Path::new(&name);
            if candidate
                .extension()
                .is_some_and(|value| value == extension)
                && let Some(stem) = candidate.file_stem().and_then(|value| value.to_str())
            {
                let display_path = self.root().join(path).join(candidate);
                let mut file = match open_file_no_follow(&directory, &name) {
                    Ok(file) => file,
                    Err(error) => {
                        tracing::warn!(path = %display_path.display(), %error, "could not read workspace prompt file");
                        continue;
                    }
                };
                let mut content = String::new();
                if let Err(error) = file.read_to_string(&mut content) {
                    tracing::warn!(path = %display_path.display(), %error, "could not read workspace prompt file");
                    continue;
                }
                files.push((stem.to_string(), content));
            }
        }
        Ok(files)
    }

    #[cfg(test)]
    pub(crate) fn read_relative_dir_files_bounded_status(
        &self,
        path: &Path,
        extension: &str,
        max_bytes: usize,
    ) -> io::Result<Vec<(String, Result<String, String>)>> {
        let directory = self.open_dir_relative(path)?;
        let mut files = Vec::new();
        for entry in directory.read_dir(".")? {
            let entry = entry?;
            let name = entry.file_name();
            let candidate = Path::new(&name);
            if candidate.extension().is_none_or(|value| value != extension) {
                continue;
            }
            let Some(stem) = candidate.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            let content = match open_file_no_follow(&directory, &name) {
                Ok(file) => match read_utf8_bounded_status(file, max_bytes) {
                    Ok(BoundedUtf8Read::Content(content)) => Ok(content),
                    Ok(BoundedUtf8Read::Oversized) => {
                        Err(format!("exceeds the {max_bytes}-byte limit"))
                    }
                    Ok(BoundedUtf8Read::InvalidUtf8) => Err("is not valid UTF-8".to_string()),
                    Err(error) => Err(format!("could not be read: {error}")),
                },
                Err(error) => Err(format!("could not be opened: {error}")),
            };
            files.push((stem.to_string(), content));
        }
        Ok(files)
    }

    /// Probe a definition's existence without reading content or following links.
    #[cfg(any(test, feature = "subagents"))]
    pub(crate) fn has_relative_regular_file(&self, path: &Path) -> bool {
        let Ok(path) = self.normalize_relative(path) else {
            return false;
        };
        let Ok((parent, name)) = self.open_parent(&path, false) else {
            return false;
        };
        open_file_no_follow_impl(&parent, &name, true).is_ok()
    }

    /// Enumerate a bounded project definition layer before reading any files.
    /// Oversized layers fail closed; directory order cannot select a partial layer.
    /// Names of the plain (non-symlink) subdirectories directly under
    /// `path`, sorted; at most `max_entries` entries are scanned.
    pub(crate) fn relative_subdirectories(
        &self,
        path: &Path,
        max_entries: usize,
    ) -> io::Result<Vec<String>> {
        let directory = self.open_dir_relative(path)?;
        let mut names = Vec::new();
        for entry in directory.read_dir(".")?.take(max_entries) {
            let Ok(entry) = entry else { continue };
            // cap-std file types never follow a final symlink.
            if entry.file_type().is_ok_and(|kind| kind.is_dir())
                && let Some(name) = entry.file_name().to_str()
            {
                names.push(name.to_owned());
            }
        }
        names.sort_unstable();
        Ok(names)
    }

    pub(crate) fn read_relative_definition_layer(
        &self,
        path: &Path,
        extension: &str,
        max_bytes: usize,
        max_entries: usize,
        max_files: usize,
    ) -> io::Result<Vec<(String, Result<String, String>)>> {
        self.read_relative_definition_layer_inner(
            path,
            extension,
            max_bytes,
            max_entries,
            max_files,
            false,
        )
        .map(|(entries, _)| entries)
    }

    /// Like [`Self::read_relative_definition_layer`], but a layer with more
    /// than `max_files` matching files degrades instead of failing: the first
    /// `max_files` names in sorted order are read and the remaining file
    /// names are returned so the caller can report them.
    pub(crate) fn read_relative_definition_layer_degrading(
        &self,
        path: &Path,
        extension: &str,
        max_bytes: usize,
        max_entries: usize,
        max_files: usize,
    ) -> io::Result<DefinitionLayer> {
        self.read_relative_definition_layer_inner(
            path,
            extension,
            max_bytes,
            max_entries,
            max_files,
            true,
        )
    }

    fn read_relative_definition_layer_inner(
        &self,
        path: &Path,
        extension: &str,
        max_bytes: usize,
        max_entries: usize,
        max_files: usize,
        degrade: bool,
    ) -> io::Result<DefinitionLayer> {
        let directory = self.open_dir_relative(path)?;
        let mut names = Vec::new();
        for (index, entry) in directory.read_dir(".")?.enumerate() {
            if index >= max_entries {
                return Err(io::Error::other(
                    "project definition directory exceeds entry limit",
                ));
            }
            let name = entry?.file_name();
            let candidate = Path::new(&name);
            if candidate
                .extension()
                .is_some_and(|value| value == extension)
                && candidate
                    .file_stem()
                    .is_some_and(|value| value.to_str().is_some())
            {
                if !degrade && names.len() >= max_files {
                    return Err(io::Error::other(
                        "project definition directory exceeds file limit",
                    ));
                }
                names.push(name);
            }
        }
        names.sort_unstable();
        let skipped = if names.len() > max_files {
            names
                .split_off(max_files)
                .into_iter()
                .map(|name| name.to_string_lossy().into_owned())
                .collect()
        } else {
            Vec::new()
        };
        let entries = names
            .into_iter()
            .map(|name| {
                let stem = Path::new(&name)
                    .file_stem()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_string();
                let content = open_file_no_follow_impl(&directory, &name, true)
                    .and_then(|file| read_utf8_bounded_status(file, max_bytes))
                    .map_err(|error| format!("could not be read: {error}"))
                    .and_then(|content| match content {
                        BoundedUtf8Read::Content(content) => Ok(content),
                        BoundedUtf8Read::Oversized => {
                            Err(format!("exceeds the {max_bytes}-byte limit"))
                        }
                        BoundedUtf8Read::InvalidUtf8 => Err("is not valid UTF-8".to_string()),
                    });
                (stem, content)
            })
            .collect();
        Ok((entries, skipped))
    }

    /// Bounded first-line previews from one retained directory. Enumeration is
    /// complete before selection; overfull directories never select a partial
    /// prefix based on filesystem iteration order. No links or special files.
    #[cfg(all(feature = "memory", test))]
    pub(crate) fn read_relative_first_lines(
        &self,
        path: &Path,
        max_entries: usize,
        max_files: usize,
        max_line_bytes: usize,
    ) -> io::Result<Vec<(String, String, bool)>> {
        let directory = self.open_dir_relative(path)?;
        let mut names = Vec::new();
        for (index, entry) in directory.read_dir(".")?.enumerate() {
            if index >= max_entries {
                return Err(io::Error::other("note directory exceeds entry limit"));
            }
            let name = entry?.file_name();
            let candidate = Path::new(&name);
            if candidate.extension().is_none_or(|value| value != "md") {
                continue;
            }
            if names.len() >= max_files {
                return Err(io::Error::other("note directory exceeds file limit"));
            }
            names.push(name);
        }
        names.sort_unstable();
        Self::first_lines_of(&directory, names, max_line_bytes)
    }

    /// Like [`Self::read_relative_first_lines`] but never fails on volume:
    /// scans at most `max_entries` directory entries, keeps the `max_files`
    /// most recently modified `.md` files (newest first, ties by name) and
    /// returns their first lines plus the number of `.md` files seen and
    /// whether the scan stopped at `max_entries` (the count is then a lower
    /// bound).
    #[cfg(feature = "memory")]
    pub(crate) fn read_relative_recent_first_lines(
        &self,
        path: &Path,
        max_entries: usize,
        max_files: usize,
        max_line_bytes: usize,
    ) -> io::Result<RecentFirstLines> {
        let directory = self.open_dir_relative(path)?;
        let mut candidates = Vec::new();
        let mut capped = false;
        for (index, entry) in directory.read_dir(".")?.enumerate() {
            if index >= max_entries {
                capped = true;
                break;
            }
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            if Path::new(&name)
                .extension()
                .is_none_or(|value| value != "md")
            {
                continue;
            }
            // cap-std entry metadata never follows a final symlink.
            let modified = entry
                .metadata()
                .ok()
                .and_then(|metadata| metadata.modified().ok())
                .map(cap_std::time::SystemTime::into_std);
            candidates.push((modified, name));
        }
        let total = candidates.len();
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        candidates.truncate(max_files);
        let names = candidates.into_iter().map(|(_, name)| name).collect();
        Ok((
            Self::first_lines_of(&directory, names, max_line_bytes)?,
            total,
            capped,
        ))
    }

    #[cfg(feature = "memory")]
    fn first_lines_of(
        directory: &cap_std::fs::Dir,
        names: Vec<std::ffi::OsString>,
        max_line_bytes: usize,
    ) -> io::Result<Vec<(String, String, bool)>> {
        use std::io::BufRead;
        let mut previews = Vec::new();
        for name in names {
            let Some(stem) = Path::new(&name).file_stem().and_then(OsStr::to_str) else {
                continue;
            };
            let Ok(file) = open_file_no_follow_impl(directory, &name, true) else {
                continue;
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if file.metadata()?.nlink() != 1 {
                    continue;
                }
            }
            #[cfg(windows)]
            if crate::fs::windows_file_link_count(&file)? != 1 {
                continue;
            }
            // The take bounds BufReader's read-ahead too. Decode only the first
            // line, so malformed later content cannot hide a valid index line.
            let mut reader =
                std::io::BufReader::new(file.take(max_line_bytes.saturating_add(1) as u64));
            let mut line = Vec::new();
            reader.read_until(b'\n', &mut line)?;
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            if let Some((line, truncated)) = read_utf8_prefix(line.as_slice(), max_line_bytes)? {
                previews.push((stem.to_string(), line, truncated));
            }
        }
        Ok(previews)
    }

    /// Each named context file in the workspace, read up to `max_bytes`:
    /// `(directory, name, content, truncated)`. A file that is not UTF-8 is
    /// skipped; one larger than `max_bytes` is never read whole.
    pub(crate) fn read_root_context_files(
        &self,
        names: &[&str],
        max_bytes: usize,
    ) -> Vec<(PathBuf, String, String, bool, crate::fs::CheckedMetadata)> {
        let mut files = Vec::new();
        // Only the retained root is eligible. No ambient ancestor is opened,
        // and regular-only opens reject FIFO replacements without blocking.
        for name in names {
            if let Ok(file) = open_file_no_follow_impl(&self.capability, OsStr::new(name), true)
                && let Ok(identity) = crate::fs::checked_file_metadata(&file)
                && let Ok(Some((content, truncated))) = read_utf8_prefix(file, max_bytes)
            {
                files.push((
                    self.root.clone(),
                    (*name).to_string(),
                    content,
                    truncated,
                    identity,
                ));
            }
        }
        files
    }

    /// One context file at a retained-root-relative path (for example
    /// `.claude/CLAUDE.md`), read up to `max_bytes` without following links.
    /// `None` when it is absent, not a regular file or not UTF-8.
    pub(crate) fn read_relative_context_file(
        &self,
        path: &Path,
        max_bytes: usize,
    ) -> Option<(String, bool, crate::fs::CheckedMetadata)> {
        let file = self.open_regular_relative(path).ok()?;
        let identity = crate::fs::checked_file_metadata(&file).ok()?;
        let (content, truncated) = read_utf8_prefix(file, max_bytes).ok().flatten()?;
        Some((content, truncated, identity))
    }

    pub(crate) fn create_relative_atomic(&self, path: &Path, content: &[u8]) -> io::Result<()> {
        self.create_relative_atomic_policy(path, content, false)
    }

    pub(crate) fn create_relative_private_atomic(
        &self,
        path: &Path,
        content: &[u8],
    ) -> io::Result<()> {
        self.validate().map_err(io::Error::other)?;
        self.create_relative_atomic_policy(path, content, true)?;
        self.validate().map_err(io::Error::other)
    }

    fn create_relative_atomic_policy(
        &self,
        path: &Path,
        content: &[u8],
        private: bool,
    ) -> io::Result<()> {
        let path = self.normalize_relative(path)?;
        let (parent, name) = self.open_parent(&path, true)?;
        let temp = sibling_temp_name(&name);
        let result = (|| {
            {
                // Exclude every guarded spawn while the writable descriptor exists: a
                // concurrent fork would copy it into a child until that child's exec,
                // and an immediate exec of this file would fail with ETXTBSY.
                let _exec_write = crate::process_creation::executable_write_guard();
                let mut options = cap_std::fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use cap_std::fs::OpenOptionsExt;
                    // Workspace files follow ordinary creation semantics: the
                    // caller's umask narrows 0666. Private application state uses
                    // the separate restrictive atomic-write helpers in `fs`.
                    options.mode(0o666);
                }
                let mut file = parent.open_with(&temp, &options)?;
                if private {
                    crate::fs::prepare_new_private_file(&file.try_clone()?.into_std())?;
                }
                file.write_all(content)?;
                file.flush()?;
                // Close the writer before the file becomes reachable by its final
                // name so it is never open for writing while another thread can
                // exec it (ETXTBSY).
                drop(file);
            }
            match parent.hard_link(&temp, &parent, &name) {
                Ok(()) => Ok(()),
                // Filesystems without link(2) (exFAT/FAT, some SMB/FUSE): a
                // no-replace rename gives the same create-only publication.
                Err(error) if hard_link_unsupported(&error) => {
                    rename_no_replace_relative(&parent, &temp, &name).map_err(|_| error)
                }
                Err(error) => Err(error),
            }
        })();
        let _ = parent.remove_file(&temp);
        result
    }

    /// Replace a workspace file whose contents the caller does not claim to have
    /// based its replacement on. Only inode identity is enforced.
    #[cfg(any(feature = "js", test))]
    pub(crate) fn replace_relative_atomic(
        &self,
        path: &Path,
        content: &[u8],
        expected: &crate::fs::CheckedMetadata,
    ) -> io::Result<()> {
        self.replace_relative_atomic_with_hook(path, content, expected, None, || {})
    }

    /// Replace a workspace file only while it still holds exactly the bytes the
    /// replacement was computed from. An editor or background job that rewrote
    /// the same inode after the agent read it is not overwritten.
    pub(crate) fn replace_relative_atomic_expecting(
        &self,
        path: &Path,
        content: &[u8],
        expected: &crate::fs::CheckedMetadata,
        base: &crate::fs::ContentDigest,
    ) -> io::Result<()> {
        self.replace_relative_atomic_with_hook(path, content, expected, Some(base), || {})
    }

    fn replace_relative_atomic_with_hook(
        &self,
        path: &Path,
        content: &[u8],
        expected: &crate::fs::CheckedMetadata,
        base: Option<&crate::fs::ContentDigest>,
        before_final_identity_check: impl FnOnce(),
    ) -> io::Result<()> {
        self.replace_relative_atomic_with_hook_and_cancellation(
            path,
            content,
            expected,
            base,
            false,
            before_final_identity_check,
            None,
        )
    }

    pub(crate) fn replace_relative_private_atomic_expecting(
        &self,
        path: &Path,
        content: &[u8],
        expected: &crate::fs::CheckedMetadata,
        base: &crate::fs::ContentDigest,
    ) -> io::Result<()> {
        self.validate().map_err(io::Error::other)?;
        self.replace_relative_atomic_with_hook_and_cancellation(
            path,
            content,
            expected,
            Some(base),
            true,
            || {},
            None,
        )?;
        self.validate().map_err(io::Error::other)
    }

    pub(crate) fn replace_relative_atomic_expecting_cancellable(
        &self,
        path: &Path,
        content: &[u8],
        expected: &crate::fs::CheckedMetadata,
        base: &crate::fs::ContentDigest,
        cancellation: &crate::fs::AtomicWriteCancellation,
    ) -> io::Result<()> {
        self.replace_relative_atomic_with_hook_and_cancellation(
            path,
            content,
            expected,
            Some(base),
            false,
            || {},
            Some(cancellation),
        )
    }

    // Private config publication shares the existing identity/content exchange
    // while ordinary notebook publication retains its cancellation decision.
    #[allow(clippy::too_many_arguments)]
    fn replace_relative_atomic_with_hook_and_cancellation(
        &self,
        path: &Path,
        content: &[u8],
        expected: &crate::fs::CheckedMetadata,
        base: Option<&crate::fs::ContentDigest>,
        private: bool,
        before_final_identity_check: impl FnOnce(),
        cancellation: Option<&crate::fs::AtomicWriteCancellation>,
    ) -> io::Result<()> {
        if !expected.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workspace replacement target is not a regular file",
            ));
        }
        let path = self.normalize_relative(path)?;
        let (parent, name) = self.open_parent(&path, false)?;
        let current = open_file_no_follow(&parent, &name)?;
        let current_metadata = crate::fs::checked_file_metadata(&current)?;
        if !current_metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workspace replacement target is not a regular file",
            ));
        }
        crate::fs::ensure_same_file(&path, expected, &current_metadata)?;
        if let Some(base) = base
            && !base.matches_file(&current)?
        {
            return Err(crate::fs::stale_content_error(&path));
        }
        // Kept open so the replacement can inherit its owner and attributes.
        let original = current;
        let temp = sibling_temp_name(&name);
        let result = (|| {
            let mut options = cap_std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use cap_std::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = parent.open_with(&temp, &options)?;
            if private {
                crate::fs::prepare_new_private_file(&file.try_clone()?.into_std())?;
            }
            file.write_all(content)?;
            file.flush()?;
            let file = file.into_std();
            if !private {
                // Best effort: ownership and extended attributes (ACLs on
                // Linux, Finder tags and provenance on macOS) follow the
                // content; the mode is applied last because chown clears
                // set-id bits.
                copy_file_identity(&original, &file);
                file.set_permissions(expected.permissions())?;
            }
            drop(original);
            let replacement_metadata = crate::fs::checked_file_metadata(&file)?;
            drop(file);
            let current = open_file_no_follow(&parent, &name)?;
            let current_metadata = crate::fs::checked_file_metadata(&current)?;
            if !current_metadata.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "workspace replacement target is not a regular file",
                ));
            }
            crate::fs::ensure_same_file(&path, expected, &current_metadata)?;
            if let Some(base) = base
                && !base.matches_file(&current)?
            {
                return Err(crate::fs::stale_content_error(&path));
            }
            drop(current);
            before_final_identity_check();
            if let Some(cancellation) = cancellation {
                cancellation.publish(|| exchange_relative(&parent, &temp, &name))?;
            } else {
                exchange_relative(&parent, &temp, &name)?;
            }

            if entry_matches_regular_file(&parent, &temp, expected)? {
                // The exchange displaced the approved inode to `temp`. Validate
                // its contents at the publication point rather than before it,
                // so a rewrite of that inode racing the final check is still
                // caught and rolled back.
                if let Some(base) = base {
                    let displaced = open_file_no_follow(&parent, &temp)?;
                    let unchanged = base.matches_file(&displaced)?;
                    drop(displaced);
                    if !unchanged {
                        restore_after_failed_exchange(
                            &parent,
                            &temp,
                            &name,
                            &replacement_metadata,
                        )?;
                        return Err(crate::fs::stale_content_error(&path));
                    }
                }
                parent.remove_file(&temp)?;
                return Ok(());
            }

            restore_after_failed_exchange(&parent, &temp, &name, &replacement_metadata)?;
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("Path changed after permission check: {}", path.display()),
            ))
        })();
        let _ = parent.remove_file(&temp);
        result
    }

    /// Retire one exact file into a newly-created private sibling directory before
    /// checking the displaced identity/content. A raced foreign file is retained,
    /// never deleted; restoration is create-only if its original name is occupied.
    pub(crate) fn retire_relative_expecting(
        &self,
        path: &Path,
        expected: &crate::fs::CheckedMetadata,
        base: &crate::fs::ContentDigest,
    ) -> io::Result<()> {
        #[cfg(windows)]
        {
            self.validate().map_err(io::Error::other)?;
            let path = self.normalize_relative(path)?;
            let (parent, name) = self.open_parent(&path, false)?;
            let directory = parent.try_clone()?.into_std_file();
            crate::fs::windows_retire_leaf_relative(&directory, &name, expected, base, &path)?;
            self.validate().map_err(io::Error::other)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (path, expected, base);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "checked file retirement is unsupported on this platform",
            ))
        }
        #[cfg(unix)]
        {
            use cap_std::fs::DirBuilderExt;
            self.validate().map_err(io::Error::other)?;
            let path = self.normalize_relative(path)?;
            let (parent, name) = self.open_parent(&path, false)?;
            let current = open_file_no_follow(&parent, &name)?;
            crate::fs::ensure_same_file(
                &path,
                expected,
                &crate::fs::checked_file_metadata(&current)?,
            )?;
            if !base.matches_file(&current)? {
                return Err(crate::fs::stale_content_error(&path));
            }
            drop(current);
            let quarantine = sibling_temp_name(&name);
            let mut builder = cap_std::fs::DirBuilder::new();
            builder.mode(0o700);
            parent.create_dir_with(&quarantine, &builder)?;
            let directory = open_dir_no_follow(&parent, &quarantine)?;
            if let Err(error) = parent.rename(&name, &directory, "retired") {
                let _ = parent.remove_dir(&quarantine);
                return Err(error);
            }
            let displaced = open_file_no_follow(&directory, OsStr::new("retired"));
            let matches = displaced.as_ref().ok().is_some_and(|file| {
                crate::fs::checked_file_metadata(file)
                    .and_then(|actual| crate::fs::ensure_same_file(&path, expected, &actual))
                    .is_ok()
                    && base.matches_file(file).unwrap_or(false)
            });
            drop(displaced);
            if !matches {
                // hard_link refuses an existing destination. Never overwrite a
                // concurrently created editor file when rolling back the race.
                if directory.hard_link("retired", &parent, &name).is_ok() {
                    directory.remove_file("retired")?;
                    drop(directory);
                    parent.remove_dir(&quarantine)?;
                }
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "file changed during retirement; displaced bytes retained",
                ));
            }
            directory.remove_file("retired")?;
            drop(directory);
            parent.remove_dir(&quarantine)?;
            self.validate().map_err(io::Error::other)
        }
    }

    fn open_parent(
        &self,
        path: &Path,
        create_missing: bool,
    ) -> io::Result<(cap_std::fs::Dir, OsString)> {
        let name = path.file_name().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "workspace target has no file name",
            )
        })?;
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        Ok((
            self.open_directory_path(parent, create_missing)?,
            name.to_os_string(),
        ))
    }

    fn open_directory_path(
        &self,
        path: &Path,
        create_missing: bool,
    ) -> io::Result<cap_std::fs::Dir> {
        // Open `.` relative to the retained capability to get an independent
        // file description. A plain descriptor clone shares its directory
        // cursor on Unix, so one search could otherwise consume another.
        let mut directory = open_dir_no_follow(&self.capability, OsStr::new("."))?;
        for component in path.components() {
            let std::path::Component::Normal(name) = component else {
                if matches!(component, std::path::Component::CurDir) {
                    continue;
                }
                return Err(contained_path_error(path));
            };
            directory = match open_dir_no_follow(&directory, name) {
                Ok(child) => child,
                Err(error) if create_missing && error.kind() == io::ErrorKind::NotFound => {
                    match directory.create_dir(name) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(error) => return Err(error),
                    }
                    open_dir_no_follow(&directory, name)?
                }
                Err(error) => return Err(error),
            };
        }
        Ok(directory)
    }

    fn normalize_relative(&self, path: &Path) -> io::Result<PathBuf> {
        let mut normalized = PathBuf::new();
        for component in path.components() {
            match component {
                std::path::Component::CurDir => {}
                std::path::Component::Normal(part) => normalized.push(part),
                _ => {
                    return Err(contained_path_error(path));
                }
            }
        }
        if normalized.as_os_str().is_empty() {
            normalized.push(".");
        }
        Ok(normalized)
    }

    pub(crate) fn try_clone_directory_file(&self) -> io::Result<std::fs::File> {
        self.directory.try_clone()
    }

    #[cfg(test)]
    pub(crate) fn validation_count(&self) -> usize {
        self.validations.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Fail closed if the canonical target or its directory identity changed.
    /// Consumers call this immediately before each filesystem/process effect.
    pub(crate) fn validate(&self) -> Result<(), String> {
        #[cfg(test)]
        VALIDATE_CALLS.with(|calls| calls.set(calls.get() + 1));
        #[cfg(test)]
        self.validations
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        #[cfg(target_os = "linux")]
        self.spelling
            .validate()
            .map_err(|_| "workspace spelling changed after session creation".to_string())?;
        let canonical = std::fs::canonicalize(&self.root)
            .map_err(|error| format!("workspace binding is unavailable: {error}"))?;
        if canonical != self.root {
            return Err("workspace binding changed after session creation".to_string());
        }
        let metadata = crate::fs::checked_path_metadata(&canonical)
            .map_err(|error| format!("workspace binding is unavailable: {error}"))?;
        if !metadata.is_dir() {
            return Err("workspace binding is no longer a directory".to_string());
        }
        crate::fs::ensure_same_identity(&canonical, &self.identity, &metadata.identity())
            .map_err(|_| "workspace binding identity changed after session creation".to_string())?;
        let (_, held) = crate::fs::file_identity(&self.directory)
            .map_err(|error| format!("workspace binding handle is unavailable: {error}"))?;
        crate::fs::ensure_same_identity(&canonical, &self.identity, &held)
            .map_err(|_| "workspace binding handle identity changed".to_string())?;
        Ok(())
    }
}

impl WorkspaceBinding {
    /// Validate this binding right after `validated` (a binding of the same
    /// workspace) passed `validate()` in the same check. When both name the
    /// same path and directory identity, the path was just canonicalized and
    /// compared, so only this binding's own held descriptor is re-checked by
    /// identity (one fstat). Any difference falls back to the full `validate`,
    /// and nothing is cached across calls.
    #[cfg(feature = "mcp")]
    pub(crate) fn validate_after(&self, validated: &Self) -> Result<(), String> {
        if self.root != validated.root
            || crate::fs::ensure_same_identity(&self.root, &self.identity, &validated.identity)
                .is_err()
        {
            return self.validate();
        }
        #[cfg(target_os = "linux")]
        self.spelling
            .validate()
            .map_err(|_| "workspace spelling changed after session creation".to_string())?;
        let (_, held) = crate::fs::file_identity(&self.directory)
            .map_err(|error| format!("workspace binding handle is unavailable: {error}"))?;
        crate::fs::ensure_same_identity(&self.root, &self.identity, &held)
            .map_err(|_| "workspace binding handle identity changed".to_string())
    }
}

#[cfg(test)]
thread_local! {
    /// `WorkspaceBinding::validate` calls on this thread, for "validated once" tests.
    pub(crate) static VALIDATE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Fixed-length sibling name, independent of the target's own name so a valid
/// name near NAME_MAX still has a valid staging name.
fn sibling_temp_name(_name: &OsStr) -> OsString {
    OsString::from(format!(".mini-agent-{}", uuid::Uuid::new_v4()))
}

/// Whether `link(2)` failed because the filesystem cannot hard-link (as
/// opposed to the target existing or another real error).
fn hard_link_unsupported(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(
            error.raw_os_error(),
            Some(code) if code == libc::EPERM
                || code == libc::ENOTSUP
                || code == libc::EOPNOTSUPP
                || code == libc::ENOSYS
                || code == libc::EMLINK
        )
    }
    #[cfg(not(unix))]
    {
        error.kind() == io::ErrorKind::Unsupported
    }
}

/// Atomically exchange two names in one retained directory. The old target is
/// left at `replacement`, allowing its identity to be validated after the
/// publication point without a check-to-rename race.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(unsafe_code)]
fn exchange_relative(
    directory: &cap_std::fs::Dir,
    replacement: &OsStr,
    target: &OsStr,
) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let replacement = CString::new(replacement.as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "workspace path component contains NUL",
        )
    })?;
    let target = CString::new(target.as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "workspace path component contains NUL",
        )
    })?;
    #[cfg(target_os = "linux")]
    // SAFETY: the names and retained directory descriptor remain valid for
    // this syscall, which confines the exchange to the held directory.
    let result = unsafe {
        crate::fs::linux_renameat2(
            directory.as_raw_fd(),
            replacement.as_ptr(),
            directory.as_raw_fd(),
            target.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    #[cfg(target_os = "macos")]
    // SAFETY: the names and retained directory descriptor remain valid for
    // this syscall, which confines the swap to the held directory.
    let result = unsafe {
        libc::renameatx_np(
            directory.as_raw_fd(),
            replacement.as_ptr(),
            directory.as_raw_fd(),
            target.as_ptr(),
            libc::RENAME_SWAP,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(unsafe_code)]
fn rename_no_replace_relative(
    directory: &cap_std::fs::Dir,
    source: &OsStr,
    target: &OsStr,
) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let source = CString::new(source.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path component contains NUL"))?;
    let target = CString::new(target.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path component contains NUL"))?;
    #[cfg(target_os = "linux")]
    // SAFETY: the names and retained directory descriptor remain valid for
    // this syscall, which confines the rename to the held directory.
    let result = unsafe {
        crate::fs::linux_renameat2(
            directory.as_raw_fd(),
            source.as_ptr(),
            directory.as_raw_fd(),
            target.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    // SAFETY: the names and retained directory descriptor remain valid for
    // this syscall, which confines the rename to the held directory.
    let result = unsafe {
        libc::renameatx_np(
            directory.as_raw_fd(),
            source.as_ptr(),
            directory.as_raw_fd(),
            target.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Windows exchange: see [`crate::fs::windows_exchange_open_file_relative`] for
/// the guarantee and the residual window (the target name is briefly absent).
#[cfg(windows)]
fn exchange_relative(
    directory: &cap_std::fs::Dir,
    replacement: &OsStr,
    target: &OsStr,
) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let directory = directory.try_clone()?.into_std_file();
    let new = crate::fs::windows_open_leaf_relative(
        &directory,
        replacement,
        DELETE,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
    )?;
    crate::fs::windows_exchange_open_file_relative(&directory, &new, replacement, target)
}

#[cfg(windows)]
fn rename_no_replace_relative(
    directory: &cap_std::fs::Dir,
    source: &OsStr,
    target: &OsStr,
) -> io::Result<()> {
    let directory = directory.try_clone()?.into_std_file();
    crate::fs::windows_rename_no_replace_relative(&directory, source, target)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn exchange_relative(
    _directory: &cap_std::fs::Dir,
    _replacement: &OsStr,
    _target: &OsStr,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic compare-and-replace is unsupported on this platform",
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn rename_no_replace_relative(
    _directory: &cap_std::fs::Dir,
    _source: &OsStr,
    _target: &OsStr,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic compare-and-replace is unsupported on this platform",
    ))
}

/// Restore the newest raced target after an exchange displaced an inode other
/// than the caller's expected one. Publication is create-if-absent, so a
/// still-newer writer is never overwritten during rollback.
fn restore_after_failed_exchange(
    directory: &cap_std::fs::Dir,
    displaced: &OsStr,
    target: &OsStr,
    replacement_metadata: &crate::fs::CheckedMetadata,
) -> io::Result<()> {
    let rollback = sibling_temp_name(target);
    if let Err(error) = rename_no_replace_relative(directory, target, &rollback) {
        if error.kind() == io::ErrorKind::NotFound {
            // A concurrent delete after the exchange is the newest state.
            return Ok(());
        }
        return Err(error);
    }

    let rollback_is_replacement =
        entry_matches_regular_file(directory, &rollback, replacement_metadata)?;
    let restore_source = if rollback_is_replacement {
        displaced
    } else {
        rollback.as_os_str()
    };

    match rename_no_replace_relative(directory, restore_source, target) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            // A later writer won while rollback was in progress.
        }
        Err(error) => return Err(error),
    }
    if rollback_is_replacement {
        let _ = directory.remove_file(&rollback);
    }
    Ok(())
}

fn entry_matches_regular_file(
    directory: &cap_std::fs::Dir,
    name: &OsStr,
    expected: &crate::fs::CheckedMetadata,
) -> io::Result<bool> {
    let entry = directory.symlink_metadata(name)?;
    if !entry.is_file() {
        return Ok(false);
    }
    let file = open_file_no_follow(directory, name)?;
    let current = crate::fs::checked_file_metadata(&file)?;
    Ok(crate::fs::ensure_same_file(Path::new("workspace replacement"), expected, &current).is_ok())
}

/// Copies the owner group (and the owner when permitted) and every extended
/// attribute from `source` onto `target`, ignoring failures: a filesystem
/// without xattrs, or an attribute this process may not set, never blocks an
/// edit. Hard links are not preserved by the atomic exchange; callers report
/// that from the link count they already hold.
#[cfg(unix)]
#[allow(unsafe_code)]
pub(crate) fn copy_file_identity(source: &std::fs::File, target: &std::fs::File) {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    let (source_fd, target_fd) = (source.as_raw_fd(), target.as_raw_fd());
    if let Ok(metadata) = source.metadata() {
        let none = libc::uid_t::MAX;
        // SAFETY: both descriptors are open for the duration of the call.
        let owner_and_group = unsafe { libc::fchown(target_fd, metadata.uid(), metadata.gid()) };
        if owner_and_group != 0 {
            // Only root may give a file away; the group is usually allowed.
            // SAFETY: as above.
            unsafe { libc::fchown(target_fd, none, metadata.gid()) };
        }
    }
    copy_xattrs(source_fd, target_fd);
}

#[cfg(not(unix))]
pub(crate) fn copy_file_identity(_source: &std::fs::File, _target: &std::fs::File) {}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(unsafe_code)]
fn copy_xattrs(source: std::os::fd::RawFd, target: std::os::fd::RawFd) {
    #[cfg(target_os = "macos")]
    unsafe fn list(fd: i32, buffer: *mut libc::c_char, size: usize) -> isize {
        unsafe { libc::flistxattr(fd, buffer, size, 0) }
    }
    #[cfg(target_os = "linux")]
    unsafe fn list(fd: i32, buffer: *mut libc::c_char, size: usize) -> isize {
        unsafe { libc::flistxattr(fd, buffer, size) }
    }
    #[cfg(target_os = "macos")]
    unsafe fn get(
        fd: i32,
        name: *const libc::c_char,
        value: *mut libc::c_void,
        size: usize,
    ) -> isize {
        unsafe { libc::fgetxattr(fd, name, value, size, 0, 0) }
    }
    #[cfg(target_os = "linux")]
    unsafe fn get(
        fd: i32,
        name: *const libc::c_char,
        value: *mut libc::c_void,
        size: usize,
    ) -> isize {
        unsafe { libc::fgetxattr(fd, name, value, size) }
    }
    #[cfg(target_os = "macos")]
    unsafe fn set(
        fd: i32,
        name: *const libc::c_char,
        value: *const libc::c_void,
        size: usize,
    ) -> i32 {
        unsafe { libc::fsetxattr(fd, name, value, size, 0, 0) }
    }
    #[cfg(target_os = "linux")]
    unsafe fn set(
        fd: i32,
        name: *const libc::c_char,
        value: *const libc::c_void,
        size: usize,
    ) -> i32 {
        unsafe { libc::fsetxattr(fd, name, value, size, 0) }
    }

    // Names change between the size query and the read only if another
    // process races the edit; a short or failed read just copies less.
    // SAFETY (all calls): the descriptors are open and the buffers are sized
    // by the preceding query.
    let size = unsafe { list(source, std::ptr::null_mut(), 0) };
    if size <= 0 || size > 1 << 20 {
        return;
    }
    let mut names = vec![0u8; size as usize];
    let size = unsafe { list(source, names.as_mut_ptr().cast(), names.len()) };
    if size <= 0 {
        return;
    }
    names.truncate(size as usize);
    for name in names
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let Ok(name) = std::ffi::CString::new(name) else {
            continue;
        };
        let length = unsafe { get(source, name.as_ptr(), std::ptr::null_mut(), 0) };
        if !(0..=1 << 20).contains(&length) {
            continue;
        }
        let mut value = vec![0u8; length as usize];
        let read = unsafe {
            get(
                source,
                name.as_ptr(),
                value.as_mut_ptr().cast(),
                value.len(),
            )
        };
        if read < 0 {
            continue;
        }
        value.truncate(read as usize);
        let _ = unsafe { set(target, name.as_ptr(), value.as_ptr().cast(), value.len()) };
    }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn copy_xattrs(_source: std::os::fd::RawFd, _target: std::os::fd::RawFd) {}

fn open_file_no_follow(directory: &cap_std::fs::Dir, name: &OsStr) -> io::Result<std::fs::File> {
    open_file_no_follow_impl(directory, name, false)
}

fn open_file_no_follow_impl(
    directory: &cap_std::fs::Dir,
    name: &OsStr,
    regular_only: bool,
) -> io::Result<std::fs::File> {
    let mut options = cap_std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        // A FIFO open cannot be cancelled once it blocks in the kernel. Open
        // nonblocking, then reject special nodes before returning a handle.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use cap_std::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options
            // The retained handle keeps the approved file identity alive;
            // delete sharing lets the name race and be rejected by the final
            // identity check instead of making our own publication impossible.
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(not(any(unix, windows)))]
    return Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "symlink-safe workspace capabilities are unsupported on this platform",
    ));

    let file = directory.open_with(name, &options)?.into_std();
    #[cfg(windows)]
    reject_windows_reparse_point(&file)?;
    let metadata = file.metadata()?;
    // Generic callers may inspect a directory to produce their own typed
    // IsDirectory error. Neither path may consume a pipe or device.
    if !metadata.is_file() && (regular_only || !metadata.is_dir()) {
        return Err(io::Error::other("workspace target is not a regular file"));
    }
    Ok(file)
}

fn open_dir_no_follow(directory: &cap_std::fs::Dir, name: &OsStr) -> io::Result<cap_std::fs::Dir> {
    let mut options = cap_std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use cap_std::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        };
        options
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(not(any(unix, windows)))]
    return Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "symlink-safe workspace capabilities are unsupported on this platform",
    ));

    let file = directory.open_with(name, &options)?.into_std();
    #[cfg(windows)]
    reject_windows_reparse_point(&file)?;
    if !file.metadata()?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "workspace path component is not a directory",
        ));
    }
    Ok(cap_std::fs::Dir::from_std_file(file))
}

#[cfg(windows)]
fn is_reparse_point(metadata: &cap_std::fs::Metadata) -> bool {
    use cap_std::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_metadata: &cap_std::fs::Metadata) -> bool {
    false
}

#[cfg(windows)]
fn reject_windows_reparse_point(file: &std::fs::File) -> io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "workspace path traverses a reparse point",
        ));
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod workspace_binding_tests {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::WorkspaceBinding;

    fn temp_root(label: &str) -> std::path::PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "mini-agent-workspace-binding-{label}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn create_relative_accepts_a_name_at_the_filesystem_limit() {
        let root = temp_root("long-name").canonicalize().unwrap();
        let binding = WorkspaceBinding::capture(&root).unwrap();
        let name = "n".repeat(250);
        binding
            .create_relative_atomic_policy(Path::new(&name), b"data", false)
            .unwrap();
        assert_eq!(std::fs::read(root.join(&name)).unwrap(), b"data");
        let second = binding.create_relative_atomic_policy(Path::new(&name), b"x", false);
        assert_eq!(
            second.unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hard_link_fallback_only_for_unsupported_errors() {
        assert!(super::hard_link_unsupported(
            &std::io::Error::from_raw_os_error(libc::EPERM)
        ));
        assert!(!super::hard_link_unsupported(
            &std::io::Error::from_raw_os_error(libc::EEXIST)
        ));
    }

    #[test]
    fn filesystem_root_cannot_be_captured_as_a_workspace() {
        let error = WorkspaceBinding::capture(Path::new("/")).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("filesystem root"));
    }

    #[test]
    fn ancestor_context_is_limited_to_the_captured_workspace_root() {
        let container = temp_root("root-context").canonicalize().unwrap();
        let root = container.join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(container.join("AGENTS.md"), "parent injection").unwrap();
        std::fs::write(root.join("AGENTS.md"), "workspace instruction").unwrap();

        let binding = WorkspaceBinding::capture(&root).unwrap();
        let context = binding.read_root_context_files(&["AGENTS.md"], 1024);
        assert_eq!(
            context
                .iter()
                .map(|(root, name, content, truncated, _)| (
                    root.clone(),
                    name.clone(),
                    content.clone(),
                    *truncated
                ))
                .collect::<Vec<_>>(),
            vec![(
                root.clone(),
                "AGENTS.md".to_string(),
                "workspace instruction".to_string(),
                false
            )]
        );
        let current = crate::fs::checked_file_metadata(
            &binding
                .open_regular_relative(Path::new("AGENTS.md"))
                .unwrap(),
        )
        .unwrap();
        crate::fs::ensure_same_file(&root.join("AGENTS.md"), &context[0].4, &current).unwrap();
        let capped = binding.read_root_context_files(&["AGENTS.md"], 9);
        assert_eq!(capped[0].2, "workspace");
        assert!(capped[0].3);

        std::fs::remove_dir_all(container).unwrap();
    }

    #[test]
    fn capability_operations_reject_symlink_components_and_targets() {
        let root = temp_root("symlink-traversal");
        std::fs::create_dir_all(root.join("safe")).unwrap();
        std::fs::create_dir_all(root.join("secret")).unwrap();
        std::fs::write(root.join("secret/value.txt"), "secret").unwrap();
        symlink("../secret/value.txt", root.join("safe/link.txt")).unwrap();
        symlink("../secret", root.join("safe/link-dir")).unwrap();
        let binding = WorkspaceBinding::capture(&root).unwrap();

        assert!(binding.open_relative(Path::new("safe/link.txt")).is_err());
        assert!(
            binding
                .create_relative_atomic(Path::new("safe/link-dir/new.txt"), b"bad")
                .is_err()
        );
        assert!(!root.join("secret/new.txt").exists());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn capability_atomic_writes_respect_umask_and_preserve_existing_mode() {
        let root = temp_root("atomic-mode");
        let binding = WorkspaceBinding::capture(&root).unwrap();

        binding
            .create_relative_atomic(std::path::Path::new("created.txt"), b"created")
            .unwrap();
        let control = root.join("control.txt");
        std::fs::write(&control, "control").unwrap();
        let created_mode = std::fs::metadata(root.join("created.txt"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let control_mode = std::fs::metadata(control).unwrap().permissions().mode() & 0o777;
        assert_eq!(created_mode, control_mode);

        let existing = root.join("existing.sh");
        std::fs::write(&existing, "old").unwrap();
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o751)).unwrap();
        let expected_file = binding
            .open_relative(std::path::Path::new("existing.sh"))
            .unwrap();
        let expected = crate::fs::checked_file_metadata(&expected_file).unwrap();
        binding
            .replace_relative_atomic(std::path::Path::new("existing.sh"), b"new", &expected)
            .unwrap();
        let replaced = std::fs::metadata(&existing).unwrap();
        assert_eq!(replaced.permissions().mode() & 0o777, 0o751);
        assert_eq!(std::fs::read_to_string(existing).unwrap(), "new");

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn capability_atomic_replace_detects_a_race_at_the_atomic_swap() {
        let root = temp_root("atomic-cas");
        let binding = WorkspaceBinding::capture(&root).unwrap();
        std::fs::write(root.join("target.txt"), "expected").unwrap();
        std::fs::write(root.join("concurrent.txt"), "concurrent").unwrap();
        let expected_file = binding.open_relative(Path::new("target.txt")).unwrap();
        let expected = crate::fs::checked_file_metadata(&expected_file).unwrap();

        let result = binding.replace_relative_atomic_with_hook(
            Path::new("target.txt"),
            b"agent replacement",
            &expected,
            None,
            || std::fs::rename(root.join("concurrent.txt"), root.join("target.txt")).unwrap(),
        );

        assert!(result.is_err(), "concurrent replacement must fail the CAS");
        assert_eq!(
            std::fs::read_to_string(root.join("target.txt")).unwrap(),
            "concurrent"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn capability_atomic_replace_rejects_an_existing_directory_without_mutation() {
        let root = temp_root("atomic-directory");
        let binding = WorkspaceBinding::capture(&root).unwrap();
        std::fs::create_dir(root.join("target")).unwrap();
        std::fs::write(root.join("target/sentinel.txt"), "directory-content").unwrap();
        let expected = crate::fs::checked_path_metadata(&root.join("target")).unwrap();

        let result =
            binding.replace_relative_atomic(Path::new("target"), b"agent replacement", &expected);

        assert!(result.is_err());
        assert!(root.join("target").is_dir());
        assert_eq!(
            std::fs::read_to_string(root.join("target/sentinel.txt")).unwrap(),
            "directory-content"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn capability_atomic_replace_restores_raced_directory_and_symlink_targets() {
        let root = temp_root("atomic-raced-types");
        let binding = WorkspaceBinding::capture(&root).unwrap();

        std::fs::write(root.join("directory-target"), "expected").unwrap();
        std::fs::create_dir(root.join("raced-directory")).unwrap();
        std::fs::write(root.join("raced-directory/sentinel.txt"), "raced-directory").unwrap();
        let expected = crate::fs::checked_path_metadata(&root.join("directory-target")).unwrap();
        let result = binding.replace_relative_atomic_with_hook(
            Path::new("directory-target"),
            b"agent replacement",
            &expected,
            None,
            || {
                std::fs::rename(
                    root.join("directory-target"),
                    root.join("parked-directory-target"),
                )
                .unwrap();
                std::fs::rename(root.join("raced-directory"), root.join("directory-target"))
                    .unwrap();
            },
        );
        assert!(result.is_err());
        assert!(root.join("directory-target").is_dir());
        assert_eq!(
            std::fs::read_to_string(root.join("directory-target/sentinel.txt")).unwrap(),
            "raced-directory"
        );

        std::fs::write(root.join("symlink-target"), "expected").unwrap();
        std::fs::write(root.join("symlink-referent"), "referent").unwrap();
        let expected = crate::fs::checked_path_metadata(&root.join("symlink-target")).unwrap();
        let result = binding.replace_relative_atomic_with_hook(
            Path::new("symlink-target"),
            b"agent replacement",
            &expected,
            None,
            || {
                std::fs::rename(
                    root.join("symlink-target"),
                    root.join("parked-symlink-target"),
                )
                .unwrap();
                symlink("symlink-referent", root.join("symlink-target")).unwrap();
            },
        );
        assert!(result.is_err());
        assert!(
            std::fs::symlink_metadata(root.join("symlink-target"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read_to_string(root.join("symlink-target")).unwrap(),
            "referent"
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn guarded_replacement_rejects_a_concurrent_in_place_rewrite() {
        let root = temp_root("stale-content");
        let target = root.join("file.txt");
        std::fs::write(&target, "old contents").unwrap();
        let binding = WorkspaceBinding::capture(&root).unwrap();
        let opened = binding.open_relative(Path::new("file.txt")).unwrap();
        let expected = crate::fs::checked_file_metadata(&opened).unwrap();
        let base = crate::fs::ContentDigest::of(b"old contents");
        drop(opened);

        // Same inode, new contents: identity is unchanged, so only the content
        // snapshot can reject this replacement.
        std::fs::write(&target, "concurrent user change").unwrap();
        let result = binding.replace_relative_atomic_expecting(
            Path::new("file.txt"),
            b"agent edit based on old contents",
            &expected,
            &base,
        );

        assert!(result.is_err(), "stale replacement must not publish");
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "concurrent user change",
            "the newer user contents must survive"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[allow(unsafe_code)]
    #[test]
    fn guarded_replacement_keeps_extended_attributes() {
        use std::os::fd::AsRawFd;
        let root = temp_root("xattr-copy");
        let target = root.join("file.txt");
        std::fs::write(&target, "old").unwrap();
        let name = std::ffi::CString::new("user.mini_agent_test").unwrap();
        let file = std::fs::File::open(&target).unwrap();
        #[cfg(target_os = "macos")]
        let set = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                b"v1".as_ptr().cast(),
                2,
                0,
                0,
            )
        };
        #[cfg(target_os = "linux")]
        let set = unsafe {
            libc::fsetxattr(file.as_raw_fd(), name.as_ptr(), b"v1".as_ptr().cast(), 2, 0)
        };
        drop(file);
        if set != 0 {
            // The temp filesystem has no user xattrs (for example tmpfs).
            std::fs::remove_dir_all(root).unwrap();
            return;
        }
        let binding = WorkspaceBinding::capture(&root).unwrap();
        let opened = binding.open_relative(Path::new("file.txt")).unwrap();
        let expected = crate::fs::checked_file_metadata(&opened).unwrap();
        drop(opened);
        binding
            .replace_relative_atomic_expecting(
                Path::new("file.txt"),
                b"new",
                &expected,
                &crate::fs::ContentDigest::of(b"old"),
            )
            .unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        let file = std::fs::File::open(&target).unwrap();
        let mut value = [0u8; 8];
        #[cfg(target_os = "macos")]
        let read = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_mut_ptr().cast(),
                8,
                0,
                0,
            )
        };
        #[cfg(target_os = "linux")]
        let read = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_mut_ptr().cast(),
                8,
            )
        };
        assert_eq!(read, 2, "the attribute survives the replacement");
        assert_eq!(&value[..2], b"v1");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn guarded_replacement_preserves_group_and_mode() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let root = temp_root("group-copy");
        let target = root.join("file.txt");
        std::fs::write(&target, "old").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        let before = std::fs::metadata(&target).unwrap();
        let binding = WorkspaceBinding::capture(&root).unwrap();
        let opened = binding.open_relative(Path::new("file.txt")).unwrap();
        let expected = crate::fs::checked_file_metadata(&opened).unwrap();
        drop(opened);
        binding
            .replace_relative_atomic_expecting(
                Path::new("file.txt"),
                b"new",
                &expected,
                &crate::fs::ContentDigest::of(b"old"),
            )
            .unwrap();
        let after = std::fs::metadata(&target).unwrap();
        assert_eq!(after.gid(), before.gid());
        assert_eq!(after.permissions().mode() & 0o777, 0o640);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn guarded_replacement_rejects_a_same_length_rewrite() {
        let root = temp_root("stale-same-length");
        let target = root.join("file.txt");
        std::fs::write(&target, "aaaa").unwrap();
        let binding = WorkspaceBinding::capture(&root).unwrap();
        let opened = binding.open_relative(Path::new("file.txt")).unwrap();
        let expected = crate::fs::checked_file_metadata(&opened).unwrap();
        let base = crate::fs::ContentDigest::of(b"aaaa");
        drop(opened);

        std::fs::write(&target, "bbbb").unwrap();
        let result = binding.replace_relative_atomic_expecting(
            Path::new("file.txt"),
            b"cccc",
            &expected,
            &base,
        );

        assert!(result.is_err(), "a same-length rewrite must be rejected");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "bbbb");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn guarded_replacement_publishes_when_contents_are_unchanged() {
        let root = temp_root("fresh-content");
        let target = root.join("file.txt");
        std::fs::write(&target, "old contents").unwrap();
        let binding = WorkspaceBinding::capture(&root).unwrap();
        let opened = binding.open_relative(Path::new("file.txt")).unwrap();
        let expected = crate::fs::checked_file_metadata(&opened).unwrap();
        let base = crate::fs::ContentDigest::of(b"old contents");
        drop(opened);

        binding
            .replace_relative_atomic_expecting(
                Path::new("file.txt"),
                b"agent edit",
                &expected,
                &base,
            )
            .unwrap();

        assert_eq!(std::fs::read_to_string(&target).unwrap(), "agent edit");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn guarded_replacement_rejects_a_rewrite_racing_the_publication_point() {
        let root = temp_root("stale-at-publication");
        let target = root.join("file.txt");
        std::fs::write(&target, "old contents").unwrap();
        let binding = WorkspaceBinding::capture(&root).unwrap();
        let opened = binding.open_relative(Path::new("file.txt")).unwrap();
        let expected = crate::fs::checked_file_metadata(&opened).unwrap();
        let base = crate::fs::ContentDigest::of(b"old contents");
        drop(opened);

        // Rewrite the approved inode after the pre-publication check has run.
        // Only the post-exchange revalidation can observe this, and it must
        // roll the exchange back.
        let raced = target.clone();
        let result = binding.replace_relative_atomic_with_hook(
            Path::new("file.txt"),
            b"agent edit based on old contents",
            &expected,
            Some(&base),
            move || std::fs::write(&raced, "concurrent user change").unwrap(),
        );

        assert!(result.is_err(), "a rewrite racing publication must not win");
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "concurrent user change"
        );
        let entries = std::fs::read_dir(&root).unwrap().count();
        assert_eq!(entries, 1, "rollback must leave no temporary files behind");
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(all(test, windows))]
mod windows_workspace_binding_tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::WorkspaceBinding;

    fn temp_root(label: &str) -> std::path::PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "mini-agent-windows-workspace-binding-{label}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn checked_replace_preserves_a_target_raced_after_the_last_identity_check() {
        let root = temp_root("atomic-cas");
        let target = root.join("target.txt");
        let displaced = root.join("expected-displaced.txt");
        let raced = root.join("raced.txt");
        std::fs::write(&target, "expected").unwrap();
        std::fs::write(&raced, "newer writer").unwrap();
        let raced_identity = crate::fs::checked_path_metadata(&raced).unwrap();
        let binding = WorkspaceBinding::capture(&root).unwrap();
        let expected_file = binding.open_relative(Path::new("target.txt")).unwrap();
        let expected = crate::fs::checked_file_metadata(&expected_file).unwrap();
        drop(expected_file);

        let result = binding.replace_relative_atomic_with_hook(
            Path::new("target.txt"),
            b"agent replacement",
            &expected,
            None,
            || {
                std::fs::rename(&target, &displaced).unwrap();
                std::fs::rename(&raced, &target).unwrap();
            },
        );

        assert!(result.is_err(), "a raced replacement must not publish");
        let published_identity = crate::fs::checked_path_metadata(&target).unwrap();
        crate::fs::ensure_same_file(&target, &raced_identity, &published_identity).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "newer writer");
        assert_eq!(std::fs::read_to_string(&displaced).unwrap(), "expected");
        assert!(std::fs::read_dir(&root).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".mini-agent-")
        }));

        drop(published_identity);
        drop(raced_identity);
        drop(expected);
        drop(binding);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Hidden leftovers. A deleted object stays listed until every handle to
    /// it (virus scanners and indexers briefly open new files) is closed, so
    /// allow a short settle time before reporting residue.
    fn residue(root: &Path) -> Vec<String> {
        for _ in 0..50 {
            if residue_now(root).is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        residue_now(root)
    }

    fn residue_now(root: &Path) -> Vec<String> {
        std::fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".mini-agent-") || name.starts_with(".zswrite"))
            .collect()
    }

    fn capture(
        root: &Path,
        name: &str,
    ) -> (
        WorkspaceBinding,
        crate::fs::CheckedMetadata,
        crate::fs::ContentDigest,
    ) {
        let binding = WorkspaceBinding::capture(root).unwrap();
        let file = binding.open_relative(Path::new(name)).unwrap();
        let expected = crate::fs::checked_file_metadata(&file).unwrap();
        drop(file);
        let base = crate::fs::ContentDigest::of(&std::fs::read(root.join(name)).unwrap());
        (binding, expected, base)
    }

    #[test]
    fn checked_replace_publishes_an_unchanged_file_and_keeps_crlf() {
        let root = temp_root("replace-ok");
        std::fs::write(root.join("report.py"), b"count = 0\r\nprint(count)\r\n").unwrap();
        let (binding, expected, base) = capture(&root, "report.py");

        binding
            .replace_relative_atomic_expecting(
                Path::new("report.py"),
                b"count = 1\r\nprint(count)\r\n",
                &expected,
                &base,
            )
            .unwrap();

        assert_eq!(
            std::fs::read(root.join("report.py")).unwrap(),
            b"count = 1\r\nprint(count)\r\n"
        );
        assert!(residue(&root).is_empty(), "{:?}", residue(&root));
        drop(binding);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checked_replace_refuses_content_changed_after_the_read() {
        let root = temp_root("replace-stale");
        std::fs::write(root.join("a.txt"), b"before").unwrap();
        let (binding, expected, base) = capture(&root, "a.txt");
        std::fs::write(root.join("a.txt"), b"edited elsewhere").unwrap();

        let error = binding
            .replace_relative_atomic_expecting(Path::new("a.txt"), b"agent", &expected, &base)
            .expect_err("a file changed after the read must not be replaced");

        assert_eq!(
            std::fs::read(root.join("a.txt")).unwrap(),
            b"edited elsewhere"
        );
        assert!(!error.to_string().is_empty());
        assert!(residue(&root).is_empty(), "{:?}", residue(&root));
        drop(binding);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checked_replace_rolls_back_a_rewrite_after_the_last_check() {
        let root = temp_root("replace-rewrite");
        let target = root.join("a.txt");
        std::fs::write(&target, b"before").unwrap();
        let (binding, expected, base) = capture(&root, "a.txt");

        let result = binding.replace_relative_atomic_with_hook(
            Path::new("a.txt"),
            b"agent",
            &expected,
            Some(&base),
            || std::fs::write(&target, b"concurrent editor").unwrap(),
        );

        assert!(
            result.is_err(),
            "an in-place rewrite must not be overwritten"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"concurrent editor");
        assert!(residue(&root).is_empty(), "{:?}", residue(&root));
        drop(binding);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checked_replace_refuses_a_name_swapped_for_a_symlink() {
        let root = temp_root("replace-link");
        let target = root.join("a.txt");
        let outside = root.join("outside.txt");
        std::fs::write(&target, b"before").unwrap();
        std::fs::write(&outside, b"outside").unwrap();
        let (binding, expected, base) = capture(&root, "a.txt");

        let result = binding.replace_relative_atomic_with_hook(
            Path::new("a.txt"),
            b"agent",
            &expected,
            Some(&base),
            || {
                std::fs::remove_file(&target).unwrap();
                // Needs the symlink privilege or developer mode; the swap is
                // still refused without it because the name then holds a
                // different file.
                if std::os::windows::fs::symlink_file(&outside, &target).is_err() {
                    std::fs::write(&target, b"other file").unwrap();
                }
            },
        );

        assert!(result.is_err(), "a swapped name must not be replaced");
        assert_eq!(std::fs::read(&outside).unwrap(), b"outside");
        assert!(std::fs::symlink_metadata(&target).is_ok());
        assert!(residue(&root).is_empty(), "{:?}", residue(&root));
        drop(binding);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checked_replace_refuses_a_file_held_open_for_writing() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = temp_root("replace-held");
        let target = root.join("a.txt");
        std::fs::write(&target, b"before").unwrap();
        let (binding, expected, base) = capture(&root, "a.txt");
        // Another program that keeps the file open for writing (sharing
        // everything) is a concurrent writer the exchange must not race.
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .share_mode(7)
            .open(&target)
            .unwrap();

        let result = binding.replace_relative_atomic_expecting(
            Path::new("a.txt"),
            b"agent",
            &expected,
            &base,
        );

        drop(writer);
        assert!(
            result.is_err(),
            "a concurrently open writer must block publication"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"before");
        assert!(residue(&root).is_empty(), "{:?}", residue(&root));
        drop(binding);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retire_removes_an_unchanged_file_and_frees_the_name() {
        let root = temp_root("retire-ok");
        std::fs::write(root.join("gone.txt"), b"created by agent").unwrap();
        let (binding, expected, base) = capture(&root, "gone.txt");

        binding
            .retire_relative_expecting(Path::new("gone.txt"), &expected, &base)
            .unwrap();

        assert!(!root.join("gone.txt").exists());
        assert!(residue(&root).is_empty(), "{:?}", residue(&root));
        // The name is immediately reusable.
        std::fs::write(root.join("gone.txt"), b"again").unwrap();
        drop(binding);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retire_refuses_content_changed_after_the_read() {
        let root = temp_root("retire-stale");
        std::fs::write(root.join("a.txt"), b"before").unwrap();
        let (binding, expected, base) = capture(&root, "a.txt");
        std::fs::write(root.join("a.txt"), b"edited elsewhere").unwrap();

        binding
            .retire_relative_expecting(Path::new("a.txt"), &expected, &base)
            .expect_err("a changed file must not be retired");

        assert_eq!(
            std::fs::read(root.join("a.txt")).unwrap(),
            b"edited elsewhere"
        );
        assert!(residue(&root).is_empty(), "{:?}", residue(&root));
        drop(binding);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retire_refuses_a_file_held_open_for_writing() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = temp_root("retire-held");
        let target = root.join("a.txt");
        std::fs::write(&target, b"before").unwrap();
        let (binding, expected, base) = capture(&root, "a.txt");
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .share_mode(7)
            .open(&target)
            .unwrap();

        let result = binding.retire_relative_expecting(Path::new("a.txt"), &expected, &base);

        drop(writer);
        assert!(result.is_err(), "a concurrent writer must block retirement");
        assert_eq!(std::fs::read(&target).unwrap(), b"before");
        assert!(residue(&root).is_empty(), "{:?}", residue(&root));
        drop(binding);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retire_refuses_a_swapped_file_without_deleting_it() {
        let root = temp_root("retire-swap");
        let target = root.join("a.txt");
        std::fs::write(&target, b"before").unwrap();
        let (binding, expected, base) = capture(&root, "a.txt");
        std::fs::remove_file(&target).unwrap();
        std::fs::write(&target, b"before").unwrap();

        binding
            .retire_relative_expecting(Path::new("a.txt"), &expected, &base)
            .expect_err("a different file object with equal bytes must be kept");

        assert_eq!(std::fs::read(&target).unwrap(), b"before");
        assert!(residue(&root).is_empty(), "{:?}", residue(&root));
        drop(binding);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn no_replace_rename_refuses_an_existing_name() {
        let root = temp_root("no-replace");
        std::fs::write(root.join("src.txt"), b"source").unwrap();
        std::fs::write(root.join("dst.txt"), b"existing").unwrap();
        let directory =
            cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();

        let error = super::rename_no_replace_relative(
            &directory,
            std::ffi::OsStr::new("src.txt"),
            std::ffi::OsStr::new("dst.txt"),
        )
        .expect_err("an occupied name must not be replaced");
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists, "{error}");
        assert_eq!(std::fs::read(root.join("dst.txt")).unwrap(), b"existing");
        assert_eq!(std::fs::read(root.join("src.txt")).unwrap(), b"source");

        super::rename_no_replace_relative(
            &directory,
            std::ffi::OsStr::new("src.txt"),
            std::ffi::OsStr::new("free.txt"),
        )
        .unwrap();
        assert_eq!(std::fs::read(root.join("free.txt")).unwrap(), b"source");
        assert!(!root.join("src.txt").exists());

        let missing = super::rename_no_replace_relative(
            &directory,
            std::ffi::OsStr::new("absent.txt"),
            std::ffi::OsStr::new("other.txt"),
        )
        .expect_err("a missing source is NotFound");
        assert_eq!(missing.kind(), std::io::ErrorKind::NotFound, "{missing}");
        drop(directory);
        std::fs::remove_dir_all(root).unwrap();
    }
}

pub mod portable;

#[cfg(any(feature = "mcp", test))]
pub use portable::collision_key;
#[cfg(any(feature = "js", test))]
pub use portable::ensure_no_link_traversal;
pub use portable::{digest_filename, opaque_name, validate_portable_component};
// Re-exported for the portable-filename acceptance suite only; production
// callers reach these through `paths::portable`.
#[cfg(test)]
pub use portable::{
    PortablePathError, contained_join, ensure_contained, validate_portable_relative_path,
};

const APP_COMPONENT: &str = crate::product::APP_COMPONENT;
const LEGACY_APP_COMPONENT: &str = crate::product::LEGACY_APP_COMPONENT;
const MIGRATION_VERSION: u32 = 1;
pub(crate) const PRIVATE_PATH_LINK_POLICY: &str = "reject symlinked path components";

static PROCESS_PATHS: OnceLock<AppPaths> = OnceLock::new();
pub(crate) const SUBAGENT_RESUME_ARTIFACT: &str = "subagent resume store";
static DISABLED_ARTIFACTS: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathPlatform {
    Linux,
    MacOs,
    Windows,
}

impl PathPlatform {
    fn current() -> Result<Self, AppPathError> {
        if cfg!(target_os = "linux") {
            Ok(Self::Linux)
        } else if cfg!(target_os = "macos") {
            Ok(Self::MacOs)
        } else if cfg!(target_os = "windows") {
            Ok(Self::Windows)
        } else {
            Err(AppPathError::UnsupportedPlatform)
        }
    }
}

impl std::fmt::Display for PathPlatform {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Linux => formatter.write_str("Linux"),
            Self::MacOs => formatter.write_str("macOS"),
            Self::Windows => formatter.write_str("Windows"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppPathRoot {
    Home,
    Config,
    Data,
    LocalData,
    State,
    Cache,
    Workspace,
}

impl std::fmt::Display for AppPathRoot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Home => formatter.write_str("global home"),
            Self::Config => formatter.write_str("configuration"),
            Self::Data => formatter.write_str("portable data"),
            Self::LocalData => formatter.write_str("local data"),
            Self::State => formatter.write_str("state"),
            Self::Cache => formatter.write_str("cache"),
            Self::Workspace => formatter.write_str("workspace"),
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AppPathError {
    #[error("this operating system is not supported")]
    UnsupportedPlatform,
    #[error("required {root} base directory is unavailable on {platform}")]
    MissingBase {
        root: AppPathRoot,
        platform: PathPlatform,
    },
    #[error("{variable} is set but empty")]
    EmptyOverride { variable: &'static str },
    #[error("{variable} uses '~', but the home directory is unavailable")]
    MissingHomeForTilde { variable: &'static str },
    #[error("{variable} must be an absolute path, got {value:?}")]
    RelativeOverride {
        variable: &'static str,
        value: PathBuf,
    },
    #[error("the {root} base directory must be absolute, got {value:?}")]
    RelativeBase { root: AppPathRoot, value: PathBuf },
    #[error("application paths were already initialized with different roots")]
    AlreadyInitialized,
    #[cfg_attr(test, allow(dead_code))]
    #[error("application paths have not been initialized")]
    NotInitialized,
}

/// Default layout used for roots that no environment override selects.
///
/// Production observes the host once in [`PathEnvironment::from_process`]
/// ([`probe_default_layout`]); tests inject the value. The default models an
/// existing legacy install so fixtures never depend on the host filesystem.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DefaultLayout {
    /// Per-OS `dirs` bases joined with the legacy `zerostack` component.
    #[default]
    LegacyPlatform,
    /// One visible `~/.mini-agent` home, like `~/.codex` or `~/.claude`.
    GlobalHome,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathOverrides {
    /// `MINI_AGENT_HOME`: hosts every root not selected by a `ZS_*_DIR` override.
    pub home_dir: Option<OsString>,
    pub config_dir: Option<OsString>,
    pub data_dir: Option<OsString>,
    pub local_data_dir: Option<OsString>,
    pub state_dir: Option<OsString>,
    pub cache_dir: Option<OsString>,
    pub credentials_dir: Option<OsString>,
    /// Host-observed layout for roots with no override; not an environment variable.
    pub default_layout: DefaultLayout,
}

impl PathOverrides {
    fn from_process() -> Self {
        #[cfg(test)]
        {
            crate::tests::with_shared_process_env(Self::read_process)
        }
        #[cfg(not(test))]
        {
            Self::read_process()
        }
    }

    fn read_process() -> Self {
        Self {
            home_dir: std::env::var_os(crate::product::GLOBAL_HOME_ENV),
            config_dir: process_override("MINI_AGENT_CONFIG_DIR", "CONFIG_DIR"),
            data_dir: process_override("MINI_AGENT_DATA_DIR", "DATA_DIR"),
            local_data_dir: process_override("MINI_AGENT_LOCAL_DATA_DIR", "LOCAL_DATA_DIR"),
            state_dir: process_override("MINI_AGENT_STATE_DIR", "STATE_DIR"),
            cache_dir: process_override("MINI_AGENT_CACHE_DIR", "CACHE_DIR"),
            credentials_dir: process_override("MINI_AGENT_CREDENTIALS_DIR", "CREDENTIALS_DIR"),
            default_layout: DefaultLayout::LegacyPlatform,
        }
    }
}

fn process_override(canonical: &str, legacy_suffix: &str) -> Option<OsString> {
    let legacy = || {
        let legacy = format!("{}{legacy_suffix}", crate::product::LEGACY_ENV_PREFIX);
        std::env::var_os(format!("ZS_{legacy_suffix}")).or_else(|| std::env::var_os(legacy))
    };
    select_process_override(std::env::var_os(canonical), legacy())
}

fn select_process_override(
    canonical: Option<OsString>,
    legacy: Option<OsString>,
) -> Option<OsString> {
    canonical.or(legacy)
}

/// All host inputs used to resolve application paths.
///
/// Production captures this value once. Tests construct it directly, avoiding
/// process-global environment mutation and host-dependent expectations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathEnvironment {
    pub platform: PathPlatform,
    pub home_dir: Option<PathBuf>,
    pub config_base: Option<PathBuf>,
    pub data_base: Option<PathBuf>,
    pub local_data_base: Option<PathBuf>,
    pub state_base: Option<PathBuf>,
    pub cache_base: Option<PathBuf>,
    pub workspace_root: Option<PathBuf>,
    pub overrides: PathOverrides,
}

impl PathEnvironment {
    pub fn from_process(workspace_root: Option<PathBuf>) -> Result<Self, AppPathError> {
        // `dirs::home_dir()` and friends read HOME/XDG_* directly; guard them
        // the same way `PathOverrides::from_process` already guards its own
        // reads, so a test never observes a torn mix of one reader seeing a
        // concurrent `ScopedProcessEnv` writer's temporary value and another
        // (or this same call's `PathOverrides::from_process`) seeing the
        // restored one.
        #[cfg(test)]
        {
            crate::tests::with_shared_process_env(|| Self::read_process(workspace_root))
        }
        #[cfg(not(test))]
        {
            Self::read_process(workspace_root)
        }
    }

    fn read_process(workspace_root: Option<PathBuf>) -> Result<Self, AppPathError> {
        let mut environment = Self {
            platform: PathPlatform::current()?,
            home_dir: dirs::home_dir(),
            config_base: dirs::config_dir(),
            data_base: dirs::data_dir(),
            local_data_base: dirs::data_local_dir(),
            state_base: dirs::state_dir(),
            cache_base: dirs::cache_dir(),
            workspace_root,
            overrides: PathOverrides::from_process(),
        };
        environment.overrides.default_layout = probe_default_layout(&environment);
        Ok(environment)
    }
}

/// Chooses the default layout from what already exists on disk.
///
/// `~/.mini-agent` wins when it exists (the user adopted it, or a previous
/// fresh start created it) or when no legacy `zerostack` configuration, data,
/// or local-data root exists (fresh install). Otherwise an existing legacy
/// install keeps its roots: identity changes never silently move user data.
pub fn probe_default_layout(environment: &PathEnvironment) -> DefaultLayout {
    let platform = environment.platform;
    let Some(home) = environment
        .home_dir
        .as_deref()
        .filter(|home| is_absolute(platform, home))
    else {
        return DefaultLayout::LegacyPlatform;
    };
    let exists = |path: &Path| std::fs::symlink_metadata(path).is_ok();
    if exists(&join_component(
        platform,
        home,
        crate::product::GLOBAL_HOME_DIRECTORY,
    )) {
        return DefaultLayout::GlobalHome;
    }
    let legacy_present = [
        &environment.config_base,
        &environment.data_base,
        &environment.local_data_base,
    ]
    .into_iter()
    .flatten()
    .any(|base| {
        exists(&join_component(platform, base, APP_COMPONENT))
            || exists(&join_component(platform, base, LEGACY_APP_COMPONENT))
    });
    if legacy_present {
        DefaultLayout::LegacyPlatform
    } else {
        DefaultLayout::GlobalHome
    }
}

/// Immutable, fully resolved roots for all persistent application storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub local_data_dir: PathBuf,
    pub state_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub credentials_dir: PathBuf,
    pub project_dir: Option<PathBuf>,
}

/// Typed owner for the private, machine-local JavaScript effect audit.
///
/// Callers receive only fixed child paths below the resolved state root; effect metadata can never
/// influence an audit filename or redirect the writer into the workspace.
#[cfg(any(feature = "js", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectAuditPathOwner {
    state_root: PathBuf,
    directory: PathBuf,
}

#[cfg(any(feature = "js", test))]
impl EffectAuditPathOwner {
    pub fn state_root(&self) -> PathBuf {
        self.state_root.clone()
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn lock_file(&self) -> PathBuf {
        self.directory.join("writer.lock")
    }

    pub fn target_key_file(&self) -> PathBuf {
        self.directory.join("target-hmac-v1.key")
    }

    pub fn initialization_marker(&self) -> PathBuf {
        self.state_root.join("js-effect-audit-v1.initialized")
    }

    #[cfg(feature = "js")]
    pub(crate) fn segment_file(&self, index: u64) -> PathBuf {
        self.directory.join(format!("segment-{index:020}.audit"))
    }
}

impl AppPaths {
    pub fn from_process(workspace_root: Option<PathBuf>) -> Result<Self, AppPathError> {
        if let Some(paths) = PROCESS_PATHS.get() {
            return Ok(paths.clone());
        }
        Self::resolve(&PathEnvironment::from_process(workspace_root)?)
    }

    pub fn resolve(environment: &PathEnvironment) -> Result<Self, AppPathError> {
        let platform = environment.platform;
        let global_home = resolve_global_home(environment)?;
        let config_override = resolve_override(
            environment,
            "MINI_AGENT_CONFIG_DIR",
            environment.overrides.config_dir.as_deref(),
        )?;
        let data_override = resolve_override(
            environment,
            "MINI_AGENT_DATA_DIR",
            environment.overrides.data_dir.as_deref(),
        )?;
        let local_data_override = resolve_override(
            environment,
            "MINI_AGENT_LOCAL_DATA_DIR",
            environment.overrides.local_data_dir.as_deref(),
        )?;
        let state_override = resolve_override(
            environment,
            "MINI_AGENT_STATE_DIR",
            environment.overrides.state_dir.as_deref(),
        )?;

        let config_dir = match (config_override, &global_home) {
            (Some(path), _) => path,
            (None, Some(home)) => home.clone(),
            (None, None) => {
                default_root(environment, AppPathRoot::Config, &environment.config_base)?
            }
        };
        let data_dir = match (&data_override, &global_home) {
            (Some(path), _) | (None, Some(path)) => path.clone(),
            (None, None) => default_root(environment, AppPathRoot::Data, &environment.data_base)?,
        };
        let local_data_dir = match (&local_data_override, &data_override, &global_home) {
            (Some(path), _, _) | (None, Some(path), _) | (None, None, Some(path)) => path.clone(),
            (None, None, None) => default_root(
                environment,
                AppPathRoot::LocalData,
                &environment.local_data_base,
            )?,
        };
        let state_dir = match (&state_override, &local_data_override, &data_override) {
            (Some(path), _, _) | (None, Some(path), _) | (None, None, Some(path)) => path.clone(),
            (None, None, None) if global_home.is_some() => {
                join_component(platform, &local_data_dir, "state")
            }
            (None, None, None) => match platform {
                PathPlatform::Linux => {
                    default_root(environment, AppPathRoot::State, &environment.state_base)?
                }
                PathPlatform::MacOs | PathPlatform::Windows => {
                    join_component(platform, &local_data_dir, "state")
                }
            },
        };
        let cache_override = resolve_override(
            environment,
            "MINI_AGENT_CACHE_DIR",
            environment.overrides.cache_dir.as_deref(),
        )?;
        let cache_dir = match (cache_override, &global_home) {
            (Some(path), _) => path,
            (None, Some(home)) => join_component(platform, home, "cache"),
            (None, None) => {
                let base = required_base(
                    platform,
                    AppPathRoot::Cache,
                    environment.cache_base.as_deref(),
                )?;
                let application = join_component(platform, base, APP_COMPONENT);
                match platform {
                    PathPlatform::Windows => join_component(platform, &application, "cache"),
                    PathPlatform::Linux | PathPlatform::MacOs => application,
                }
            }
        };
        let credentials_dir = match resolve_override(
            environment,
            "MINI_AGENT_CREDENTIALS_DIR",
            environment.overrides.credentials_dir.as_deref(),
        )? {
            Some(path) => path,
            None => join_component(platform, &local_data_dir, "credentials"),
        };
        let project_dir = environment
            .workspace_root
            .as_deref()
            .map(|root| {
                ensure_absolute(platform, AppPathRoot::Workspace, root)?;
                Ok(join_component(
                    platform,
                    root,
                    crate::product::PROJECT_DIRECTORY,
                ))
            })
            .transpose()?;

        Ok(Self {
            config_dir,
            data_dir,
            local_data_dir,
            state_dir,
            cache_dir,
            credentials_dir,
            project_dir,
        })
    }

    /// Rebind only workspace-owned application storage while retaining the
    /// immutable process-wide config/data/cache roots selected at startup.
    pub fn with_workspace_root(&self, workspace_root: &Path) -> Result<Self, AppPathError> {
        let platform = PathPlatform::current()?;
        ensure_absolute(platform, AppPathRoot::Workspace, workspace_root)?;
        let mut paths = self.clone();
        paths.project_dir = Some(join_component(
            platform,
            workspace_root,
            crate::product::PROJECT_DIRECTORY,
        ));
        Ok(paths)
    }

    #[cfg(test)]
    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn suffix_file(&self) -> PathBuf {
        self.config_dir.join("SUFFIX.md")
    }

    pub fn global_agents_file(&self) -> PathBuf {
        self.config_dir.join("agent").join("AGENTS.md")
    }

    #[cfg(feature = "archmd")]
    pub fn global_architecture_file(&self) -> PathBuf {
        self.config_dir.join("agent").join("ARCHITECTURE.md")
    }

    #[cfg(any(feature = "hooks", test))]
    pub fn global_hook_settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.json")
    }

    pub fn project_config_file(&self) -> Option<PathBuf> {
        self.project_dir
            .as_ref()
            .map(|directory| directory.join("config.toml"))
    }

    pub fn project_prompts_dir(&self) -> Option<PathBuf> {
        self.project_dir
            .as_ref()
            .map(|directory| directory.join("prompts"))
    }

    #[cfg(test)]
    pub fn project_agent_skills_dir(&self) -> Option<PathBuf> {
        self.project_dir
            .as_ref()
            .map(|directory| directory.join("skills"))
    }

    #[cfg(any(feature = "hooks", test))]
    pub fn project_hook_settings_file(&self) -> Option<PathBuf> {
        self.project_dir
            .as_ref()
            .map(|directory| directory.join("settings.json"))
    }

    pub fn prompts_dir(&self) -> PathBuf {
        self.data_dir.join("prompts")
    }

    pub fn themes_dir(&self) -> PathBuf {
        self.data_dir.join("themes")
    }

    pub fn docs_dir(&self) -> PathBuf {
        self.data_dir.join("docs")
    }

    pub fn memory_dir(&self) -> PathBuf {
        self.data_dir.join("memory")
    }

    pub fn agents_dir(&self) -> PathBuf {
        self.data_dir.join("agents")
    }

    #[cfg(test)]
    pub fn portable_agent_skills_dir(&self) -> PathBuf {
        self.data_dir.join("skills")
    }

    pub fn learned_skills_dir(&self) -> PathBuf {
        self.local_data_dir.join("skills")
    }

    pub fn learned_skills_db(&self) -> PathBuf {
        self.learned_skills_dir().join("skills.db")
    }

    #[cfg(test)]
    pub fn embedding_models_dir(&self) -> PathBuf {
        self.cache_dir.join("models")
    }

    #[cfg(test)]
    pub fn learned_skills_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("skills")
    }

    #[cfg(test)]
    pub fn import_staging_dir(&self) -> PathBuf {
        self.cache_dir.join("import-staging")
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.state_dir.join("sessions")
    }

    pub fn tool_outputs_dir(&self) -> PathBuf {
        self.state_dir.join("tool-outputs")
    }

    pub fn transcripts_dir(&self) -> PathBuf {
        self.state_dir.join("loops")
    }

    /// Goal round records. Kept apart from `loops` so a goal's history is never
    /// confused with a `--loop` iteration's; see the artifact ownership table
    /// in `docs/specs/platform-paths.md`.
    #[cfg(feature = "goal")]
    pub fn goals_dir(&self) -> PathBuf {
        self.state_dir.join("goals")
    }

    #[cfg(test)]
    pub fn turn_telemetry_dir(&self) -> PathBuf {
        self.state_dir.join("telemetry")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.state_dir.join("logs")
    }

    pub fn crash_logs_dir(&self) -> PathBuf {
        self.logs_dir().join("crashes")
    }

    pub fn chat_history_file(&self) -> PathBuf {
        self.state_dir.join("chat_history.json")
    }

    pub fn welcome_marker_file(&self) -> PathBuf {
        self.state_dir.join("shown_welcome_msg")
    }

    pub fn hook_trust_file(&self) -> PathBuf {
        self.state_dir.join("hooks").join("trusted-hooks.json")
    }

    pub fn project_config_trust_file(&self) -> PathBuf {
        self.state_dir
            .join("config")
            .join("trusted-project-configs.json")
    }

    #[cfg(any(feature = "mcp", test))]
    pub fn mcp_oauth_dir(&self) -> PathBuf {
        self.credentials_dir.join("mcp-oauth")
    }

    pub fn archmd_state_dir(&self) -> PathBuf {
        self.state_dir.join("archmd")
    }

    pub fn theme_selection_file(&self) -> PathBuf {
        self.data_dir.join("theme.json")
    }

    pub fn migration_markers_dir(&self) -> PathBuf {
        self.state_dir.join("migrations").join("v1")
    }

    /// Slot 0 owner; production opens through [`Self::effect_audit_slot`], so this is test-only.
    #[cfg(test)]
    pub fn effect_audit(&self) -> EffectAuditPathOwner {
        self.effect_audit_slot(0)
    }

    /// Audit owner for writer `slot`. The audit allows one writer per directory, so
    /// concurrent mini-agent processes each claim the first free slot: slot 0 is the
    /// historical `js-effects` directory and slot `n` is `js-effects-n`. A slot is a fixed
    /// child of the audit root derived from an integer, so it can never be redirected.
    #[cfg(any(feature = "js", test))]
    pub fn effect_audit_slot(&self, slot: u32) -> EffectAuditPathOwner {
        let name = if slot == 0 {
            "js-effects".to_string()
        } else {
            format!("js-effects-{slot}")
        };
        EffectAuditPathOwner {
            state_root: self.state_dir.clone(),
            directory: self.state_dir.join("audit").join(name),
        }
    }
}

/// Installs the immutable roots resolved by startup for process-wide artifact
/// owners that cannot carry an `AppPaths` reference in their public API.
pub fn install_process_paths(paths: &AppPaths) -> Result<(), AppPathError> {
    match PROCESS_PATHS.set(paths.clone()) {
        Ok(()) => Ok(()),
        Err(candidate) if PROCESS_PATHS.get() == Some(&candidate) => Ok(()),
        Err(_) => Err(AppPathError::AlreadyInitialized),
    }
}

/// Returns the roots installed by startup.
///
/// Unit tests retain a process-derived fallback while older tests migrate to
/// explicit fixtures. Production never re-reads path environment variables.
pub fn process_paths() -> Result<AppPaths, AppPathError> {
    if let Some(paths) = PROCESS_PATHS.get() {
        return Ok(paths.clone());
    }
    #[cfg(test)]
    {
        AppPaths::from_process(std::env::current_dir().ok())
    }
    #[cfg(not(test))]
    {
        Err(AppPathError::NotInitialized)
    }
}

/// Borrowing form of [`process_paths`] for per-request/per-save callers: no
/// `PathBuf` clones. Unit tests without installed roots leak one derived value
/// per call (test-only; production never reaches that arm).
pub fn process_paths_ref() -> Result<&'static AppPaths, AppPathError> {
    if let Some(paths) = PROCESS_PATHS.get() {
        return Ok(paths);
    }
    #[cfg(test)]
    {
        AppPaths::from_process(std::env::current_dir().ok()).map(|p| &*Box::leak(Box::new(p)))
    }
    #[cfg(not(test))]
    {
        Err(AppPathError::NotInitialized)
    }
}

pub fn process_home_dir() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(home) = TEST_HOME_OVERRIDE.with(|home| home.borrow().clone()) {
        return Some(home);
    }
    dirs::home_dir()
}

#[cfg(test)]
thread_local! {
    static TEST_HOME_OVERRIDE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Test-only home directory override for the current thread. Unlike changing
/// `HOME` process-wide, it cannot race tests on other threads that expand `~`.
/// It is visible to `~`/`$HOME` expansion performed on this thread, which
/// covers a current-thread `#[tokio::test]` driving a tool call.
#[cfg(all(test, unix))]
pub(crate) struct ScopedTestHome {
    previous: Option<PathBuf>,
}

#[cfg(all(test, unix))]
impl ScopedTestHome {
    pub(crate) fn set(home: &Path) -> Self {
        let previous = TEST_HOME_OVERRIDE.with(|slot| slot.replace(Some(home.to_path_buf())));
        Self { previous }
    }
}

#[cfg(all(test, unix))]
impl Drop for ScopedTestHome {
    fn drop(&mut self) {
        let previous = self.previous.take();
        TEST_HOME_OVERRIDE.with(|slot| *slot.borrow_mut() = previous);
    }
}

pub fn prepare_storage_roots(paths: &AppPaths) -> io::Result<()> {
    for root in [
        &paths.config_dir,
        &paths.data_dir,
        &paths.local_data_dir,
        &paths.state_dir,
        &paths.cache_dir,
        &paths.credentials_dir,
    ] {
        create_private_dir(root)?;
    }
    Ok(())
}

pub(crate) fn ensure_private_directory(path: &Path) -> io::Result<()> {
    create_private_dir(path)
}

pub fn artifact_disabled(artifact: &'static str) -> bool {
    DISABLED_ARTIFACTS
        .get()
        .and_then(|disabled| disabled.lock().ok())
        .is_some_and(|disabled| disabled.contains(artifact))
}

/// Suppress the per-run records that belong to a session.
///
/// `--no-session` promises that the run leaves no session behind. A goal's
/// round transcripts are that session's audit trail, written as the rounds
/// settle, so they are switched off with it rather than left as an orphaned
/// directory for a session that was never saved.
pub fn disable_session_artifacts() {
    disable_artifact("goal transcripts");
    // Resumable subagent conversations hold file contents and tool output.
    disable_artifact(SUBAGENT_RESUME_ARTIFACT);
}

fn disable_artifact(artifact: &'static str) {
    let disabled = DISABLED_ARTIFACTS.get_or_init(|| Mutex::new(HashSet::new()));
    if let Ok(mut disabled) = disabled.lock() {
        disabled.insert(artifact);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyArtifactRequirement {
    Required,
    Optional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyArtifactKind {
    File,
    Directory,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyConflict {
    pub artifact: &'static str,
    pub canonical: PathBuf,
    pub candidates: Vec<PathBuf>,
    pub requirement: LegacyArtifactRequirement,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyMigrationStatus {
    NoLegacyContent,
    CanonicalPresent,
    Migrated { source: PathBuf },
    DisabledByConflict(LegacyConflict),
}

#[derive(Debug, thiserror::Error)]
pub enum LegacyMigrationError {
    #[error(
        "legacy {artifact} conflict: canonical path {canonical:?}; choose one of {candidates:?}"
    )]
    Conflict {
        artifact: &'static str,
        canonical: PathBuf,
        candidates: Vec<PathBuf>,
    },
    #[error("invalid legacy selection {selected:?} for {artifact}")]
    InvalidSelection {
        artifact: &'static str,
        selected: PathBuf,
    },
    #[error("legacy {artifact} migration failed at {path:?}: {source}")]
    Io {
        artifact: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("legacy {artifact} changed while it was being migrated")]
    Changed { artifact: &'static str },
    #[error("legacy {artifact} verification failed")]
    Verification { artifact: &'static str },
}

#[derive(Debug, Clone)]
pub struct LegacyMigrationRequest {
    pub artifact: &'static str,
    pub canonical: PathBuf,
    pub candidates: Vec<PathBuf>,
    pub marker: PathBuf,
    pub requirement: LegacyArtifactRequirement,
    pub kind: LegacyArtifactKind,
    pub selected: Option<PathBuf>,
}

#[derive(serde::Serialize)]
struct MigrationMarker {
    version: u32,
    artifact: String,
    source: String,
    canonical: String,
    content_sha256: String,
}

pub fn migrate_legacy_path(
    request: &LegacyMigrationRequest,
) -> Result<LegacyMigrationStatus, LegacyMigrationError> {
    if path_exists_no_follow(&request.canonical, request.artifact, request.kind)? {
        if !path_exists_no_follow(&request.marker, request.artifact, LegacyArtifactKind::File)? {
            // Enumerate candidates first (stat only); the canonical tree is
            // hashed only when a legacy candidate could be compared to it.
            let candidates =
                existing_candidates(&request.candidates, request.artifact, request.kind)?
                    .into_iter()
                    // Shared data/state roots can nominate the canonical path
                    // itself. It is not a legacy source, and hashing it would
                    // unnecessarily read live state, including locked files.
                    .filter(|candidate| candidate != &request.canonical)
                    .collect::<Vec<_>>();
            if !candidates.is_empty() {
                let canonical_identity =
                    content_identity(&request.canonical).map_err(|source| {
                        LegacyMigrationError::Io {
                            artifact: request.artifact,
                            path: request.canonical.clone(),
                            source,
                        }
                    })?;
                for candidate in candidates {
                    let candidate_identity = content_identity(&candidate).map_err(|source| {
                        LegacyMigrationError::Io {
                            artifact: request.artifact,
                            path: candidate.clone(),
                            source,
                        }
                    })?;
                    if candidate_identity == canonical_identity {
                        write_migration_marker(request, &candidate, &canonical_identity)?;
                        break;
                    }
                }
            }
        }
        return Ok(LegacyMigrationStatus::CanonicalPresent);
    }

    let mut candidates = existing_candidates(&request.candidates, request.artifact, request.kind)?;
    if candidates.is_empty() {
        return Ok(LegacyMigrationStatus::NoLegacyContent);
    }
    candidates.sort();
    candidates.dedup();

    let identities = candidates
        .iter()
        .map(|path| {
            content_identity(path)
                .map(|identity| (path.clone(), identity))
                .map_err(|source| LegacyMigrationError::Io {
                    artifact: request.artifact,
                    path: path.clone(),
                    source,
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let all_identical = identities.windows(2).all(|pair| pair[0].1 == pair[1].1);

    let source = if let Some(selected) = request.selected.as_ref() {
        identities
            .iter()
            .find(|(path, _)| path == selected)
            .map(|(path, _)| path.clone())
            .ok_or_else(|| LegacyMigrationError::InvalidSelection {
                artifact: request.artifact,
                selected: selected.clone(),
            })?
    } else if identities.len() == 1 || all_identical {
        identities[0].0.clone()
    } else {
        let conflict = LegacyConflict {
            artifact: request.artifact,
            canonical: request.canonical.clone(),
            candidates: candidates.clone(),
            requirement: request.requirement,
        };
        return match request.requirement {
            LegacyArtifactRequirement::Required => Err(LegacyMigrationError::Conflict {
                artifact: request.artifact,
                canonical: request.canonical.clone(),
                candidates,
            }),
            LegacyArtifactRequirement::Optional => {
                Ok(LegacyMigrationStatus::DisabledByConflict(conflict))
            }
        };
    };

    let source_identity =
        content_identity(&source).map_err(|source_error| LegacyMigrationError::Io {
            artifact: request.artifact,
            path: source.clone(),
            source: source_error,
        })?;
    copy_verified(&source, &request.canonical, request.artifact, request.kind)?;
    let canonical_identity =
        content_identity(&request.canonical).map_err(|source_error| LegacyMigrationError::Io {
            artifact: request.artifact,
            path: request.canonical.clone(),
            source: source_error,
        })?;
    if source_identity != canonical_identity {
        remove_created_canonical(&request.canonical);
        return Err(LegacyMigrationError::Verification {
            artifact: request.artifact,
        });
    }
    let source_after =
        content_identity(&source).map_err(|source_error| LegacyMigrationError::Io {
            artifact: request.artifact,
            path: source.clone(),
            source: source_error,
        })?;
    if source_after != source_identity {
        remove_created_canonical(&request.canonical);
        return Err(LegacyMigrationError::Changed {
            artifact: request.artifact,
        });
    }

    write_migration_marker(request, &source, &source_identity)?;

    Ok(LegacyMigrationStatus::Migrated { source })
}

fn write_migration_marker(
    request: &LegacyMigrationRequest,
    source_path: &Path,
    content_sha256: &str,
) -> Result<(), LegacyMigrationError> {
    let marker = serde_json::to_vec_pretty(&MigrationMarker {
        version: MIGRATION_VERSION,
        artifact: request.artifact.to_string(),
        source: source_path.to_string_lossy().into_owned(),
        canonical: request.canonical.to_string_lossy().into_owned(),
        content_sha256: content_sha256.to_string(),
    })
    .map_err(|source| LegacyMigrationError::Io {
        artifact: request.artifact,
        path: request.marker.clone(),
        source: io::Error::other(source),
    })?;
    if let Some(parent) = request.marker.parent() {
        create_private_dir(parent).map_err(|source| LegacyMigrationError::Io {
            artifact: request.artifact,
            path: parent.to_path_buf(),
            source,
        })?;
    }
    crate::fs::atomic_write_sync(&request.marker, &marker).map_err(|source| {
        LegacyMigrationError::Io {
            artifact: request.artifact,
            path: request.marker.clone(),
            source,
        }
    })?;
    Ok(())
}

pub fn converge_legacy_artifacts(
    paths: &AppPaths,
    interactive: bool,
) -> Result<Vec<LegacyMigrationStatus>, LegacyMigrationError> {
    let mut statuses = Vec::new();
    statuses.push(converge_legacy_config(paths, interactive)?);

    let legacy_data_roots = documented_legacy_data_roots(paths);
    let legacy_config_roots = documented_legacy_config_roots(paths);
    let optional: Vec<(&'static str, PathBuf, Vec<PathBuf>, LegacyArtifactKind)> = vec![
        (
            "sessions",
            paths.sessions_dir(),
            legacy_data_roots
                .iter()
                .map(|root| root.join("sessions"))
                .collect(),
            LegacyArtifactKind::Directory,
        ),
        (
            "tool outputs",
            paths.tool_outputs_dir(),
            legacy_data_roots
                .iter()
                .map(|root| root.join("tool-outputs"))
                .collect(),
            LegacyArtifactKind::Directory,
        ),
        (
            "loop transcripts",
            paths.transcripts_dir(),
            legacy_data_roots
                .iter()
                .map(|root| root.join("loops"))
                .collect(),
            LegacyArtifactKind::Directory,
        ),
        (
            "logs",
            paths.logs_dir(),
            legacy_data_roots
                .iter()
                .map(|root| root.join("logs"))
                .collect(),
            LegacyArtifactKind::Directory,
        ),
        (
            "chat history",
            paths.chat_history_file(),
            legacy_data_roots
                .iter()
                .map(|root| root.join("chat_history.json"))
                .collect(),
            LegacyArtifactKind::File,
        ),
        (
            "welcome marker",
            paths.welcome_marker_file(),
            legacy_data_roots
                .iter()
                .map(|root| root.join("shown_welcome_msg"))
                .collect(),
            LegacyArtifactKind::File,
        ),
        (
            "hook trust",
            paths.hook_trust_file(),
            legacy_data_roots
                .iter()
                .map(|root| root.join("trusted-hooks.json"))
                .collect(),
            LegacyArtifactKind::File,
        ),
        (
            "architecture prompt state",
            paths.archmd_state_dir().join("dirs_asked_architecture.txt"),
            legacy_data_roots
                .iter()
                .map(|root| root.join("dirs_asked_architecture.txt"))
                .collect(),
            LegacyArtifactKind::File,
        ),
        (
            "memory",
            paths.memory_dir(),
            legacy_config_roots
                .iter()
                .map(|root| root.join("agent").join("memory"))
                .collect(),
            LegacyArtifactKind::Directory,
        ),
        (
            "learned JS skill database",
            paths.learned_skills_db(),
            legacy_config_roots
                .iter()
                .flat_map(|root| [root.join("skills.db"), root.join("agent").join("skills.db")])
                .chain(legacy_data_roots.iter().flat_map(|root| {
                    [
                        root.join("skills.db"),
                        root.join("skills").join("skills.db"),
                    ]
                }))
                .collect(),
            LegacyArtifactKind::File,
        ),
    ];

    for (artifact, canonical, candidates, kind) in optional {
        let marker = paths
            .migration_markers_dir()
            .join(format!("{}.json", artifact.replace(' ', "-")));
        let mut request = LegacyMigrationRequest {
            artifact,
            canonical,
            candidates,
            marker,
            requirement: LegacyArtifactRequirement::Optional,
            kind,
            selected: None,
        };
        let mut status = migrate_legacy_path(&request)?;
        if interactive
            && let LegacyMigrationStatus::DisabledByConflict(conflict) = &status
            && let Some(selected) = prompt_legacy_selection(conflict)
        {
            request.selected = Some(selected);
            status = migrate_legacy_path(&request)?;
        }
        if let LegacyMigrationStatus::DisabledByConflict(conflict) = &status {
            disable_artifact(conflict.artifact);
            tracing::warn!(
                "legacy {} conflict disables this optional feature; candidates: {:?}",
                conflict.artifact,
                conflict.candidates
            );
        }
        statuses.push(status);
    }
    Ok(statuses)
}

fn converge_legacy_config(
    paths: &AppPaths,
    interactive: bool,
) -> Result<LegacyMigrationStatus, LegacyMigrationError> {
    for name in ["config.toml", "config.yaml", "config.yml", "config.json"] {
        let canonical = paths.config_dir.join(name);
        // A config file the user links in (stow, home-manager, a mounted
        // ConfigMap) is the current config, not a legacy path
        // (mini-agent-nvnkx.192).
        if std::fs::symlink_metadata(&canonical)
            .is_ok_and(|metadata| portable::is_link_or_reparse(&metadata))
            && std::fs::metadata(&canonical).is_ok_and(|metadata| metadata.is_file())
        {
            return Ok(LegacyMigrationStatus::CanonicalPresent);
        }
        if path_exists_no_follow(&canonical, "configuration", LegacyArtifactKind::File)? {
            return Ok(LegacyMigrationStatus::CanonicalPresent);
        }
    }
    let mut legacy_roots = documented_legacy_config_roots(paths);
    legacy_roots.extend(documented_legacy_data_roots(paths));
    legacy_roots.sort();
    legacy_roots.dedup();
    let candidates = legacy_roots
        .iter()
        .flat_map(|root| {
            ["config.toml", "config.yaml", "config.yml", "config.json"].map(|name| root.join(name))
        })
        .collect::<Vec<_>>();
    let existing = existing_candidates(&candidates, "configuration", LegacyArtifactKind::File)?;
    let canonical_name = existing
        .first()
        .and_then(|path| path.file_name())
        .unwrap_or_else(|| OsStr::new("config.toml"));
    let mut request = LegacyMigrationRequest {
        artifact: "configuration",
        canonical: paths.config_dir.join(canonical_name),
        candidates,
        marker: paths.migration_markers_dir().join("configuration.json"),
        requirement: LegacyArtifactRequirement::Required,
        kind: LegacyArtifactKind::File,
        selected: None,
    };
    if existing.len() > 1 {
        let identities = existing
            .iter()
            .map(|path| {
                content_identity(path).map_err(|source| LegacyMigrationError::Io {
                    artifact: "configuration",
                    path: path.clone(),
                    source,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if identities.windows(2).all(|pair| pair[0] == pair[1]) {
            request.selected = existing.first().cloned();
        }
    }
    match migrate_legacy_path(&request) {
        Err(LegacyMigrationError::Conflict {
            artifact,
            canonical,
            candidates,
        }) if interactive => {
            let conflict = LegacyConflict {
                artifact,
                canonical,
                candidates,
                requirement: LegacyArtifactRequirement::Required,
            };
            if let Some(selected) = prompt_legacy_selection(&conflict) {
                request.canonical = paths.config_dir.join(
                    selected
                        .file_name()
                        .unwrap_or_else(|| OsStr::new("config.toml")),
                );
                request.selected = Some(selected);
                migrate_legacy_path(&request)
            } else {
                Err(LegacyMigrationError::Conflict {
                    artifact: conflict.artifact,
                    canonical: conflict.canonical,
                    candidates: conflict.candidates,
                })
            }
        }
        result => result,
    }
}

fn documented_legacy_config_roots(paths: &AppPaths) -> Vec<PathBuf> {
    let mut roots = vec![paths.config_dir.clone()];
    // Only add the OS-default legacy sibling when nothing explicitly
    // redirected the canonical config directory. `dirs::config_dir()` is the
    // real machine-wide default regardless of any `MINI_AGENT_CONFIG_DIR` (or
    // legacy `ZEROSTACK_CONFIG_DIR`) override; including it unconditionally
    // would migrate unrelated host content into whatever directory the
    // override selected (for example an isolated test or container profile).
    if PathOverrides::from_process().config_dir.is_none()
        && let Some(root) = dirs::config_dir()
    {
        roots.push(root.join(crate::product::LEGACY_APP_COMPONENT));
    }
    roots.sort();
    roots.dedup();
    roots
}

fn documented_legacy_data_roots(paths: &AppPaths) -> Vec<PathBuf> {
    let mut roots = vec![paths.data_dir.clone()];
    // See `documented_legacy_config_roots`: skip the OS-default legacy
    // sibling when `MINI_AGENT_DATA_DIR`/`ZEROSTACK_DATA_DIR` overrides the
    // canonical data directory.
    if PathOverrides::from_process().data_dir.is_none()
        && let Some(root) = dirs::data_dir()
    {
        roots.push(root.join(crate::product::LEGACY_APP_COMPONENT));
    }
    roots.sort();
    roots.dedup();
    roots
}

fn prompt_legacy_selection(conflict: &LegacyConflict) -> Option<PathBuf> {
    use std::io::Write;

    eprintln!(
        "Conflicting legacy {} files were found. Select one to migrate:",
        conflict.artifact
    );
    for (index, candidate) in conflict.candidates.iter().enumerate() {
        eprintln!("  {}. {}", index + 1, candidate.display());
    }
    eprint!("Selection (blank cancels): ");
    io::stderr().flush().ok()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input).ok()?;
    let index = input.trim().parse::<usize>().ok()?;
    conflict.candidates.get(index.checked_sub(1)?).cloned()
}

fn existing_candidates(
    candidates: &[PathBuf],
    artifact: &'static str,
    kind: LegacyArtifactKind,
) -> Result<Vec<PathBuf>, LegacyMigrationError> {
    let mut existing = Vec::new();
    for candidate in candidates {
        if path_exists_no_follow(candidate, artifact, kind)? {
            existing.push(candidate.clone());
        }
    }
    Ok(existing)
}

fn path_exists_no_follow(
    path: &Path,
    artifact: &'static str,
    kind: LegacyArtifactKind,
) -> Result<bool, LegacyMigrationError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if portable::is_link_or_reparse(&metadata) => Err(LegacyMigrationError::Io {
            artifact,
            path: path.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::PermissionDenied,
                "legacy paths must not be symbolic links",
            ),
        }),
        Ok(metadata)
            if (matches!(kind, LegacyArtifactKind::File) && metadata.is_file())
                || (matches!(kind, LegacyArtifactKind::Directory) && metadata.is_dir()) =>
        {
            Ok(true)
        }
        Ok(_) => Err(LegacyMigrationError::Io {
            artifact,
            path: path.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::InvalidData,
                "legacy artifact has the wrong filesystem type",
            ),
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(LegacyMigrationError::Io {
            artifact,
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn content_identity(path: &Path) -> io::Result<String> {
    use sha2::{Digest, Sha256};

    reject_link_components(path)?;
    if let Some(parent) = path.parent() {
        reject_link_components(parent)?;
    }

    fn update(hasher: &mut Sha256, root: &Path, path: &Path) -> io::Result<()> {
        let metadata = std::fs::symlink_metadata(path)?;
        if portable::is_link_or_reparse(&metadata) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "legacy migration does not follow links",
            ));
        }
        let relative = path.strip_prefix(root).unwrap_or(path);
        hasher.update(relative.to_string_lossy().as_bytes());
        if metadata.is_file() {
            hasher.update([0]);
            let mut file = open_regular_no_follow(path)?;
            let mut buffer = [0_u8; 16 * 1024];
            loop {
                let read = file.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
        } else if metadata.is_dir() {
            hasher.update([1]);
            let mut entries = std::fs::read_dir(path)?.collect::<Result<Vec<_>, _>>()?;
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                update(hasher, root, &entry.path())?;
            }
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "legacy artifact is not a regular file or directory",
            ));
        }
        Ok(())
    }

    let mut hasher = Sha256::new();
    update(&mut hasher, path, path)?;
    Ok(crate::hex::encode_lower(hasher.finalize()))
}

fn open_regular_no_follow(path: &Path) -> io::Result<std::fs::File> {
    let before = crate::fs::checked_path_metadata(path)?;
    if portable::is_link_or_reparse(&before) || !before.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "legacy artifact must be a regular file",
        ));
    }
    let file = std::fs::File::open(path)?;
    let opened = crate::fs::checked_file_metadata(&file)?;
    let after = crate::fs::checked_path_metadata(path)?;
    crate::fs::ensure_same_file(path, &before, &opened)?;
    crate::fs::ensure_same_file(path, &opened, &after)?;
    Ok(file)
}

fn copy_verified(
    source: &Path,
    canonical: &Path,
    artifact: &'static str,
    kind: LegacyArtifactKind,
) -> Result<(), LegacyMigrationError> {
    let metadata =
        std::fs::symlink_metadata(source).map_err(|source_error| LegacyMigrationError::Io {
            artifact,
            path: source.to_path_buf(),
            source: source_error,
        })?;
    if matches!(kind, LegacyArtifactKind::File) && metadata.is_file() {
        let mut input =
            open_regular_no_follow(source).map_err(|source_error| LegacyMigrationError::Io {
                artifact,
                path: source.to_path_buf(),
                source: source_error,
            })?;
        let mut bytes = Vec::new();
        input
            .read_to_end(&mut bytes)
            .map_err(|source_error| LegacyMigrationError::Io {
                artifact,
                path: source.to_path_buf(),
                source: source_error,
            })?;
        if let Some(parent) = canonical.parent() {
            create_private_dir(parent).map_err(|source_error| LegacyMigrationError::Io {
                artifact,
                path: parent.to_path_buf(),
                source: source_error,
            })?;
        }
        match crate::fs::atomic_create_sync(canonical, &bytes) {
            Ok(()) => Ok(()),
            Err(_) if existing_content_is_identical(source, canonical) => Ok(()),
            Err(source_error) => Err(LegacyMigrationError::Io {
                artifact,
                path: canonical.to_path_buf(),
                source: source_error,
            }),
        }
    } else if matches!(kind, LegacyArtifactKind::Directory) && metadata.is_dir() {
        copy_directory_verified(source, canonical, artifact)
    } else {
        Err(LegacyMigrationError::Io {
            artifact,
            path: source.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::InvalidData,
                "legacy artifact is not a regular file or directory",
            ),
        })
    }
}

fn remove_created_canonical(path: &Path) {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return;
    };
    if portable::is_link_or_reparse(&metadata) {
        return;
    }
    if metadata.is_dir() {
        let _ = std::fs::remove_dir_all(path);
    } else if metadata.is_file() {
        let _ = std::fs::remove_file(path);
    }
}

fn copy_directory_verified(
    source: &Path,
    canonical: &Path,
    artifact: &'static str,
) -> Result<(), LegacyMigrationError> {
    let parent = canonical.parent().ok_or_else(|| LegacyMigrationError::Io {
        artifact,
        path: canonical.to_path_buf(),
        source: io::Error::new(io::ErrorKind::InvalidInput, "canonical path has no parent"),
    })?;
    create_private_dir(parent).map_err(|source| LegacyMigrationError::Io {
        artifact,
        path: parent.to_path_buf(),
        source,
    })?;
    let stage = parent.join(format!(".migration-{}", uuid::Uuid::new_v4()));
    create_private_dir(&stage).map_err(|source| LegacyMigrationError::Io {
        artifact,
        path: stage.clone(),
        source,
    })?;

    fn copy_tree(source: &Path, target: &Path) -> io::Result<()> {
        let mut entries = std::fs::read_dir(source)?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let source_path = entry.path();
            let metadata = std::fs::symlink_metadata(&source_path)?;
            if portable::is_link_or_reparse(&metadata) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "legacy migration does not follow links",
                ));
            }
            let target_path = target.join(entry.file_name());
            if metadata.is_dir() {
                create_private_dir(&target_path)?;
                copy_tree(&source_path, &target_path)?;
            } else if metadata.is_file() {
                let mut input = open_regular_no_follow(&source_path)?;
                let mut bytes = Vec::new();
                input.read_to_end(&mut bytes)?;
                crate::fs::atomic_create_sync(&target_path, &bytes)?;
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "legacy artifact contains a special file",
                ));
            }
        }
        Ok(())
    }

    let copy_result = copy_tree(source, &stage).and_then(|()| {
        if content_identity(source)? != content_identity(&stage)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "staged migration verification failed",
            ));
        }
        sync_directory_tree(&stage)?;
        publish_staged_directory(&stage, canonical)?;
        sync_directory(parent)
    });
    match copy_result {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_dir_all(&stage);
            if existing_content_is_identical(source, canonical) {
                Ok(())
            } else {
                Err(LegacyMigrationError::Io {
                    artifact,
                    path: canonical.to_path_buf(),
                    source: error,
                })
            }
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn publish_staged_directory(stage: &Path, canonical: &Path) -> io::Result<()> {
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_RENAME_INFORMATION, FileRenameInformation, NtSetInformationFile,
    };
    use windows_sys::Win32::Foundation::RtlNtStatusToDosError;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    let stage_parent = stage
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "stage has no parent"))?;
    let canonical_parent = canonical
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "target has no parent"))?;
    if stage_parent != canonical_parent {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "staged directory and target do not share a parent",
        ));
    }
    let parent_identity = crate::fs::checked_path_metadata(canonical_parent)?;
    if portable::is_link_or_reparse(&parent_identity) || !parent_identity.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "migration parent is not a real directory",
        ));
    }
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    let destination_parent = std::fs::OpenOptions::new()
        .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES)
        .share_mode(share)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(canonical_parent)?;
    crate::fs::ensure_same_file(
        canonical_parent,
        &parent_identity,
        &crate::fs::checked_file_metadata(&destination_parent)?,
    )?;
    let stage_identity = crate::fs::checked_path_metadata(stage)?;
    if portable::is_link_or_reparse(&stage_identity) || !stage_identity.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "migration stage is not a real directory",
        ));
    }
    match std::fs::symlink_metadata(canonical) {
        Ok(metadata) if portable::is_link_or_reparse(&metadata) || !metadata.is_dir() => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "migration target is not a real directory",
            ));
        }
        Ok(_) => {
            // Windows cannot rename a directory over even an empty directory.
            // Root initialization may have created this exact empty target;
            // remove_dir is intentionally non-recursive, so a concurrent
            // writer makes this fail without losing any content.
            std::fs::remove_dir(canonical)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let source = std::fs::OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(share)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(stage)?;
    crate::fs::ensure_same_file(
        stage,
        &stage_identity,
        &crate::fs::checked_file_metadata(&source)?,
    )?;
    let target_name = canonical
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "target has no filename"))?
        .encode_wide()
        .collect::<Vec<_>>();
    let name_bytes = target_name
        .len()
        .checked_mul(size_of::<u16>())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "migration target name is too long",
            )
        })?;
    let header_bytes = std::mem::offset_of!(FILE_RENAME_INFORMATION, FileName);
    let total_bytes = header_bytes
        .checked_add(name_bytes)
        .and_then(|bytes| bytes.checked_add(size_of::<u16>()))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "migration rename buffer is too large",
            )
        })?;
    let mut storage = vec![0usize; total_bytes.div_ceil(size_of::<usize>())];
    let information = storage.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
    crate::fs::ensure_same_file(
        canonical_parent,
        &parent_identity,
        &crate::fs::checked_path_metadata(canonical_parent)?,
    )?;
    // SAFETY: `storage` is pointer-aligned and sized for the fixed header, the
    // complete UTF-16 target name, and its trailing zero. The source and
    // identity-verified destination-parent handles and buffer remain live for
    // the synchronous system call.
    let mut io_status = IO_STATUS_BLOCK::default();
    unsafe {
        (*information).Anonymous.ReplaceIfExists = false;
        (*information).RootDirectory = destination_parent.as_raw_handle().cast();
        (*information).FileNameLength = u32::try_from(name_bytes).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "migration target name is too long",
            )
        })?;
        std::ptr::copy_nonoverlapping(
            target_name.as_ptr(),
            std::ptr::addr_of_mut!((*information).FileName).cast::<u16>(),
            target_name.len(),
        );
        let status = NtSetInformationFile(
            source.as_raw_handle().cast(),
            &mut io_status,
            information.cast(),
            u32::try_from(total_bytes).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "migration rename buffer is too large",
                )
            })?,
            FileRenameInformation,
        );
        if status < 0 {
            return Err(io::Error::from_raw_os_error(
                RtlNtStatusToDosError(status) as i32
            ));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn publish_staged_directory(stage: &Path, canonical: &Path) -> io::Result<()> {
    std::fs::rename(stage, canonical)
}

fn existing_content_is_identical(left: &Path, right: &Path) -> bool {
    match (content_identity(left), content_identity(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn sync_directory_tree(path: &Path) -> io::Result<()> {
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let metadata = std::fs::symlink_metadata(entry.path())?;
        if metadata.is_dir() {
            sync_directory_tree(&entry.path())?;
        }
    }
    sync_directory(path)
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> io::Result<()> {
    std::fs::File::open(path)?.sync_all()
}

#[cfg(not(unix))]
fn sync_directory(_path: &Path) -> io::Result<()> {
    Ok(())
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    reject_link_components(path)?;
    crate::fs::ensure_private_directory(path)
}

fn reject_link_components(path: &Path) -> io::Result<()> {
    for component in path.ancestors() {
        match std::fs::symlink_metadata(component) {
            Ok(metadata) if portable::is_link_or_reparse(&metadata) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "private paths {PRIVATE_PATH_LINK_POLICY}: {}",
                        component.display()
                    ),
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// `MINI_AGENT_HOME` when set, else `~/.mini-agent` when the default layout is
/// the global home, else `None` (legacy per-OS roots).
fn resolve_global_home(environment: &PathEnvironment) -> Result<Option<PathBuf>, AppPathError> {
    if let Some(home) = resolve_override(
        environment,
        crate::product::GLOBAL_HOME_ENV,
        environment.overrides.home_dir.as_deref(),
    )? {
        return Ok(Some(home));
    }
    match (environment.overrides.default_layout, &environment.home_dir) {
        (DefaultLayout::GlobalHome, Some(home)) => {
            ensure_absolute(environment.platform, AppPathRoot::Home, home)?;
            Ok(Some(join_component(
                environment.platform,
                home,
                crate::product::GLOBAL_HOME_DIRECTORY,
            )))
        }
        (DefaultLayout::GlobalHome, None) => Err(AppPathError::MissingBase {
            root: AppPathRoot::Home,
            platform: environment.platform,
        }),
        (DefaultLayout::LegacyPlatform, _) => Ok(None),
    }
}

fn default_root(
    environment: &PathEnvironment,
    root: AppPathRoot,
    base: &Option<PathBuf>,
) -> Result<PathBuf, AppPathError> {
    let base = required_base(environment.platform, root, base.as_deref())?;
    Ok(join_component(environment.platform, base, APP_COMPONENT))
}

fn required_base(
    platform: PathPlatform,
    root: AppPathRoot,
    base: Option<&Path>,
) -> Result<&Path, AppPathError> {
    let base = base.ok_or(AppPathError::MissingBase { root, platform })?;
    ensure_absolute(platform, root, base)?;
    Ok(base)
}

fn resolve_override(
    environment: &PathEnvironment,
    variable: &'static str,
    value: Option<&OsStr>,
) -> Result<Option<PathBuf>, AppPathError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_empty() {
        return Err(AppPathError::EmptyOverride { variable });
    }

    let path = expand_tilde(
        environment.platform,
        environment.home_dir.as_deref(),
        variable,
        value,
    )?;
    if !is_absolute(environment.platform, &path) {
        return Err(AppPathError::RelativeOverride {
            variable,
            value: path,
        });
    }
    Ok(Some(path))
}

fn expand_tilde(
    platform: PathPlatform,
    home_dir: Option<&Path>,
    variable: &'static str,
    value: &OsStr,
) -> Result<PathBuf, AppPathError> {
    let text = value.to_string_lossy();
    let suffix = if text == "~" {
        Some("")
    } else if let Some(suffix) = text.strip_prefix("~/") {
        Some(suffix)
    } else {
        text.strip_prefix("~\\")
    };
    let Some(suffix) = suffix else {
        return Ok(PathBuf::from(value));
    };
    let home_dir = home_dir.ok_or(AppPathError::MissingHomeForTilde { variable })?;
    if suffix.is_empty() {
        return Ok(home_dir.to_path_buf());
    }
    match platform {
        PathPlatform::Windows => Ok(join_component(
            platform,
            home_dir,
            &suffix.replace('/', "\\"),
        )),
        PathPlatform::Linux | PathPlatform::MacOs => Ok(join_component(platform, home_dir, suffix)),
    }
}

fn ensure_absolute(
    platform: PathPlatform,
    root: AppPathRoot,
    value: &Path,
) -> Result<(), AppPathError> {
    if is_absolute(platform, value) {
        Ok(())
    } else {
        Err(AppPathError::RelativeBase {
            root,
            value: value.to_path_buf(),
        })
    }
}

fn is_absolute(platform: PathPlatform, path: &Path) -> bool {
    match platform {
        PathPlatform::Linux | PathPlatform::MacOs => {
            path.as_os_str().to_string_lossy().starts_with('/')
        }
        PathPlatform::Windows => {
            let value = path.as_os_str().to_string_lossy();
            let value = value.as_bytes();
            let has_drive_root = value.len() >= 3
                && value[0].is_ascii_alphabetic()
                && value[1] == b':'
                && matches!(value[2], b'\\' | b'/');
            let has_unc_root =
                value.len() >= 2 && matches!(value[0], b'\\' | b'/') && value[1] == value[0];
            has_drive_root || has_unc_root
        }
    }
}

fn join_component(platform: PathPlatform, base: &Path, component: &str) -> PathBuf {
    let separator = match platform {
        PathPlatform::Linux | PathPlatform::MacOs => "/",
        PathPlatform::Windows => "\\",
    };
    let mut value = base.as_os_str().to_os_string();
    let base_text = base.as_os_str().to_string_lossy();
    let has_separator = match platform {
        PathPlatform::Linux | PathPlatform::MacOs => base_text.ends_with('/'),
        PathPlatform::Windows => base_text.ends_with('/') || base_text.ends_with('\\'),
    };
    if !has_separator {
        value.push(separator);
    }
    value.push(component);
    PathBuf::from(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_path_overrides_keep_both_legacy_prefixes_with_canonical_precedence() {
        for (canonical, prior, expected) in [
            (Some("/canonical"), Some("/existing-main"), "/canonical"),
            (None, Some("/existing-main"), "/existing-main"),
            (None, None, "/legacy-fork"),
        ] {
            let _environment = crate::tests::ScopedProcessEnv::set(&[
                ("MINI_AGENT_CONFIG_DIR", canonical.map(OsString::from)),
                ("ZS_CONFIG_DIR", prior.map(OsString::from)),
                ("ZEROSTACK_CONFIG_DIR", Some("/legacy-fork".into())),
            ]);
            assert_eq!(
                process_override("MINI_AGENT_CONFIG_DIR", "CONFIG_DIR"),
                Some(expected.into())
            );
        }
    }

    #[test]
    fn canonical_path_override_wins_over_legacy_fallback() {
        assert_eq!(
            select_process_override(
                Some(OsString::from("/canonical")),
                Some(OsString::from("/legacy")),
            ),
            Some(OsString::from("/canonical"))
        );
        assert_eq!(
            select_process_override(None, Some(OsString::from("/legacy"))),
            Some(OsString::from("/legacy"))
        );
    }

    fn set_override(
        overrides: &mut PathOverrides,
        variable: &'static str,
        value: Option<OsString>,
    ) {
        match variable {
            "MINI_AGENT_CONFIG_DIR" => overrides.config_dir = value,
            "MINI_AGENT_DATA_DIR" => overrides.data_dir = value,
            "MINI_AGENT_LOCAL_DATA_DIR" => overrides.local_data_dir = value,
            "MINI_AGENT_STATE_DIR" => overrides.state_dir = value,
            "MINI_AGENT_CACHE_DIR" => overrides.cache_dir = value,
            "MINI_AGENT_CREDENTIALS_DIR" => overrides.credentials_dir = value,
            _ => unreachable!("unknown path override"),
        }
    }

    fn linux_environment() -> PathEnvironment {
        PathEnvironment {
            platform: PathPlatform::Linux,
            home_dir: Some(PathBuf::from("/home/alice")),
            config_base: Some(PathBuf::from("/home/alice/.config")),
            data_base: Some(PathBuf::from("/home/alice/.local/share")),
            local_data_base: Some(PathBuf::from("/home/alice/.local/share")),
            state_base: Some(PathBuf::from("/home/alice/.local/state")),
            cache_base: Some(PathBuf::from("/home/alice/.cache")),
            workspace_root: Some(PathBuf::from("/work/project")),
            overrides: PathOverrides::default(),
        }
    }

    #[test]
    fn app_paths_matrix_linux_defaults_and_project_root() {
        let paths = AppPaths::resolve(&linux_environment()).unwrap();

        assert_eq!(
            paths.config_dir,
            PathBuf::from("/home/alice/.config/mini-agent")
        );
        assert_eq!(
            paths.data_dir,
            PathBuf::from("/home/alice/.local/share/mini-agent")
        );
        assert_eq!(paths.local_data_dir, paths.data_dir);
        assert_eq!(
            paths.state_dir,
            PathBuf::from("/home/alice/.local/state/mini-agent")
        );
        assert_eq!(
            paths.cache_dir,
            PathBuf::from("/home/alice/.cache/mini-agent")
        );
        assert_eq!(
            paths.credentials_dir,
            PathBuf::from("/home/alice/.local/share/mini-agent/credentials")
        );
        assert_eq!(
            paths.project_dir,
            Some(PathBuf::from("/work/project/.mini-agent"))
        );
    }

    #[test]
    fn app_paths_matrix_macos_defaults() {
        let environment = PathEnvironment {
            platform: PathPlatform::MacOs,
            home_dir: Some(PathBuf::from("/Users/alice")),
            config_base: Some(PathBuf::from("/Users/alice/Library/Application Support")),
            data_base: Some(PathBuf::from("/Users/alice/Library/Application Support")),
            local_data_base: Some(PathBuf::from("/Users/alice/Library/Application Support")),
            state_base: None,
            cache_base: Some(PathBuf::from("/Users/alice/Library/Caches")),
            workspace_root: None,
            overrides: PathOverrides::default(),
        };

        let paths = AppPaths::resolve(&environment).unwrap();
        let application_support =
            PathBuf::from("/Users/alice/Library/Application Support/mini-agent");
        assert_eq!(paths.config_dir, application_support);
        assert_eq!(paths.data_dir, application_support);
        assert_eq!(paths.local_data_dir, application_support);
        assert_eq!(
            paths.state_dir,
            PathBuf::from("/Users/alice/Library/Application Support/mini-agent/state")
        );
        assert_eq!(
            paths.cache_dir,
            PathBuf::from("/Users/alice/Library/Caches/mini-agent")
        );
        assert_eq!(
            paths.credentials_dir,
            PathBuf::from("/Users/alice/Library/Application Support/mini-agent/credentials")
        );
        assert_eq!(paths.project_dir, None);
    }

    #[test]
    fn app_paths_matrix_windows_defaults_drive_unc_and_long_overrides() {
        let mut environment = PathEnvironment {
            platform: PathPlatform::Windows,
            home_dir: Some(PathBuf::from(r"C:\Users\Alice")),
            config_base: Some(PathBuf::from(r"C:\Users\Alice\AppData\Roaming")),
            data_base: Some(PathBuf::from(r"C:\Users\Alice\AppData\Roaming")),
            local_data_base: Some(PathBuf::from(r"C:\Users\Alice\AppData\Local")),
            state_base: None,
            cache_base: Some(PathBuf::from(r"C:\Users\Alice\AppData\Local")),
            workspace_root: Some(PathBuf::from(r"C:\work\project")),
            overrides: PathOverrides::default(),
        };

        let paths = AppPaths::resolve(&environment).unwrap();
        assert_eq!(
            paths.config_dir,
            PathBuf::from(r"C:\Users\Alice\AppData\Roaming\mini-agent")
        );
        assert_eq!(paths.config_dir, paths.data_dir);
        assert_eq!(
            paths.local_data_dir,
            PathBuf::from(r"C:\Users\Alice\AppData\Local\mini-agent")
        );
        assert_eq!(
            paths.state_dir,
            PathBuf::from(r"C:\Users\Alice\AppData\Local\mini-agent\state")
        );
        assert_eq!(
            paths.cache_dir,
            PathBuf::from(r"C:\Users\Alice\AppData\Local\mini-agent\cache")
        );
        assert_eq!(
            paths.credentials_dir,
            PathBuf::from(r"C:\Users\Alice\AppData\Local\mini-agent\credentials")
        );
        assert_eq!(
            paths.project_dir,
            Some(PathBuf::from(r"C:\work\project\.mini-agent"))
        );

        environment.overrides.data_dir = Some(OsString::from(r"\\server\share\portable"));
        environment.overrides.cache_dir = Some(OsString::from(format!(
            r"C:\{}",
            "long-segment\\".repeat(30)
        )));
        let paths = AppPaths::resolve(&environment).unwrap();
        assert_eq!(paths.data_dir, PathBuf::from(r"\\server\share\portable"));
        assert_eq!(paths.local_data_dir, paths.data_dir);
        assert_eq!(paths.state_dir, paths.data_dir);
        assert!(paths.cache_dir.to_string_lossy().len() > 260);

        environment.overrides.config_dir = Some(OsString::from("~/nested/config"));
        let paths = AppPaths::resolve(&environment).unwrap();
        assert_eq!(
            paths.config_dir,
            PathBuf::from(r"C:\Users\Alice\nested\config")
        );
    }

    #[test]
    fn app_paths_matrix_override_precedence_and_tilde_expansion() {
        let mut environment = linux_environment();
        environment.overrides = PathOverrides {
            config_dir: Some(OsString::from("~/config")),
            data_dir: Some(OsString::from("/legacy")),
            local_data_dir: Some(OsString::from("/local")),
            state_dir: Some(OsString::from("/state")),
            cache_dir: Some(OsString::from("/cache")),
            credentials_dir: Some(OsString::from("/secrets")),
            ..PathOverrides::default()
        };

        let paths = AppPaths::resolve(&environment).unwrap();
        assert_eq!(paths.config_dir, PathBuf::from("/home/alice/config"));
        assert_eq!(paths.data_dir, PathBuf::from("/legacy"));
        assert_eq!(paths.local_data_dir, PathBuf::from("/local"));
        assert_eq!(paths.state_dir, PathBuf::from("/state"));
        assert_eq!(paths.cache_dir, PathBuf::from("/cache"));
        assert_eq!(paths.credentials_dir, PathBuf::from("/secrets"));

        environment.overrides.state_dir = None;
        let paths = AppPaths::resolve(&environment).unwrap();
        assert_eq!(paths.state_dir, PathBuf::from("/local"));

        environment.overrides.local_data_dir = None;
        environment.overrides.credentials_dir = None;
        let paths = AppPaths::resolve(&environment).unwrap();
        assert_eq!(paths.local_data_dir, PathBuf::from("/legacy"));
        assert_eq!(paths.state_dir, PathBuf::from("/legacy"));
        assert_eq!(paths.credentials_dir, PathBuf::from("/legacy/credentials"));
        assert_eq!(
            paths.config_dir,
            PathBuf::from("/home/alice/config"),
            "MINI_AGENT_DATA_DIR must not select the configuration root"
        );

        environment.overrides.config_dir = None;
        let paths = AppPaths::resolve(&environment).unwrap();
        assert_eq!(
            paths.config_dir,
            PathBuf::from("/home/alice/.config/mini-agent"),
            "MINI_AGENT_DATA_DIR must fall through to the platform configuration base"
        );
    }

    #[test]
    fn app_paths_matrix_rejects_invalid_overrides_and_missing_bases() {
        const VARIABLES: [&str; 6] = [
            "MINI_AGENT_CONFIG_DIR",
            "MINI_AGENT_DATA_DIR",
            "MINI_AGENT_LOCAL_DATA_DIR",
            "MINI_AGENT_STATE_DIR",
            "MINI_AGENT_CACHE_DIR",
            "MINI_AGENT_CREDENTIALS_DIR",
        ];
        for variable in VARIABLES {
            let mut environment = linux_environment();
            set_override(&mut environment.overrides, variable, Some(OsString::new()));
            assert_eq!(
                AppPaths::resolve(&environment),
                Err(AppPathError::EmptyOverride { variable })
            );

            let mut environment = linux_environment();
            set_override(
                &mut environment.overrides,
                variable,
                Some(OsString::from("relative/path")),
            );
            assert_eq!(
                AppPaths::resolve(&environment),
                Err(AppPathError::RelativeOverride {
                    variable,
                    value: PathBuf::from("relative/path"),
                })
            );

            let mut environment = linux_environment();
            environment.home_dir = None;
            set_override(
                &mut environment.overrides,
                variable,
                Some(OsString::from("~/path")),
            );
            assert_eq!(
                AppPaths::resolve(&environment),
                Err(AppPathError::MissingHomeForTilde { variable })
            );
        }

        let mut environment = linux_environment();
        environment.config_base = None;
        assert_eq!(
            AppPaths::resolve(&environment),
            Err(AppPathError::MissingBase {
                root: AppPathRoot::Config,
                platform: PathPlatform::Linux,
            })
        );

        environment = linux_environment();
        environment.data_base = None;
        assert_eq!(
            AppPaths::resolve(&environment),
            Err(AppPathError::MissingBase {
                root: AppPathRoot::Data,
                platform: PathPlatform::Linux,
            })
        );

        environment = linux_environment();
        environment.local_data_base = None;
        assert_eq!(
            AppPaths::resolve(&environment),
            Err(AppPathError::MissingBase {
                root: AppPathRoot::LocalData,
                platform: PathPlatform::Linux,
            })
        );

        environment = linux_environment();
        environment.state_base = None;
        assert_eq!(
            AppPaths::resolve(&environment),
            Err(AppPathError::MissingBase {
                root: AppPathRoot::State,
                platform: PathPlatform::Linux,
            })
        );

        environment = linux_environment();
        environment.cache_base = None;
        assert_eq!(
            AppPaths::resolve(&environment),
            Err(AppPathError::MissingBase {
                root: AppPathRoot::Cache,
                platform: PathPlatform::Linux,
            })
        );

        environment = linux_environment();
        environment.cache_base = Some(PathBuf::from("relative/cache"));
        assert_eq!(
            AppPaths::resolve(&environment),
            Err(AppPathError::RelativeBase {
                root: AppPathRoot::Cache,
                value: PathBuf::from("relative/cache"),
            })
        );
    }

    #[test]
    fn app_paths_matrix_routes_startup_config_to_resolved_root() {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("mini-agent-app-paths-{}", uuid::Uuid::new_v4()));
        let environment = PathEnvironment {
            platform: PathPlatform::current().unwrap(),
            home_dir: Some(root.join("home")),
            config_base: Some(root.join("config-base")),
            data_base: Some(root.join("data-base")),
            local_data_base: Some(root.join("local-data-base")),
            state_base: Some(root.join("state-base")),
            cache_base: Some(root.join("cache-base")),
            workspace_root: Some(root.join("workspace")),
            overrides: PathOverrides {
                config_dir: Some(root.as_os_str().to_os_string()),
                ..PathOverrides::default()
            },
        };
        let paths = AppPaths::resolve(&environment).unwrap();

        let (_, is_first_startup) = crate::config::load_with_paths(&paths, false);

        assert!(is_first_startup);
        assert!(root.join("config.toml").is_file());
        assert!(!root.join("workspace/.mini-agent/config.toml").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    fn isolated_paths() -> (PathBuf, AppPaths) {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("mini-agent-path-owner-{}", uuid::Uuid::new_v4()));
        let paths = AppPaths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            local_data_dir: root.join("local"),
            state_dir: root.join("state"),
            cache_dir: root.join("cache"),
            credentials_dir: root.join("credentials"),
            project_dir: Some(root.join("workspace/.mini-agent")),
        };
        (root, paths)
    }

    #[test]
    fn windows_directory_publication_uses_a_same_parent_leaf_rename() {
        let source = include_str!("paths.rs");
        let windows_publication = source
            .split("#[cfg(windows)]\n#[allow(unsafe_code)]\nfn publish_staged_directory")
            .nth(1)
            .expect("Windows directory publication implementation");
        let windows_publication = windows_publication
            .split("#[cfg(not(windows))]")
            .next()
            .expect("end of Windows directory publication implementation");

        assert!(windows_publication.contains(".file_name()"));
        assert!(windows_publication.contains("NtSetInformationFile"));
        assert!(
            windows_publication
                .contains("RootDirectory = destination_parent.as_raw_handle().cast()")
        );
        assert!(!windows_publication.contains("canonical.as_os_str().encode_wide()"));
    }

    #[test]
    fn persistent_artifact_ownership_routes_every_class_to_its_typed_root() {
        let (root, paths) = isolated_paths();

        assert!(paths.config_file().starts_with(&paths.config_dir));
        assert!(paths.suffix_file().starts_with(&paths.config_dir));
        assert!(paths.global_agents_file().starts_with(&paths.config_dir));
        assert!(
            paths
                .global_hook_settings_file()
                .starts_with(&paths.config_dir)
        );
        assert!(
            paths
                .project_config_file()
                .unwrap()
                .starts_with(paths.project_dir.as_ref().unwrap())
        );
        assert!(paths.prompts_dir().starts_with(&paths.data_dir));
        assert!(paths.themes_dir().starts_with(&paths.data_dir));
        assert!(paths.docs_dir().starts_with(&paths.data_dir));
        assert!(paths.memory_dir().starts_with(&paths.data_dir));
        assert!(
            paths
                .portable_agent_skills_dir()
                .starts_with(&paths.data_dir)
        );
        assert!(paths.learned_skills_db().starts_with(&paths.local_data_dir));
        assert!(paths.embedding_models_dir().starts_with(&paths.cache_dir));
        assert!(
            paths
                .learned_skills_cache_dir()
                .starts_with(&paths.cache_dir)
        );
        assert!(paths.sessions_dir().starts_with(&paths.state_dir));
        assert!(paths.tool_outputs_dir().starts_with(&paths.state_dir));
        assert!(paths.transcripts_dir().starts_with(&paths.state_dir));
        assert!(paths.logs_dir().starts_with(&paths.state_dir));
        assert!(paths.chat_history_file().starts_with(&paths.state_dir));
        assert!(paths.hook_trust_file().starts_with(&paths.state_dir));
        assert!(
            paths
                .effect_audit()
                .directory()
                .starts_with(&paths.state_dir)
        );
        assert!(
            paths
                .project_config_trust_file()
                .starts_with(&paths.state_dir)
        );
        assert!(paths.mcp_oauth_dir().starts_with(&paths.credentials_dir));
        assert!(paths.credentials_dir.starts_with(root.join("credentials")));
    }

    #[test]
    fn persistent_artifact_ownership_config_load_never_falls_back_to_data() {
        let (root, paths) = isolated_paths();
        crate::fs::ensure_private_directory(&paths.config_dir).unwrap();
        crate::fs::ensure_private_directory(&paths.data_dir).unwrap();
        crate::fs::private_atomic_create_sync(
            &paths.config_dir.join("config.toml"),
            b"provider = \"openai\"\n",
        )
        .unwrap();
        crate::fs::private_atomic_create_sync(
            &paths.data_dir.join("config.toml"),
            b"provider = \"anthropic\"\n",
        )
        .unwrap();

        let (config, is_first_startup) = crate::config::load_with_paths(&paths, false);

        assert!(!is_first_startup);
        assert_eq!(config.provider.as_deref(), Some("openai"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn legacy_path_migration_without_candidates_never_reads_canonical_tree() {
        use std::os::unix::fs::PermissionsExt;
        let (root, paths) = isolated_paths();
        let canonical = paths.sessions_dir();
        std::fs::create_dir_all(&canonical).unwrap();
        let unreadable = canonical.join("big.json");
        std::fs::write(&unreadable, b"session").unwrap();
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
        let request = LegacyMigrationRequest {
            artifact: "sessions",
            canonical,
            candidates: vec![paths.data_dir.join("sessions")],
            marker: paths.migration_markers_dir().join("sessions.json"),
            requirement: LegacyArtifactRequirement::Optional,
            kind: LegacyArtifactKind::Directory,
            selected: None,
        };
        // Hashing the canonical tree would fail on the unreadable file (unless root).
        let result = migrate_legacy_path(&request);
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(result.unwrap(), LegacyMigrationStatus::CanonicalPresent);
        assert!(!request.marker.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn legacy_path_migration_self_candidate_never_reads_canonical_tree() {
        let (root, paths) = isolated_paths();
        let canonical = paths.sessions_dir();
        std::fs::create_dir_all(&canonical).unwrap();
        let poison = canonical.join("poison");
        #[cfg(unix)]
        {
            let outside = root.join("outside");
            std::fs::write(&outside, b"untouched").unwrap();
            std::os::unix::fs::symlink(outside, &poison).unwrap();
        }
        #[cfg(windows)]
        let held = {
            let mut file = std::fs::File::create(&poison).unwrap();
            file.write_all(b"held").unwrap();
            file.lock().unwrap();
            file
        };
        // Prove the fixture would reject a tree read: a link on Unix, or an
        // actual mandatory Windows byte-range lock held throughout migration.
        let rejected = content_identity(&canonical).unwrap_err();
        #[cfg(windows)]
        assert_eq!(rejected.raw_os_error(), Some(33));
        #[cfg(unix)]
        assert_eq!(rejected.kind(), io::ErrorKind::PermissionDenied);
        let request = LegacyMigrationRequest {
            artifact: "sessions",
            canonical: canonical.clone(),
            candidates: vec![canonical],
            marker: paths.migration_markers_dir().join("sessions.json"),
            requirement: LegacyArtifactRequirement::Optional,
            kind: LegacyArtifactKind::Directory,
            selected: None,
        };
        assert_eq!(
            migrate_legacy_path(&request).unwrap(),
            LegacyMigrationStatus::CanonicalPresent
        );
        assert!(!request.marker.exists());
        #[cfg(windows)]
        {
            held.unlock().unwrap();
            drop(held);
            assert_eq!(std::fs::read(&poison).unwrap(), b"held");
        }
        #[cfg(unix)]
        {
            assert!(
                std::fs::symlink_metadata(&poison)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(std::fs::read(root.join("outside")).unwrap(), b"untouched");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_path_migration_self_candidate_does_not_mask_real_legacy_comparison() {
        for identical in [false, true] {
            let (root, paths) = isolated_paths();
            let canonical = paths.sessions_dir();
            let legacy = paths.data_dir.join("sessions");
            std::fs::create_dir_all(&canonical).unwrap();
            std::fs::create_dir_all(&legacy).unwrap();
            std::fs::write(canonical.join("one.json"), b"canonical").unwrap();
            let legacy_bytes: &[u8] = if identical {
                b"canonical"
            } else {
                b"different"
            };
            std::fs::write(legacy.join("one.json"), legacy_bytes).unwrap();
            let request = LegacyMigrationRequest {
                artifact: "sessions",
                canonical: canonical.clone(),
                candidates: vec![canonical.clone(), legacy.clone()],
                marker: paths.migration_markers_dir().join("sessions.json"),
                requirement: LegacyArtifactRequirement::Optional,
                kind: LegacyArtifactKind::Directory,
                selected: None,
            };
            assert_eq!(
                migrate_legacy_path(&request).unwrap(),
                LegacyMigrationStatus::CanonicalPresent
            );
            assert_eq!(request.marker.exists(), identical);
            if identical {
                let marker: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&request.marker).unwrap()).unwrap();
                assert_eq!(marker["source"], legacy.to_string_lossy().as_ref());
                assert_eq!(marker["canonical"], canonical.to_string_lossy().as_ref());
            }
            assert_eq!(
                std::fs::read(canonical.join("one.json")).unwrap(),
                b"canonical"
            );
            assert_eq!(
                std::fs::read(legacy.join("one.json")).unwrap(),
                legacy_bytes
            );
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn legacy_path_migration_is_verified_idempotent_and_retains_source() {
        let (root, paths) = isolated_paths();
        let legacy = paths.data_dir.join("sessions");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("one.json"), b"session").unwrap();
        let request = LegacyMigrationRequest {
            artifact: "sessions",
            canonical: paths.sessions_dir(),
            candidates: vec![legacy.clone()],
            marker: paths.migration_markers_dir().join("sessions.json"),
            requirement: LegacyArtifactRequirement::Optional,
            kind: LegacyArtifactKind::Directory,
            selected: None,
        };

        assert_eq!(
            migrate_legacy_path(&request).unwrap(),
            LegacyMigrationStatus::Migrated {
                source: legacy.clone()
            }
        );
        assert_eq!(
            std::fs::read(paths.sessions_dir().join("one.json")).unwrap(),
            b"session"
        );
        assert!(legacy.join("one.json").is_file());
        assert!(request.marker.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(paths.sessions_dir())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(paths.sessions_dir().join("one.json"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        assert_eq!(
            migrate_legacy_path(&request).unwrap(),
            LegacyMigrationStatus::CanonicalPresent
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_path_migration_repairs_marker_after_publish_interruption() {
        let (root, paths) = isolated_paths();
        std::fs::create_dir_all(&root).unwrap();
        let legacy = root.join("legacy");
        let marker_blocker = root.join("marker-parent");
        std::fs::write(&legacy, b"content").unwrap();
        std::fs::write(&marker_blocker, b"not a directory").unwrap();
        let request = LegacyMigrationRequest {
            artifact: "interrupted",
            canonical: paths.state_dir.join("canonical"),
            candidates: vec![legacy.clone()],
            marker: marker_blocker.join("marker.json"),
            requirement: LegacyArtifactRequirement::Required,
            kind: LegacyArtifactKind::File,
            selected: None,
        };

        assert!(matches!(
            migrate_legacy_path(&request),
            Err(LegacyMigrationError::Io { .. })
        ));
        assert_eq!(std::fs::read(&request.canonical).unwrap(), b"content");
        assert_eq!(std::fs::read(&legacy).unwrap(), b"content");

        std::fs::remove_file(&marker_blocker).unwrap();
        assert_eq!(
            migrate_legacy_path(&request).unwrap(),
            LegacyMigrationStatus::CanonicalPresent
        );
        assert!(request.marker.is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_path_migration_never_chooses_differing_candidates() {
        let (root, paths) = isolated_paths();
        let first = root.join("legacy-a");
        let second = root.join("legacy-b");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(first.join("value"), b"a").unwrap();
        std::fs::write(second.join("value"), b"b").unwrap();
        let canonical = paths.memory_dir();
        let required = LegacyMigrationRequest {
            artifact: "memory",
            canonical: canonical.clone(),
            candidates: vec![first.clone(), second.clone()],
            marker: paths.migration_markers_dir().join("memory.json"),
            requirement: LegacyArtifactRequirement::Required,
            kind: LegacyArtifactKind::Directory,
            selected: None,
        };

        assert!(matches!(
            migrate_legacy_path(&required),
            Err(LegacyMigrationError::Conflict { .. })
        ));
        assert!(!canonical.exists());

        let optional = LegacyMigrationRequest {
            requirement: LegacyArtifactRequirement::Optional,
            ..required
        };
        assert!(matches!(
            migrate_legacy_path(&optional).unwrap(),
            LegacyMigrationStatus::DisabledByConflict(_)
        ));
        assert!(!canonical.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_path_migration_converges_identical_candidates_deterministically() {
        let (root, paths) = isolated_paths();
        std::fs::create_dir_all(&root).unwrap();
        let first = root.join("legacy-a");
        let second = root.join("legacy-b");
        std::fs::write(&first, b"same").unwrap();
        std::fs::write(&second, b"same").unwrap();
        let request = LegacyMigrationRequest {
            artifact: "identical",
            canonical: paths.state_dir.join("identical"),
            candidates: vec![second, first.clone()],
            marker: paths.migration_markers_dir().join("identical.json"),
            requirement: LegacyArtifactRequirement::Required,
            kind: LegacyArtifactKind::File,
            selected: None,
        };

        assert_eq!(
            migrate_legacy_path(&request).unwrap(),
            LegacyMigrationStatus::Migrated { source: first }
        );
        assert_eq!(std::fs::read(&request.canonical).unwrap(), b"same");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_path_migration_honors_explicit_selection() {
        let (root, paths) = isolated_paths();
        std::fs::create_dir_all(&root).unwrap();
        let first = root.join("legacy-a");
        let second = root.join("legacy-b");
        std::fs::write(&first, b"a").unwrap();
        std::fs::write(&second, b"b").unwrap();
        let canonical = paths.state_dir.join("selected");
        let request = LegacyMigrationRequest {
            artifact: "selection",
            canonical: canonical.clone(),
            candidates: vec![first.clone(), second.clone()],
            marker: paths.migration_markers_dir().join("selection.json"),
            requirement: LegacyArtifactRequirement::Required,
            kind: LegacyArtifactKind::File,
            selected: Some(second.clone()),
        };

        assert_eq!(
            migrate_legacy_path(&request).unwrap(),
            LegacyMigrationStatus::Migrated { source: second }
        );
        assert_eq!(std::fs::read(canonical).unwrap(), b"b");
        assert_eq!(std::fs::read(first).unwrap(), b"a");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn legacy_path_migration_rejects_links_without_creating_canonical_content() {
        use std::os::unix::fs::symlink;

        let (root, paths) = isolated_paths();
        std::fs::create_dir_all(&root).unwrap();
        let target = root.join("target");
        let legacy = root.join("legacy-link");
        std::fs::write(&target, b"secret").unwrap();
        symlink(&target, &legacy).unwrap();
        let canonical = paths.state_dir.join("copied");
        let request = LegacyMigrationRequest {
            artifact: "linked",
            canonical: canonical.clone(),
            candidates: vec![legacy],
            marker: paths.migration_markers_dir().join("linked.json"),
            requirement: LegacyArtifactRequirement::Required,
            kind: LegacyArtifactKind::File,
            selected: None,
        };

        assert!(matches!(
            migrate_legacy_path(&request),
            Err(LegacyMigrationError::Io { .. })
        ));
        assert!(!canonical.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn legacy_path_migration_rejects_symlinked_parent_without_creating_canonical_content() {
        use std::os::unix::fs::symlink;

        let (root, paths) = isolated_paths();
        let outside = root.with_extension("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("legacy"), b"secret").unwrap();
        symlink(&outside, root.join("legacy-root")).unwrap();

        let canonical = paths.state_dir.join("copied");
        let request = LegacyMigrationRequest {
            artifact: "linked parent",
            canonical: canonical.clone(),
            candidates: vec![root.join("legacy-root").join("legacy")],
            marker: paths.migration_markers_dir().join("linked-parent.json"),
            requirement: LegacyArtifactRequirement::Required,
            kind: LegacyArtifactKind::File,
            selected: None,
        };

        let error = migrate_legacy_path(&request).unwrap_err();
        let LegacyMigrationError::Io { source, .. } = error else {
            panic!("expected an I/O error for a symlinked parent");
        };
        assert!(source.to_string().contains(PRIVATE_PATH_LINK_POLICY));
        assert!(!canonical.exists());
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(outside).unwrap();
    }

    // mini-agent: an explicit MINI_AGENT_DATA_DIR/MINI_AGENT_CONFIG_DIR (or
    // legacy ZEROSTACK_*_DIR) override must suppress the real OS-default
    // legacy sibling as a migration candidate. Before this test existed,
    // `documented_legacy_data_roots`/`documented_legacy_config_roots` called
    // `dirs::data_dir()`/`dirs::config_dir()` unconditionally, so an
    // overridden (for example sandboxed, test, or container) install still
    // scanned and migrated unrelated content from the host's real default
    // `~/.local/share/zerostack` (etc.) into whatever directory the override
    // selected.
    #[test]
    fn documented_legacy_roots_exclude_the_os_default_when_overridden() {
        let (_root, paths) = isolated_paths();
        let marker = Some(std::ffi::OsString::from("/explicit-override-marker"));
        let overridden = crate::tests::ScopedProcessEnv::set(&[
            ("MINI_AGENT_DATA_DIR", marker.clone()),
            ("MINI_AGENT_CONFIG_DIR", marker),
        ]);
        assert_eq!(
            documented_legacy_data_roots(&paths),
            vec![paths.data_dir.clone()]
        );
        assert_eq!(
            documented_legacy_config_roots(&paths),
            vec![paths.config_dir.clone()]
        );
        drop(overridden);
        // Without an override, the real OS-default legacy sibling is still a
        // candidate wherever the host actually exposes one.
        if let Some(default_data) = dirs::data_dir() {
            assert!(
                documented_legacy_data_roots(&paths)
                    .contains(&default_data.join(crate::product::LEGACY_APP_COMPONENT))
            );
        }
        if let Some(default_config) = dirs::config_dir() {
            assert!(
                documented_legacy_config_roots(&paths)
                    .contains(&default_config.join(crate::product::LEGACY_APP_COMPONENT))
            );
        }
    }
}

#[cfg(all(test, unix))]
mod config69_clone_tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[test]
    #[allow(unsafe_code)]
    fn config69_retained_clone_partial_failure_and_replacement_are_closed() {
        let root = crate::tests::OwnedTestDirectory::new("config69-clone");
        let directory = root.path().join("source");
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(directory.join("control"), "original").unwrap();
        let binding = WorkspaceBinding::capture(&directory).unwrap();
        // Descriptor numbers are reused by parallel tests, so closure is
        // checked by file identity: after the failed clone, the recorded
        // number must be closed or name a different file than the duplicate.
        // Only this test opens `directory`, so a matching identity is a leak.
        fn identity(fd: std::os::fd::RawFd) -> Option<(u64, u64)> {
            // SAFETY: fstat only reads the descriptor into a local buffer.
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            (unsafe { libc::fstat(fd, &mut stat) } == 0)
                .then_some((stat.st_dev as u64, stat.st_ino as u64))
        }
        let mut failed_duplicate = None;
        assert!(
            binding
                .try_clone_with(|_, duplicate| {
                    let fd = duplicate.as_raw_fd();
                    failed_duplicate = Some((fd, identity(fd).expect("duplicate is open")));
                    Err(io::Error::other("controlled capability clone failure"))
                })
                .is_err()
        );
        let (failed_fd, failed_identity) = failed_duplicate.unwrap();
        assert_ne!(
            identity(failed_fd),
            Some(failed_identity),
            "the failed operation must drop its duplicate"
        );
        let clone = binding.try_clone().unwrap();
        drop(binding);
        assert!(clone.validate().is_ok());
        assert_eq!(
            std::io::read_to_string(clone.open_regular_relative(Path::new("control")).unwrap())
                .unwrap(),
            "original"
        );
        std::fs::rename(&directory, root.path().join("retained")).unwrap();
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(directory.join("control"), "replacement").unwrap();
        assert!(clone.validate().is_err());
        assert!(clone.try_clone().is_err());
    }
}

#[cfg(test)]
mod native_workspace_compatibility_tests {
    use super::*;

    #[test]
    fn native_host_workspace_fingerprint_is_retained_bounded_data() {
        let root = crate::tests::OwnedTestDirectory::new("native-workspace-fingerprint");
        let binding = WorkspaceBinding::capture(root.path()).unwrap();
        let same = WorkspaceBinding::capture(root.path()).unwrap();
        assert_eq!(
            binding.compatibility_fingerprint().unwrap(),
            same.compatibility_fingerprint().unwrap()
        );
        let mut oversized = WorkspaceBinding::capture(root.path()).unwrap();
        oversized.root = PathBuf::from("x".repeat(4 * 1024 * 1024 + 1));
        assert_eq!(
            oversized.compatibility_fingerprint().unwrap_err(),
            "workspace path exceeds compatibility limits"
        );
        assert!(binding.validate().is_ok());
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn open_descriptor_count() -> usize {
        #[cfg(target_os = "macos")]
        let directory = "/dev/fd";
        #[cfg(target_os = "linux")]
        let directory = "/proc/self/fd";
        std::fs::read_dir(directory).unwrap().count()
    }

    /// Other tests in this process open descriptors concurrently, so each
    /// measurement is retried until it is undisturbed.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn settled_descriptor_delta(operation: impl Fn() -> Box<dyn std::any::Any>) -> isize {
        let mut last = 0;
        for _ in 0..20 {
            let before = open_descriptor_count() as isize;
            let held = operation();
            let after = open_descriptor_count() as isize;
            drop(held);
            last = after - before;
            if last == 0 || last == 2 || last == 3 {
                // Plausible exact values; a concurrent test can still skew
                // them, so require two identical consecutive readings.
                let again_before = open_descriptor_count() as isize;
                let held = operation();
                let again_after = open_descriptor_count() as isize;
                drop(held);
                if again_after - again_before == last {
                    return last;
                }
            }
        }
        last
    }

    /// Descriptor counts are process-global, so concurrent tests skew them.
    /// Run with `-- --ignored --test-threads=1` to measure.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    #[ignore = "descriptor counts are process-global; run with --test-threads=1"]
    fn native_host_binding_retains_two_descriptors_and_validation_retains_none() {
        let root = crate::tests::OwnedTestDirectory::new("native-binding-descriptors");
        let path = root.path().to_path_buf();
        let captured =
            settled_descriptor_delta(|| Box::new(WorkspaceBinding::capture(&path).unwrap()));
        // Directory file plus capability directory; no third identity handle.
        assert_eq!(captured, 2, "a binding must retain exactly two descriptors");

        let binding = WorkspaceBinding::capture(&path).unwrap();
        let validated = settled_descriptor_delta(|| {
            binding.validate().unwrap();
            Box::new(())
        });
        assert_eq!(validated, 0, "validate must not leave descriptors behind");
    }

    #[cfg(unix)]
    #[test]
    fn native_host_binding_keeps_no_identity_handle_and_still_detects_replacement() {
        let root = crate::tests::OwnedTestDirectory::new("native-binding-replacement-identity");
        let victim = root.path().join("workspace");
        std::fs::create_dir(&victim).unwrap();
        let binding = WorkspaceBinding::capture(&victim).unwrap();
        // The retained identity is plain data; the held directory descriptor
        // is the only object it vouches for.
        let _: crate::fs::FileIdentity = binding.identity;
        assert!(binding.validate().is_ok());
        std::fs::rename(&victim, root.path().join("moved")).unwrap();
        std::fs::create_dir(&victim).unwrap();
        assert!(binding.validate().is_err(), "replacement must still fail");
    }

    #[cfg(unix)]
    #[test]
    fn native_host_same_path_workspace_replacement_refuses_old_binding() {
        let roots = crate::tests::OwnedTestDirectory::new("native-workspace-replacement");
        let path = roots.path().join("workspace");
        std::fs::create_dir(&path).unwrap();
        let binding = WorkspaceBinding::capture(&path).unwrap();
        let old = binding.compatibility_fingerprint().unwrap();
        std::fs::rename(&path, roots.path().join("old-workspace")).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(binding.compatibility_fingerprint().is_err());
        let replacement = WorkspaceBinding::capture(&path).unwrap();
        assert_ne!(replacement.compatibility_fingerprint().unwrap(), old);
    }
}

#[cfg(all(test, unix))]
#[allow(unsafe_code)]
mod bound_special_file_tests {
    use super::*;
    use std::os::unix::fs::OpenOptionsExt;
    use std::time::Duration;

    #[test]
    fn bound_file_open_refuses_fifo_before_a_writer_arrives() {
        let root = crate::tests::OwnedTestDirectory::new("continuation-bound-fifo");
        let target = root.path().join("input.txt");
        let cpath = std::ffi::CString::new(target.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: cpath is an owned valid NUL-terminated fixture path.
        assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
        let binding = WorkspaceBinding::capture(root.path()).unwrap();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let job = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let result = binding.open_relative(std::path::Path::new("input.txt"));
            done_tx.send(result.is_err()).unwrap();
        });
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let observed = done_rx.recv_timeout(Duration::from_secs(2));
        let blocked_until_writer = observed.is_err();
        if blocked_until_writer {
            // Controlled cleanup: release the read-only FIFO open before asserting.
            let release = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&target)
                .unwrap();
            done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            drop(release);
        }
        job.join().unwrap();
        assert!(
            !blocked_until_writer,
            "workspace-bound file open waited for the controlled FIFO writer"
        );
        assert!(observed.unwrap(), "non-regular target must be rejected");
    }
}

#[cfg(test)]
mod generic_workspace_open_tests {
    use super::*;
    #[test]
    fn generic_workspace_open_preserves_directory_type_information() {
        let root = crate::tests::OwnedTestDirectory::new("workspace-open-directory");
        std::fs::create_dir(root.path().join("folder")).unwrap();
        let binding = WorkspaceBinding::capture(root.path()).unwrap();
        assert!(
            binding
                .open_relative(Path::new("folder"))
                .unwrap()
                .metadata()
                .unwrap()
                .is_dir()
        );
        assert!(binding.open_regular_relative(Path::new("folder")).is_err());
    }
}

/// Refusal for a path the workspace capability cannot hold. The leading
/// phrase is matched by the ACP error classifier; the rest names the path and
/// the policy that does apply (mini-agent-vkd3f).
fn contained_path_error(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!(
            "workspace capability requires a contained relative path: '{}' resolves outside the workspace root; use an absolute path (external_directory permission rules decide whether it is allowed)",
            path.display()
        ),
    )
}
