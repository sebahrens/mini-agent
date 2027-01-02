use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

use globset::{GlobBuilder, GlobMatcher};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use regex::Regex;
use rig::tool::Tool;

use crate::agent::tools::{
    AskSender, FindFilesArgs, FindFilesMode, FindFilesSort, PermCheck, ToolError, check_perm,
    check_perm_bound_path, check_perm_path, combine_coaching, is_skip_dir, is_vcs_metadata,
};

fn path_changed_error(path: &Path) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        format!("Path changed after permission check: {}", path.display()),
    )
}

/// What a directory entry is, as far as `readdir` (d_type) or a no-follow
/// `fstatat` can tell without opening it. `Unknown` makes the walker fall back
/// to opening the entry and classifying the descriptor.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryKind {
    Directory,
    File,
    Symlink,
    Other,
    Unknown,
}

struct DirectoryName {
    name: OsString,
    kind: EntryKind,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(unsafe_code)]
mod bound_platform {
    use super::{DirectoryName, EntryKind};
    use std::ffi::{CStr, CString, OsStr, OsString};
    use std::fs::File;
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
    use std::os::raw::{c_char, c_int, c_uint};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::Path;

    const OPEN_NOFOLLOW: c_int = libc::O_NOFOLLOW;
    const OPEN_CLOEXEC: c_int = libc::O_CLOEXEC;
    const OPEN_NONBLOCK: c_int = libc::O_NONBLOCK;

    #[repr(C)]
    struct DirectoryStream {
        _private: [u8; 0],
    }

    #[cfg(target_os = "linux")]
    #[repr(C)]
    struct DirectoryEntry {
        inode: u64,
        offset: i64,
        record_length: u16,
        file_type: u8,
        name: [c_char; 256],
    }

    #[cfg(target_os = "macos")]
    #[repr(C)]
    struct DirectoryEntry {
        inode: u64,
        seek_offset: u64,
        record_length: u16,
        name_length: u16,
        file_type: u8,
        name: [c_char; 1024],
    }

    unsafe extern "C" {
        fn openat(directory: c_int, path: *const c_char, flags: c_int, mode: c_uint) -> c_int;
        #[cfg_attr(
            all(target_os = "macos", target_arch = "x86_64"),
            link_name = "fdopendir$INODE64"
        )]
        #[cfg_attr(
            all(target_os = "macos", target_arch = "x86"),
            link_name = "fdopendir$INODE64$UNIX2003"
        )]
        fn fdopendir(descriptor: c_int) -> *mut DirectoryStream;
        #[cfg_attr(
            all(target_os = "macos", not(target_arch = "aarch64")),
            link_name = "readdir$INODE64"
        )]
        fn readdir(directory: *mut DirectoryStream) -> *mut DirectoryEntry;
        #[cfg_attr(
            all(target_os = "macos", target_arch = "x86"),
            link_name = "closedir$UNIX2003"
        )]
        fn closedir(directory: *mut DirectoryStream) -> c_int;
    }

    struct DirectoryStreamGuard(*mut DirectoryStream);

    // SAFETY: the stream is owned by one walker and is never accessed
    // concurrently; moving that owner between executor threads is safe.
    unsafe impl Send for DirectoryStreamGuard {}

    impl Drop for DirectoryStreamGuard {
        fn drop(&mut self) {
            // SAFETY: fdopendir returned this stream and it is closed exactly once.
            let _ = unsafe { closedir(self.0) };
        }
    }

    pub(super) fn open_root(path: &Path) -> std::io::Result<File> {
        File::open(path)
    }

    pub(super) fn open_child(directory: &File, name: &OsStr) -> std::io::Result<File> {
        let name = CString::new(name.as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "path component contains NUL",
            )
        })?;
        // SAFETY: `name` is NUL-terminated and `directory` owns a valid descriptor.
        let descriptor = unsafe {
            openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                OPEN_NOFOLLOW | OPEN_CLOEXEC | OPEN_NONBLOCK,
                0,
            )
        };
        if descriptor < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            // SAFETY: openat returned a new owned descriptor.
            Ok(unsafe { File::from_raw_fd(descriptor) })
        }
    }

    pub(super) fn is_link(directory: &File, name: &OsStr) -> bool {
        let Ok(name) = CString::new(name.as_bytes()) else {
            return false;
        };
        let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `name` is NUL-terminated, the directory descriptor remains
        // live, and fstatat initializes `metadata` on success without following
        // the entry. This classifies a link but never opens its target.
        let result = unsafe {
            libc::fstatat(
                directory.as_raw_fd(),
                name.as_ptr(),
                metadata.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result != 0 {
            return false;
        }
        // SAFETY: fstatat succeeded and initialized the value.
        let metadata = unsafe { metadata.assume_init() };
        metadata.st_mode & libc::S_IFMT == libc::S_IFLNK
    }

    pub(super) fn read_link(
        directory: &File,
        name: &OsStr,
        _approved_root: &Path,
    ) -> std::io::Result<OsString> {
        let name = CString::new(name.as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "path component contains NUL",
            )
        })?;
        let mut capacity = 256usize;
        loop {
            let mut buffer = vec![0u8; capacity];
            // SAFETY: the directory descriptor and NUL-terminated name are
            // live, and `buffer` is writable for its declared capacity.
            let length = unsafe {
                libc::readlinkat(
                    directory.as_raw_fd(),
                    name.as_ptr(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                )
            };
            if length < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let length = length as usize;
            if length < buffer.len() {
                buffer.truncate(length);
                return Ok(OsString::from_vec(buffer));
            }
            capacity = capacity
                .checked_mul(2)
                .filter(|size| *size <= 64 * 1024)
                .ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, "link target is too long")
                })?;
        }
    }

    pub(super) struct DirectoryReader {
        stream: DirectoryStreamGuard,
    }

    impl Iterator for DirectoryReader {
        type Item = DirectoryName;

        fn next(&mut self) -> Option<Self::Item> {
            loop {
                // SAFETY: the stream remains valid for the lifetime of the guard.
                let entry = unsafe { readdir(self.stream.0) };
                if entry.is_null() {
                    return None;
                }
                // SAFETY: readdir returns a NUL-terminated name within a live entry.
                let name = unsafe { CStr::from_ptr((*entry).name.as_ptr()) }.to_bytes();
                if name != b"." && name != b".." {
                    // SAFETY: `entry` is the live record read above.
                    let file_type = unsafe { (*entry).file_type };
                    let kind = match file_type {
                        libc::DT_DIR => EntryKind::Directory,
                        libc::DT_REG => EntryKind::File,
                        libc::DT_LNK => EntryKind::Symlink,
                        libc::DT_UNKNOWN => EntryKind::Unknown,
                        _ => EntryKind::Other,
                    };
                    return Some(DirectoryName {
                        name: OsString::from_vec(name.to_vec()),
                        kind,
                    });
                }
            }
        }
    }

    fn stat_nofollow(directory: &File, name: &OsStr) -> Option<libc::stat> {
        let name = CString::new(name.as_bytes()).ok()?;
        let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `name` is NUL-terminated, the directory descriptor remains
        // live, and fstatat initializes `metadata` on success without
        // following the entry or opening its target.
        let result = unsafe {
            libc::fstatat(
                directory.as_raw_fd(),
                name.as_ptr(),
                metadata.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        // SAFETY: fstatat succeeded and initialized the value.
        (result == 0).then(|| unsafe { metadata.assume_init() })
    }

    fn kind_of_mode(mode: libc::mode_t) -> EntryKind {
        match mode & libc::S_IFMT {
            libc::S_IFDIR => EntryKind::Directory,
            libc::S_IFREG => EntryKind::File,
            libc::S_IFLNK => EntryKind::Symlink,
            _ => EntryKind::Other,
        }
    }

    /// Classify an entry whose d_type was unavailable with one no-follow stat
    /// relative to the parent descriptor. `Unknown` when it cannot be stat'ed.
    pub(super) fn kind_nofollow(directory: &File, name: &OsStr) -> EntryKind {
        stat_nofollow(directory, name).map_or(EntryKind::Unknown, |stat| kind_of_mode(stat.st_mode))
    }

    /// Kind and size of an entry via one no-follow stat (no open, nothing
    /// retained): the metadata-only counterpart of `open_child` + `fstat`.
    pub(super) fn child_info(directory: &File, name: &OsStr) -> std::io::Result<(EntryKind, u64)> {
        stat_nofollow(directory, name)
            .map(|stat| (kind_of_mode(stat.st_mode), stat.st_size.max(0) as u64))
            .ok_or_else(std::io::Error::last_os_error)
    }

    pub(super) fn read_directory(directory: &File) -> std::io::Result<DirectoryReader> {
        let descriptor = directory.try_clone()?.into_raw_fd();
        // SAFETY: ownership of `descriptor` is transferred to fdopendir on success.
        let stream = unsafe { fdopendir(descriptor) };
        if stream.is_null() {
            // SAFETY: fdopendir failed, so ownership of the descriptor remains here.
            drop(unsafe { File::from_raw_fd(descriptor) });
            return Err(std::io::Error::last_os_error());
        }
        Ok(DirectoryReader {
            stream: DirectoryStreamGuard(stream),
        })
    }

    pub(super) fn is_safe_entry(_metadata: &std::fs::Metadata) -> bool {
        true
    }

    pub(super) fn is_link_metadata(metadata: &std::fs::Metadata) -> bool {
        metadata.file_type().is_symlink()
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod bound_platform {
    use std::ffi::{OsStr, OsString, c_void};
    use std::fs::{File, OpenOptions};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::Path;
    use std::ptr;

    use super::{DirectoryName, EntryKind};

    type Handle = *mut c_void;
    type NtStatus = i32;

    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const FILE_GENERIC_READ: u32 = 0x0012_0089;
    const FILE_SHARE_ALL: u32 = 0x7;
    const FILE_OPEN: u32 = 0x1;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
    const OBJECT_CASE_INSENSITIVE: u32 = 0x40;
    const STATUS_NO_MORE_FILES: NtStatus = 0x8000_0006_u32 as NtStatus;

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }

    #[repr(C)]
    struct ObjectAttributes {
        length: u32,
        root_directory: Handle,
        object_name: *mut UnicodeString,
        attributes: u32,
        security_descriptor: *mut c_void,
        security_quality_of_service: *mut c_void,
    }

    #[repr(C)]
    struct IoStatusBlock {
        status: isize,
        information: usize,
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtCreateFile(
            file_handle: *mut Handle,
            desired_access: u32,
            object_attributes: *mut ObjectAttributes,
            io_status_block: *mut IoStatusBlock,
            allocation_size: *mut i64,
            file_attributes: u32,
            share_access: u32,
            create_disposition: u32,
            create_options: u32,
            ea_buffer: *mut c_void,
            ea_length: u32,
        ) -> NtStatus;
        fn NtQueryDirectoryFile(
            file_handle: Handle,
            event: Handle,
            apc_routine: *mut c_void,
            apc_context: *mut c_void,
            io_status_block: *mut IoStatusBlock,
            file_information: *mut c_void,
            length: u32,
            file_information_class: u32,
            return_single_entry: u8,
            file_name: *mut UnicodeString,
            restart_scan: u8,
        ) -> NtStatus;
    }

    fn nt_error(status: NtStatus) -> std::io::Error {
        // Keep native missing/access-denied classes: optional Git metadata
        // must distinguish absence from a failed authorization or bad path.
        // SAFETY: RtlNtStatusToDosError accepts any NTSTATUS value and does
        // not borrow memory or transfer ownership.
        let code = unsafe { windows_sys::Win32::Foundation::RtlNtStatusToDosError(status) };
        std::io::Error::from_raw_os_error(code as i32)
    }

    #[cfg(test)]
    mod native_error_tests {
        use super::*;

        #[test]
        fn windows_native_errors_preserve_missing_and_access_denied_classes() {
            use windows_sys::Win32::Foundation::{
                STATUS_ACCESS_DENIED, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND,
            };
            for status in [STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND] {
                assert_eq!(nt_error(status).kind(), std::io::ErrorKind::NotFound);
            }
            assert_eq!(
                nt_error(STATUS_ACCESS_DENIED).kind(),
                std::io::ErrorKind::PermissionDenied
            );
        }
    }

    pub(super) fn open_root(path: &Path) -> std::io::Result<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    pub(super) fn open_child(directory: &File, name: &OsStr) -> std::io::Result<File> {
        let mut wide: Vec<u16> = name.encode_wide().collect();
        let byte_length = wide
            .len()
            .checked_mul(2)
            .and_then(|length| u16::try_from(length).ok())
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "path component is too long",
                )
            })?;
        let mut name = UnicodeString {
            length: byte_length,
            maximum_length: byte_length,
            buffer: wide.as_mut_ptr(),
        };
        let mut attributes = ObjectAttributes {
            length: std::mem::size_of::<ObjectAttributes>() as u32,
            root_directory: directory.as_raw_handle().cast(),
            object_name: &mut name,
            attributes: OBJECT_CASE_INSENSITIVE,
            security_descriptor: ptr::null_mut(),
            security_quality_of_service: ptr::null_mut(),
        };
        let mut io = IoStatusBlock {
            status: 0,
            information: 0,
        };
        let mut handle = ptr::null_mut();
        // SAFETY: all native structures point to live storage for the duration
        // of the call, and a successful handle is transferred to `File`.
        let status = unsafe {
            NtCreateFile(
                &mut handle,
                FILE_GENERIC_READ,
                &mut attributes,
                &mut io,
                ptr::null_mut(),
                0,
                FILE_SHARE_ALL,
                FILE_OPEN,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
                ptr::null_mut(),
                0,
            )
        };
        if status < 0 {
            Err(nt_error(status))
        } else {
            // SAFETY: NtCreateFile returned a new owned handle.
            Ok(unsafe { File::from_raw_handle(handle.cast()) })
        }
    }

    pub(super) struct DirectoryReader {
        directory: File,
        restart: u8,
        finished: bool,
    }

    impl Iterator for DirectoryReader {
        type Item = DirectoryName;

        fn next(&mut self) -> Option<Self::Item> {
            if self.finished {
                return None;
            }
            loop {
                let mut storage = vec![0_u64; 512];
                let mut io = IoStatusBlock {
                    status: 0,
                    information: 0,
                };
                // SAFETY: the output buffer and status block remain valid for the call.
                let status = unsafe {
                    NtQueryDirectoryFile(
                        self.directory.as_raw_handle().cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut io,
                        storage.as_mut_ptr().cast(),
                        (storage.len() * std::mem::size_of::<u64>()) as u32,
                        1,
                        1,
                        ptr::null_mut(),
                        self.restart,
                    )
                };
                self.restart = 0;
                if status == STATUS_NO_MORE_FILES {
                    self.finished = true;
                    return None;
                }
                if status < 0 {
                    self.finished = true;
                    return None;
                }
                if io.information < 64 {
                    self.finished = true;
                    return None;
                }

                let bytes = storage.as_ptr().cast::<u8>();
                // FILE_DIRECTORY_INFORMATION stores FileNameLength at byte 60
                // and the UTF-16 filename at byte 64.
                let name_length =
                    unsafe { ptr::read_unaligned(bytes.add(60).cast::<u32>()) } as usize;
                if name_length % 2 != 0
                    || name_length > io.information - 64
                    || name_length > storage.len() * std::mem::size_of::<u64>() - 64
                {
                    self.finished = true;
                    return None;
                }
                let name = unsafe {
                    std::slice::from_raw_parts(bytes.add(64).cast::<u16>(), name_length / 2)
                };
                if name != [b'.' as u16] && name != [b'.' as u16, b'.' as u16] {
                    return Some(DirectoryName {
                        name: OsString::from_wide(name),
                        kind: EntryKind::Unknown,
                    });
                }
            }
        }
    }

    pub(super) fn read_directory(directory: &File) -> std::io::Result<DirectoryReader> {
        Ok(DirectoryReader {
            directory: directory.try_clone()?,
            restart: 1,
            finished: false,
        })
    }

    pub(super) fn is_safe_entry(metadata: &std::fs::Metadata) -> bool {
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    }

    pub(super) fn is_link(_directory: &File, _name: &OsStr) -> bool {
        false
    }

    /// Windows has no d_type: every entry is classified by opening it.
    pub(super) fn kind_nofollow(_directory: &File, _name: &OsStr) -> EntryKind {
        EntryKind::Unknown
    }

    pub(super) fn child_info(directory: &File, name: &OsStr) -> std::io::Result<(EntryKind, u64)> {
        let child = open_child(directory, name)?;
        let metadata = child.metadata()?;
        if !is_safe_entry(&metadata) {
            return Err(std::io::Error::other("unsafe directory entry"));
        }
        let kind = if metadata.is_dir() {
            EntryKind::Directory
        } else if metadata.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        Ok((kind, metadata.len()))
    }

    pub(super) fn read_link(
        _directory: &File,
        name: &OsStr,
        approved_root: &Path,
    ) -> std::io::Result<OsString> {
        std::fs::read_link(approved_root.join(name)).map(|target| target.into_os_string())
    }

    pub(super) fn is_link_metadata(metadata: &std::fs::Metadata) -> bool {
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod bound_platform {
    use std::ffi::{OsStr, OsString};
    use std::fs::File;
    use std::path::Path;

    use super::{DirectoryName, EntryKind};

    fn unsupported() -> std::io::Error {
        std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "descriptor-bound directory traversal is unsupported on this platform",
        )
    }

    pub(super) fn open_root(_path: &Path) -> std::io::Result<File> {
        Err(unsupported())
    }

    pub(super) fn open_child(_directory: &File, _name: &OsStr) -> std::io::Result<File> {
        Err(unsupported())
    }

    pub(super) struct DirectoryReader;

    impl Iterator for DirectoryReader {
        type Item = DirectoryName;

        fn next(&mut self) -> Option<Self::Item> {
            None
        }
    }

    pub(super) fn kind_nofollow(_directory: &File, _name: &OsStr) -> EntryKind {
        EntryKind::Unknown
    }

    pub(super) fn child_info(
        _directory: &File,
        _name: &OsStr,
    ) -> std::io::Result<(EntryKind, u64)> {
        Err(unsupported())
    }

    pub(super) fn read_directory(_directory: &File) -> std::io::Result<DirectoryReader> {
        Err(unsupported())
    }

    pub(super) fn is_safe_entry(_metadata: &std::fs::Metadata) -> bool {
        false
    }

    pub(super) fn is_link(_directory: &File, _name: &OsStr) -> bool {
        false
    }

    pub(super) fn read_link(
        _directory: &File,
        _name: &OsStr,
        _approved_root: &Path,
    ) -> std::io::Result<OsString> {
        Err(unsupported())
    }

    pub(super) fn is_link_metadata(_metadata: &std::fs::Metadata) -> bool {
        false
    }
}

pub(crate) struct BoundFile {
    pub(crate) path: PathBuf,
    #[cfg_attr(not(feature = "js"), allow(dead_code))]
    pub(crate) file_name: OsString,
    pub(crate) file: File,
    pub(crate) metadata: std::fs::Metadata,
}

/// Predicate that hides a walked entry: called with the entry's approved
/// path and whether it is a directory; `true` omits the entry (and prunes the
/// whole subtree for a directory).
pub(crate) type PathFilter = Arc<dyn Fn(&Path, bool) -> bool + Send + Sync>;

pub(crate) struct BoundDirectory {
    approved_root: PathBuf,
    root: File,
    hidden: Option<PathFilter>,
    root_hidden: bool,
    listing_incomplete: Arc<std::sync::atomic::AtomicBool>,
    ignore: Arc<IgnoreMode>,
}

#[derive(Clone, Default)]
struct IgnoreChain {
    node: Option<Arc<IgnoreChainNode>>,
    mode: Arc<IgnoreMode>,
}

/// Whether a walk honours `.gitignore`/`.ignore`/global excludes, and what it
/// pruned because of them. Shared by every chain and walker of one bound
/// directory so the tool can say that ignored entries were hidden.
#[derive(Default)]
pub(crate) struct IgnoreMode {
    include_ignored: bool,
    pruned: std::sync::atomic::AtomicUsize,
    examples: Mutex<Vec<PathBuf>>,
}

impl IgnoreMode {
    pub(crate) fn including() -> Arc<Self> {
        Arc::new(Self {
            include_ignored: true,
            ..Self::default()
        })
    }

    /// Entries pruned so far because ignore rules (or, for `list_dir`, the skip-directory
    /// list) hid them.
    #[cfg(feature = "js")]
    pub(crate) fn pruned_count(&self) -> usize {
        self.pruned.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn note(&self, path: &Path) {
        self.pruned
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Ok(mut examples) = self.examples.lock()
            && examples.len() < 3
        {
            examples.push(path.to_path_buf());
        }
    }

    /// One-line notice for results of a walk that skipped ignored entries;
    /// empty when nothing was pruned or ignore rules were not applied.
    pub(crate) fn notice(&self, root: &Path) -> String {
        let count = self.pruned.load(std::sync::atomic::Ordering::Relaxed);
        if count == 0 || self.include_ignored {
            return String::new();
        }
        let mut names: Vec<String> = self
            .examples
            .lock()
            .map(|examples| {
                examples
                    .iter()
                    .map(|path| {
                        path.strip_prefix(root)
                            .unwrap_or(path)
                            .to_string_lossy()
                            .replace('\\', "/")
                    })
                    .collect()
            })
            .unwrap_or_default();
        // The walk visits entries in filesystem order; sort so the notice is
        // deterministic across platforms.
        names.sort();
        if count > names.len() {
            names.push(format!("+{} more", count - names.len()));
        }
        format!(
            "\n[{count} gitignored {} not searched ({}); pass no_ignore=true to include ignored and generated files]",
            if count == 1 {
                "entry was"
            } else {
                "entries were"
            },
            names.join(", ")
        )
    }
}

struct IgnoreChainNode {
    parent: Option<Arc<IgnoreChainNode>>,
    matchers: Arc<[Gitignore]>,
}

impl IgnoreChain {
    fn append(self, matchers: impl Into<Arc<[Gitignore]>>) -> Self {
        let matchers = matchers.into();
        if matchers.is_empty() {
            return self;
        }
        Self {
            node: Some(Arc::new(IgnoreChainNode {
                parent: self.node,
                matchers,
            })),
            mode: self.mode,
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
struct IgnoreSourceStamp {
    source: PathBuf,
    length: Option<u64>,
    modified: Option<SystemTime>,
    is_file: bool,
}

struct ParentIgnoreCacheEntry {
    stamps: Vec<IgnoreSourceStamp>,
    matchers: Arc<[Gitignore]>,
}

const MAX_PARENT_IGNORE_CACHE_ENTRIES: usize = 64;
static PARENT_IGNORE_CACHE: LazyLock<Mutex<HashMap<PathBuf, ParentIgnoreCacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

impl BoundDirectory {
    #[cfg_attr(not(feature = "js"), allow(dead_code))]
    pub(crate) fn approved_root(&self) -> &Path {
        &self.approved_root
    }

    pub(crate) fn open(
        approved_root: &Path,
        approved_metadata: &crate::fs::CheckedMetadata,
    ) -> std::io::Result<Self> {
        if !approved_metadata.is_dir() || !bound_platform::is_safe_entry(approved_metadata) {
            return Err(path_changed_error(approved_root));
        }
        let root = bound_platform::open_root(approved_root)?;
        let opened_metadata = crate::fs::checked_file_metadata(&root)?;
        let current_metadata = std::fs::symlink_metadata(approved_root)?;
        if current_metadata.file_type().is_symlink()
            || !bound_platform::is_safe_entry(&opened_metadata)
        {
            return Err(path_changed_error(approved_root));
        }
        crate::fs::ensure_same_file(approved_root, approved_metadata, &opened_metadata)?;
        let current = bound_platform::open_root(approved_root)?;
        let current_identity = crate::fs::checked_file_metadata(&current)?;
        crate::fs::ensure_same_file(approved_root, &opened_metadata, &current_identity)?;
        Self::from_file(approved_root, root)
    }

    pub(crate) fn from_file(approved_root: &Path, root: File) -> std::io::Result<Self> {
        let metadata = root.metadata()?;
        if !metadata.is_dir() || !bound_platform::is_safe_entry(&metadata) {
            return Err(path_changed_error(approved_root));
        }
        Ok(Self {
            approved_root: approved_root.to_path_buf(),
            root,
            hidden: None,
            root_hidden: false,
            listing_incomplete: Arc::default(),
            ignore: Arc::default(),
        })
    }

    /// Search ignored and generated files too (`no_ignore`). Permission
    /// hiding and the dependency/build directory rule still apply.
    pub(crate) fn with_include_ignored(mut self, include: bool) -> Self {
        if include {
            self.ignore = IgnoreMode::including();
        }
        self
    }

    /// The shared record of entries this directory's walks pruned as ignored.
    pub(crate) fn ignore_mode(&self) -> Arc<IgnoreMode> {
        Arc::clone(&self.ignore)
    }

    /// Hide every entry for which `filter` returns true from `walker` and
    /// `list_entries`; hidden directories are not descended into.
    pub(crate) fn with_hidden_filter(mut self, filter: Option<PathFilter>) -> Self {
        // A directory pruned when walking its parent must not become readable
        // by naming it (or one of its descendants) as the explicit walk root.
        self.root_hidden = filter.as_ref().is_some_and(|hidden| {
            self.approved_root
                .ancestors()
                .any(|ancestor| hidden(ancestor, true))
        });
        self.hidden = filter;
        self
    }

    /// Narrow the entries selected for a walk without changing the policy
    /// admission of its root. A single-file search, for example, hides every
    /// directory entry but must not hide the capability-bound parent itself.
    #[cfg(feature = "js")]
    pub(crate) fn with_entry_filter(mut self, select: PathFilter) -> Self {
        let hidden = self.hidden.take();
        self.hidden = Some(Arc::new(move |path, is_directory| {
            select(path, is_directory)
                || hidden
                    .as_ref()
                    .is_some_and(|hidden| hidden(path, is_directory))
        }));
        self
    }

    fn check_visible_root(&self) -> std::io::Result<()> {
        if self.root_hidden {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "directory is excluded from discovery by a deny rule",
            ));
        }
        Ok(())
    }

    fn is_hidden(&self, path: &Path, is_directory: bool) -> bool {
        self.hidden
            .as_ref()
            .is_some_and(|hidden| hidden(path, is_directory))
    }

    pub(crate) fn walker(&self) -> std::io::Result<BoundWalker> {
        self.check_visible_root()?;
        BoundWalker::new(
            self.root.try_clone()?,
            self.approved_root.clone(),
            self.hidden.clone(),
            Arc::clone(&self.ignore),
        )
    }

    pub(super) fn listing_coverage(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.listing_incomplete)
    }

    pub(super) fn note_listing_incomplete(&self) {
        self.listing_incomplete
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub(super) fn list_entries(&self) -> std::io::Result<Vec<BoundListEntry>> {
        self.check_visible_root()?;
        let mut chain = IgnoreChain {
            node: None,
            mode: Arc::clone(&self.ignore),
        };
        if !chain.mode.include_ignored {
            chain = chain.append(global_ignore_matchers(&self.approved_root));
            chain = chain.append(parent_ignore_matchers(&self.approved_root)?);
            // Same order as BoundWalker::new: .git/info/exclude is lower priority
            // than the local .gitignore/.ignore, as in git itself.
            if let Some(matcher) = root_exclude_matcher(&self.root, &self.approved_root)? {
                chain = chain.append(vec![matcher]);
            }
            let mut local_matchers = Vec::new();
            for ignore_name in [".gitignore", ".ignore"] {
                if let Some(matcher) = local_ignore_matcher(
                    &self.root,
                    Path::new(""),
                    &self.approved_root,
                    ignore_name,
                ) {
                    local_matchers.push(matcher);
                }
            }
            chain = chain.append(local_matchers);
        }

        let mut entries = Vec::new();
        for DirectoryName { name, kind } in bound_platform::read_directory(&self.root)? {
            if is_vcs_metadata(name.to_str().unwrap_or("")) {
                continue;
            }
            let kind = if kind == EntryKind::Unknown {
                bound_platform::kind_nofollow(&self.root, &name)
            } else {
                kind
            };
            match kind {
                EntryKind::Symlink => {
                    let path = self.approved_root.join(&name);
                    if !prune_ignored(&chain, &path, false) && !self.is_hidden(&path, false) {
                        entries.push(BoundListEntry {
                            link_target: bound_platform::read_link(
                                &self.root,
                                &name,
                                &self.approved_root,
                            )
                            .ok(),
                            file_name: name,
                            is_directory: false,
                            is_link: true,
                            size: 0,
                            child_count: None,
                        });
                    }
                    continue;
                }
                EntryKind::Directory | EntryKind::File | EntryKind::Other => {
                    // Filter on the readdir/stat classification before any
                    // open; only a surviving entry is stat'ed or opened (still
                    // no-follow and relative to the parent descriptor).
                    let is_directory = kind == EntryKind::Directory;
                    let path = self.approved_root.join(&name);
                    if is_directory && skip_directory(&self.root, &name) {
                        continue;
                    }
                    if prune_ignored(&chain, &path, is_directory)
                        || self.is_hidden(&path, is_directory)
                    {
                        continue;
                    }
                    if is_directory {
                        let Ok(child) = bound_platform::open_child(&self.root, &name) else {
                            self.note_listing_incomplete();
                            continue;
                        };
                        let metadata = match child.metadata() {
                            Ok(metadata)
                                if bound_platform::is_safe_entry(&metadata)
                                    && metadata.is_dir() =>
                            {
                                metadata
                            }
                            _ => {
                                self.note_listing_incomplete();
                                continue;
                            }
                        };
                        let child_count = self.listed_child_count(&child);
                        entries.push(BoundListEntry {
                            link_target: None,
                            file_name: name,
                            is_directory: true,
                            is_link: false,
                            size: metadata.len(),
                            child_count,
                        });
                    } else {
                        let size = match bound_platform::child_info(&self.root, &name) {
                            Ok((found, size))
                                if !matches!(found, EntryKind::Directory | EntryKind::Symlink) =>
                            {
                                size
                            }
                            _ => {
                                self.note_listing_incomplete();
                                continue;
                            }
                        };
                        entries.push(BoundListEntry {
                            link_target: None,
                            file_name: name,
                            is_directory: false,
                            is_link: false,
                            size,
                            child_count: None,
                        });
                    }
                    continue;
                }
                EntryKind::Unknown => {}
            }
            let child = match bound_platform::open_child(&self.root, &name) {
                Ok(child) => child,
                Err(_) if bound_platform::is_link(&self.root, &name) => {
                    let path = self.approved_root.join(&name);
                    if !prune_ignored(&chain, &path, false) && !self.is_hidden(&path, false) {
                        entries.push(BoundListEntry {
                            link_target: bound_platform::read_link(
                                &self.root,
                                &name,
                                &self.approved_root,
                            )
                            .ok(),
                            file_name: name,
                            is_directory: false,
                            is_link: true,
                            size: 0,
                            child_count: None,
                        });
                    }
                    continue;
                }
                Err(_) => {
                    self.note_unreadable_visible(&chain, &self.approved_root.join(&name));
                    continue;
                }
            };
            let metadata = match child.metadata() {
                Ok(metadata) if bound_platform::is_link_metadata(&metadata) => {
                    let path = self.approved_root.join(&name);
                    if !prune_ignored(&chain, &path, false) && !self.is_hidden(&path, false) {
                        entries.push(BoundListEntry {
                            link_target: bound_platform::read_link(
                                &self.root,
                                &name,
                                &self.approved_root,
                            )
                            .ok(),
                            file_name: name,
                            is_directory: false,
                            is_link: true,
                            size: 0,
                            child_count: None,
                        });
                    }
                    continue;
                }
                Ok(metadata) if bound_platform::is_safe_entry(&metadata) => metadata,
                _ => {
                    self.note_unreadable_visible(&chain, &self.approved_root.join(&name));
                    continue;
                }
            };
            let path = self.approved_root.join(&name);
            let is_directory = metadata.is_dir();
            if is_directory && skip_directory(&self.root, &name) {
                continue;
            }
            if prune_ignored(&chain, &path, is_directory) || self.is_hidden(&path, is_directory) {
                continue;
            }
            let child_count = if is_directory {
                self.listed_child_count(&child)
            } else {
                None
            };
            entries.push(BoundListEntry {
                link_target: None,
                file_name: name,
                is_directory,
                is_link: false,
                size: metadata.len(),
                child_count,
            });
        }
        Ok(entries)
    }

    fn note_unreadable_visible(&self, chain: &IgnoreChain, path: &Path) {
        // Unknown entry types must not turn policy-hidden or ignored names
        // into an observable incomplete-listing signal.
        if !self.is_hidden(path, false)
            && !self.is_hidden(path, true)
            && !prune_ignored(chain, path, false)
            && !prune_ignored(chain, path, true)
        {
            self.note_listing_incomplete();
        }
    }

    fn listed_child_count(&self, child: &File) -> Option<u64> {
        match bound_platform::read_directory(child) {
            Ok(reader) => Some(reader.count() as u64),
            Err(_) => {
                self.note_listing_incomplete();
                None
            }
        }
    }

    /// Open the named child directory no-follow, relative to this
    /// descriptor, keeping the hidden filter (used by `list_dir` depth).
    pub(super) fn child_directory(&self, name: &std::ffi::OsStr) -> std::io::Result<Self> {
        let child = bound_platform::open_child(&self.root, name)?;
        let mut bound = Self::from_file(&self.approved_root.join(name), child)?;
        bound.hidden = self.hidden.clone();
        bound.listing_incomplete = Arc::clone(&self.listing_incomplete);
        bound.ignore = Arc::clone(&self.ignore);
        Ok(bound)
    }

    #[cfg(feature = "js")]
    pub(crate) fn list_entries_bounded(
        &self,
        max_entries: usize,
    ) -> std::io::Result<(Vec<BoundDiscoveryEntry>, bool)> {
        self.check_visible_root()?;
        let mut chain = IgnoreChain {
            node: None,
            mode: Arc::clone(&self.ignore),
        };
        if !chain.mode.include_ignored {
            chain = chain.append(global_ignore_matchers(&self.approved_root));
            chain = chain.append(parent_ignore_matchers(&self.approved_root)?);
            // Same order as BoundWalker::new and list_entries.
            if let Some(matcher) = root_exclude_matcher(&self.root, &self.approved_root)? {
                chain = chain.append(vec![matcher]);
            }
            let mut local_matchers = Vec::new();
            for ignore_name in [".gitignore", ".ignore"] {
                if let Some(matcher) = local_ignore_matcher(
                    &self.root,
                    Path::new(""),
                    &self.approved_root,
                    ignore_name,
                ) {
                    local_matchers.push(matcher);
                }
            }
            chain = chain.append(local_matchers);
        }

        let mut entries = Vec::with_capacity(max_entries.min(64));
        for DirectoryName { name, kind } in bound_platform::read_directory(&self.root)? {
            if is_vcs_metadata(name.to_str().unwrap_or("")) {
                continue;
            }
            let kind = if kind == EntryKind::Unknown {
                bound_platform::kind_nofollow(&self.root, &name)
            } else {
                kind
            };
            let (is_directory, is_symlink, size) = match kind {
                // Special files were never listed; links are listed by name, never followed.
                EntryKind::Other => continue,
                EntryKind::Symlink => {
                    let path = self.approved_root.join(&name);
                    if self.is_hidden(&path, false) || prune_ignored(&chain, &path, false) {
                        continue;
                    }
                    (false, true, 0)
                }
                EntryKind::Directory | EntryKind::File => {
                    let is_directory = kind == EntryKind::Directory;
                    let path = self.approved_root.join(&name);
                    // The dependency/build directory rule is an ignore rule here: it is
                    // counted, and `include_ignored` lifts it for this one-level listing.
                    if is_directory
                        && !chain.mode.include_ignored
                        && skip_directory(&self.root, &name)
                    {
                        if !self.is_hidden(&path, true) {
                            chain.mode.note(&path);
                        }
                        continue;
                    }
                    if self.is_hidden(&path, is_directory)
                        || prune_ignored(&chain, &path, is_directory)
                    {
                        continue;
                    }
                    // One no-follow stat of a surviving entry confirms the
                    // classification and supplies the size.
                    match bound_platform::child_info(&self.root, &name) {
                        Ok((found, size)) if found == kind => {
                            (is_directory, false, if is_directory { 0 } else { size })
                        }
                        _ => continue,
                    }
                }
                EntryKind::Unknown => {
                    let child = match bound_platform::open_child(&self.root, &name) {
                        Ok(child) => child,
                        Err(_) => continue,
                    };
                    let metadata = match child.metadata() {
                        Ok(metadata) if bound_platform::is_safe_entry(&metadata) => metadata,
                        _ => continue,
                    };
                    let path = self.approved_root.join(&name);
                    let is_directory = metadata.is_dir();
                    if (!is_directory && !metadata.is_file())
                        || (is_directory
                            && !chain.mode.include_ignored
                            && skip_directory(&self.root, &name))
                        || prune_ignored(&chain, &path, is_directory)
                        || self.is_hidden(&path, is_directory)
                    {
                        continue;
                    }
                    (
                        is_directory,
                        false,
                        if is_directory { 0 } else { metadata.len() },
                    )
                }
            };
            if entries.len() == max_entries {
                return Ok((entries, true));
            }
            entries.push(BoundDiscoveryEntry {
                file_name: name,
                is_directory,
                is_symlink,
                size,
            });
        }
        Ok((entries, false))
    }
}

#[cfg(feature = "js")]
pub(crate) struct BoundDiscoveryEntry {
    pub(crate) file_name: OsString,
    pub(crate) is_directory: bool,
    pub(crate) is_symlink: bool,
    pub(crate) size: u64,
}

pub(super) struct BoundListEntry {
    pub(super) file_name: OsString,
    pub(super) link_target: Option<OsString>,
    pub(super) is_directory: bool,
    pub(super) is_link: bool,
    pub(super) size: u64,
    pub(super) child_count: Option<u64>,
}

struct DirectoryFrame {
    directory: File,
    relative_path: PathBuf,
    names: bound_platform::DirectoryReader,
    matchers: IgnoreChain,
}

impl DirectoryFrame {
    fn new(
        directory: File,
        relative_path: PathBuf,
        mut matchers: IgnoreChain,
        approved_root: &Path,
    ) -> std::io::Result<Self> {
        if !matchers.mode.include_ignored {
            let mut local_matchers = Vec::new();
            for ignore_name in [".gitignore", ".ignore"] {
                if let Some(matcher) =
                    local_ignore_matcher(&directory, &relative_path, approved_root, ignore_name)
                {
                    local_matchers.push(matcher);
                }
            }
            matchers = matchers.append(local_matchers);
        }
        let names = bound_platform::read_directory(&directory)?;
        Ok(Self {
            directory,
            relative_path,
            names,
            matchers,
        })
    }
}

/// Manifests whose sibling `target` directory is build output.
const BUILD_MANIFESTS: &[&str] = &[
    "Cargo.toml",
    "pom.xml",
    "build.sbt",
    "build.gradle",
    "build.gradle.kts",
    "project.clj",
];

/// Whether the directory `name` inside `parent` is a dependency/build
/// directory to skip. With no configured `skip_dirs`, `node_modules` is always
/// skipped and `target` only next to a build manifest, so a source package
/// named `target` stays searchable.
pub(super) fn skip_directory(parent: &File, name: &std::ffi::OsStr) -> bool {
    let name = name.to_str().unwrap_or("");
    if is_skip_dir(name) {
        return true;
    }
    name == "target"
        && crate::agent::tools::limits::skip_dirs().is_none()
        && BUILD_MANIFESTS.iter().any(|manifest| {
            matches!(
                bound_platform::child_info(parent, std::ffi::OsStr::new(manifest)),
                Ok((EntryKind::File, _))
            )
        })
}

/// Bounded record of directories a walk skipped as dependency/build output.
#[derive(Default)]
pub(super) struct SkippedDirectories {
    examples: Vec<PathBuf>,
    count: usize,
}

impl SkippedDirectories {
    fn record(&mut self, relative: &Path) {
        self.count += 1;
        if self.examples.len() < 5 {
            self.examples.push(relative.to_path_buf());
        }
    }

    /// One-line notice; empty when nothing was skipped.
    pub(super) fn notice(&self) -> String {
        if self.count == 0 {
            return String::new();
        }
        let mut names: Vec<String> = self
            .examples
            .iter()
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .collect();
        if self.count > names.len() {
            names.push(format!("+{} more", self.count - names.len()));
        }
        format!(
            "\n[skipped dependency/build directories: {}; pass one as path to search it, or set [tool_limits] skip_dirs]",
            names.join(", ")
        )
    }
}

/// Bounded record of entries the walk found but could not open (permission
/// denied, removed mid-walk) or descend into. Search tools can report these
/// omissions instead of treating them as match-free.
#[derive(Default)]
pub(super) struct UnopenedEntries {
    examples: Vec<PathBuf>,
    count: usize,
}

impl UnopenedEntries {
    fn record(&mut self, relative: &Path) {
        self.count += 1;
        if self.examples.len() < 5 {
            self.examples.push(relative.to_path_buf());
        }
    }

    /// One-line notice; empty when every entry could be opened.
    pub(super) fn notice(&self) -> String {
        if self.count == 0 {
            return String::new();
        }
        let mut names: Vec<String> = self
            .examples
            .iter()
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .collect();
        if self.count > names.len() {
            names.push(format!("+{} more", self.count - names.len()));
        }
        format!(
            "\n[could not open {} files or directories (permission denied or removed during the walk), so they were not searched: {}; absence of a match does not cover them]",
            self.count,
            names.join(", ")
        )
    }
}

pub(crate) struct BoundWalker {
    approved_root: PathBuf,
    unopened: UnopenedEntries,
    stack: Vec<DirectoryFrame>,
    hidden: Option<PathFilter>,
    remaining_entries: Option<usize>,
    max_depth: usize,
    work_limit_hit: bool,
    /// The owning work scope; a cancelled owner stops the walk so cancelled
    /// turns and subagent children do not keep blocking threads busy.
    cancellation: Option<crate::agent::runner::AgentWorkCancellation>,
    cancelled: bool,
    /// Optional name filter for regular files, evaluated before the file is
    /// opened; `false` drops the entry without any syscall.
    file_filter: Option<FileFilter>,
    /// Reused per entry so filtered entries cost no path allocation; only
    /// yielded files and descended directories take an owned copy.
    scratch_relative: PathBuf,
    scratch_approved: PathBuf,
    skipped_directories: SkippedDirectories,
    /// First path left unvisited when a search limit stopped the walk.
    stop_path: Option<PathBuf>,
}

/// Called with the entry's path relative to the walk root and its file name.
pub(crate) type FileFilter = Box<dyn FnMut(&Path, &std::ffi::OsStr) -> bool + Send>;

impl BoundWalker {
    fn new(
        root: File,
        approved_root: PathBuf,
        hidden: Option<PathFilter>,
        ignore: Arc<IgnoreMode>,
    ) -> std::io::Result<Self> {
        let mut matchers = IgnoreChain {
            node: None,
            mode: ignore,
        };
        if !matchers.mode.include_ignored {
            matchers = matchers.append(global_ignore_matchers(&approved_root));
            matchers = matchers.append(parent_ignore_matchers(&approved_root)?);
            if let Some(matcher) = root_exclude_matcher(&root, &approved_root)? {
                matchers = matchers.append(vec![matcher]);
            }
        }
        let frame = DirectoryFrame::new(root, PathBuf::new(), matchers, &approved_root)?;
        Ok(Self {
            approved_root,
            stack: vec![frame],
            hidden,
            remaining_entries: None,
            max_depth: usize::MAX,
            work_limit_hit: false,
            cancellation: None,
            cancelled: false,
            file_filter: None,
            scratch_relative: PathBuf::new(),
            scratch_approved: PathBuf::new(),
            skipped_directories: SkippedDirectories::default(),
            unopened: UnopenedEntries::default(),
            stop_path: None,
        })
    }

    /// First path a search limit left unvisited (the entry at which the
    /// entry budget ran out, or the first directory beyond the depth limit).
    pub(super) fn stop_path(&self) -> Option<&Path> {
        self.stop_path.as_deref()
    }

    /// Directories this walk skipped as dependency/build output.
    pub(super) fn skipped_directories(&self) -> &SkippedDirectories {
        &self.skipped_directories
    }

    pub(super) fn unopened(&self) -> &UnopenedEntries {
        &self.unopened
    }
}

impl BoundWalker {
    pub(super) fn with_search_limits(mut self, entries: usize, depth: usize) -> Self {
        self.remaining_entries = Some(entries);
        self.max_depth = depth.max(1);
        self
    }

    pub(super) fn work_limit_hit(&self) -> bool {
        self.work_limit_hit
    }

    /// Only yield (and open) regular files for which `filter` returns true.
    /// Entries still count against the entry budget; directories are
    /// unaffected. The filter runs after the skip/ignore/hidden rules.
    pub(super) fn with_file_filter(mut self, filter: FileFilter) -> Self {
        self.file_filter = Some(filter);
        self
    }

    /// Stop the walk once `cancellation` (captured from the calling task's
    /// work scope before entering the blocking pool) is cancelled.
    pub(super) fn with_cancellation(
        mut self,
        cancellation: Option<crate::agent::runner::AgentWorkCancellation>,
    ) -> Self {
        self.cancellation = cancellation;
        self
    }

    /// Whether the walk ended because its owner was cancelled; its results
    /// are then incomplete and must not be reported as a finished search.
    pub(super) fn cancelled(&self) -> bool {
        self.cancelled
    }
}

impl Iterator for BoundWalker {
    type Item = BoundFile;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self
                .cancellation
                .as_ref()
                .is_some_and(crate::agent::runner::AgentWorkCancellation::is_cancelled)
            {
                self.cancelled = true;
                self.stack.clear();
                return None;
            }
            let depth = self.stack.len();
            let frame = self.stack.last_mut()?;
            let Some(DirectoryName { name, kind }) = frame.names.next() else {
                self.stack.pop();
                continue;
            };
            if let Some(remaining) = self.remaining_entries.as_mut() {
                if *remaining == 0 {
                    self.work_limit_hit = true;
                    if self.stop_path.is_none() {
                        self.stop_path =
                            Some(self.approved_root.join(&frame.relative_path).join(&name));
                    }
                    self.stack.clear();
                    return None;
                }
                *remaining -= 1;
            }
            if is_vcs_metadata(name.to_str().unwrap_or("")) {
                continue;
            }
            let kind = if kind == EntryKind::Unknown {
                bound_platform::kind_nofollow(&frame.directory, &name)
            } else {
                kind
            };
            self.scratch_relative.clone_from(&frame.relative_path);
            self.scratch_relative.push(&name);
            self.scratch_approved.clone_from(&self.approved_root);
            self.scratch_approved.push(&self.scratch_relative);
            let relative_path = &self.scratch_relative;
            let approved_path = &self.scratch_approved;
            let hidden = self.hidden.as_ref();
            let mut file_filter = self.file_filter.as_mut();
            let skipped_directories = &mut self.skipped_directories;
            let mut dropped = |is_directory: bool| {
                let ignored = is_ignored(&frame.matchers, approved_path, is_directory);
                if is_directory && !ignored && skip_directory(&frame.directory, &name) {
                    skipped_directories.record(relative_path);
                    return true;
                }
                if ignored {
                    frame.matchers.mode.note(approved_path);
                    return true;
                }
                hidden.is_some_and(|hidden| hidden(approved_path, is_directory))
                    || (!is_directory
                        && file_filter
                            .as_mut()
                            .is_some_and(|filter| !filter(relative_path, &name)))
            };
            let (child, metadata, is_directory) = match kind {
                // A link or special file was never yielded: the no-follow open
                // of a link failed and a non-regular file failed `is_file`.
                EntryKind::Symlink | EntryKind::Other => continue,
                EntryKind::Directory | EntryKind::File => {
                    // Decide from the readdir/stat classification before
                    // opening anything. Survivors are still opened no-follow
                    // relative to the parent descriptor and re-classified from
                    // the descriptor, so a swapped entry is refused.
                    let is_directory = kind == EntryKind::Directory;
                    if dropped(is_directory) {
                        continue;
                    }
                    let child = match bound_platform::open_child(&frame.directory, &name) {
                        Ok(child) => child,
                        Err(_) => {
                            self.unopened.record(relative_path);
                            continue;
                        }
                    };
                    let metadata = match child.metadata() {
                        Ok(metadata)
                            if bound_platform::is_safe_entry(&metadata)
                                && metadata.is_dir() == is_directory =>
                        {
                            metadata
                        }
                        _ => continue,
                    };
                    (child, metadata, is_directory)
                }
                EntryKind::Unknown => {
                    let child = match bound_platform::open_child(&frame.directory, &name) {
                        Ok(child) => child,
                        Err(_) => {
                            self.unopened.record(relative_path);
                            continue;
                        }
                    };
                    let metadata = match child.metadata() {
                        Ok(metadata) if bound_platform::is_safe_entry(&metadata) => metadata,
                        _ => continue,
                    };
                    let is_directory = metadata.is_dir();
                    if dropped(is_directory) {
                        continue;
                    }
                    (child, metadata, is_directory)
                }
            };
            if is_directory {
                if self.remaining_entries.is_some() && depth >= self.max_depth {
                    self.work_limit_hit = true;
                    if self.stop_path.is_none() {
                        self.stop_path = Some(approved_path.clone());
                    }
                    continue;
                }
                let matchers = frame.matchers.clone();
                match DirectoryFrame::new(
                    child,
                    relative_path.clone(),
                    matchers,
                    &self.approved_root,
                ) {
                    Ok(child_frame) => self.stack.push(child_frame),
                    Err(_) => self.unopened.record(relative_path),
                }
                continue;
            }
            if !metadata.is_file() {
                continue;
            }
            return Some(BoundFile {
                path: approved_path.clone(),
                file_name: name,
                file: child,
                metadata,
            });
        }
    }
}

fn open_relative(root: &File, path: &Path) -> std::io::Result<File> {
    let mut current = root.try_clone()?;
    for component in path.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "relative path contains an invalid component",
            ));
        };
        current = bound_platform::open_child(&current, name)?;
    }
    Ok(current)
}

fn local_ignore_matcher(
    directory: &File,
    relative_path: &Path,
    approved_root: &Path,
    ignore_name: &str,
) -> Option<Gitignore> {
    let file = bound_platform::open_child(directory, ignore_name.as_ref()).ok()?;
    ignore_matcher(
        file,
        &approved_root.join(relative_path),
        approved_root.join(relative_path).join(ignore_name),
    )
}

fn parent_ignore_sources(approved_root: &Path) -> std::io::Result<Vec<(PathBuf, PathBuf, bool)>> {
    let mut directories: Vec<&Path> = approved_root.ancestors().skip(1).collect();
    directories.reverse();
    let mut sources = Vec::with_capacity(directories.len().saturating_mul(3));
    for directory in directories {
        // Known-path metadata reads need search permission on ancestors, not
        // permission to list every directory above the approved workspace.
        if let Some(source) = ancestor_exclude_source(directory)? {
            sources.push((directory.to_path_buf(), source, true));
        }
        for ignore_name in [".gitignore", ".ignore"] {
            sources.push((directory.to_path_buf(), directory.join(ignore_name), false));
        }
    }
    Ok(sources)
}

fn ignore_source_stamp(source: &Path) -> IgnoreSourceStamp {
    match std::fs::metadata(source) {
        Ok(metadata) => IgnoreSourceStamp {
            source: source.to_path_buf(),
            length: Some(metadata.len()),
            modified: metadata.modified().ok(),
            is_file: metadata.is_file(),
        },
        Err(_) => IgnoreSourceStamp {
            source: source.to_path_buf(),
            length: None,
            modified: None,
            is_file: false,
        },
    }
}

fn parent_ignore_stamps(sources: &[(PathBuf, PathBuf, bool)]) -> Vec<IgnoreSourceStamp> {
    sources
        .iter()
        .map(|(_, source, _)| ignore_source_stamp(source))
        .collect()
}

struct GlobalIgnoreCacheEntry {
    /// GIT_CONFIG_GLOBAL, GIT_CONFIG_SYSTEM, XDG_CONFIG_HOME and the home
    /// directory: the inputs that choose which git configs are read.
    env: Vec<Option<std::ffi::OsString>>,
    /// Every git config candidate plus the resolved `core.excludesFile`.
    sources: Vec<PathBuf>,
    stamps: Vec<IgnoreSourceStamp>,
    matchers: Arc<[Gitignore]>,
}

type GlobalIgnoreCache = Mutex<HashMap<PathBuf, GlobalIgnoreCacheEntry>>;
static GLOBAL_IGNORE_CACHE: LazyLock<GlobalIgnoreCache> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
type RootExcludeCache = Mutex<HashMap<PathBuf, (IgnoreSourceStamp, Option<Gitignore>)>>;
static ROOT_EXCLUDE_CACHE: LazyLock<RootExcludeCache> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn global_ignore_env() -> Vec<Option<std::ffi::OsString>> {
    [
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "XDG_CONFIG_HOME",
        "HOME",
        "USERPROFILE",
    ]
    .iter()
    .map(std::env::var_os)
    .collect()
}

/// The git config files `core.excludesFile` can come from, mirroring the
/// lookup `ignore` performs in `build_global`.
fn global_ignore_config_files(env: &[Option<std::ffi::OsString>]) -> Vec<PathBuf> {
    let nonempty = |value: &Option<std::ffi::OsString>| {
        value
            .as_ref()
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let mut files = Vec::with_capacity(4);
    if let Some(path) = nonempty(&env[0]) {
        files.push(path);
    }
    let home = std::env::home_dir();
    if let Some(home) = &home {
        files.push(home.join(".gitconfig"));
    }
    if let Some(xdg) = nonempty(&env[2]).or_else(|| home.as_ref().map(|home| home.join(".config")))
    {
        files.push(xdg.join("git/config"));
    }
    files.push(nonempty(&env[1]).unwrap_or_else(|| PathBuf::from("/etc/gitconfig")));
    files
}

fn global_ignore_matchers(approved_root: &Path) -> Arc<[Gitignore]> {
    let env = global_ignore_env();
    let config_files = global_ignore_config_files(&env);
    global_ignore_cached(
        &GLOBAL_IGNORE_CACHE,
        approved_root,
        env,
        config_files,
        ignore::gitignore::gitconfig_excludes_path,
        || {
            let (global, _) = GitignoreBuilder::new(approved_root).build_global();
            if global.is_empty() {
                Arc::from(Vec::new())
            } else {
                Arc::from(vec![global])
            }
        },
    )
}

/// Memoize the global excludes matcher per root, valid while the environment
/// and the stamps (length, mtime) of every git config candidate and of the
/// resolved excludes file are unchanged. Misses rebuild exactly as before.
fn global_ignore_cached(
    cache: &GlobalIgnoreCache,
    approved_root: &Path,
    env: Vec<Option<std::ffi::OsString>>,
    config_files: Vec<PathBuf>,
    resolve_excludes: impl Fn() -> Option<PathBuf>,
    build: impl Fn() -> Arc<[Gitignore]>,
) -> Arc<[Gitignore]> {
    let known_sources = cache
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(approved_root)
        .filter(|entry| entry.env == env)
        .map(|entry| (entry.sources.clone(), entry.stamps.clone()));
    if let Some((sources, stamps)) = known_sources {
        let current: Vec<_> = sources
            .iter()
            .map(|source| ignore_source_stamp(source))
            .collect();
        if current == stamps
            && let Some(matchers) = cache
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(approved_root)
                .filter(|entry| entry.env == env && entry.stamps == stamps)
                .map(|entry| Arc::clone(&entry.matchers))
        {
            return matchers;
        }
    }

    let mut sources = config_files;
    sources.extend(resolve_excludes());
    let stamps_of = |sources: &[PathBuf]| -> Vec<IgnoreSourceStamp> {
        sources
            .iter()
            .map(|source| ignore_source_stamp(source))
            .collect()
    };
    let mut stamps = stamps_of(&sources);
    let mut matchers = build();
    let after_build = stamps_of(&sources);
    if after_build != stamps {
        // A source changed while it was being read; rebuild once and keep
        // the newer stamps so the next call revalidates.
        stamps = after_build;
        matchers = build();
    }
    let mut cache = cache.lock().unwrap_or_else(|error| error.into_inner());
    if cache.len() >= MAX_PARENT_IGNORE_CACHE_ENTRIES && !cache.contains_key(approved_root) {
        cache.clear();
    }
    cache.insert(
        approved_root.to_path_buf(),
        GlobalIgnoreCacheEntry {
            env,
            sources,
            stamps,
            matchers: Arc::clone(&matchers),
        },
    );
    matchers
}

const GIT_POINTER_MAX_BYTES: u64 = 4096;
const METADATA_IGNORE_MAX_BYTES: u64 = 1024 * 1024;

fn invalid_git_metadata() -> std::io::Error {
    std::io::Error::other("Git ignore metadata is invalid or exceeds limits")
}

/// Read-only Git metadata can live outside a linked worktree. Open only the
/// named metadata file, never a pipe/device or final symlink/reparse point.
fn open_ignore_metadata(path: &Path) -> std::io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !bound_platform::is_safe_entry(&metadata) || !metadata.is_file() {
        return Err(invalid_git_metadata());
    }
    Ok(file)
}

fn git_pointer(file: File, prefix: Option<&str>) -> std::io::Result<PathBuf> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || !bound_platform::is_safe_entry(&metadata) {
        return Err(invalid_git_metadata());
    }
    let mut text = String::new();
    file.take(GIT_POINTER_MAX_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > GIT_POINTER_MAX_BYTES {
        return Err(invalid_git_metadata());
    }
    let line = text.trim();
    let target = prefix
        .map_or(Some(line), |prefix| line.strip_prefix(prefix))
        .ok_or_else(invalid_git_metadata)?
        .trim();
    if target.is_empty() || target.contains(['\n', '\r', '\0']) {
        return Err(invalid_git_metadata());
    }
    Ok(PathBuf::from(target))
}

fn bounded_metadata_matcher(
    file: File,
    root: &Path,
    source: PathBuf,
) -> std::io::Result<Gitignore> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || !bound_platform::is_safe_entry(&metadata) {
        return Err(invalid_git_metadata());
    }
    let mut contents = String::new();
    file.take(METADATA_IGNORE_MAX_BYTES + 1)
        .read_to_string(&mut contents)?;
    if contents.len() as u64 > METADATA_IGNORE_MAX_BYTES {
        return Err(invalid_git_metadata());
    }
    let mut builder = GitignoreBuilder::new(root);
    for line in contents.lines() {
        let _ = builder.add_line(Some(source.clone()), line);
    }
    builder.build().map_err(|_| invalid_git_metadata())
}

/// Matcher for an exact ignore metadata source. A missing source is optional;
/// unreadable, special, linked or over-budget metadata refuses the ignore
/// check instead of treating unknown exclusions as permission to disclose.
#[cfg(feature = "hooks")]
pub(crate) fn metadata_ignore_matcher(
    root: &File,
    approved_root: &Path,
    relative: &Path,
) -> std::io::Result<Option<Gitignore>> {
    let source = approved_root.join(relative);
    let base = source.parent().ok_or_else(invalid_git_metadata)?;
    match open_relative(root, relative) {
        Ok(file) => bounded_metadata_matcher(file, base, source.clone()).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn common_git_directory(
    git_dir: &Path,
    pointer: std::io::Result<File>,
) -> std::io::Result<PathBuf> {
    let common = match pointer {
        Ok(pointer) => git_dir.join(git_pointer(pointer, None)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => git_dir.to_path_buf(),
        Err(error) => return Err(error),
    };
    let metadata = std::fs::symlink_metadata(&common).map_err(|_| invalid_git_metadata())?;
    if !metadata.is_dir() || !bound_platform::is_safe_entry(&metadata) {
        return Err(invalid_git_metadata());
    }
    Ok(common)
}

/// Git metadata read through known paths for an ancestor. This deliberately
/// does not open the ancestor directory itself: execute-only parents suffice.
fn ancestor_exclude_source(directory: &Path) -> std::io::Result<Option<PathBuf>> {
    let dot_git = directory.join(".git");
    let metadata = match std::fs::symlink_metadata(&dot_git) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !bound_platform::is_safe_entry(&metadata) {
        return Err(invalid_git_metadata());
    }
    let git_dir = if metadata.is_dir() {
        dot_git
    } else if metadata.is_file() {
        directory.join(git_pointer(
            open_ignore_metadata(&dot_git)?,
            Some("gitdir:"),
        )?)
    } else {
        return Err(invalid_git_metadata());
    };
    let metadata = std::fs::symlink_metadata(&git_dir).map_err(|_| invalid_git_metadata())?;
    if !metadata.is_dir() || !bound_platform::is_safe_entry(&metadata) {
        return Err(invalid_git_metadata());
    }
    let common = common_git_directory(&git_dir, open_ignore_metadata(&git_dir.join("commondir")))?;
    Ok(Some(common.join("info/exclude")))
}

fn open_root_exclude(root: &File, approved_root: &Path) -> std::io::Result<(File, PathBuf)> {
    let dot_git = open_relative(root, Path::new(".git"))?;
    let metadata = dot_git.metadata()?;
    if !bound_platform::is_safe_entry(&metadata) {
        return Err(invalid_git_metadata());
    }
    // Same Git grammar as sandbox::git_metadata: gitdir is relative to the
    // worktree; optional commondir is relative to that Git directory. Only
    // the exact common info/exclude file is read outside the workspace.
    let (git_dir, retained_directory, pointer) = if metadata.is_dir() {
        let pointer = open_relative(&dot_git, Path::new("commondir"));
        (approved_root.join(".git"), Some(dot_git), pointer)
    } else {
        let git_dir = approved_root.join(git_pointer(dot_git, Some("gitdir:"))?);
        let metadata = std::fs::symlink_metadata(&git_dir).map_err(|_| invalid_git_metadata())?;
        if !metadata.is_dir() || !bound_platform::is_safe_entry(&metadata) {
            return Err(invalid_git_metadata());
        }
        let pointer = open_ignore_metadata(&git_dir.join("commondir"));
        (git_dir, None, pointer)
    };
    let common = common_git_directory(&git_dir, pointer)?;
    let source = common.join("info/exclude");
    let exclude = if common == git_dir
        && let Some(directory) = retained_directory
    {
        open_relative(&directory, Path::new("info/exclude"))?
    } else {
        open_ignore_metadata(&source)?
    };
    Ok((exclude, source))
}

/// Repository info/exclude, including the common Git directory of a linked
/// worktree. The initial gitfile is opened through the retained root. Pointer
/// and exclude reads are bounded; invalid metadata fails closed. The matcher
/// remains anchored at the workspace, never the external metadata directory.
pub(crate) fn root_exclude_matcher(
    root: &File,
    approved_root: &Path,
) -> std::io::Result<Option<Gitignore>> {
    let (exclude, source) = match open_root_exclude(root, approved_root) {
        Ok(found) => found,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = exclude.metadata()?;
    let stamp = IgnoreSourceStamp {
        source: source.clone(),
        length: Some(metadata.len()),
        modified: metadata.modified().ok(),
        is_file: metadata.is_file(),
    };
    if let Some((cached_stamp, matcher)) = ROOT_EXCLUDE_CACHE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(approved_root)
        && *cached_stamp == stamp
    {
        return Ok(matcher.clone());
    }
    let matcher = Some(bounded_metadata_matcher(exclude, approved_root, source)?);
    let mut cache = ROOT_EXCLUDE_CACHE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if cache.len() >= MAX_PARENT_IGNORE_CACHE_ENTRIES && !cache.contains_key(approved_root) {
        cache.clear();
    }
    cache.insert(approved_root.to_path_buf(), (stamp, matcher.clone()));
    Ok(matcher)
}

fn open_parent_ignore_file(source: &Path) -> std::io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // Ordinary ancestor ignore files retain supported symlink aliases, but
    // a pipe must never block before ignore_matcher can inspect its type.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(source)?;
    if !file.metadata()?.is_file() {
        return Err(invalid_git_metadata());
    }
    Ok(file)
}

fn parse_parent_ignore_matchers(
    sources: &[(PathBuf, PathBuf, bool)],
) -> std::io::Result<Arc<[Gitignore]>> {
    let mut matchers = Vec::new();
    for (directory, source, git_metadata) in sources {
        if *git_metadata {
            match open_ignore_metadata(source) {
                Ok(file) => {
                    matchers.push(bounded_metadata_matcher(file, directory, source.clone())?)
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        } else if let Ok(file) = open_parent_ignore_file(source)
            && let Some(matcher) = ignore_matcher(file, directory, source.clone())
        {
            // Preserve established ancestor .gitignore/.ignore aliases and
            // optional-source behavior (e.g. symlinked user dotfiles).
            matchers.push(matcher);
        }
    }
    Ok(matchers.into())
}

fn parent_ignore_matchers(approved_root: &Path) -> std::io::Result<Arc<[Gitignore]>> {
    let sources = parent_ignore_sources(approved_root)?;
    let mut stamps = parent_ignore_stamps(&sources);
    if let Some(matchers) = PARENT_IGNORE_CACHE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(approved_root)
        .filter(|entry| entry.stamps == stamps)
        .map(|entry| Arc::clone(&entry.matchers))
    {
        return Ok(matchers);
    }

    let mut matchers = parse_parent_ignore_matchers(&sources)?;
    let after_parse = parent_ignore_stamps(&sources);
    if after_parse != stamps {
        stamps = after_parse;
        matchers = parse_parent_ignore_matchers(&sources)?;
    }

    let mut cache = PARENT_IGNORE_CACHE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if cache.len() >= MAX_PARENT_IGNORE_CACHE_ENTRIES && !cache.contains_key(approved_root) {
        cache.clear();
    }
    cache.insert(
        approved_root.to_path_buf(),
        ParentIgnoreCacheEntry {
            stamps,
            matchers: Arc::clone(&matchers),
        },
    );
    Ok(matchers)
}

fn ignore_matcher(file: File, root: &Path, source: PathBuf) -> Option<Gitignore> {
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    // Git treats ignore files as bytes: a stray non-UTF-8 byte only damages its
    // own line. An over-limit file is treated as unreadable, like other
    // unreadable ignore files, instead of being slurped whole.
    let mut bytes = Vec::new();
    file.take(METADATA_IGNORE_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > METADATA_IGNORE_MAX_BYTES {
        return None;
    }
    let contents = String::from_utf8_lossy(&bytes);
    let mut builder = GitignoreBuilder::new(root);
    for line in contents.lines() {
        let _ = builder.add_line(Some(source.clone()), line);
    }
    builder.build().ok()
}

/// [`is_ignored`] that also records the entry as pruned when it is ignored.
/// Use it only where an ignored entry is certainly dropped.
fn prune_ignored(matchers: &IgnoreChain, path: &Path, is_directory: bool) -> bool {
    let ignored = is_ignored(matchers, path, is_directory);
    if ignored {
        matchers.mode.note(path);
    }
    ignored
}

fn is_ignored(matchers: &IgnoreChain, path: &Path, is_directory: bool) -> bool {
    if matchers.mode.include_ignored {
        return false;
    }
    let mut node = matchers.node.as_deref();
    while let Some(current) = node {
        for matcher in current.matchers.iter().rev() {
            let matched = matcher.matched(path, is_directory);
            if matched.is_ignore() {
                return true;
            }
            if matched.is_whitelist() {
                return false;
            }
        }
        node = current.parent.as_deref();
    }
    false
}

const NOT_A_DIRECTORY_HINT: &str =
    "Pass a directory as path (for example its parent) and match the file name with pattern.";

pub struct FindFilesTool {
    pub permission: Option<PermCheck>,
    pub ask_tx: Option<AskSender>,
    pub max_results: u64,
    workspace: Option<std::sync::Arc<crate::paths::WorkspaceBinding>>,
}

enum FindFilesPattern {
    FileNameRegex(Regex),
    RelativePathGlob(GlobMatcher),
}

impl FindFilesPattern {
    fn compile(pattern: &str, mode: FindFilesMode) -> Result<Self, ToolError> {
        let compile_regex = || {
            Regex::new(pattern)
                .map(Self::FileNameRegex)
                .map_err(|error| ToolError::Msg(format!("Invalid filename regex: {error}")))
        };
        let compile_glob = || {
            // A basename glob searches at every depth; a path glob is relative
            // to the requested search root and retains separator boundaries.
            let glob_pattern = if pattern.contains('/') {
                pattern.to_string()
            } else {
                format!("**/{pattern}")
            };
            GlobBuilder::new(&glob_pattern)
                .literal_separator(true)
                .build()
                .map(|glob| Self::RelativePathGlob(glob.compile_matcher()))
                .map_err(|error| ToolError::Msg(format!("Invalid relative-path glob: {error}")))
        };
        match mode {
            FindFilesMode::Regex => compile_regex(),
            FindFilesMode::Glob => compile_glob(),
            FindFilesMode::Auto if pattern.contains(['*', '?', '[', '{', '/']) => compile_glob()
                .or_else(|glob_error| {
                    compile_regex().map_err(|regex_error| {
                        ToolError::Msg(format!("{glob_error}; {regex_error}"))
                    })
                }),
            FindFilesMode::Auto => compile_regex(),
        }
    }

    fn no_matches_hint(&self) -> &'static str {
        match self {
            Self::RelativePathGlob(_) => {
                "Interpreted as glob; try **/*.rs for recursive paths or mode: \"regex\" for a filename regex."
            }
            Self::FileNameRegex(_) => {
                "Interpreted as regex; try mode: \"glob\" with **/*.rs for recursive paths."
            }
        }
    }

    fn is_match(&self, file_name: &str, relative_path: &Path) -> bool {
        match self {
            Self::FileNameRegex(regex) => regex.is_match(file_name),
            Self::RelativePathGlob(glob) => glob.is_match(relative_path),
        }
    }
}

impl FindFilesTool {
    pub fn new(permission: Option<PermCheck>, ask_tx: Option<AskSender>, max_results: u64) -> Self {
        FindFilesTool {
            permission,
            ask_tx,
            // A zero cap would panic `clamp(1, cap)` and page forever.
            max_results: max_results.max(1),
            workspace: None,
        }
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
}

fn find_file_rank_time(
    sort: FindFilesSort,
    modified: Option<SystemTime>,
) -> Reverse<Option<SystemTime>> {
    Reverse(if sort == FindFilesSort::Mtime {
        modified
    } else {
        None
    })
}

fn find_file_rank(
    sort: FindFilesSort,
    modified: Option<SystemTime>,
    path: String,
) -> (Reverse<Option<SystemTime>>, String) {
    (find_file_rank_time(sort, modified), path)
}

impl Tool for FindFilesTool {
    const NAME: &'static str = "find_files";

    type Error = ToolError;
    type Args = FindFilesArgs;
    type Output = String;

    fn description(&self) -> String {
        let skip_dirs = crate::agent::tools::skip_dirs_phrase();
        format!(
            "Recursively find files using relative-path globs such as `src/*.rs` or `**/*.rs`; basename globs such as `test_*.rs` match at any depth. Auto detects glob syntax; use mode `regex` for filename regular expressions. Respects .gitignore by default (pass no_ignore=true to include ignored entries). Sorts by name by default, or newest modification time with sort `mtime`; ties use path order, unavailable times sort last. Skips VCS metadata, {skip_dirs}, naming skipped ones in a notice; pass such a directory as path to search it. A call visits at most {} directory entries and depth {}; a partial result names the first unsearched path.",
            super::limits::current().search_max_entries,
            super::limits::current().search_max_depth
        )
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Relative-path glob (src/*.rs, **/*.rs), basename glob at any depth (test_*.rs), or filename regex (^test_.*\\.rs$) with mode regex"
                },
                "path": {
                    "type": "string",
                    "description": "Directory to search in (defaults to current working directory)"
                },
                "sort": {
                    "type": "string",
                    "enum": ["name", "mtime"],
                    "default": "name",
                    "description": "Name order, or newest modification time first; path breaks ties and unavailable times sort last"
                },
                "offset": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Matches to skip (0-based) to continue a truncated result; order is stable on an unchanged tree"
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Lower the configured result cap for this call"
                },
                "no_ignore": {
                    "type": "boolean",
                    "default": false,
                    "description": "Also list files hidden by .gitignore/.ignore (default false)"
                },
                "mode": {
                    "type": "string",
                    "enum": ["auto", "glob", "regex"],
                    "default": "auto",
                    "description": "Auto treats *, ?, [, {, or / as glob syntax, falling back to filename regex only for invalid globs; regex explicitly matches filenames"
                }
            },
            "required": ["pattern"]
        })
    }

    async fn call(&self, args: FindFilesArgs) -> Result<String, ToolError> {
        tracing::debug!(
            "tool find_files start: pattern={}, path={}",
            args.pattern,
            args.path.as_deref().unwrap_or("."),
        );
        let pattern = FindFilesPattern::compile(&args.pattern, args.mode)?;
        let no_matches_hint = pattern.no_matches_hint();
        let configured_cap = usize::try_from(self.max_results).unwrap_or(usize::MAX);
        if args.limit == Some(0) {
            return Err(ToolError::Msg(
                "find_files limit must be at least 1. Example: {\"pattern\":\"*.rs\",\"limit\":50}"
                    .to_string(),
            ));
        }
        // A request above the configured cap is served at the cap and says so.
        let cap_note = args.limit.filter(|limit| *limit > configured_cap).map(|limit| {
            format!("[limit {limit} exceeds the cap {configured_cap}; showing up to {configured_cap}]")
        });
        // Arguments are validated before any permission effect, so a prompt is
        // never raised for a call that fails on its own arguments.
        let coaching =
            check_perm(&self.permission, &self.ask_tx, "find_files", &args.pattern).await?;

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
            "find_files",
            &search_path.to_string_lossy(),
        )?;
        let (bound_directory, path_coaching) = if let Some(relative) =
            target.bound_relative.as_deref()
            && let Some(workspace) = &self.workspace
        {
            let logical = workspace.logical_relative_path(relative)?;
            let directory = workspace
                .open_relative_directory_file(relative)
                .map_err(|error| {
                    if crate::agent::tools::names_regular_file(&logical) {
                        crate::agent::tools::not_a_directory_error(
                            "find_files",
                            &logical,
                            NOT_A_DIRECTORY_HINT,
                        )
                    } else {
                        crate::agent::tools::bound_open_error_for(
                            Some("find_files"),
                            workspace,
                            relative,
                            error,
                        )
                    }
                })?;
            let bound = BoundDirectory::from_file(&logical, directory)?
                .with_hidden_filter(crate::agent::tools::walk_deny_filter(
                    &self.permission,
                    "find_files",
                    Some(workspace.root()),
                ))
                .with_include_ignored(args.no_ignore);
            let coaching = check_perm_bound_path(
                &self.permission,
                &self.ask_tx,
                "find_files",
                workspace,
                relative,
            )
            .await?;
            (bound, coaching)
        } else {
            let traversal_root = tokio::fs::canonicalize(&search_path)
                .await
                .map_err(|error| {
                    crate::agent::tools::missing_path_error("find_files", &search_path, error)
                })?;
            let authorized_metadata = crate::fs::stable_path_metadata(&traversal_root).await?;
            if authorized_metadata.is_file() {
                return Err(crate::agent::tools::not_a_directory_error(
                    "find_files",
                    &traversal_root,
                    NOT_A_DIRECTORY_HINT,
                ));
            }
            let bound = BoundDirectory::open(&traversal_root, &authorized_metadata)?
                .with_hidden_filter(crate::agent::tools::walk_deny_filter(
                    &self.permission,
                    "find_files",
                    None,
                ))
                .with_include_ignored(args.no_ignore);
            let coaching = check_perm_path(
                &self.permission,
                &self.ask_tx,
                "find_files",
                &traversal_root.to_string_lossy(),
            )
            .await?;
            (bound, coaching)
        };
        let coaching = combine_coaching(combine_coaching(coaching, path_coaching), cap_note);

        let max_results = args
            .limit
            .map_or(configured_cap, |limit| limit.min(configured_cap));
        let offset = args.offset.unwrap_or(0);
        // The heap keeps the first `offset + page` matches in stable order.
        let keep = offset.saturating_add(max_results);
        let sort = args.sort;
        let cancellation = crate::agent::runner::current_work_cancellation();
        let limits = super::limits::current();
        let (first_results, total_matches, work_limit_hit, skipped_notice, stop_path) =
            crate::agent::runner::spawn_blocking_scoped(move || -> Result<_, ToolError> {
                // The pattern is evaluated on the name before a file is
                // opened, so only matching files cost an open and fstat.
                let ignore_mode = bound_directory.ignore_mode();
                let notice_root = bound_directory.approved_root().to_path_buf();
                let mut walker = bound_directory
                    .walker()?
                    .with_search_limits(limits.search_max_entries, limits.search_max_depth)
                    .with_cancellation(cancellation)
                    .with_file_filter(Box::new(move |relative_path, file_name| {
                        pattern.is_match(&file_name.to_string_lossy(), relative_path)
                    }));
                let mut first_results = BinaryHeap::with_capacity(keep.min(64));
                let mut total_matches = 0_usize;

                for entry in walker.by_ref() {
                    total_matches = total_matches.saturating_add(1);
                    let path = entry.path.to_string_lossy();
                    let modified = entry.metadata.modified().ok();
                    if first_results.len() < keep {
                        first_results.push(find_file_rank(sort, modified, path.into_owned()));
                    } else if let Some(current_last) = first_results.peek() {
                        // Compare against the heap top on the borrowed
                        // path; allocate only for a candidate that wins.
                        let key = find_file_rank_time(sort, modified);
                        let wins = match key.cmp(&current_last.0) {
                            std::cmp::Ordering::Less => true,
                            std::cmp::Ordering::Equal => *path < *current_last.1,
                            std::cmp::Ordering::Greater => false,
                        };
                        if wins {
                            first_results.pop();
                            first_results.push(find_file_rank(sort, modified, path.into_owned()));
                        }
                    }
                }
                if walker.cancelled() {
                    return Err(ToolError::Msg("find_files cancelled".into()));
                }
                let unopened = walker.unopened().count;
                let unopened_notice = if unopened == 0 {
                    String::new()
                } else {
                    format!(
                        "\n[search incomplete: could not open {unopened} directory entries (permission denied or removed during the walk)]"
                    )
                };
                Ok((
                    first_results,
                    total_matches,
                    walker.work_limit_hit(),
                    format!(
                        "{}{unopened_notice}{}",
                        walker.skipped_directories().notice(),
                        ignore_mode.notice(&notice_root)
                    ),
                    walker.stop_path().map(Path::to_path_buf),
                ))
            })
            .await
            .map_err(|error| {
                ToolError::Msg(format!("find_files directory walker failed: {error}"))
            })??;
        let work_notice = if work_limit_hit {
            format!(
                "\n[search traversal limit reached ({} directory entries or depth {}; [tool_limits] search_max_entries/search_max_depth); results cover only the visited entries{} — narrow the path]",
                limits.search_max_entries,
                limits.search_max_depth,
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
        let work_notice = format!("{skipped_notice}{work_notice}");
        if total_matches == 0 {
            let msg =
                format!("No files found matching the pattern.\n{no_matches_hint}{work_notice}");
            return Ok(match coaching {
                Some(c) => format!("{}\n\n{}", c, msg),
                None => msg,
            });
        }

        let start = offset.min(total_matches);
        let end = total_matches.min(start.saturating_add(max_results));
        let limit_hit = end < total_matches;
        let mut results = first_results.into_vec();
        results.sort();
        let results: Vec<_> = results
            .into_iter()
            .skip(start)
            .map(|(_, path)| path)
            .collect();

        let result = if start >= total_matches {
            format!(
                "{total_matches} files found (no entries at offset {offset}; the search has {total_matches} matches)"
            )
        } else if limit_hit {
            let window = if start == 0 {
                format!("first {max_results}")
            } else {
                format!("{}-{}", start + 1, end)
            };
            format!(
                "{} files found (showing {window}):\n{}\n\n[truncated after {} entries — {} additional entries; continue with offset={end}, or narrow the pattern or path]",
                total_matches,
                results.join("\n"),
                end - start,
                total_matches - end,
            )
        } else if start > 0 {
            format!(
                "{} files found (showing {}-{}):\n{}",
                total_matches,
                start + 1,
                end,
                results.join("\n")
            )
        } else {
            format!("{} files found:\n{}", total_matches, results.join("\n"))
        };

        let result = format!("{result}{work_notice}");
        tracing::debug!(
            "tool find_files done: results={}, truncated={}",
            total_matches,
            limit_hit,
        );
        Ok(match coaching {
            Some(c) => format!("{}\n\n{}", c, result),
            None => result,
        })
    }
}

/// An owned real linked-worktree fixture shared by discovery and hook tests.
#[cfg(test)]
pub(crate) use linked_ignore_fixture::linked_worktree_ignore_fixture;

#[cfg(test)]
mod linked_ignore_fixture {
    use super::*;
    pub(crate) fn linked_worktree_ignore_fixture()
    -> (crate::tests::OwnedTestDirectory, PathBuf, PathBuf) {
        let owner = crate::tests::OwnedTestDirectory::new("linked-worktree-ignore");
        let base = owner.path().canonicalize().unwrap();
        let repo = base.join("repo");
        let workspace = base.join("linked");
        let empty = base.join("empty");
        std::fs::create_dir(&repo).unwrap();
        std::fs::create_dir(&empty).unwrap();
        let global = base.join("empty-gitconfig");
        std::fs::write(&global, "").unwrap();
        let child_path = |path: &Path| {
            #[cfg(windows)]
            {
                crate::sandbox::windows::child_process_path(path)
            }
            #[cfg(not(windows))]
            {
                path.to_path_buf()
            }
        };
        // Rust keeps the canonical owned paths. Every path given to C Git
        // uses its supported child-process spelling on Windows.
        let child_repo = child_path(&repo);
        let child_workspace = child_path(&workspace);
        let child_empty = child_path(&empty);
        let child_global = child_path(&global);
        let git = |args: &[std::ffi::OsString]| {
            let mut argv: Vec<std::ffi::OsString> = vec![
                "-C".into(),
                child_repo.as_os_str().to_owned(),
                "-c".into(),
                "user.name=fixture".into(),
                "-c".into(),
                "user.email=fixture@example.invalid".into(),
                "-c".into(),
                "commit.gpgSign=false".into(),
                "-c".into(),
                format!("core.hooksPath={}", child_empty.display()).into(),
            ];
            argv.extend_from_slice(args);
            let output = std::process::Command::new("git")
                .args(&argv)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &child_global)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_COMMON_DIR")
                .env_remove("GIT_CONFIG_COUNT")
                .env_remove("GIT_CONFIG_PARAMETERS")
                .output()
                .unwrap_or_else(|error| panic!("fixture Git failed to start: {error}; argv={argv:?}; GIT_CONFIG_GLOBAL={child_global:?}"));
            assert!(
                output.status.success(),
                "fixture Git failed: argv={argv:?}; GIT_CONFIG_GLOBAL={child_global:?}; status={}; stdout={:?}; stderr={:?}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&[
            "init".into(),
            "--quiet".into(),
            format!("--template={}", child_empty.display()).into(),
        ]);
        git(&[
            "commit".into(),
            "--allow-empty".into(),
            "--quiet".into(),
            "-m".into(),
            "fixture".into(),
        ]);
        git(&[
            "worktree".into(),
            "add".into(),
            "--detach".into(),
            "--quiet".into(),
            child_workspace.as_os_str().to_owned(),
        ]);
        std::fs::create_dir_all(repo.join(".git/info")).unwrap();
        std::fs::write(repo.join(".git/info/exclude"), "notes.txt\nkept.txt\n").unwrap();
        std::fs::write(workspace.join(".gitignore"), "!kept.txt\n").unwrap();
        for name in ["notes.txt", "kept.txt", "plain.txt"] {
            std::fs::write(workspace.join(name), "fixture-needle\n").unwrap();
        }
        assert!(workspace.join(".git").is_file());
        (owner, repo, workspace)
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

    fn restrictive_permission_allowing_pattern() -> PermCheck {
        let config = PermissionConfig {
            find_files: Some(ToolPerm::Granular(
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
                None,
            )
            .expect("valid permission test configuration"),
        ))
    }

    async fn call_answering_path_permission(
        permission: PermCheck,
        args: FindFilesArgs,
        expected_path: &Path,
        decision: UserDecision,
    ) -> Result<String, ToolError> {
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let tool = FindFilesTool::new(Some(permission), Some(ask_tx), 10);
        let call = tool.call(args);
        let respond = async {
            let request = tokio::time::timeout(Duration::from_secs(1), ask_rx.recv())
                .await
                .expect("find_files did not request path permission")
                .expect("find_files permission channel closed")
                .into_permission();
            assert_eq!(request.tool.as_str(), "find_files");
            assert_eq!(
                PathBuf::from(request.input.as_str()),
                expected_path.to_path_buf()
            );
            request
                .reply
                .send(decision)
                .expect("find_files dropped the permission reply");
        };

        let (result, ()) = tokio::join!(call, respond);
        result
    }

    #[tokio::test]
    async fn prompts_before_searching_external_path() {
        let external = TempDir::new("restrictive_external");
        let canonical_external = std::fs::canonicalize(external.path()).unwrap();
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let tool = FindFilesTool::new(
            Some(restrictive_permission_allowing_pattern()),
            Some(ask_tx),
            10,
        );

        let call = tool.call(FindFilesArgs {
            no_ignore: false,
            offset: None,
            limit: None,
            sort: crate::agent::tools::FindFilesSort::Name,
            mode: crate::agent::tools::FindFilesMode::Regex,
            pattern: "needle".to_string(),
            path: Some(external.path().to_string_lossy().into_owned()),
        });
        let respond = async {
            let request = tokio::time::timeout(Duration::from_secs(1), ask_rx.recv())
                .await
                .expect("find_files did not request path permission")
                .expect("find_files permission channel closed")
                .into_permission();
            assert_eq!(request.tool.as_str(), "find_files");
            assert_eq!(PathBuf::from(request.input.as_str()), canonical_external);
            request
                .reply
                .send(UserDecision::Deny)
                .expect("find_files dropped the permission reply");
        };

        let (result, ()) = tokio::join!(call, respond);
        assert!(matches!(
            result,
            Err(ToolError::Msg(ref msg)) if msg == "Permission denied by user"
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn find_files_reports_incomplete_coverage_for_unopened_directories() {
        use std::os::unix::fs::PermissionsExt;

        let workspace = TempDir::new("find-files-unopened");
        let root = workspace.path().canonicalize().unwrap();
        let denied = root.join("unreadable-subtree");
        std::fs::create_dir(&denied).unwrap();
        std::fs::write(denied.join("nested.txt"), "").unwrap();
        std::fs::write(root.join("visible.txt"), "").unwrap();
        let original_permissions = std::fs::metadata(&denied).unwrap().permissions();
        std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o000)).unwrap();
        let can_list = std::fs::read_dir(&denied).is_ok();
        let result = FindFilesTool::new(None, None, 10)
            .with_workspace(root)
            .call(FindFilesArgs {
                pattern: "*.txt".into(),
                path: None,
                sort: FindFilesSort::Name,
                offset: None,
                limit: None,
                no_ignore: true,
                mode: FindFilesMode::Glob,
            })
            .await;
        std::fs::set_permissions(&denied, original_permissions).unwrap();

        let output = result.unwrap();
        assert!(output.contains("visible.txt"), "{output}");
        if !can_list {
            assert!(
                output.contains("search incomplete: could not open 1 directory"),
                "{output}"
            );
            assert!(!output.contains("unreadable-subtree"), "{output}");
            assert!(!output.contains("nested.txt"), "{output}");
        }
    }

    // Fixtures live in an injected temp workspace, never the process working
    // directory: the crate root is a git checkout, and a fixture left there by
    // a failed or killed run could be committed (mini-agent-863fb).
    #[tokio::test]
    async fn find_files_external_path_permission_keeps_local_relative_searches() {
        let workspace = TempDir::new("local_relative");
        std::fs::create_dir_all(workspace.path().join("nested")).unwrap();
        let marker = "find_files_local_relative_marker.txt";
        std::fs::write(workspace.path().join("nested").join(marker), "").unwrap();

        let found = FindFilesTool::new(Some(standard_permission(workspace.path())), None, 10)
            .with_workspace(workspace.path())
            .call(FindFilesArgs {
                no_ignore: false,
                offset: None,
                limit: None,
                sort: crate::agent::tools::FindFilesSort::Name,
                mode: crate::agent::tools::FindFilesMode::Regex,
                pattern: format!("^{marker}$"),
                path: Some("nested".to_string()),
            })
            .await
            .unwrap();
        assert!(found.contains(marker), "{found}");

        // Without a workspace binding a relative root resolves against the
        // process working directory. Search an existing source directory
        // instead of creating a fixture there.
        let cwd = std::env::current_dir().unwrap();
        let found = FindFilesTool::new(Some(standard_permission(&cwd)), None, 10)
            .call(FindFilesArgs {
                no_ignore: false,
                offset: None,
                limit: None,
                sort: crate::agent::tools::FindFilesSort::Name,
                mode: crate::agent::tools::FindFilesMode::Regex,
                pattern: r"^find_files\.rs$".to_string(),
                path: Some("src/agent/tools".to_string()),
            })
            .await
            .unwrap();
        assert!(found.contains("find_files.rs"), "{found}");
    }

    #[tokio::test]
    async fn find_files_external_path_permission_uses_canonical_absolute_root() {
        let container = TempDir::new("absolute_external");
        let workspace = container.path().join("workspace");
        let external = container.path().join("external");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let marker = "absolute_external_marker.txt";
        std::fs::write(external.join(marker), "").unwrap();
        let canonical_external = std::fs::canonicalize(&external).unwrap();

        let result = call_answering_path_permission(
            standard_permission(&workspace),
            FindFilesArgs {
                no_ignore: false,
                offset: None,
                limit: None,
                sort: crate::agent::tools::FindFilesSort::Name,
                mode: crate::agent::tools::FindFilesMode::Regex,
                pattern: format!("^{marker}$"),
                path: Some(external.to_string_lossy().into_owned()),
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
    async fn find_files_external_path_permission_resolves_traversal_before_asking() {
        let container = TempDir::new("traversal_external");
        let workspace = container.path().join("workspace");
        let external = container.path().join("external");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let requested = workspace.join("..").join("external");
        let canonical_external = std::fs::canonicalize(&external).unwrap();

        let result = call_answering_path_permission(
            standard_permission(&workspace),
            FindFilesArgs {
                no_ignore: false,
                offset: None,
                limit: None,
                sort: crate::agent::tools::FindFilesSort::Name,
                mode: crate::agent::tools::FindFilesMode::Regex,
                pattern: "needle".to_string(),
                path: Some(requested.to_string_lossy().into_owned()),
            },
            &canonical_external,
            UserDecision::Deny,
        )
        .await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn find_files_external_path_permission_expands_tilde_before_asking() {
        let home = PathBuf::from(crate::fs::expand_tilde("~"));
        assert_ne!(home, PathBuf::from("~"), "test requires a home directory");
        let workspace = TempDir::new("tilde_workspace");
        let canonical_home = std::fs::canonicalize(&home).unwrap();

        let result = call_answering_path_permission(
            standard_permission(workspace.path()),
            FindFilesArgs {
                no_ignore: false,
                offset: None,
                limit: None,
                sort: crate::agent::tools::FindFilesSort::Name,
                mode: crate::agent::tools::FindFilesMode::Regex,
                pattern: "needle".to_string(),
                path: Some("~".to_string()),
            },
            &canonical_home,
            UserDecision::Deny,
        )
        .await;

        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn find_files_external_path_permission_resolves_symlink_escape_before_asking() {
        let container = TempDir::new("symlink_external");
        let workspace = container.path().join("workspace");
        let external = container.path().join("external");
        let link = workspace.join("escaped");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        std::os::unix::fs::symlink(&external, &link).unwrap();
        let canonical_external = std::fs::canonicalize(&external).unwrap();

        let result = call_answering_path_permission(
            standard_permission(&workspace),
            FindFilesArgs {
                no_ignore: false,
                offset: None,
                limit: None,
                sort: crate::agent::tools::FindFilesSort::Name,
                mode: crate::agent::tools::FindFilesMode::Regex,
                pattern: "needle".to_string(),
                path: Some(link.to_string_lossy().into_owned()),
            },
            &canonical_external,
            UserDecision::Deny,
        )
        .await;

        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn find_files_external_path_permission_binds_walker_to_authorized_symlink_target() {
        let container = TempDir::new("symlink_binding");
        let workspace = container.path().join("workspace");
        let authorized = container.path().join("authorized");
        let swapped = container.path().join("swapped");
        let link = workspace.join("root");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&authorized).unwrap();
        std::fs::create_dir_all(&swapped).unwrap();
        std::fs::write(authorized.join("authorized_marker.txt"), "").unwrap();
        std::fs::write(swapped.join("swapped_marker.txt"), "").unwrap();
        std::os::unix::fs::symlink(&authorized, &link).unwrap();
        let canonical_authorized = std::fs::canonicalize(&authorized).unwrap();
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let tool = FindFilesTool::new(Some(standard_permission(&workspace)), Some(ask_tx), 10);

        let call = tool.call(FindFilesArgs {
            no_ignore: false,
            offset: None,
            limit: None,
            sort: crate::agent::tools::FindFilesSort::Name,
            mode: crate::agent::tools::FindFilesMode::Regex,
            pattern: "marker".to_string(),
            path: Some(link.to_string_lossy().into_owned()),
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
        assert!(output.contains("authorized_marker.txt"));
        assert!(!output.contains("swapped_marker.txt"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn find_files_external_path_permission_retains_authorized_root_on_replacement() {
        let container = TempDir::new("root_replacement");
        let workspace = container.path().join("workspace");
        let authorized = container.path().join("authorized");
        let moved = container.path().join("moved");
        let swapped = container.path().join("swapped");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&authorized).unwrap();
        std::fs::create_dir_all(&swapped).unwrap();
        std::fs::write(swapped.join("must_not_be_returned.txt"), "").unwrap();
        let canonical_authorized = std::fs::canonicalize(&authorized).unwrap();
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let tool = FindFilesTool::new(Some(standard_permission(&workspace)), Some(ask_tx), 10);

        let call = tool.call(FindFilesArgs {
            no_ignore: false,
            offset: None,
            limit: None,
            sort: crate::agent::tools::FindFilesSort::Name,
            mode: crate::agent::tools::FindFilesMode::Regex,
            pattern: "must_not_be_returned".to_string(),
            path: Some(authorized.to_string_lossy().into_owned()),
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
        let output = result.expect("descriptor-bound search must retain the authorized root");
        assert!(output.contains("No files found"));
        assert!(!output.contains("must_not_be_returned.txt"));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn bound_walker_never_observes_an_aba_root_replacement() {
        let container = TempDir::new("aba_root_replacement");
        let authorized = container.path().join("authorized");
        let moved = container.path().join("moved");
        let replacement = container.path().join("replacement");
        std::fs::create_dir_all(&authorized).unwrap();
        std::fs::create_dir_all(&replacement).unwrap();
        std::fs::write(authorized.join("authorized_one.txt"), "").unwrap();
        std::fs::write(authorized.join("authorized_two.txt"), "").unwrap();
        let secret = "aba_secret_marker.txt";
        std::fs::write(replacement.join(secret), "").unwrap();

        let approved_metadata = crate::fs::checked_path_metadata(&authorized).unwrap();
        let bound = BoundDirectory::open(&authorized, &approved_metadata).unwrap();
        std::fs::rename(&authorized, &moved).unwrap();
        std::fs::rename(&replacement, &authorized).unwrap();

        let mut walker = bound.walker().unwrap();
        let first = walker.next().expect("approved directory has two files");
        let mut names = vec![first.file_name.to_string_lossy().into_owned()];

        std::fs::rename(&authorized, &replacement).unwrap();
        std::fs::rename(&moved, &authorized).unwrap();
        names.extend(walker.map(|entry| entry.file_name.to_string_lossy().into_owned()));

        assert_eq!(names.len(), 2);
        assert!(!names.iter().any(|name| name == secret));
    }

    #[tokio::test]
    async fn find_files_external_path_permission_pattern_cannot_widen_root() {
        let container = TempDir::new("pattern_root");
        let workspace = container.path().join("workspace");
        let external = container.path().join("external");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let marker = "pattern_must_not_escape_marker.txt";
        std::fs::write(external.join(marker), "").unwrap();

        let output = FindFilesTool::new(Some(standard_permission(&workspace)), None, 10)
            .call(FindFilesArgs {
                no_ignore: false,
                offset: None,
                limit: None,
                sort: crate::agent::tools::FindFilesSort::Name,
                mode: crate::agent::tools::FindFilesMode::Regex,
                pattern: format!(".*{marker}$"),
                path: Some(workspace.to_string_lossy().into_owned()),
            })
            .await
            .unwrap();

        assert!(
            output.starts_with("No files found matching the pattern."),
            "{output}"
        );
        assert!(output.contains("Interpreted as regex"), "{output}");
    }

    #[tokio::test]
    async fn find_files_external_path_permission_omitted_root_searches_cwd() {
        let workspace = TempDir::new("omitted_root");
        let marker = "find_files_omitted_root_marker.txt";
        std::fs::write(workspace.path().join(marker), "").unwrap();

        let found = FindFilesTool::new(Some(standard_permission(workspace.path())), None, 10)
            .with_workspace(workspace.path())
            .call(FindFilesArgs {
                no_ignore: false,
                offset: None,
                limit: None,
                sort: crate::agent::tools::FindFilesSort::Name,
                mode: crate::agent::tools::FindFilesMode::Regex,
                pattern: format!("^{marker}$"),
                path: None,
            })
            .await
            .unwrap();
        assert!(found.contains(marker), "{found}");

        // Unbound: the omitted root is the process working directory (the
        // crate root under `cargo test`), which already contains this source.
        let cwd = std::env::current_dir().unwrap();
        let found = FindFilesTool::new(Some(standard_permission(&cwd)), None, 10)
            .call(FindFilesArgs {
                no_ignore: false,
                offset: None,
                limit: None,
                sort: crate::agent::tools::FindFilesSort::Name,
                mode: crate::agent::tools::FindFilesMode::Regex,
                pattern: r"^find_files\.rs$".to_string(),
                path: None,
            })
            .await
            .unwrap();
        assert!(found.contains("find_files.rs"), "{found}");
    }

    #[tokio::test]
    async fn find_files_external_path_permission_rejects_empty_root_before_asking() {
        let cwd = std::env::current_dir().unwrap();
        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel(1);
        let tool = FindFilesTool::new(Some(standard_permission(&cwd)), Some(ask_tx), 10);

        let result = tool
            .call(FindFilesArgs {
                no_ignore: false,
                offset: None,
                limit: None,
                sort: crate::agent::tools::FindFilesSort::Name,
                mode: crate::agent::tools::FindFilesMode::Regex,
                pattern: "needle".to_string(),
                path: Some(String::new()),
            })
            .await;

        assert!(matches!(
            result,
            Err(ToolError::Msg(ref msg)) if msg == "Search path cannot be empty"
        ));
        assert!(ask_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn find_files_external_path_permission_fails_closed_on_permission_channel_failure() {
        let container = TempDir::new("closed_permission_channel");
        let workspace = container.path().join("workspace");
        let external = container.path().join("external");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let marker = "closed_permission_channel_marker.txt";
        std::fs::write(external.join(marker), "").unwrap();
        let (ask_tx, ask_rx) = tokio::sync::mpsc::channel(1);
        drop(ask_rx);
        let tool = FindFilesTool::new(Some(standard_permission(&workspace)), Some(ask_tx), 10);

        let result = tool
            .call(FindFilesArgs {
                no_ignore: false,
                offset: None,
                limit: None,
                sort: crate::agent::tools::FindFilesSort::Name,
                mode: crate::agent::tools::FindFilesMode::Regex,
                pattern: format!("^{marker}$"),
                path: Some(external.to_string_lossy().into_owned()),
            })
            .await;

        assert!(matches!(
            result,
            Err(ToolError::Msg(ref msg)) if msg == "Permission system unavailable"
        ));
    }

    #[tokio::test]
    async fn reports_exact_remaining_count_when_result_limit_is_hit() {
        let dir = TempDir::new("truncation");
        for index in 0..101 {
            std::fs::write(dir.path().join(format!("match_{index:03}.txt")), "").unwrap();
        }

        let output = FindFilesTool::new(None, None, 100)
            .call(FindFilesArgs {
                no_ignore: false,
                offset: None,
                limit: None,
                sort: crate::agent::tools::FindFilesSort::Name,
                mode: crate::agent::tools::FindFilesMode::Regex,
                pattern: r"^match_\d+\.txt$".to_string(),
                path: Some(dir.path().to_string_lossy().into_owned()),
            })
            .await
            .unwrap();

        assert!(output.contains("truncated after 100 entries"));
        assert!(output.contains("1 additional entries"));
    }

    #[tokio::test]
    async fn pages_across_three_pages_in_stable_order() {
        let dir = TempDir::new("paging");
        for index in 0..25 {
            std::fs::write(dir.path().join(format!("match_{index:03}.txt")), "").unwrap();
        }
        let tool = FindFilesTool::new(None, None, 10);
        let mut seen = Vec::new();
        let mut offset = None;
        for page in 0..3 {
            let output = tool
                .call(FindFilesArgs {
                    offset,
                    limit: None,
                    mode: crate::agent::tools::FindFilesMode::Regex,
                    pattern: r"^match_\d+\.txt$".to_string(),
                    path: Some(dir.path().to_string_lossy().into_owned()),
                    ..Default::default()
                })
                .await
                .unwrap();
            seen.extend(
                output
                    .lines()
                    .filter(|l| l.contains("match_"))
                    .map(str::to_owned),
            );
            if page < 2 {
                let next = (page + 1) * 10;
                assert!(
                    output.contains(&format!("continue with offset={next}")),
                    "{output}"
                );
                offset = Some(next);
            } else {
                assert!(!output.contains("truncated"), "{output}");
            }
        }
        let expected: Vec<String> = (0..25)
            .map(|i| {
                dir.path()
                    .join(format!("match_{i:03}.txt"))
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(seen.len(), 25, "{seen:?}");
        assert!(seen.windows(2).all(|w| w[0] < w[1]));
        let _ = expected;

        let past = tool
            .call(FindFilesArgs {
                offset: Some(99),
                mode: crate::agent::tools::FindFilesMode::Regex,
                pattern: r"^match_\d+\.txt$".to_string(),
                path: Some(dir.path().to_string_lossy().into_owned()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(past.contains("no entries at offset 99"), "{past}");
    }

    #[tokio::test]
    async fn does_not_report_truncation_when_walker_is_exhausted_at_result_limit() {
        let dir = TempDir::new("exact_limit");
        for index in 0..100 {
            std::fs::write(dir.path().join(format!("match_{index:03}.txt")), "").unwrap();
        }

        let output = FindFilesTool::new(None, None, 100)
            .call(FindFilesArgs {
                no_ignore: false,
                offset: None,
                limit: None,
                sort: crate::agent::tools::FindFilesSort::Name,
                mode: crate::agent::tools::FindFilesMode::Regex,
                pattern: r"^match_\d+\.txt$".to_string(),
                path: Some(dir.path().to_string_lossy().into_owned()),
            })
            .await
            .unwrap();

        assert!(output.starts_with("100 files found:\n"));
        assert!(!output.contains("[truncated"));
    }

    #[tokio::test]
    async fn path_glob_matches_nested_and_root_files() {
        let dir = TempDir::new("path_glob");
        std::fs::create_dir_all(dir.path().join("nested")).unwrap();
        std::fs::write(dir.path().join("root.rs"), "").unwrap();
        std::fs::write(dir.path().join("nested").join("child.rs"), "").unwrap();
        std::fs::write(dir.path().join("nested").join("child.txt"), "").unwrap();

        let output = FindFilesTool::new(None, None, 10)
            .call(FindFilesArgs {
                no_ignore: false,
                offset: None,
                limit: None,
                sort: crate::agent::tools::FindFilesSort::Name,
                mode: FindFilesMode::Auto,
                pattern: "**/*.rs".to_string(),
                path: Some(dir.path().to_string_lossy().into_owned()),
            })
            .await
            .unwrap();

        assert!(
            output.contains(dir.path().join("root.rs").to_string_lossy().as_ref()),
            "{output}"
        );
        assert!(
            output.contains(
                dir.path()
                    .join("nested")
                    .join("child.rs")
                    .to_string_lossy()
                    .as_ref()
            ),
            "{output}"
        );
        assert!(!output.contains("child.txt"), "{output}");
    }

    #[tokio::test]
    async fn common_globs_and_explicit_regex_find_the_expected_paths() {
        let dir = TempDir::new("common_globs");
        std::fs::create_dir_all(dir.path().join("src/deep")).unwrap();
        for name in [
            "test_root.rs",
            "src/test_a.rs",
            "src/deep/test_b.rs",
            "src/other.txt",
        ] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        for (pattern, mode, expected) in [
            ("src/*.rs", "auto", vec!["src/test_a.rs"]),
            (
                "test_*.rs",
                "auto",
                vec!["test_root.rs", "src/test_a.rs", "src/deep/test_b.rs"],
            ),
            (
                "*.rs",
                "auto",
                vec!["test_root.rs", "src/test_a.rs", "src/deep/test_b.rs"],
            ),
            (
                r"^test_.*\.rs$",
                "regex",
                vec!["test_root.rs", "src/test_a.rs", "src/deep/test_b.rs"],
            ),
            ("test_*.rs", "regex", vec![]),
            ("test_root.rs", "glob", vec!["test_root.rs"]),
        ] {
            let args = serde_json::from_value(serde_json::json!({
                "pattern": pattern,
                "path": dir.path().to_string_lossy(),
                "mode": mode,
            }))
            .unwrap();
            let output = FindFilesTool::new(None, None, 20).call(args).await.unwrap();
            if expected.is_empty() {
                assert!(output.contains("Interpreted as regex"), "{output}");
            } else {
                assert!(
                    output.starts_with(&format!("{} files found:", expected.len())),
                    "{pattern}: {output}"
                );
                for name in expected {
                    assert!(
                        output.lines().any(|line| line
                            == dir
                                .path()
                                .canonicalize()
                                .unwrap()
                                .join(name)
                                .to_string_lossy()),
                        "{pattern}: missing {name}: {output}"
                    );
                }
            }
        }

        // Omitted mode keeps the existing JSON shape while selecting globs.
        let args = serde_json::from_value(serde_json::json!({
            "pattern": "src/*.rs",
            "path": dir.path().to_string_lossy(),
        }))
        .unwrap();
        let output = FindFilesTool::new(None, None, 20).call(args).await.unwrap();
        assert!(output.starts_with("1 files found:"), "{output}");
        assert!(output.contains("test_a.rs"), "{output}");
    }

    #[tokio::test]
    async fn invalid_patterns_and_no_matches_report_the_interpretation() {
        let dir = TempDir::new("pattern_diagnostics");
        std::fs::write(dir.path().join("aa}"), "").unwrap();
        for (pattern, mode, expected) in [
            ("missing*.rs", FindFilesMode::Auto, "Interpreted as glob"),
            ("^missing$", FindFilesMode::Regex, "Interpreted as regex"),
            ("a{2}}", FindFilesMode::Auto, "1 files found:"),
        ] {
            let output = FindFilesTool::new(None, None, 10)
                .call(FindFilesArgs {
                    no_ignore: false,
                    offset: None,
                    limit: None,
                    sort: crate::agent::tools::FindFilesSort::Name,
                    pattern: pattern.to_string(),
                    path: Some(dir.path().to_string_lossy().into_owned()),
                    mode,
                })
                .await
                .unwrap();
            assert!(output.contains(expected), "{pattern}: {output}");
        }
        for mode in [
            FindFilesMode::Auto,
            FindFilesMode::Glob,
            FindFilesMode::Regex,
        ] {
            let error = FindFilesTool::new(None, None, 10)
                .call(FindFilesArgs {
                    no_ignore: false,
                    offset: None,
                    limit: None,
                    sort: crate::agent::tools::FindFilesSort::Name,
                    pattern: "[".to_string(),
                    path: Some(dir.path().to_string_lossy().into_owned()),
                    mode,
                })
                .await
                .unwrap_err();
            assert!(error.to_string().contains("Invalid"), "{error}");
        }
    }

    #[tokio::test]
    async fn capped_results_are_lexicographically_first_independent_of_walk_order() {
        let dir = TempDir::new("deterministic_cap");
        for name in ["z.txt", "m.txt", "a.txt", "b.txt"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }

        let output = FindFilesTool::new(None, None, 2)
            .call(FindFilesArgs {
                no_ignore: false,
                offset: None,
                limit: None,
                sort: crate::agent::tools::FindFilesSort::Name,
                mode: crate::agent::tools::FindFilesMode::Regex,
                pattern: r"^[a-z]\.txt$".to_string(),
                path: Some(dir.path().to_string_lossy().into_owned()),
            })
            .await
            .unwrap();

        assert!(output.contains("a.txt"), "{output}");
        assert!(output.contains("b.txt"), "{output}");
        assert!(!output.contains("m.txt"), "{output}");
        assert!(!output.contains("z.txt"), "{output}");
        assert!(output.starts_with("4 files found (showing first 2):"));
    }

    /// mini-agent-sx8pj: a zero cap used to panic `limit.clamp(1, cap)` and,
    /// without a limit, page forever with `offset=0`.
    #[tokio::test]
    async fn zero_result_cap_does_not_panic_or_return_an_empty_page() {
        let dir = TempDir::new("zero_cap");
        for name in ["a.txt", "b.txt"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        for limit in [Some(1), None] {
            let output = FindFilesTool::new(None, None, 0)
                .call(FindFilesArgs {
                    no_ignore: false,
                    offset: None,
                    limit,
                    sort: crate::agent::tools::FindFilesSort::Name,
                    mode: crate::agent::tools::FindFilesMode::Regex,
                    pattern: r"\.txt$".to_string(),
                    path: Some(dir.path().to_string_lossy().into_owned()),
                })
                .await
                .unwrap();
            assert!(output.contains("a.txt"), "{output}");
            assert!(!output.contains("offset=0"), "{output}");
        }
    }

    #[tokio::test]
    async fn mtime_sort_retains_newest_paths_with_stable_ties_and_name_default() {
        let directory = crate::tests::OwnedTestDirectory::new("find-files-mtime");
        for (name, seconds) in [
            ("a.txt", 100),
            ("z.txt", 300),
            ("b.txt", 200),
            ("c.txt", 200),
        ] {
            let path = directory.path().join(name);
            std::fs::write(&path, "").unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_times(
                    std::fs::FileTimes::new()
                        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)),
                )
                .unwrap();
        }
        let tool = FindFilesTool::new(None, None, 3);
        let call = |sort: Option<&str>| {
            let mut value =
                serde_json::json!({"pattern":"*.txt", "path":directory.path().to_string_lossy()});
            if let Some(sort) = sort {
                value["sort"] = sort.into();
            }
            serde_json::from_value(value).unwrap()
        };
        let newest = tool.call(call(Some("mtime"))).await.unwrap();
        let paths: Vec<_> = newest
            .lines()
            .filter(|line| line.ends_with(".txt"))
            .collect();
        assert_eq!(
            paths
                .iter()
                .map(|path| Path::new(path).file_name().unwrap().to_str().unwrap())
                .collect::<Vec<_>>(),
            ["z.txt", "b.txt", "c.txt"]
        );
        assert!(
            newest.starts_with("4 files found (showing first 3)"),
            "{newest}"
        );
        let names = tool.call(call(None)).await.unwrap();
        let paths: Vec<_> = names
            .lines()
            .filter(|line| line.ends_with(".txt"))
            .collect();
        assert_eq!(
            paths
                .iter()
                .map(|path| Path::new(path).file_name().unwrap().to_str().unwrap())
                .collect::<Vec<_>>(),
            ["a.txt", "b.txt", "c.txt"]
        );
        assert!(
            serde_json::from_value::<FindFilesArgs>(
                serde_json::json!({"pattern":"*", "sort":"size"})
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn linked_worktree_common_exclude_applies_to_native_discovery() {
        let (_owner, _repo, workspace) = linked_worktree_ignore_fixture();
        let find = FindFilesTool::new(None, None, 100).with_workspace(&workspace);
        let listed = find
            .call(serde_json::from_value(serde_json::json!({"pattern":"*.txt"})).unwrap())
            .await
            .unwrap();
        assert!(
            !listed
                .lines()
                .any(|line| !line.starts_with('[') && line.contains("notes.txt")),
            "{listed}"
        );
        assert!(
            listed.contains("kept.txt") && listed.contains("plain.txt"),
            "{listed}"
        );
        let list =
            crate::agent::tools::ListDirTool::new(None, None, None).with_workspace(&workspace);
        let listed = list
            .call(crate::agent::tools::ListDirArgs::default())
            .await
            .unwrap();
        assert!(
            !listed
                .lines()
                .any(|line| !line.starts_with('[') && line.contains("notes.txt")),
            "{listed}"
        );
        assert!(
            listed.contains("kept.txt") && listed.contains("plain.txt"),
            "{listed}"
        );
        let grep = crate::agent::tools::GrepTool::new(None, None, 100).with_workspace(&workspace);
        let found = grep
            .call(serde_json::from_value(serde_json::json!({"pattern":"fixture-needle"})).unwrap())
            .await
            .unwrap();
        assert!(!found.contains("notes.txt:"), "{found}");
        assert!(
            found.contains("kept.txt:") && found.contains("plain.txt:"),
            "{found}"
        );
        #[cfg(feature = "js")]
        {
            let metadata = crate::fs::checked_path_metadata(&workspace).unwrap();
            let bound = BoundDirectory::open(&workspace, &metadata).unwrap();
            let (entries, _) = bound.list_entries_bounded(100).unwrap();
            assert!(!entries.iter().any(|entry| entry.file_name == "notes.txt"));
            assert!(entries.iter().any(|entry| entry.file_name == "kept.txt"));
        }
        let nested = workspace.join("nested");
        std::fs::create_dir(&nested).unwrap();
        for name in ["notes.txt", "kept.txt", "plain.txt"] {
            std::fs::write(nested.join(name), "fixture-needle\n").unwrap();
        }
        let nested_find = FindFilesTool::new(None, None, 100).with_workspace(&workspace);
        let found = nested_find
            .call(
                serde_json::from_value(serde_json::json!({"pattern":"*.txt", "path":"nested"}))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            !found
                .lines()
                .any(|line| !line.starts_with('[') && line.contains("notes.txt")),
            "{found}"
        );
        assert!(
            found.contains("kept.txt") && found.contains("plain.txt"),
            "{found}"
        );
        let listed = list
            .call(crate::agent::tools::ListDirArgs {
                path: Some("nested".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            !listed
                .lines()
                .any(|line| !line.starts_with('[') && line.contains("notes.txt")),
            "{listed}"
        );
        let found = grep
            .call(
                serde_json::from_value(
                    serde_json::json!({"pattern":"fixture-needle", "path":"nested"}),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        assert!(!found.contains("notes.txt:"), "{found}");
        assert!(
            found.contains("kept.txt:") && found.contains("plain.txt:"),
            "{found}"
        );
        // Git marks this existing gitfile hidden on Windows. Truncate
        // without create so the fixture preserves that attribute.
        std::io::Write::write_all(
            &mut std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(workspace.join(".git"))
                .unwrap(),
            b"invalid gitfile\n",
        )
        .unwrap();
        assert!(
            find.call(
                serde_json::from_value(serde_json::json!({"pattern":"*.txt", "path":"nested"}))
                    .unwrap()
            )
            .await
            .is_err()
        );
        let found = find
            .call(
                serde_json::from_value(
                    serde_json::json!({"pattern":"*.txt", "path":"nested", "no_ignore":true}),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        assert!(found.contains("notes.txt"), "{found}");
        let found = find
            .call(
                serde_json::from_value(serde_json::json!({"pattern":"*.txt", "no_ignore":true}))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            found
                .lines()
                .any(|line| Path::new(line).file_name() == Some(std::ffi::OsStr::new("notes.txt"))),
            "explicit no_ignore failed: {found}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_optional_git_metadata_accepts_missing_paths_and_rejects_corruption() {
        let owner = crate::tests::OwnedTestDirectory::new("windows-optional-git-ignore");
        let workspace = owner.path().canonicalize().unwrap();
        std::fs::write(workspace.join("plain.txt"), "fixture").unwrap();
        let metadata = crate::fs::checked_path_metadata(&workspace).unwrap();
        let bound = BoundDirectory::open(&workspace, &metadata).unwrap();
        // No repository, ordinary repository without commondir/info, then
        // missing optional exclude: each uses the actual relative NT opener.
        assert!(
            root_exclude_matcher(&bound.root, &workspace)
                .unwrap()
                .is_none()
        );
        assert!(
            bound
                .walker()
                .unwrap()
                .any(|entry| entry.file_name == "plain.txt")
        );
        std::fs::create_dir(workspace.join(".git")).unwrap();
        assert!(
            root_exclude_matcher(&bound.root, &workspace)
                .unwrap()
                .is_none()
        );
        std::fs::create_dir(workspace.join(".git/info")).unwrap();
        assert!(
            root_exclude_matcher(&bound.root, &workspace)
                .unwrap()
                .is_none()
        );
        std::fs::write(workspace.join(".git/info/exclude"), "plain.txt\n").unwrap();
        assert!(
            !bound
                .walker()
                .unwrap()
                .any(|entry| entry.file_name == "plain.txt")
        );
        std::fs::write(workspace.join(".git/commondir"), "\0").unwrap();
        assert!(root_exclude_matcher(&bound.root, &workspace).is_err());
        let denied = common_git_directory(
            &workspace.join(".git"),
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
        )
        .unwrap_err();
        assert_eq!(denied.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn invalid_linked_git_metadata_refuses_discovery_before_exposing_entries() {
        for case in [
            "malformed-gitfile",
            "oversized-gitfile",
            "malformed-commondir",
            "oversized-commondir",
            "missing-gitdir",
            "oversized-exclude",
        ] {
            let owner = crate::tests::OwnedTestDirectory::new("invalid-git-ignore-metadata");
            let workspace = owner.path().join("workspace");
            let git_dir = owner.path().join("git-dir");
            std::fs::create_dir_all(&workspace).unwrap();
            std::fs::create_dir_all(git_dir.join("info")).unwrap();
            std::fs::write(workspace.join("notes.txt"), "fixture").unwrap();
            std::fs::write(workspace.join(".gitignore"), "!notes.txt\n").unwrap();
            std::fs::write(
                workspace.join(".git"),
                format!("gitdir: {}\n", git_dir.display()),
            )
            .unwrap();
            match case {
                "malformed-gitfile" => std::fs::write(workspace.join(".git"), "invalid\n").unwrap(),
                "oversized-gitfile" => std::fs::write(
                    workspace.join(".git"),
                    format!("gitdir: {}", "a".repeat(GIT_POINTER_MAX_BYTES as usize)),
                )
                .unwrap(),
                "malformed-commondir" => std::fs::write(git_dir.join("commondir"), "\0").unwrap(),
                "oversized-commondir" => std::fs::write(
                    git_dir.join("commondir"),
                    "a".repeat(GIT_POINTER_MAX_BYTES as usize + 1),
                )
                .unwrap(),
                "missing-gitdir" => {
                    std::fs::write(workspace.join(".git"), "gitdir: missing-directory\n").unwrap()
                }
                "oversized-exclude" => std::fs::File::create(git_dir.join("info/exclude"))
                    .unwrap()
                    .set_len(METADATA_IGNORE_MAX_BYTES + 1)
                    .unwrap(),
                _ => unreachable!(),
            }
            let workspace = workspace.canonicalize().unwrap();
            let metadata = crate::fs::checked_path_metadata(&workspace).unwrap();
            let bound = BoundDirectory::open(&workspace, &metadata).unwrap();
            assert!(bound.walker().is_err(), "{case} allowed a walk");
            assert!(bound.list_entries().is_err(), "{case} allowed a listing");
            let bound = bound.with_include_ignored(true);
            assert!(
                bound.walker().unwrap().any(|entry| entry
                    .path
                    .file_name()
                    .is_some_and(|name| name == "notes.txt")),
                "{case}: no_ignore still parsed metadata"
            );
            let hidden = bound.with_hidden_filter(Some(Arc::new(|path, _| {
                path.file_name().is_some_and(|name| name == "notes.txt")
            })));
            assert!(
                !hidden.walker().unwrap().any(|entry| entry
                    .path
                    .file_name()
                    .is_some_and(|name| name == "notes.txt")),
                "{case}: no_ignore bypassed a read deny"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn linked_git_metadata_rejects_symlink_sources() {
        let (_owner, repo, workspace) = linked_worktree_ignore_fixture();
        let exclude = repo.join(".git/info/exclude");
        std::fs::remove_file(&exclude).unwrap();
        std::os::unix::fs::symlink(workspace.join("plain.txt"), &exclude).unwrap();
        let metadata = crate::fs::checked_path_metadata(&workspace).unwrap();
        let bound = BoundDirectory::open(&workspace, &metadata).unwrap();
        assert!(bound.walker().is_err());
    }

    /// mini-agent-iddn9: the JS directory listing honours `.git/info/exclude`
    /// like list_dir, and `.gitignore` still outranks it.
    #[cfg(feature = "js")]
    #[test]
    fn js_discovery_listing_honours_git_info_exclude() {
        let directory = crate::tests::OwnedTestDirectory::new("find-files-js-exclude");
        std::fs::create_dir_all(directory.path().join(".git/info")).unwrap();
        std::fs::write(
            directory.path().join(".git/info/exclude"),
            "secret.txt\nkept.txt\n",
        )
        .unwrap();
        std::fs::write(directory.path().join(".gitignore"), "!kept.txt\n").unwrap();
        for name in ["secret.txt", "kept.txt", "plain.txt"] {
            std::fs::write(directory.path().join(name), "x").unwrap();
        }
        let metadata = crate::fs::checked_path_metadata(directory.path()).unwrap();
        let bound = BoundDirectory::open(directory.path(), &metadata).unwrap();
        let (entries, _) = bound.list_entries_bounded(100).unwrap();
        let names: Vec<String> = entries
            .iter()
            .map(|entry| entry.file_name.to_string_lossy().into_owned())
            .collect();
        assert!(!names.contains(&"secret.txt".to_string()), "{names:?}");
        assert!(names.contains(&"kept.txt".to_string()), "{names:?}");
        assert!(names.contains(&"plain.txt".to_string()), "{names:?}");
    }

    #[test]
    fn bound_search_entry_budget_counts_ignored_entries_and_releases_the_walk() {
        let directory = crate::tests::OwnedTestDirectory::new("find-files-entry-budget");
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(directory.path().join(name), "").unwrap();
        }
        let metadata = crate::fs::checked_path_metadata(directory.path()).unwrap();
        let bound = BoundDirectory::open(directory.path(), &metadata).unwrap();
        let mut walker = bound
            .walker()
            .unwrap()
            .with_search_limits(2, crate::agent::tools::limits::DEFAULT_SEARCH_MAX_DEPTH);
        assert_eq!(walker.by_ref().count(), 2);
        assert!(walker.work_limit_hit());
        // mini-agent-5efke: the partial result names the next unvisited entry.
        let stop = walker.stop_path().expect("first unsearched path");
        assert_eq!(stop.parent(), Some(directory.path()));
        assert!(
            stop.file_name()
                .is_some_and(|name| name.to_string_lossy().ends_with(".txt"))
        );
        assert!(
            walker.stack.is_empty(),
            "work exhaustion releases directory descriptors"
        );
        let bound = BoundDirectory::open(directory.path(), &metadata)
            .unwrap()
            .with_hidden_filter(Some(Arc::new(|path, _| path.extension().is_some())));
        let mut walker = bound
            .walker()
            .unwrap()
            .with_search_limits(2, crate::agent::tools::limits::DEFAULT_SEARCH_MAX_DEPTH);
        assert_eq!(walker.by_ref().count(), 0);
        assert!(
            walker.work_limit_hit(),
            "hidden entries consume traversal work too"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn file_filter_runs_before_open_and_links_stay_refused() {
        let directory = crate::tests::OwnedTestDirectory::new("find-files-filter-before-open");
        let root = directory.path();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("keep.rs"), "").unwrap();
        std::fs::write(root.join("skip.txt"), "").unwrap();
        std::fs::write(root.join("sub/deep.rs"), "").unwrap();
        // A link whose name passes the filter must still never be yielded,
        // and a linked directory must never be descended into.
        let outside = crate::tests::OwnedTestDirectory::new("find-files-filter-outside");
        std::fs::write(outside.path().join("secret.rs"), "").unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.rs"), root.join("link.rs")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("linked_dir")).unwrap();

        let metadata = crate::fs::checked_path_metadata(root).unwrap();
        let bound = BoundDirectory::open(root, &metadata).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&seen);
        let walker = bound
            .walker()
            .unwrap()
            .with_file_filter(Box::new(move |relative, name| {
                recorder.lock().unwrap().push(relative.to_path_buf());
                name.to_string_lossy().ends_with(".rs")
            }));
        let mut names: Vec<_> = walker
            .map(|entry| {
                entry
                    .path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        assert_eq!(names, ["keep.rs", "sub/deep.rs"]);
        // Links are classified from d_type and never reach the filter.
        let seen = seen.lock().unwrap();
        assert!(seen.iter().all(|path| !path.starts_with("linked_dir")));
        assert!(!seen.iter().any(|path| path == Path::new("link.rs")));
    }

    #[test]
    fn mtime_sort_unavailable_timestamps_sort_last_and_name_ignores_them() {
        let older = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let newer = SystemTime::UNIX_EPOCH + Duration::from_secs(200);
        let mut ranks = [
            find_file_rank(FindFilesSort::Mtime, None, "a".into()),
            find_file_rank(FindFilesSort::Mtime, Some(older), "b".into()),
            find_file_rank(FindFilesSort::Mtime, Some(newer), "c".into()),
        ];
        ranks.sort();
        assert_eq!(ranks.map(|(_, path)| path), ["c", "b", "a"]);
        assert!(
            find_file_rank(FindFilesSort::Name, Some(older), "a".into())
                < find_file_rank(FindFilesSort::Name, Some(newer), "b".into())
        );
    }

    #[test]
    fn bound_walker_stops_once_its_owner_is_cancelled() {
        let directory = crate::tests::OwnedTestDirectory::new("find-files-cancelled-walk");
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(directory.path().join(name), "").unwrap();
        }
        let metadata = crate::fs::checked_path_metadata(directory.path()).unwrap();
        let bound = BoundDirectory::open(directory.path(), &metadata).unwrap();
        let scope = crate::agent::runner::AgentWorkScope::new();
        let cancellation = scope.cancellation_handle();

        let mut live = bound
            .walker()
            .unwrap()
            .with_cancellation(Some(scope.cancellation_handle()));
        assert!(live.next().is_some());
        cancellation.cancel();
        assert!(live.next().is_none());
        assert!(live.cancelled());
        assert!(live.stack.is_empty());

        // A fresh binding: walkers of one binding share its directory handle.
        let bound = BoundDirectory::open(directory.path(), &metadata).unwrap();
        let mut uncancellable = bound.walker().unwrap().with_cancellation(None);
        assert_eq!(uncancellable.by_ref().count(), 3);
        assert!(!uncancellable.cancelled());
    }

    #[test]
    fn bound_search_depth_limit_skips_deep_descendants_and_preserves_siblings() {
        let directory = crate::tests::OwnedTestDirectory::new("find-files-depth-budget");
        std::fs::create_dir_all(directory.path().join("one/two/three")).unwrap();
        for relative in ["root.txt", "one/visible.txt", "one/two/deep.txt"] {
            std::fs::write(directory.path().join(relative), "").unwrap();
        }
        let metadata = crate::fs::checked_path_metadata(directory.path()).unwrap();
        let bound = BoundDirectory::open(directory.path(), &metadata).unwrap();
        let mut walker = bound.walker().unwrap().with_search_limits(100, 2);
        let mut names: Vec<_> = walker.by_ref().map(|file| file.file_name).collect();
        names.sort();
        assert_eq!(
            names,
            [OsString::from("root.txt"), OsString::from("visible.txt")]
        );
        assert!(walker.work_limit_hit());
        assert_eq!(
            walker.stop_path(),
            Some(directory.path().join("one/two").as_path())
        );
        assert!(walker.stack.is_empty());
    }

    #[test]
    fn walker_allocations_scale_with_matches_not_entries() {
        let directory = TempDir::new("walker_alloc_budget");
        let entries = 1000;
        for index in 0..entries {
            std::fs::write(directory.path().join(format!("skip_{index}.dat")), "").unwrap();
        }
        for index in 0..3 {
            std::fs::write(directory.path().join(format!("keep_{index}.txt")), "").unwrap();
        }
        let metadata = crate::fs::checked_path_metadata(directory.path()).unwrap();
        let bound = BoundDirectory::open(directory.path(), &metadata).unwrap();
        let walker = bound
            .walker()
            .unwrap()
            .with_file_filter(Box::new(|_, name| name.to_string_lossy().ends_with(".txt")));
        let (kept, allocations, _) = crate::tests::alloc_counter::measure(|| walker.count());
        assert_eq!(kept, 3);
        // One name per directory entry is unavoidable; the two per-entry path
        // buffers must not be allocated for filtered entries.
        assert!(
            allocations < entries * 3 / 2,
            "{allocations} allocations for {entries} filtered entries"
        );
    }

    #[cfg(unix)]
    #[allow(unsafe_code)]
    #[test]
    fn ancestor_ignore_fifo_never_waits_for_a_writer() {
        use std::os::unix::fs::OpenOptionsExt;
        let owner = crate::tests::OwnedTestDirectory::new("parent-ignore-fifo");
        let workspace = owner.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::write(workspace.join("plain.txt"), "fixture").unwrap();
        let fifo = owner.path().join(".gitignore");
        let cpath = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: cpath is an owned valid NUL-terminated fixture pathname.
        assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
        let workspace = workspace.canonicalize().unwrap();
        let metadata = crate::fs::checked_path_metadata(&workspace).unwrap();
        let bound = BoundDirectory::open(&workspace, &metadata).unwrap();
        let (started, start) = std::sync::mpsc::channel();
        let (finished, finish) = std::sync::mpsc::channel();
        let job = std::thread::spawn(move || {
            started.send(()).unwrap();
            finished.send(bound.walker().is_ok()).unwrap();
        });
        start.recv_timeout(Duration::from_secs(5)).unwrap();
        let observed = finish.recv_timeout(Duration::from_secs(2));
        if observed.is_err() {
            // Always release the controlled reader before any failure assertion.
            let release = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo)
                .unwrap();
            finish.recv_timeout(Duration::from_secs(5)).unwrap();
            drop(release);
        }
        job.join().unwrap();
        assert!(observed.is_ok(), "ancestor ignore FIFO waited for a writer");
        assert!(
            observed.unwrap(),
            "invalid optional parent source should be skipped"
        );
    }

    #[cfg(unix)]
    #[test]
    fn ancestor_ignore_accepts_execute_only_parent_and_symlinked_dotfile() {
        use std::os::unix::fs::PermissionsExt;
        let owner = crate::tests::OwnedTestDirectory::new("ignore-search-only-parent");
        let parent = owner.path().join("parent");
        let workspace = parent.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(parent.join("patterns"), "notes.txt\n").unwrap();
        std::os::unix::fs::symlink("patterns", parent.join(".gitignore")).unwrap();
        std::fs::write(workspace.join("notes.txt"), "hidden").unwrap();
        std::fs::write(workspace.join("plain.txt"), "public").unwrap();
        struct Restore(PathBuf);
        impl Drop for Restore {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
            }
        }
        let _restore = Restore(parent.clone());
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o111)).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let metadata = crate::fs::checked_path_metadata(&workspace).unwrap();
        let bound = BoundDirectory::open(&workspace, &metadata).unwrap();
        let names: Vec<_> = bound
            .walker()
            .unwrap()
            .map(|entry| entry.file_name)
            .collect();
        assert!(!names.iter().any(|name| name == "notes.txt"), "{names:?}");
        assert!(names.iter().any(|name| name == "plain.txt"), "{names:?}");
    }

    #[test]
    fn ignore_matcher_survives_non_utf8_bytes_and_rejects_oversized_files() {
        let container = TempDir::new("ignore_matcher_bytes");
        let root = container.path();
        let latin1 = root.join("latin1.ignore");
        std::fs::write(&latin1, b"# caf\xe9\nbuild.out\n").unwrap();
        let matcher =
            ignore_matcher(File::open(&latin1).unwrap(), root, latin1.clone()).expect("matcher");
        assert!(matcher.matched(root.join("build.out"), false).is_ignore());

        let huge = root.join("huge.ignore");
        std::fs::File::create(&huge)
            .unwrap()
            .set_len(METADATA_IGNORE_MAX_BYTES + 1)
            .unwrap();
        assert!(ignore_matcher(File::open(&huge).unwrap(), root, huge.clone()).is_none());
    }

    #[test]
    fn parent_ignore_matchers_are_cached_and_invalidated_by_source_changes() {
        let container = TempDir::new("parent_ignore_cache");
        let workspace = container.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let ignore = container.path().join(".gitignore");
        std::fs::write(&ignore, "first.txt\n").unwrap();

        let first = parent_ignore_matchers(&workspace).unwrap();
        let cached = parent_ignore_matchers(&workspace).unwrap();
        assert!(Arc::ptr_eq(&first, &cached));

        std::fs::write(&ignore, "different-length-name.txt\n").unwrap();
        let refreshed = parent_ignore_matchers(&workspace).unwrap();
        assert!(!Arc::ptr_eq(&cached, &refreshed));
    }

    #[test]
    fn global_ignore_matchers_are_cached_until_a_config_or_the_environment_changes() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let container = TempDir::new("global_ignore_cache");
        let root = container.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let config = container.path().join("gitconfig");
        let excludes = container.path().join("global_ignore");
        std::fs::write(&config, "[core]\n\texcludesfile = x\n").unwrap();
        std::fs::write(&excludes, "one.txt\n").unwrap();
        let cache = GlobalIgnoreCache::default();
        let builds = AtomicUsize::new(0);
        let call = |env: Vec<Option<std::ffi::OsString>>| {
            global_ignore_cached(
                &cache,
                &root,
                env,
                vec![config.clone()],
                || Some(excludes.clone()),
                || {
                    builds.fetch_add(1, Ordering::SeqCst);
                    Arc::from(Vec::new())
                },
            )
        };
        let first = call(vec![None]);
        let second = call(vec![None]);
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(
            builds.load(Ordering::SeqCst),
            1,
            "warm call must not rebuild"
        );

        std::fs::write(&excludes, "different-length.txt\n").unwrap();
        let third = call(vec![None]);
        assert!(!Arc::ptr_eq(&second, &third));
        assert_eq!(builds.load(Ordering::SeqCst), 2);

        std::fs::write(&config, "[core]\n\texcludesfile = other-path\n").unwrap();
        call(vec![None]);
        assert_eq!(builds.load(Ordering::SeqCst), 3);

        call(vec![Some("elsewhere".into())]);
        assert_eq!(
            builds.load(Ordering::SeqCst),
            4,
            "environment change rebuilds"
        );
    }

    #[test]
    fn nested_ignore_whitelist_overrides_parent_matcher_without_cloning_chain() {
        let dir = TempDir::new("ignore_chain_precedence");
        let nested = dir.path().join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(dir.path().join(".gitignore"), "*.txt\n").unwrap();
        std::fs::write(nested.join(".gitignore"), "!keep.txt\n").unwrap();
        std::fs::write(nested.join("keep.txt"), "visible").unwrap();
        std::fs::write(nested.join("drop.txt"), "hidden").unwrap();

        let metadata = crate::fs::checked_path_metadata(dir.path()).unwrap();
        let bound = BoundDirectory::open(dir.path(), &metadata).unwrap();
        let names: Vec<_> = bound
            .walker()
            .unwrap()
            .map(|entry| entry.file_name.to_string_lossy().into_owned())
            .collect();

        assert!(names.iter().any(|name| name == "keep.txt"));
        assert!(!names.iter().any(|name| name == "drop.txt"));
    }

    // mini-agent-06im2: names of paths denied to `read` or `find_files` are
    // not enumerated, for workspace-bound, absolute and external roots.
    #[tokio::test]
    async fn find_files_omits_denied_paths() {
        let container = TempDir::new("denied-paths");
        let container_path = container.path().canonicalize().unwrap();
        let workspace = container_path.join("workspace");
        let external = container_path.join("external");
        for root in [&workspace, &external] {
            std::fs::create_dir_all(root.join("config/secrets")).unwrap();
            std::fs::create_dir_all(root.join("private")).unwrap();
            std::fs::write(root.join("config/secrets/key.txt"), "").unwrap();
            std::fs::write(root.join("config/app.txt"), "").unwrap();
            std::fs::write(root.join("private/plan.txt"), "").unwrap();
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
            find_files: Some(ToolPerm::Granular(
                [
                    ("private".to_string(), Action::Deny),
                    (format!("{}/private", external.display()), Action::Deny),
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
        let permission = Arc::new(Mutex::new(
            PermissionChecker::new(
                &PermissionConfigs::from(config),
                SecurityMode::Standard,
                Some(workspace.clone()),
                None,
            )
            .expect("valid permission test configuration"),
        ));
        let tool = FindFilesTool::new(Some(permission), None, 50).with_workspace(&workspace);
        let workspace_absolute = workspace.to_string_lossy().into_owned();
        let external_absolute = external.to_string_lossy().into_owned();
        for path in [
            None,
            Some(workspace_absolute.as_str()),
            Some(external_absolute.as_str()),
        ] {
            let listing = tool
                .call(FindFilesArgs {
                    no_ignore: false,
                    offset: None,
                    limit: None,
                    sort: crate::agent::tools::FindFilesSort::Name,
                    mode: crate::agent::tools::FindFilesMode::Regex,
                    pattern: r"\.txt$".to_string(),
                    path: path.map(str::to_string),
                })
                .await
                .unwrap();
            assert!(listing.contains("app.txt"), "{path:?}: {listing}");
            assert!(listing.starts_with("1 files found"), "{path:?}: {listing}");
            assert!(!listing.contains("key.txt"), "{path:?}: {listing}");
            assert!(!listing.contains("plan.txt"), "{path:?}: {listing}");
        }
    }

    // mini-agent-10dje: a regular file as `path` gets an actionable error.
    #[tokio::test]
    async fn file_path_reports_a_clear_not_a_directory_error() {
        let directory = TempDir::new("file-path");
        let root = directory.path().canonicalize().unwrap();
        std::fs::write(root.join("notes.txt"), "notes").unwrap();
        let absolute = root.join("notes.txt").to_string_lossy().into_owned();
        for (tool, path) in [
            (
                FindFilesTool::new(None, None, 10).with_workspace(&root),
                "notes.txt",
            ),
            (FindFilesTool::new(None, None, 10), absolute.as_str()),
        ] {
            let error = tool
                .call(FindFilesArgs {
                    no_ignore: false,
                    offset: None,
                    limit: None,
                    pattern: "*".to_string(),
                    path: Some(path.to_string()),
                    mode: Default::default(),
                    sort: Default::default(),
                })
                .await
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("find_files: ") && error.contains("is a file, not a directory"),
                "{path}: {error}"
            );
            assert!(!error.contains("os error"), "{path}: {error}");
        }
    }
}
