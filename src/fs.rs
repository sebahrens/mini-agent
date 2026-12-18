use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

#[cfg(windows)]
use std::sync::atomic::AtomicBool;

mod private;

#[cfg(unix)]
pub(crate) use private::current_uid as private_current_uid;

#[cfg(all(test, unix))]
pub(crate) use private::with_open_test_hook as with_private_open_test_hook;

#[cfg(all(test, unix))]
pub(crate) use private::atomic_write_with_failure as private_atomic_write_with_failure_sync;
#[cfg(windows)]
pub(crate) use private::create_directory_exclusive as create_private_directory_exclusive;
#[cfg(all(test, windows))]
pub(crate) use private::dacl_sddl as private_dacl_sddl;
pub(crate) use private::validate_directory_checked as validate_private_directory;
pub(crate) use private::{
    PrivateFileAccess, atomic_create as private_atomic_create_sync,
    atomic_write as private_atomic_write_sync, ensure_directory as ensure_private_directory,
    open_checked as open_private_file_checked, open_existing as open_private_file,
    validate_checked as validate_private_file,
};

// Export destinations are chosen by the operator, not application state; only
// the learned-skill distiller writes to one today.
#[cfg(feature = "skills")]
pub(crate) use private::{
    atomic_create_export as private_atomic_create_export_sync,
    ensure_export_directory as ensure_export_parent_directory,
};

#[cfg(any(windows, test))]
const WINDOWS_LOCK_RETRY_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(750);
#[cfg(any(windows, test))]
const WINDOWS_LOCK_RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_millis(10);

#[cfg(any(windows, test))]
fn is_windows_lock_violation(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32 | 33))
}

/// Retry one already-prepared Windows publication without reopening either
/// path. The first attempt is always made; cancellation and the deadline gate
/// only subsequent attempts after a confirmed sharing/lock violation.
#[cfg(windows)]
pub(crate) fn retry_windows_lock_violation<T>(
    operation: impl FnMut() -> std::io::Result<T>,
    cancellation_requested: impl Fn() -> bool,
) -> std::io::Result<T> {
    retry_windows_lock_violation_with(
        operation,
        cancellation_requested,
        std::time::Instant::now,
        std::thread::sleep,
    )
}

#[cfg(any(windows, test))]
pub(crate) fn retry_windows_lock_violation_with<T>(
    mut operation: impl FnMut() -> std::io::Result<T>,
    cancellation_requested: impl Fn() -> bool,
    now: impl Fn() -> std::time::Instant,
    sleep: impl Fn(std::time::Duration),
) -> std::io::Result<T> {
    let deadline = now() + WINDOWS_LOCK_RETRY_TIMEOUT;
    let mut retry_error = None;
    loop {
        if let Some(error) = retry_error.take() {
            if cancellation_requested() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "atomic write cancelled during publication retry",
                ));
            }
            let remaining = deadline.saturating_duration_since(now());
            if remaining.is_zero() {
                return Err(error);
            }
            sleep(WINDOWS_LOCK_RETRY_BACKOFF.min(remaining));
            let cancelled = cancellation_requested();
            if cancelled || now() >= deadline {
                return if cancelled {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "atomic write cancelled during publication retry",
                    ))
                } else {
                    Err(error)
                };
            }
        }
        match operation() {
            Ok(value) => return Ok(value),
            Err(error) if is_windows_lock_violation(&error) => retry_error = Some(error),
            Err(error) => return Err(error),
        }
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub(crate) unsafe fn linux_renameat2(
    old_directory: libc::c_int,
    old_path: *const libc::c_char,
    new_directory: libc::c_int,
    new_path: *const libc::c_char,
    flags: libc::c_uint,
) -> libc::c_int {
    // Call the kernel directly: glibc exports renameat2, but musl does not
    // provide that symbol even though Linux supports the syscall.
    unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            old_directory,
            old_path,
            new_directory,
            new_path,
            flags,
        ) as libc::c_int
    }
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WindowsFileIdentity {
    pub(crate) volume_serial_number: u64,
    pub(crate) file_id: [u8; 16],
}

#[cfg(all(target_os = "macos", feature = "js"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MacOsFileIdentity {
    pub(crate) volume_uuid: [u8; 16],
    pub(crate) file_id: u64,
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct MacOsAttrList {
    bitmap_count: u16,
    reserved: u16,
    common_attributes: u32,
    volume_attributes: u32,
    directory_attributes: u32,
    file_attributes: u32,
    fork_attributes: u32,
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MacOsRealFileIdentity {
    filesystem: [i32; 2],
    object_type: u32,
    file_id: u64,
}

#[cfg(target_os = "macos")]
fn macos_real_file_identity_attributes() -> MacOsAttrList {
    const ATTRIBUTE_BITMAP_COUNT: u16 = 5;
    MacOsAttrList {
        bitmap_count: ATTRIBUTE_BITMAP_COUNT,
        reserved: 0,
        common_attributes: libc::ATTR_CMN_FSID | libc::ATTR_CMN_OBJTYPE | libc::ATTR_CMN_FILEID,
        volume_attributes: 0,
        directory_attributes: 0,
        file_attributes: 0,
        fork_attributes: 0,
    }
}

#[cfg(target_os = "macos")]
fn parse_macos_real_file_identity(buffer: &[u8]) -> std::io::Result<MacOsRealFileIdentity> {
    const LENGTH_SIZE: usize = size_of::<u32>();
    const FSID_SIZE: usize = size_of::<libc::fsid_t>();
    const OBJECT_TYPE_SIZE: usize = size_of::<u32>();
    const FILE_ID_SIZE: usize = size_of::<u64>();
    const EXPECTED_SIZE: usize = LENGTH_SIZE + FSID_SIZE + OBJECT_TYPE_SIZE + FILE_ID_SIZE;
    if FSID_SIZE != size_of::<[i32; 2]>()
        || buffer.len() != EXPECTED_SIZE
        || u32::from_ne_bytes(buffer[..LENGTH_SIZE].try_into().unwrap()) as usize != EXPECTED_SIZE
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "macOS returned an invalid real file-identity attribute size",
        ));
    }
    let fsid_end = LENGTH_SIZE + FSID_SIZE;
    let object_type_end = fsid_end + OBJECT_TYPE_SIZE;
    let filesystem = [
        i32::from_ne_bytes(buffer[LENGTH_SIZE..LENGTH_SIZE + 4].try_into().unwrap()),
        i32::from_ne_bytes(buffer[LENGTH_SIZE + 4..fsid_end].try_into().unwrap()),
    ];
    let object_type = u32::from_ne_bytes(buffer[fsid_end..object_type_end].try_into().unwrap());
    let file_id = u64::from_ne_bytes(buffer[object_type_end..].try_into().unwrap());
    if filesystem == [0; 2] || file_id == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "the filesystem does not expose a stable real file identity",
        ));
    }
    Ok(MacOsRealFileIdentity {
        filesystem,
        object_type,
        file_id,
    })
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_real_file_identity<T>(file: &T) -> std::io::Result<MacOsRealFileIdentity>
where
    T: std::os::fd::AsRawFd,
{
    const BUFFER_SIZE: usize =
        size_of::<u32>() + size_of::<libc::fsid_t>() + size_of::<u32>() + size_of::<u64>();
    let mut attributes = macos_real_file_identity_attributes();
    let mut buffer = [0u8; BUFFER_SIZE];
    // SAFETY: `file` owns a live descriptor and both buffers remain valid for
    // the synchronous call. RETURN_REALDEV removes volume-group/firmlink aliases.
    if unsafe {
        libc::fgetattrlist(
            file.as_raw_fd(),
            (&mut attributes as *mut MacOsAttrList).cast(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            libc::FSOPT_RETURN_REALDEV,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error());
    }
    parse_macos_real_file_identity(&buffer)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_real_file_identity_at<T>(
    directory: &T,
    name: &std::ffi::CStr,
) -> std::io::Result<MacOsRealFileIdentity>
where
    T: std::os::fd::AsRawFd,
{
    const BUFFER_SIZE: usize =
        size_of::<u32>() + size_of::<libc::fsid_t>() + size_of::<u32>() + size_of::<u64>();
    let mut attributes = macos_real_file_identity_attributes();
    let mut buffer = [0u8; BUFFER_SIZE];
    // SAFETY: the retained directory descriptor and C string remain live and
    // both buffers have the exact fixed layout requested for this call.
    if unsafe {
        libc::getattrlistat(
            directory.as_raw_fd(),
            name.as_ptr(),
            (&mut attributes as *mut MacOsAttrList).cast(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            (libc::FSOPT_NOFOLLOW | libc::FSOPT_RETURN_REALDEV).into(),
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error());
    }
    parse_macos_real_file_identity(&buffer)
}

#[cfg(all(target_os = "macos", feature = "js"))]
#[allow(unsafe_code)]
fn macos_common_attribute<T, const N: usize>(
    file: &T,
    common_attributes: u32,
) -> std::io::Result<[u8; N]>
where
    T: std::os::fd::AsRawFd,
{
    use std::ffi::c_void;

    unsafe extern "C" {
        fn fgetattrlist(
            descriptor: std::ffi::c_int,
            attributes: *const c_void,
            buffer: *mut c_void,
            buffer_size: usize,
            options: std::ffi::c_uint,
        ) -> std::ffi::c_int;
    }

    const ATTRIBUTE_BITMAP_COUNT: u16 = 5;
    let attributes = MacOsAttrList {
        bitmap_count: ATTRIBUTE_BITMAP_COUNT,
        reserved: 0,
        common_attributes,
        volume_attributes: 0,
        directory_attributes: 0,
        file_attributes: 0,
        fork_attributes: 0,
    };
    let mut buffer = vec![0u8; size_of::<u32>() + N];
    // SAFETY: `file` owns a live descriptor, both pointers reference initialized
    // storage of the supplied sizes, and `fgetattrlist` does not retain them.
    if unsafe {
        fgetattrlist(
            file.as_raw_fd(),
            (&attributes as *const MacOsAttrList).cast(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            0,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let returned_size = u32::from_ne_bytes(buffer[..size_of::<u32>()].try_into().unwrap());
    if returned_size as usize != buffer.len() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "macOS returned an invalid file-identity attribute size",
        ));
    }
    Ok(buffer[size_of::<u32>()..].try_into().unwrap())
}

#[cfg(all(target_os = "macos", feature = "js"))]
#[allow(unsafe_code)]
fn macos_volume_uuid<T>(file: &T) -> std::io::Result<[u8; 16]>
where
    T: std::os::fd::AsRawFd,
{
    use std::ffi::{c_char, c_void};

    unsafe extern "C" {
        fn getattrlist(
            path: *const c_char,
            attributes: *const c_void,
            buffer: *mut c_void,
            buffer_size: usize,
            options: std::ffi::c_uint,
        ) -> std::ffi::c_int;
    }

    const ATTRIBUTE_BITMAP_COUNT: u16 = 5;
    const ATTR_VOL_UUID: u32 = 0x0004_0000;
    const ATTR_VOL_INFO: u32 = 0x8000_0000;
    let mut filesystem = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: the descriptor remains live and `filesystem` points to writable
    // storage of the exact structure expected by fstatfs.
    if unsafe { libc::fstatfs(file.as_raw_fd(), filesystem.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: successful fstatfs initialized the complete structure, including
    // its NUL-terminated mounted-on path.
    let filesystem = unsafe { filesystem.assume_init() };
    if !filesystem.f_mntonname.contains(&0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "macOS returned an unterminated volume mount path",
        ));
    }
    let attributes = MacOsAttrList {
        bitmap_count: ATTRIBUTE_BITMAP_COUNT,
        reserved: 0,
        common_attributes: 0,
        volume_attributes: ATTR_VOL_INFO | ATTR_VOL_UUID,
        directory_attributes: 0,
        file_attributes: 0,
        fork_attributes: 0,
    };
    let mut buffer = [0u8; size_of::<u32>() + 16];
    // Darwin requires volume attributes to be requested against the mounted
    // volume's root. The mount path comes from the already-open descriptor,
    // and the returned UUID is paired with that descriptor's file ID below.
    // SAFETY: both buffers remain live for the synchronous call and the mount
    // path is the NUL-terminated array returned by fstatfs.
    if unsafe {
        getattrlist(
            filesystem.f_mntonname.as_ptr(),
            (&attributes as *const MacOsAttrList).cast(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            0,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let returned_size = u32::from_ne_bytes(buffer[..size_of::<u32>()].try_into().unwrap());
    if returned_size as usize != buffer.len() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "macOS returned an invalid volume-identity attribute size",
        ));
    }
    Ok(buffer[size_of::<u32>()..].try_into().unwrap())
}

#[cfg(all(target_os = "macos", feature = "js"))]
pub(crate) fn macos_file_identity<T>(file: &T) -> std::io::Result<MacOsFileIdentity>
where
    T: std::os::fd::AsRawFd,
{
    const ATTR_CMN_FILEID: u32 = 0x0200_0000;
    let volume_uuid = macos_volume_uuid(file)?;
    let file_id = u64::from_ne_bytes(macos_common_attribute(file, ATTR_CMN_FILEID)?);
    if volume_uuid == [0; 16] || file_id == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "the filesystem does not expose a stable volume and file identity",
        ));
    }
    Ok(MacOsFileIdentity {
        volume_uuid,
        file_id,
    })
}

#[cfg(windows)]
fn validated_windows_file_identity(
    volume_serial_number: u64,
    file_id: [u8; 16],
) -> std::io::Result<WindowsFileIdentity> {
    if file_id == [0; 16] {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "the filesystem does not expose a stable 128-bit file identity",
        ));
    }
    Ok(WindowsFileIdentity {
        volume_serial_number,
        file_id,
    })
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn windows_file_identity<T>(file: &T) -> std::io::Result<WindowsFileIdentity>
where
    T: std::os::windows::io::AsRawHandle,
{
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };

    let mut information = FILE_ID_INFO::default();
    // SAFETY: `file` owns a live Windows handle for the duration of the call and
    // `information` points to initialized, writable storage of the required type.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle().cast(),
            FileIdInfo,
            (&mut information as *mut FILE_ID_INFO).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    validated_windows_file_identity(
        information.VolumeSerialNumber,
        information.FileId.Identifier,
    )
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn windows_file_link_count<T>(file: &T) -> std::io::Result<u32>
where
    T: std::os::windows::io::AsRawHandle,
{
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_STANDARD_INFO, FileStandardInfo, GetFileInformationByHandleEx,
    };

    let mut information = FILE_STANDARD_INFO::default();
    // SAFETY: `file` owns a live Windows handle for the duration of the call and
    // `information` points to initialized, writable storage of the required type.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle().cast(),
            FileStandardInfo,
            (&mut information as *mut FILE_STANDARD_INFO).cast(),
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(information.NumberOfLinks)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FileIdentity {
    #[cfg(all(unix, not(target_os = "macos")))]
    Unix { device: u64, inode: u64 },
    #[cfg(target_os = "macos")]
    MacOs { filesystem: [i32; 2], inode: u64 },
    #[cfg(windows)]
    Windows {
        volume_serial_number: u64,
        file_id: [u8; 16],
    },
}

#[derive(Debug, Clone)]
pub(crate) struct CheckedMetadata {
    metadata: std::fs::Metadata,
    identity: FileIdentity,
    // Keeping this handle alive prevents the approved object's identity from
    // being recycled while a permission prompt or asynchronous operation is
    // outstanding.
    handle: Arc<std::fs::File>,
}

impl FileIdentity {
    /// Fixed-size digest of the physical identity; not a capability.
    pub(crate) fn fingerprint(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(b"mini-agent.physical-file-identity.v1\0");
        match *self {
            #[cfg(all(unix, not(target_os = "macos")))]
            FileIdentity::Unix { device, inode } => {
                hash.update(b"unix\0");
                hash.update(device.to_le_bytes());
                hash.update(inode.to_le_bytes());
            }
            #[cfg(target_os = "macos")]
            FileIdentity::MacOs { filesystem, inode } => {
                hash.update(b"macos\0");
                for component in filesystem {
                    hash.update(component.to_le_bytes());
                }
                hash.update(inode.to_le_bytes());
            }
            #[cfg(windows)]
            FileIdentity::Windows {
                volume_serial_number,
                file_id,
            } => {
                hash.update(b"windows\0");
                hash.update(volume_serial_number.to_le_bytes());
                hash.update(file_id);
            }
        }
        hash.finalize().into()
    }
}

impl std::ops::Deref for CheckedMetadata {
    type Target = std::fs::Metadata;

    fn deref(&self) -> &Self::Target {
        &self.metadata
    }
}

impl CheckedMetadata {
    /// Fixed-size compatibility data from the retained physical identity.
    /// This digest is not a file capability and cannot reopen or authorize it.
    pub(crate) fn identity_fingerprint(&self) -> [u8; 32] {
        self.identity.fingerprint()
    }

    /// The physical identity alone, without the retained descriptor.
    pub(crate) fn identity(&self) -> FileIdentity {
        self.identity
    }

    /// The retained descriptor for the approved object. Only callers that know
    /// the handle was opened readable may read through it; `checked_path_metadata`
    /// uses `O_PATH` on Linux.
    pub(crate) fn handle(&self) -> &std::fs::File {
        &self.handle
    }
}

/// Physical identity of an open file, from the descriptor alone (fstat, plus
/// the real-device query on macOS and the file-id query on Windows).
fn file_identity_of(
    file: &std::fs::File,
    metadata: &std::fs::Metadata,
) -> std::io::Result<FileIdentity> {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = file;
        Ok(FileIdentity::Unix {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
    #[cfg(target_os = "macos")]
    {
        let _ = metadata;
        let identity = macos_real_file_identity(file)?;
        Ok(FileIdentity::MacOs {
            filesystem: identity.filesystem,
            inode: identity.file_id,
        })
    }
    #[cfg(windows)]
    {
        let _ = metadata;
        let identity = windows_file_identity(file)?;
        Ok(FileIdentity::Windows {
            volume_serial_number: identity.volume_serial_number,
            file_id: identity.file_id,
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (file, metadata);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "stable file identity is unavailable on this platform",
        ))
    }
}

/// Metadata and physical identity of an already-open file without duplicating
/// or retaining its descriptor. Use when only a comparison is needed.
pub(crate) fn file_identity(
    file: &std::fs::File,
) -> std::io::Result<(std::fs::Metadata, FileIdentity)> {
    let metadata = file.metadata()?;
    let identity = file_identity_of(file, &metadata)?;
    Ok((metadata, identity))
}

fn checked_owned_file(
    file: std::fs::File,
    metadata: std::fs::Metadata,
) -> std::io::Result<CheckedMetadata> {
    let identity = file_identity_of(&file, &metadata)?;
    Ok(CheckedMetadata {
        metadata,
        identity,
        handle: Arc::new(file),
    })
}

#[allow(unsafe_code)]
pub(crate) fn checked_path_metadata(path: &Path) -> std::io::Result<CheckedMetadata> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::fd::FromRawFd;
        use std::os::unix::ffi::OsStrExt;

        let path_bytes = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL")
        })?;
        #[cfg(target_os = "linux")]
        let flags = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        #[cfg(target_os = "macos")]
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
        // SAFETY: `path_bytes` is NUL-terminated and a successful descriptor
        // is immediately transferred into an owned `File`.
        let descriptor = unsafe { libc::open(path_bytes.as_ptr(), flags) };
        if descriptor < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `open` returned a new owned descriptor.
        let file = unsafe { std::fs::File::from_raw_fd(descriptor) };
        let metadata = file.metadata()?;
        checked_owned_file(file, metadata)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };

        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let file = std::fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let metadata = file.metadata()?;
        checked_owned_file(file, metadata)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "stable file identity is unavailable on this platform",
        ))
    }
}

pub(crate) fn checked_file_metadata(file: &std::fs::File) -> std::io::Result<CheckedMetadata> {
    let file = file.try_clone()?;
    let metadata = file.metadata()?;
    checked_owned_file(file, metadata)
}

pub(crate) async fn checked_tokio_file_metadata(
    file: &tokio::fs::File,
) -> std::io::Result<CheckedMetadata> {
    let metadata = file.metadata().await?;
    let file = file.try_clone().await?.into_std().await;
    #[cfg(windows)]
    {
        return tokio::task::spawn_blocking(move || checked_owned_file(file, metadata))
            .await
            .map_err(std::io::Error::other)?;
    }
    #[cfg(not(windows))]
    {
        checked_owned_file(file, metadata)
    }
}

/// Digest of the exact bytes a caller read before computing a replacement.
///
/// Inode identity cannot detect an in-place rewrite of the same file, so a
/// guarded replacement carries this snapshot from the read that produced the
/// new contents and refuses to publish over anything else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContentDigest {
    len: u64,
    hash: [u8; 32],
}

impl ContentDigest {
    /// Lowercase SHA-256 hex, identical to hashing the same bytes directly.
    pub(crate) fn hex(&self) -> String {
        crate::hex::encode_lower(self.hash)
    }

    pub(crate) fn of(bytes: &[u8]) -> Self {
        use sha2::Digest;

        let mut hasher = sha2::Sha256::new();
        hasher.update(bytes);
        Self {
            len: bytes.len() as u64,
            hash: hasher.finalize().into(),
        }
    }

    /// Digest of everything `file` yields, streamed so the contents are never
    /// held in memory.
    #[cfg(feature = "subagents")]
    pub(crate) fn of_reader(file: &mut impl std::io::Read) -> std::io::Result<Self> {
        use sha2::Digest;

        let mut hasher = sha2::Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut len: u64 = 0;
        loop {
            match file.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    len += read as u64;
                    hasher.update(&buffer[..read]);
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(Self {
            len,
            hash: hasher.finalize().into(),
        })
    }

    /// Whether `file` still holds exactly the snapshotted bytes.
    ///
    /// Reading is bounded by the snapshot length plus one byte, so a file that
    /// grew since the read is rejected without allocating its new contents.
    pub(crate) fn matches_reader(&self, file: &mut impl std::io::Read) -> std::io::Result<bool> {
        use sha2::Digest;

        let mut hasher = sha2::Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut seen: u64 = 0;
        loop {
            let remaining = self.len.saturating_sub(seen);
            let limit = remaining.saturating_add(1).min(buffer.len() as u64) as usize;
            let read = match file.read(&mut buffer[..limit]) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            if read as u64 > remaining {
                return Ok(false);
            }
            seen += read as u64;
            hasher.update(&buffer[..read]);
        }
        if seen != self.len {
            return Ok(false);
        }
        let hash: [u8; 32] = hasher.finalize().into();
        Ok(hash == self.hash)
    }

    /// Whether the regular file behind `file` still holds the snapshotted
    /// bytes. The descriptor is read from its start without disturbing the
    /// caller's cursor.
    pub(crate) fn matches_file(&self, file: &std::fs::File) -> std::io::Result<bool> {
        #[cfg(unix)]
        {
            struct PositionedReader<'a> {
                file: &'a std::fs::File,
                offset: u64,
            }
            impl std::io::Read for PositionedReader<'_> {
                fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                    let read = std::os::unix::fs::FileExt::read_at(self.file, buffer, self.offset)?;
                    self.offset += read as u64;
                    Ok(read)
                }
            }
            self.matches_reader(&mut PositionedReader { file, offset: 0 })
        }
        #[cfg(windows)]
        {
            // Windows seek_read changes the shared cursor too. Reopen the
            // object by handle to obtain an independent file position.
            self.matches_reader(&mut reopen_for_content_read(file)?)
        }
        #[cfg(not(any(unix, windows)))]
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "independent file reads are unavailable on this platform",
        ))
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn reopen_for_content_read(file: &std::fs::File) -> std::io::Result<std::fs::File> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, ReOpenFile,
    };
    // SAFETY: the borrowed handle remains live, and ReOpenFile returns a new
    // owned handle to the same object, without resolving its mutable pathname.
    // https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-reopenfile
    let handle = unsafe {
        ReOpenFile(
            file.as_raw_handle(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            0,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: successful ReOpenFile transferred this unique handle to us.
    Ok(unsafe { std::fs::File::from_raw_handle(handle) })
}

/// The bytes a replacement was computed from are no longer the bytes on disk.
pub(crate) fn stale_content_error(path: &Path) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        StaleContentError(path.to_path_buf()),
    )
}

#[derive(Debug)]
struct StaleContentError(PathBuf);

impl std::fmt::Display for StaleContentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "File changed after it was read: {}. Re-read the file and retry; the newer contents were kept.",
            self.0.display()
        )
    }
}

impl std::error::Error for StaleContentError {}

/// Whether `error` reports that the target no longer holds the bytes the
/// replacement was computed from.
#[cfg(feature = "js")]
pub(crate) fn is_stale_content_error(error: &std::io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|source| source.downcast_ref::<StaleContentError>().is_some())
}

#[derive(Debug)]
struct PathChangedError(PathBuf);

impl std::fmt::Display for PathChangedError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Path changed after permission check: {}",
            self.0.display()
        )
    }
}

impl std::error::Error for PathChangedError {}

fn path_changed_error(path: &Path) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        PathChangedError(path.to_path_buf()),
    )
}

#[cfg(any(feature = "js", unix))]
pub(crate) fn is_path_changed_error(error: &std::io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|source| source.downcast_ref::<PathChangedError>().is_some())
}

#[cfg(unix)]
pub(crate) fn is_symlink_loop_error(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(libc::ELOOP)
}

#[cfg(not(unix))]
pub(crate) fn is_symlink_loop_error(_error: &std::io::Error) -> bool {
    false
}

fn non_regular_file_error(path: &Path) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("Path is not a regular file: {}", path.display()),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AtomicWriteFailure {
    None,
    #[cfg(test)]
    Write,
    #[cfg(test)]
    Rename,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AtomicWriteMode {
    Replace,
    ReplacePrivate,
    CreateNew,
    CreateNewPrivate,
}

impl AtomicWriteMode {
    fn create_only(self) -> bool {
        matches!(self, Self::CreateNew | Self::CreateNewPrivate)
    }
    #[cfg(windows)]
    fn private(self) -> bool {
        matches!(self, Self::ReplacePrivate | Self::CreateNewPrivate)
    }
}

/// Whether an atomic write must be on stable storage when it reports success
/// (mini-agent-p73n1).
#[derive(Clone, Copy, PartialEq, Eq)]
enum AtomicWriteDurability {
    /// Flush userspace buffers only. The rename is still atomic, but a crash
    /// or power loss shortly afterwards may leave the previous version (or,
    /// on some filesystems, an empty file). Used for workspace edits made by
    /// tools, which the user's own tooling already treats as ordinary writes.
    Flush,
    /// `fsync` the temporary file before the rename and the parent directory
    /// after it, so both the new contents and the directory entry naming them
    /// survive a crash or power loss once the call returns. Used for the
    /// application's own state (sessions, config, memory, credentials).
    Sync,
}

#[cfg(test)]
thread_local! {
    /// Count of durable syncs performed on this thread, so tests can prove
    /// the persistence entry points actually reach stable storage.
    pub(crate) static DURABLE_SYNCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn record_durable_sync() {
    #[cfg(test)]
    DURABLE_SYNCS.with(|count| count.set(count.get() + 1));
}

/// `fsync` a directory so a rename inside it is durable. Filesystems that
/// cannot sync a directory report `EINVAL`/`ENOTSUP`; nothing more can be done
/// there, so that is not an error.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sync_directory(directory: &std::fs::File) -> std::io::Result<()> {
    match directory.sync_all() {
        Ok(()) => {
            record_durable_sync();
            Ok(())
        }
        Err(error)
            if matches!(
                error.raw_os_error(),
                Some(libc::EINVAL) | Some(libc::ENOTSUP)
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// Cooperative stop signal for descriptor-relative atomic writes. Cancellation and the final
/// publication-start decision share one atomic state transition: cancellation which wins prevents
/// rename, while an already-approved syscall may finish under an ambiguous caller result.
const ATOMIC_WRITE_ACTIVE: u8 = 0;
const ATOMIC_WRITE_CANCELLED: u8 = 1;
const ATOMIC_WRITE_PUBLISHING: u8 = 2;
const ATOMIC_WRITE_FINISHED: u8 = 3;

#[derive(Debug, Default)]
struct AtomicWriteCancellationState {
    publication: AtomicU8,
    #[cfg(windows)]
    cancel_requested: AtomicBool,
    #[cfg(test)]
    publication_probe: Option<AtomicWritePublicationProbe>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct AtomicWriteCancellation(Arc<AtomicWriteCancellationState>);

#[cfg(test)]
#[derive(Clone, Debug)]
pub(crate) struct AtomicWritePublicationProbe {
    state: Arc<(std::sync::Mutex<AtomicWriteProbeState>, std::sync::Condvar)>,
    point: AtomicWriteProbePoint,
}

#[cfg(test)]
#[derive(Debug, Default)]
struct AtomicWriteProbeState {
    reached: bool,
    resumed: bool,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AtomicWriteProbePoint {
    #[cfg(windows)]
    BeforeTempCreation,
    #[cfg(windows)]
    AfterRetry,
    BeforeDecision,
    AfterDecision,
}

#[cfg(test)]
impl AtomicWritePublicationProbe {
    const WAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

    pub(crate) fn wait_until_reached(&self) {
        let (state, changed) = &*self.state;
        let (mut state, _) = changed
            .wait_timeout_while(state.lock().unwrap(), Self::WAIT_LIMIT, |state| {
                !state.reached
            })
            .unwrap();
        let reached = state.reached;
        if !reached {
            // If the writer arrives late, it must not become stranded while
            // the test reports the missing checkpoint.
            state.resumed = true;
            changed.notify_all();
        }
        drop(state);
        assert!(
            reached,
            "writer did not reach the atomic publication checkpoint"
        );
    }

    pub(crate) fn resume(&self) {
        let (state, changed) = &*self.state;
        state.lock().unwrap().resumed = true;
        changed.notify_all();
    }

    fn pause(&self) {
        let (state, changed) = &*self.state;
        let mut state = state.lock().unwrap();
        state.reached = true;
        changed.notify_all();
        let (state, _) = changed
            .wait_timeout_while(state, Self::WAIT_LIMIT, |state| !state.resumed)
            .unwrap();
        let resumed = state.resumed;
        drop(state);
        assert!(
            resumed,
            "test did not release the atomic publication checkpoint"
        );
    }
}

impl AtomicWriteCancellation {
    pub(crate) fn cancel(&self) {
        #[cfg(windows)]
        self.0.cancel_requested.store(true, Ordering::Release);
        let _ = self.0.publication.compare_exchange(
            ATOMIC_WRITE_ACTIVE,
            ATOMIC_WRITE_CANCELLED,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    fn check(&self) -> std::io::Result<()> {
        if self.0.publication.load(Ordering::Acquire) == ATOMIC_WRITE_CANCELLED {
            Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "atomic write cancelled before publication",
            ))
        } else {
            Ok(())
        }
    }

    // `publication` arbitrates whether the first syscall may start. Once that
    // decision is won, this separate signal can still stop another attempt
    // after a retryable Windows failure without misreporting an in-flight call.
    #[cfg(windows)]
    fn cancellation_requested(&self) -> bool {
        self.0.cancel_requested.load(Ordering::Acquire)
    }

    #[cfg(all(test, windows))]
    fn probe_before_temp_creation(&self) {
        if let Some(probe) = &self.0.publication_probe
            && probe.point == AtomicWriteProbePoint::BeforeTempCreation
        {
            probe.pause();
        }
    }

    pub(crate) fn publish<T>(
        &self,
        operation: impl FnOnce() -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        #[cfg(test)]
        if let Some(probe) = &self.0.publication_probe
            && probe.point == AtomicWriteProbePoint::BeforeDecision
        {
            probe.pause();
        }
        self.0
            .publication
            .compare_exchange(
                ATOMIC_WRITE_ACTIVE,
                ATOMIC_WRITE_PUBLISHING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "atomic write cancelled before publication",
                )
            })?;
        #[cfg(test)]
        if let Some(probe) = &self.0.publication_probe
            && probe.point == AtomicWriteProbePoint::AfterDecision
        {
            probe.pause();
        }
        // CAS is the publication-start decision. Cancellation never waits for OS I/O: if it wins,
        // this operation cannot begin; if publication wins, the already-approved syscall may
        // finish and the caller truthfully reports OutcomeUnknown.
        let result = operation();
        self.0
            .publication
            .store(ATOMIC_WRITE_FINISHED, Ordering::Release);
        result
    }

    #[cfg(all(test, windows))]
    pub(crate) fn with_retry_probe_for_test() -> (Self, AtomicWritePublicationProbe) {
        let probe = AtomicWritePublicationProbe {
            state: Default::default(),
            point: AtomicWriteProbePoint::AfterRetry,
        };
        (
            Self(Arc::new(AtomicWriteCancellationState {
                publication: AtomicU8::new(ATOMIC_WRITE_ACTIVE),
                cancel_requested: AtomicBool::new(false),
                publication_probe: Some(probe.clone()),
            })),
            probe,
        )
    }

    #[cfg(all(test, windows))]
    pub(crate) fn with_temp_creation_probe_for_test() -> (Self, AtomicWritePublicationProbe) {
        let probe = AtomicWritePublicationProbe {
            state: Default::default(),
            point: AtomicWriteProbePoint::BeforeTempCreation,
        };
        let cancellation = Self(Arc::new(AtomicWriteCancellationState {
            publication: AtomicU8::new(ATOMIC_WRITE_ACTIVE),
            #[cfg(windows)]
            cancel_requested: AtomicBool::new(false),
            publication_probe: Some(probe.clone()),
        }));
        (cancellation, probe)
    }

    #[cfg(test)]
    pub(crate) fn with_publication_probe_for_test() -> (Self, AtomicWritePublicationProbe) {
        let probe = AtomicWritePublicationProbe {
            state: Default::default(),
            point: AtomicWriteProbePoint::BeforeDecision,
        };
        let cancellation = Self(Arc::new(AtomicWriteCancellationState {
            publication: AtomicU8::new(ATOMIC_WRITE_ACTIVE),
            #[cfg(windows)]
            cancel_requested: AtomicBool::new(false),
            publication_probe: Some(probe.clone()),
        }));
        (cancellation, probe)
    }

    #[cfg(test)]
    pub(crate) fn with_blocking_publication_probe_for_test() -> (Self, AtomicWritePublicationProbe)
    {
        let probe = AtomicWritePublicationProbe {
            state: Default::default(),
            point: AtomicWriteProbePoint::AfterDecision,
        };
        let cancellation = Self(Arc::new(AtomicWriteCancellationState {
            publication: AtomicU8::new(ATOMIC_WRITE_ACTIVE),
            #[cfg(windows)]
            cancel_requested: AtomicBool::new(false),
            publication_probe: Some(probe.clone()),
        }));
        (cancellation, probe)
    }
}

pub(crate) async fn stable_path_metadata(path: &Path) -> std::io::Result<CheckedMetadata> {
    let path = path.to_path_buf();
    let checked_path = path.clone();
    let metadata = tokio::task::spawn_blocking(move || checked_path_metadata(&checked_path))
        .await
        .map_err(std::io::Error::other)?
        .map_err(|error| {
            if is_symlink_loop_error(&error) {
                path_changed_error(&path)
            } else {
                error
            }
        })?;
    if metadata.file_type().is_symlink() {
        return Err(path_changed_error(&path));
    }
    Ok(metadata)
}

/// Like [`ensure_same_file`] for a bare identity (no retained descriptor).
pub(crate) fn ensure_same_identity(
    path: &Path,
    expected: &FileIdentity,
    current: &FileIdentity,
) -> std::io::Result<()> {
    if expected == current {
        Ok(())
    } else {
        Err(path_changed_error(path))
    }
}

pub(crate) fn ensure_same_file(
    path: &Path,
    checked: &CheckedMetadata,
    current: &CheckedMetadata,
) -> std::io::Result<()> {
    if checked.identity == current.identity {
        Ok(())
    } else {
        Err(path_changed_error(path))
    }
}

/// Open a regular path after permission approval and verify that it was not
/// replaced while the open was in progress.
pub(crate) async fn open_stable_file(path: &Path) -> std::io::Result<tokio::fs::File> {
    let before = stable_path_metadata(path).await?;
    // Opening a FIFO can block forever. Reject every non-regular node from
    // metadata before attempting the open, then verify the descriptor too so
    // a replacement raced between those operations cannot be consumed.
    if !before.is_file() {
        return Err(non_regular_file_error(path));
    }
    #[cfg(unix)]
    let file = {
        let mut options = tokio::fs::OpenOptions::new();
        options
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC);
        options.open(path).await?
    };
    #[cfg(not(unix))]
    let file = tokio::fs::File::open(path).await?;
    let opened = checked_tokio_file_metadata(&file).await?;
    if !opened.is_file() {
        return Err(non_regular_file_error(path));
    }
    let after = stable_path_metadata(path).await?;
    if !after.is_file() {
        return Err(non_regular_file_error(path));
    }
    ensure_same_file(path, &before, &opened)?;
    ensure_same_file(path, &opened, &after)?;
    Ok(file)
}

/// Atomically write `contents` to `path`.
///
/// On Linux and macOS, every destination-directory operation is relative to an
/// identity-verified open directory descriptor. Descendants use `O_NOFOLLOW`;
/// the final target must be absent or a regular file, so symlinks and
/// directories are rejected. The temporary file is created exclusively with a
/// random name and mode `0600`, then renamed over the target in the same
/// directory.
///
/// This test entry point, like the tool-facing `atomic_write_resolved*` family,
/// flushes userspace buffers but does not `fsync`: atomicity, not power-loss
/// durability. The persistence entry points ([`atomic_write_sync`],
/// [`atomic_create_sync`]) are durable; see [`AtomicWriteDurability`].
///
/// Other platforms use a conservative no-symlink fallback. Because their
/// standard library APIs cannot provide equivalent descriptor-relative replace
/// semantics, replacing an existing file fails closed with `Unsupported`.
#[cfg(test)]
pub async fn atomic_write(
    path: impl AsRef<Path>,
    contents: impl AsRef<[u8]>,
) -> std::io::Result<()> {
    atomic_write_resolved(path, contents).await
}

/// Atomically write to a path that the caller has already resolved and
/// permission-checked.
///
/// The parent directory is treated as the approved root. Path containment is
/// component-aware, so a sibling such as `/safe-root-evil` never satisfies an
/// approval for `/safe-root`.
#[cfg(test)]
pub(crate) async fn atomic_write_resolved(
    path: impl AsRef<Path>,
    contents: impl AsRef<[u8]>,
) -> std::io::Result<()> {
    atomic_write_resolved_inner(
        path.as_ref(),
        contents.as_ref(),
        None,
        None,
        AtomicWriteCancellation::default(),
    )
    .await
}

/// Replace an approved absolute path only while it still holds exactly the
/// bytes the replacement was computed from.
pub(crate) async fn atomic_write_resolved_expecting(
    path: impl AsRef<Path>,
    contents: impl AsRef<[u8]>,
    approved_parent: CheckedMetadata,
    base: ContentDigest,
) -> std::io::Result<()> {
    atomic_write_resolved_inner(
        path.as_ref(),
        contents.as_ref(),
        Some(approved_parent),
        Some(base),
        AtomicWriteCancellation::default(),
    )
    .await
}

/// Exact-content companion used by cancellable notebook publication.
pub(crate) async fn atomic_write_resolved_expecting_cancellable(
    path: &Path,
    contents: &[u8],
    approved_parent: CheckedMetadata,
    base: ContentDigest,
    cancellation: AtomicWriteCancellation,
) -> std::io::Result<()> {
    atomic_write_resolved_inner(
        path,
        contents,
        Some(approved_parent),
        Some(base),
        cancellation,
    )
    .await
}

#[cfg(any(feature = "js", all(test, windows)))]
pub(crate) async fn atomic_write_resolved_checked_cancellable(
    path: impl AsRef<Path>,
    contents: impl AsRef<[u8]>,
    approved_parent: CheckedMetadata,
    cancellation: AtomicWriteCancellation,
) -> std::io::Result<()> {
    atomic_write_resolved_inner(
        path.as_ref(),
        contents.as_ref(),
        Some(approved_parent),
        None,
        cancellation,
    )
    .await
}

async fn atomic_write_resolved_inner(
    path: &Path,
    contents: &[u8],
    approved_parent: Option<CheckedMetadata>,
    expected_content: Option<ContentDigest>,
    cancellation: AtomicWriteCancellation,
) -> std::io::Result<()> {
    tracing::debug!(
        "atomic_write: {} ({} bytes)",
        path.display(),
        contents.len(),
    );
    let root = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::new(),
    };
    let path = path.to_path_buf();
    let contents = contents.to_vec();
    crate::agent::runner::spawn_blocking_scoped(move || {
        atomic_write_within_sync_impl(
            &root,
            &path,
            &contents,
            approved_parent.as_ref(),
            expected_content.as_ref(),
            AtomicWriteMode::Replace,
            AtomicWriteDurability::Flush,
            AtomicWriteFailure::None,
            &cancellation,
        )
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Create a new file atomically after permission approval. If any entry appears
/// at the final name before the descriptor-relative rename, the operation fails
/// instead of replacing it.
pub(crate) async fn atomic_create_resolved_checked(
    path: impl AsRef<Path>,
    contents: impl AsRef<[u8]>,
    approved_parent: CheckedMetadata,
) -> std::io::Result<()> {
    atomic_create_resolved_checked_cancellable(
        path,
        contents,
        approved_parent,
        AtomicWriteCancellation::default(),
    )
    .await
}

pub(crate) async fn atomic_create_resolved_checked_cancellable(
    path: impl AsRef<Path>,
    contents: impl AsRef<[u8]>,
    approved_parent: CheckedMetadata,
    cancellation: AtomicWriteCancellation,
) -> std::io::Result<()> {
    let path = path.as_ref().to_path_buf();
    let contents = contents.as_ref().to_vec();
    let root = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    crate::agent::runner::spawn_blocking_scoped(move || {
        atomic_write_within_sync_impl(
            &root,
            &path,
            &contents,
            Some(&approved_parent),
            None,
            AtomicWriteMode::CreateNew,
            AtomicWriteDurability::Flush,
            AtomicWriteFailure::None,
            &cancellation,
        )
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Synchronous entry point for config/session/memory persistence.
///
/// Durable (mini-agent-p73n1): the temporary file is `fsync`ed before the
/// rename and the parent directory after it, so once this returns `Ok` the new
/// contents survive a crash or power loss. Before this change the write was
/// only atomic, and a crash could leave a session `--continue` would pick
/// undecodable. The no-follow, private-mode and identity guarantees are
/// unchanged.
pub(crate) fn atomic_write_sync(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let root = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    atomic_write_within_sync_impl(
        root,
        path,
        contents,
        None,
        None,
        AtomicWriteMode::Replace,
        AtomicWriteDurability::Sync,
        AtomicWriteFailure::None,
        &AtomicWriteCancellation::default(),
    )
}

/// Durably append one record to a private regular file with a single `fsync`.
///
/// Unlike `atomic_write_sync` this never copies the existing content. The
/// parent is canonicalized and opened without following links, its identity is
/// compared with the pre-canonicalization path, and the leaf is opened
/// descriptor-relative with `O_NOFOLLOW | O_APPEND` (a symlink or non-regular
/// leaf is refused). A new file is created `0600` and its directory entry is
/// synced; an existing file keeps its mode. With `separate`, a `\n` is written
/// first when the file is non-empty and does not already end in one, so a torn
/// previous record can never fuse with this one. Callers serialize writers
/// (the memory store holds its flock). Returns `Unsupported` where the
/// primitive is unavailable; callers fall back to `atomic_write_sync`.
#[cfg(feature = "memory")]
pub(crate) fn private_append_sync(
    path: &Path,
    record: &[u8],
    separate: bool,
) -> std::io::Result<()> {
    let path = absolute_lexical(path)?;
    let leaf = path
        .file_name()
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "append target has no name",
            )
        })?
        .to_os_string();
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "append target has no parent",
        )
    })?;
    let lexical_parent = checked_path_metadata(parent)?;
    if lexical_parent.file_type().is_symlink() || !lexical_parent.is_dir() {
        return Err(path_changed_error(parent));
    }
    let canonical_parent = std::fs::canonicalize(parent)?;
    let canonical_metadata = checked_path_metadata(&canonical_parent)?;
    ensure_same_file(parent, &lexical_parent, &canonical_metadata)?;
    private_append_platform(
        &canonical_parent,
        &canonical_metadata,
        &leaf,
        record,
        separate,
    )
}

#[cfg(feature = "memory")]
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(unsafe_code)]
fn private_append_platform(
    parent: &Path,
    parent_identity: &CheckedMetadata,
    leaf: &std::ffi::OsStr,
    record: &[u8],
    separate: bool,
) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{FileExt, OpenOptionsExt};

    let directory = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(OPEN_DIRECTORY | OPEN_NOFOLLOW | OPEN_CLOEXEC)
        .open(parent)?;
    ensure_same_file(parent, parent_identity, &checked_file_metadata(&directory)?)?;
    let name = CString::new(leaf.as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path component contains NUL",
        )
    })?;
    let open = |flags: std::os::raw::c_int| -> std::io::Result<std::fs::File> {
        // SAFETY: `name` is NUL-terminated for this call and `directory` owns a
        // valid descriptor; a successful descriptor is transferred to `File`.
        let descriptor = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDWR | libc::O_APPEND | OPEN_NOFOLLOW | OPEN_CLOEXEC | flags,
                0o600 as std::os::raw::c_uint,
            )
        };
        if descriptor < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(unsafe { std::fs::File::from_raw_fd(descriptor) })
        }
    };
    let mut created = false;
    let mut file = None;
    for _ in 0..3 {
        match open(0) {
            Ok(opened) => {
                file = Some(opened);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match open(OPEN_CREATE | OPEN_EXCLUSIVE) {
                    Ok(opened) => {
                        created = true;
                        file = Some(opened);
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }
    let mut file = file.ok_or_else(|| path_changed_error(&parent.join(leaf)))?;
    let metadata = checked_file_metadata(&file)?;
    if !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "append target is not a regular file",
        ));
    }
    {
        use std::os::unix::fs::MetadataExt;
        // A shared inode would append to another name's content; the atomic
        // replacement this primitive stands in for would have unlinked it.
        if metadata.nlink() != 1 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "append target has multiple hard links",
            ));
        }
    }
    let length = file.metadata()?.len();
    let mut buffer = Vec::with_capacity(record.len() + 1);
    if separate && length > 0 {
        let mut last = [0_u8; 1];
        file.read_exact_at(&mut last, length - 1)?;
        if last[0] != b'\n' {
            buffer.push(b'\n');
        }
    }
    buffer.extend_from_slice(record);
    // One write on an `O_APPEND` descriptor lands atomically at the end.
    file.write_all(&buffer)?;
    file.sync_all()?;
    record_durable_sync();
    if created {
        sync_directory(&directory)?;
    }
    // The parent must still be the directory we validated; otherwise the
    // record landed somewhere the caller did not approve.
    ensure_same_file(parent, parent_identity, &checked_path_metadata(parent)?)?;
    Ok(())
}

#[cfg(feature = "memory")]
#[cfg(windows)]
fn private_append_platform(
    parent: &Path,
    parent_identity: &CheckedMetadata,
    leaf: &std::ffi::OsStr,
    record: &[u8],
    separate: bool,
) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::windows::fs::{FileExt, OpenOptionsExt};

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let target = parent.join(leaf);
    if std::fs::symlink_metadata(&target).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err(path_changed_error(&target));
    }
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&target)?;
    let metadata = checked_file_metadata(&file)?;
    if !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "append target is not a regular file",
        ));
    }
    ensure_same_file(&target, &metadata, &checked_path_metadata(&target)?)?;
    if windows_file_link_count(&file)? != 1 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "append target has multiple hard links",
        ));
    }
    let length = file.metadata()?.len();
    let mut buffer = Vec::with_capacity(record.len() + 1);
    if separate && length > 0 {
        let mut last = [0_u8; 1];
        file.seek_read(&mut last, length - 1)?;
        if last[0] != b'\n' {
            buffer.push(b'\n');
        }
    }
    buffer.extend_from_slice(record);
    file.write_all(&buffer)?;
    file.sync_all()?;
    record_durable_sync();
    ensure_same_file(parent, parent_identity, &checked_path_metadata(parent)?)?;
    Ok(())
}

#[cfg(feature = "memory")]
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn private_append_platform(
    _parent: &Path,
    _parent_identity: &CheckedMetadata,
    _leaf: &std::ffi::OsStr,
    _record: &[u8],
    _separate: bool,
) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "private append is unsupported on this platform",
    ))
}

/// Strict private checkpoint replacement bound to a retained parent's
/// identity. The platform opens and compares that exact directory before
/// descriptor-relative creation/publication; it never repairs an ambient
/// destination or treats a replacement directory as the old authority.
pub(crate) fn private_atomic_write_checked_sync(
    path: &Path,
    contents: &[u8],
    approved_parent: &CheckedMetadata,
) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "checkpoint has no parent")
    })?;
    atomic_write_within_sync_impl(
        parent,
        path,
        contents,
        Some(approved_parent),
        None,
        AtomicWriteMode::ReplacePrivate,
        AtomicWriteDurability::Sync,
        AtomicWriteFailure::None,
        &AtomicWriteCancellation::default(),
    )
}

pub(crate) fn private_atomic_create_checked_sync(
    path: &Path,
    contents: &[u8],
    approved_parent: &CheckedMetadata,
) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "checkpoint has no parent")
    })?;
    atomic_write_within_sync_impl(
        parent,
        path,
        contents,
        Some(approved_parent),
        None,
        AtomicWriteMode::CreateNewPrivate,
        AtomicWriteDurability::Sync,
        AtomicWriteFailure::None,
        &AtomicWriteCancellation::default(),
    )
}

/// Synchronous create-only variant used for randomly named tool output and
/// private state files. Durable like [`atomic_write_sync`].
pub(crate) fn atomic_create_sync(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let root = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    atomic_write_within_sync_impl(
        root,
        path,
        contents,
        None,
        None,
        AtomicWriteMode::CreateNew,
        AtomicWriteDurability::Sync,
        AtomicWriteFailure::None,
        &AtomicWriteCancellation::default(),
    )
}

#[cfg(test)]
pub(crate) fn atomic_write_within_sync(
    approved_root: &Path,
    path: &Path,
    contents: &[u8],
) -> std::io::Result<()> {
    atomic_write_within_sync_impl(
        approved_root,
        path,
        contents,
        None,
        None,
        AtomicWriteMode::Replace,
        AtomicWriteDurability::Sync,
        AtomicWriteFailure::None,
        &AtomicWriteCancellation::default(),
    )
}

#[cfg(test)]
pub(crate) fn atomic_write_with_failure_sync(
    approved_root: &Path,
    path: &Path,
    contents: &[u8],
    fail_rename: bool,
) -> std::io::Result<()> {
    atomic_write_within_sync_impl(
        approved_root,
        path,
        contents,
        None,
        None,
        AtomicWriteMode::Replace,
        AtomicWriteDurability::Sync,
        if fail_rename {
            AtomicWriteFailure::Rename
        } else {
            AtomicWriteFailure::Write
        },
        &AtomicWriteCancellation::default(),
    )
}

fn absolute_lexical(path: &Path) -> std::io::Result<PathBuf> {
    if path.is_absolute() {
        Ok(lexical_normalize(path))
    } else {
        Ok(lexical_normalize(&std::env::current_dir()?.join(path)))
    }
}

/// Collapse `.` and `..` without touching the filesystem. A `..` that has a
/// normal component to remove removes it; one directly under a root or prefix
/// is dropped (nothing is above the root); in a relative path with nothing
/// left to remove it is kept, so `../docs/x` never becomes `docs/x`.
pub(crate) fn lexical_normalize(path: &Path) -> PathBuf {
    use std::path::Component;

    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match normalized.components().next_back() {
                Some(Component::Normal(_)) => {
                    normalized.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => normalized.push(".."),
            },
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// [`lexical_normalize`] of `path`, resolved against `base` when relative.
#[cfg(any(feature = "js", test))]
pub(crate) fn absolute_lexical_from_base(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        lexical_normalize(path)
    } else {
        lexical_normalize(&base.join(path))
    }
}

fn relative_target<'a>(
    approved_root: &Path,
    path: &'a Path,
) -> std::io::Result<(PathBuf, &'a std::ffi::OsStr)> {
    use std::path::Component;

    let relative = path.strip_prefix(approved_root).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "{} is outside approved root {}",
                path.display(),
                approved_root.display()
            ),
        )
    })?;
    let leaf = relative.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "atomic write target must name a file",
        )
    })?;
    if relative
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "atomic write target contains an invalid path component",
        ));
    }
    Ok((
        relative
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .to_path_buf(),
        leaf,
    ))
}

#[allow(clippy::too_many_arguments)]
fn atomic_write_within_sync_impl(
    approved_root: &Path,
    path: &Path,
    contents: &[u8],
    approved_parent: Option<&CheckedMetadata>,
    expected_content: Option<&ContentDigest>,
    mode: AtomicWriteMode,
    durability: AtomicWriteDurability,
    failure: AtomicWriteFailure,
    cancellation: &AtomicWriteCancellation,
) -> std::io::Result<()> {
    atomic_write_stage("initial_cancellation", cancellation.check())?;
    let approved_root = atomic_write_stage("absolute_root", absolute_lexical(approved_root))?;
    let path = atomic_write_stage("absolute_path", absolute_lexical(path))?;
    let (relative_parent, leaf) =
        atomic_write_stage("relative_target", relative_target(&approved_root, &path))?;
    let approved_root_metadata = atomic_write_stage(
        "approved_root_metadata",
        checked_path_metadata(&approved_root),
    )?;
    if approved_root_metadata.file_type().is_symlink() || !approved_root_metadata.is_dir() {
        return Err(path_changed_error(&approved_root));
    }
    let canonical_root =
        atomic_write_stage("canonical_root", std::fs::canonicalize(&approved_root))?;
    let canonical_root_metadata = atomic_write_stage(
        "canonical_root_metadata",
        checked_path_metadata(&canonical_root),
    )?;
    atomic_write_stage(
        "canonical_root_identity",
        ensure_same_file(
            &approved_root,
            &approved_root_metadata,
            &canonical_root_metadata,
        ),
    )?;

    atomic_write_stage(
        "platform_publication",
        atomic_write_platform(
            &canonical_root,
            &relative_parent,
            leaf,
            contents,
            &approved_root_metadata,
            approved_parent,
            expected_content,
            mode,
            durability,
            failure,
            cancellation,
        ),
    )
}

fn atomic_write_stage<T>(_stage: &'static str, result: std::io::Result<T>) -> std::io::Result<T> {
    #[cfg(test)]
    if result.is_err() {
        eprintln!("ATOMIC_WRITE_FAILED={_stage}");
    }
    result
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
const OPEN_DIRECTORY: std::os::raw::c_int = libc::O_DIRECTORY;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const OPEN_NOFOLLOW: std::os::raw::c_int = libc::O_NOFOLLOW;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const OPEN_CLOEXEC: std::os::raw::c_int = libc::O_CLOEXEC;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const OPEN_CREATE: std::os::raw::c_int = libc::O_CREAT;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const OPEN_EXCLUSIVE: std::os::raw::c_int = libc::O_EXCL;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(clippy::too_many_arguments, unsafe_code)]
fn atomic_write_platform(
    canonical_root: &Path,
    relative_parent: &Path,
    leaf: &std::ffi::OsStr,
    contents: &[u8],
    approved_root: &CheckedMetadata,
    approved_parent: Option<&CheckedMetadata>,
    expected_content: Option<&ContentDigest>,
    mode: AtomicWriteMode,
    durability: AtomicWriteDurability,
    failure: AtomicWriteFailure,
    cancellation: &AtomicWriteCancellation,
) -> std::io::Result<()> {
    use std::ffi::{CString, OsStr};
    use std::fs::File;
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::raw::{c_char, c_int, c_uint};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    unsafe extern "C" {
        fn openat(directory: c_int, path: *const c_char, flags: c_int, mode: c_uint) -> c_int;
        fn renameat(
            old_directory: c_int,
            old_path: *const c_char,
            new_directory: c_int,
            new_path: *const c_char,
        ) -> c_int;
        #[cfg(target_os = "macos")]
        fn renameatx_np(
            old_directory: c_int,
            old_path: *const c_char,
            new_directory: c_int,
            new_path: *const c_char,
            flags: c_uint,
        ) -> c_int;
        fn unlinkat(directory: c_int, path: *const c_char, flags: c_int) -> c_int;
    }

    let _ = failure;

    fn c_name(name: &OsStr) -> std::io::Result<CString> {
        CString::new(name.as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "path component contains NUL",
            )
        })
    }

    fn open_at(
        directory: &File,
        name: &OsStr,
        flags: c_int,
        mode: c_uint,
    ) -> std::io::Result<File> {
        let name = c_name(name)?;
        // SAFETY: `name` is NUL-terminated for this call and `directory` owns a
        // valid descriptor. A successful descriptor is transferred to `File`.
        let descriptor = unsafe { openat(directory.as_raw_fd(), name.as_ptr(), flags, mode) };
        if descriptor < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            // SAFETY: `openat` returned a new owned descriptor.
            Ok(unsafe { File::from_raw_fd(descriptor) })
        }
    }

    fn open_directory_at(directory: &File, name: &OsStr) -> std::io::Result<File> {
        open_at(
            directory,
            name,
            OPEN_DIRECTORY | OPEN_NOFOLLOW | OPEN_CLOEXEC,
            0,
        )
    }

    fn open_absolute_directory(path: &Path) -> std::io::Result<File> {
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::OpenOptionsExt;

            // APFS firmlinks (notably /Users) can report a different st_dev
            // when walked one component at a time from `/`. Opening the
            // canonical path directly avoids that alias; the caller verifies
            // this live descriptor against the retained approved identity
            // before any relative operation.
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(OPEN_DIRECTORY | OPEN_NOFOLLOW | OPEN_CLOEXEC)
                .open(path)
        }

        #[cfg(target_os = "linux")]
        {
            use std::path::Component;

            let mut directory = File::open(Path::new("/"))?;
            for component in path.components() {
                match component {
                    Component::RootDir => {}
                    Component::Normal(name) => {
                        directory = open_directory_at(&directory, name)?;
                    }
                    _ => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "canonical root contains an invalid component",
                        ));
                    }
                }
            }
            Ok(directory)
        }
    }

    fn open_parent(
        canonical_root: &Path,
        relative_parent: &Path,
        approved_root: &CheckedMetadata,
    ) -> std::io::Result<File> {
        let mut directory = atomic_write_stage(
            "platform_open_absolute_root",
            open_absolute_directory(canonical_root),
        )?;
        let opened_root = atomic_write_stage(
            "platform_opened_root_metadata",
            checked_file_metadata(&directory),
        )?;
        atomic_write_stage(
            "platform_opened_root_identity",
            ensure_same_file(canonical_root, approved_root, &opened_root),
        )?;
        for component in relative_parent.components() {
            let std::path::Component::Normal(name) = component else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "relative parent contains an invalid component",
                ));
            };
            directory = atomic_write_stage(
                "platform_open_relative_parent",
                open_directory_at(&directory, name),
            )?;
        }
        Ok(directory)
    }

    fn inspect_target(directory: &File, name: &OsStr) -> std::io::Result<Option<CheckedMetadata>> {
        match open_at(directory, name, OPEN_NOFOLLOW | OPEN_CLOEXEC, 0) {
            Ok(file) => {
                let metadata = checked_file_metadata(&file)?;
                if !metadata.is_file() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "atomic write target is not a regular file",
                    ));
                }
                Ok(Some(metadata))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn same_optional_target(
        path: &Path,
        before: Option<&CheckedMetadata>,
        after: Option<&CheckedMetadata>,
    ) -> std::io::Result<()> {
        match (before, after) {
            (None, None) => Ok(()),
            (Some(before), Some(after)) => ensure_same_file(path, before, after),
            _ => Err(path_changed_error(path)),
        }
    }

    #[cfg(target_os = "linux")]
    fn unlink_owned_temp(directory: &File, name: &CString, identity: &CheckedMetadata) {
        let still_ours = open_at(
            directory,
            OsStr::from_bytes(name.as_bytes()),
            OPEN_NOFOLLOW,
            0,
        )
        .and_then(|file| checked_file_metadata(&file))
        .is_ok_and(|metadata| identity.identity == metadata.identity);
        if still_ours {
            // SAFETY: both the directory descriptor and C string are valid.
            let _ = unsafe { unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) };
        }
    }

    #[cfg(target_os = "macos")]
    fn unlink_owned_temp(directory: &File, name: &CString, identity: &CheckedMetadata) {
        if temp_entry_matches(directory, name, identity).unwrap_or(false) {
            // SAFETY: both the directory descriptor and C string are valid,
            // and the descriptor-relative identity check selected this entry.
            let _ = unsafe { unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) };
        }
    }

    #[cfg(target_os = "macos")]
    fn temp_entry_matches(
        directory: &File,
        name: &CString,
        identity: &CheckedMetadata,
    ) -> std::io::Result<bool> {
        const VREG: u32 = 1;
        // Request the physical filesystem and 64-bit file ID without reopening
        // the private entry. This removes APFS firmlink/volume-group aliases;
        // the retained original handle prevents the identity from being reused.
        let entry = macos_real_file_identity_at(directory, name)?;
        Ok(entry.object_type == VREG
            && identity.identity
                == FileIdentity::MacOs {
                    filesystem: entry.filesystem,
                    inode: entry.file_id,
                })
    }

    fn rename_entry(
        directory: &File,
        old_name: &CString,
        new_name: &CString,
        mode: AtomicWriteMode,
    ) -> c_int {
        if !mode.create_only() {
            // SAFETY: both names are valid C strings and the descriptor remains
            // open for the duration of the call.
            return unsafe {
                renameat(
                    directory.as_raw_fd(),
                    old_name.as_ptr(),
                    directory.as_raw_fd(),
                    new_name.as_ptr(),
                )
            };
        }

        #[cfg(target_os = "linux")]
        {
            // `RENAME_NOREPLACE` makes create-only publication atomic with the
            // non-existence check instead of relying on a racy final `stat`.
            unsafe {
                linux_renameat2(
                    directory.as_raw_fd(),
                    old_name.as_ptr(),
                    directory.as_raw_fd(),
                    new_name.as_ptr(),
                    1,
                )
            }
        }
        #[cfg(target_os = "macos")]
        {
            // Darwin's `RENAME_EXCL` is the create-only equivalent.
            unsafe {
                renameatx_np(
                    directory.as_raw_fd(),
                    old_name.as_ptr(),
                    directory.as_raw_fd(),
                    new_name.as_ptr(),
                    0x4,
                )
            }
        }
    }

    cancellation.check()?;
    let directory = atomic_write_stage(
        "platform_open_parent",
        open_parent(canonical_root, relative_parent, approved_root),
    )?;
    let directory_metadata = atomic_write_stage(
        "platform_directory_metadata",
        checked_file_metadata(&directory),
    )?;
    if let Some(approved) = approved_parent {
        ensure_same_file(canonical_root, approved, &directory_metadata)?;
    }

    let target_path = canonical_root.join(relative_parent).join(leaf);
    let initial_target =
        atomic_write_stage("platform_initial_target", inspect_target(&directory, leaf))?;
    if mode.create_only() && initial_target.is_some() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "atomic create target already exists",
        ));
    }

    let (temp_name, mut temp, temp_identity) = {
        let mut result = None;
        for _ in 0..128 {
            let candidate = CString::new(format!(".zswrite.{}.tmp", uuid::Uuid::new_v4().simple()))
                .expect("UUID temp name never contains NUL");
            match atomic_write_stage(
                "platform_temp_create",
                open_at(
                    &directory,
                    OsStr::from_bytes(candidate.as_bytes()),
                    1 | OPEN_CREATE | OPEN_EXCLUSIVE | OPEN_NOFOLLOW | OPEN_CLOEXEC,
                    0o600,
                ),
            ) {
                Ok(file) => {
                    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
                    #[cfg(target_os = "macos")]
                    let identity =
                        atomic_write_stage("platform_temp_metadata", checked_file_metadata(&file))?;
                    #[cfg(target_os = "linux")]
                    let identity = checked_file_metadata(&file)?;
                    result = Some((candidate, file, identity));
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        result.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "could not allocate a unique atomic-write temp file",
            )
        })?
    };

    let write_result = (|| {
        #[cfg(test)]
        if failure == AtomicWriteFailure::Write {
            return Err(std::io::Error::other("injected atomic-write failure"));
        }
        atomic_write_stage("platform_temp_write", temp.write_all(contents))?;
        atomic_write_stage("platform_temp_flush", temp.flush())?;
        if durability == AtomicWriteDurability::Sync {
            atomic_write_stage("platform_temp_sync", temp.sync_all())?;
            record_durable_sync();
        }
        Ok(())
    })();
    if let Err(error) = write_result {
        drop(temp);
        unlink_owned_temp(&directory, &temp_name, &temp_identity);
        return Err(error);
    }

    if let Err(error) = cancellation.check() {
        drop(temp);
        unlink_owned_temp(&directory, &temp_name, &temp_identity);
        return Err(error);
    }

    let current_target = match inspect_target(&directory, leaf) {
        Ok(target) => target,
        Err(error) => {
            drop(temp);
            unlink_owned_temp(&directory, &temp_name, &temp_identity);
            return Err(error);
        }
    };
    if let Err(error) = atomic_write_stage(
        "platform_target_revalidation",
        same_optional_target(
            &target_path,
            initial_target.as_ref(),
            current_target.as_ref(),
        ),
    ) {
        drop(temp);
        unlink_owned_temp(&directory, &temp_name, &temp_identity);
        return Err(error);
    }
    // Inode identity cannot see an in-place rewrite of the approved file, so a
    // caller that computed its replacement from the previous bytes verifies
    // them here, immediately before the publication decision.
    if let Some(expected) = expected_content {
        let unchanged = match current_target.as_ref() {
            Some(target) => expected.matches_file(target.handle()),
            None => Ok(false),
        };
        let unchanged = match unchanged {
            Ok(unchanged) => unchanged,
            Err(error) => {
                drop(temp);
                unlink_owned_temp(&directory, &temp_name, &temp_identity);
                return Err(error);
            }
        };
        if !unchanged {
            drop(temp);
            unlink_owned_temp(&directory, &temp_name, &temp_identity);
            return Err(stale_content_error(&target_path));
        }
    }

    let current_directory_metadata =
        match open_parent(canonical_root, relative_parent, approved_root)
            .and_then(|directory| checked_file_metadata(&directory))
        {
            Ok(metadata) => metadata,
            Err(error) => {
                drop(temp);
                unlink_owned_temp(&directory, &temp_name, &temp_identity);
                return Err(error);
            }
        };
    if let Err(error) = atomic_write_stage(
        "platform_parent_revalidation",
        ensure_same_file(
            &target_path,
            &directory_metadata,
            &current_directory_metadata,
        ),
    ) {
        drop(temp);
        unlink_owned_temp(&directory, &temp_name, &temp_identity);
        return Err(error);
    }

    #[cfg(target_os = "macos")]
    match atomic_write_stage(
        "platform_temp_revalidation",
        temp_entry_matches(&directory, &temp_name, &temp_identity),
    ) {
        Ok(true) => {}
        Ok(false) => {
            drop(temp);
            return Err(path_changed_error(&target_path));
        }
        Err(error) => {
            drop(temp);
            return Err(error);
        }
    }
    #[cfg(target_os = "linux")]
    {
        let temp_still_ours = open_at(
            &directory,
            OsStr::from_bytes(temp_name.as_bytes()),
            OPEN_NOFOLLOW | OPEN_CLOEXEC,
            0,
        )
        .and_then(|file| checked_file_metadata(&file))
        .and_then(|metadata| ensure_same_file(&target_path, &temp_identity, &metadata));
        if let Err(error) = temp_still_ours {
            drop(temp);
            return Err(error);
        }
    }

    #[cfg(test)]
    if failure == AtomicWriteFailure::Rename {
        drop(temp);
        unlink_owned_temp(&directory, &temp_name, &temp_identity);
        return Err(std::io::Error::other("injected atomic-rename failure"));
    }

    if let Some(metadata) = initial_target.as_ref()
        && let Err(error) = temp.set_permissions(metadata.permissions())
    {
        drop(temp);
        unlink_owned_temp(&directory, &temp_name, &temp_identity);
        return Err(error);
    }

    let leaf = match c_name(leaf) {
        Ok(leaf) => leaf,
        Err(error) => {
            drop(temp);
            unlink_owned_temp(&directory, &temp_name, &temp_identity);
            return Err(error);
        }
    };
    let publication = cancellation
        .publish(|| {
            // Capture errno before diagnostics or publication bookkeeping.
            Ok(if rename_entry(&directory, &temp_name, &leaf, mode) < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            })
        })
        .and_then(|rename| {
            atomic_write_stage("platform_rename", rename).inspect_err(|_| {
                let _ = temp.set_permissions(std::fs::Permissions::from_mode(0o600));
            })
        });
    if let Err(error) = publication {
        drop(temp);
        unlink_owned_temp(&directory, &temp_name, &temp_identity);
        return Err(error);
    }
    drop(temp);
    if durability == AtomicWriteDurability::Sync {
        // The contents were synced before the rename; the new directory entry
        // is durable only once the directory itself is.
        atomic_write_stage("platform_directory_sync", sync_directory(&directory))?;
    }
    Ok(())
}

// Test-only closed stages identify the original failing subcall without
// printing paths, payloads or error messages. Non-test expansion is exactly
// the original expression; authority, error values and retries are unchanged.
#[cfg(windows)]
macro_rules! observe_windows_atomic {
    ($stage:literal, $operation:expr) => {{
        #[cfg(test)]
        {
            let result = $operation;
            if let Err(error) = &result {
                eprintln!(
                    "WINDOWS_ATOMIC_WRITE_FAILURE stage={} os_code={:?}",
                    $stage,
                    error.raw_os_error()
                );
            }
            result
        }
        #[cfg(not(test))]
        {
            $operation
        }
    }};
}

/// One native, handle-relative rename attempt. Callers retain their own retry/cancellation
/// policy and directory identity authority. `replace=false` never overwrites an existing leaf.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn windows_rename_open_file_relative(
    directory: &std::fs::File,
    file: &std::fs::File,
    name: &std::ffi::OsStr,
    replace: bool,
) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_RENAME_INFORMATION, FILE_RENAME_POSIX_SEMANTICS, FILE_RENAME_REPLACE_IF_EXISTS,
        FileRenameInformation, FileRenameInformationEx, NtSetInformationFile,
    };
    use windows_sys::Win32::Foundation::RtlNtStatusToDosError;
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    let name: Vec<u16> = name.encode_wide().collect();
    // A leaf only: callers must not turn a retained-directory operation into a path traversal.
    if name.is_empty()
        || name == [46]
        || name == [46, 46]
        || name.iter().any(|unit| matches!(*unit, 0 | 47 | 58 | 92))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid rename leaf",
        ));
    }
    let name_bytes = name
        .len()
        .checked_mul(std::mem::size_of::<u16>())
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "rename name overflow")
        })?;
    let required = std::mem::size_of::<FILE_RENAME_INFORMATION>()
        .checked_add(name_bytes)
        .filter(|size| *size <= u32::MAX as usize)
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "rename buffer overflow")
        })?;
    let mut storage = vec![0usize; required.div_ceil(std::mem::size_of::<usize>())];
    let information = storage.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
    // The native RootDirectory contract is necessary; Win32's wrapper does not preserve it
    // consistently. POSIX replacement keeps existing readers, while create-only uses the ordinary
    // information class. The aligned buffer and both retained handles live through this call.
    // https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information
    unsafe {
        (*information).Anonymous.Flags = if replace {
            FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_POSIX_SEMANTICS
        } else {
            0
        };
        (*information).RootDirectory = directory.as_raw_handle().cast();
        (*information).FileNameLength = name_bytes as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            (*information).FileName.as_mut_ptr(),
            name.len(),
        );
    }
    let mut io_status = IO_STATUS_BLOCK::default();
    // SAFETY: live DELETE-access file, directory, initialized native buffer and writable status.
    let status = unsafe {
        NtSetInformationFile(
            file.as_raw_handle().cast(),
            &mut io_status,
            information.cast(),
            required as u32,
            if replace {
                FileRenameInformationEx
            } else {
                FileRenameInformation
            },
        )
    };
    if status >= 0 {
        Ok(())
    } else {
        #[cfg(test)]
        eprintln!(
            "WINDOWS_ATOMIC_WRITE_NATIVE_FAILURE stage=rename ntstatus=0x{:08x}",
            status as u32
        );
        // SAFETY: accepts the NTSTATUS returned by the native operation.
        Err(std::io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ))
    }
}

/// Open one existing leaf of a retained directory by handle, without following
/// a reparse point and without any ambient path: `NtCreateFile` is relative to
/// `directory`. `share` is the share mode other openers must satisfy.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn windows_open_leaf_relative(
    directory: &std::fs::File,
    name: &std::ffi::OsStr,
    access: u32,
    share: u32,
) -> std::io::Result<std::fs::File> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
        NtCreateFile,
    };
    use windows_sys::Win32::Foundation::{
        OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, UNICODE_STRING,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_NORMAL, FILE_READ_ATTRIBUTES, SYNCHRONIZE,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    let mut name: Vec<u16> = name.encode_wide().collect();
    if name.is_empty()
        || name == [46]
        || name == [46, 46]
        || name.iter().any(|unit| matches!(*unit, 0 | 47 | 58 | 92))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid leaf name",
        ));
    }
    let name_bytes = name
        .len()
        .checked_mul(std::mem::size_of::<u16>())
        .filter(|bytes| *bytes <= u16::MAX as usize)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "leaf too long"))?;
    let object_name = UNICODE_STRING {
        Length: name_bytes as u16,
        MaximumLength: name_bytes as u16,
        Buffer: name.as_mut_ptr(),
    };
    let object_attributes = OBJECT_ATTRIBUTES {
        Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: directory.as_raw_handle().cast(),
        ObjectName: &object_name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: std::ptr::null(),
        SecurityQualityOfService: std::ptr::null(),
    };
    let mut io_status = IO_STATUS_BLOCK::default();
    let mut handle = std::ptr::null_mut();
    // SAFETY: the structures and the UTF-16 leaf outlive the call and
    // RootDirectory is a live directory handle owned by the caller. FILE_OPEN
    // never creates; FILE_OPEN_REPARSE_POINT opens a link itself, not its target.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &object_attributes,
            &mut io_status,
            std::ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            std::ptr::null(),
            0,
        )
    };
    if status < 0 {
        // SAFETY: accepts any NTSTATUS returned by NtCreateFile.
        let code = unsafe { RtlNtStatusToDosError(status) };
        return Err(std::io::Error::from_raw_os_error(code as i32));
    }
    if handle.is_null() {
        return Err(std::io::Error::other("relative open returned no handle"));
    }
    // SAFETY: successful NtCreateFile returned a new owned handle.
    Ok(unsafe { std::fs::File::from_raw_handle(handle.cast()) })
}

/// Create-only rename of the object currently named `source` to `target`
/// inside one retained directory. Fails with `AlreadyExists` when `target` is
/// occupied and `NotFound` when `source` is absent.
#[cfg(windows)]
pub(crate) fn windows_rename_no_replace_relative(
    directory: &std::fs::File,
    source: &std::ffi::OsStr,
    target: &std::ffi::OsStr,
) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = windows_open_leaf_relative(
        directory,
        source,
        DELETE,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
    )?;
    windows_rename_open_file_relative(directory, &file, target, false)
}

/// Checked name exchange for a retained directory, built from handle-bound
/// operations because Windows has no atomic exchange or compare-and-replace.
///
/// `replacement` is an open handle (DELETE access) to the new file currently
/// named `replacement_name`. On success `target` names the replacement and the
/// object that previously held `target` is named `replacement_name`, exactly
/// as after `renameat2(RENAME_EXCHANGE)`, so callers can validate the
/// displaced object after publication and roll back.
///
/// The old target is opened by handle without following a reparse point and
/// with a share mode that denies concurrent writers (`FILE_SHARE_READ |
/// FILE_SHARE_DELETE`), and every later step renames that handle, not a name.
/// The object moved away is therefore always the one the handle verified,
/// even if the name is swapped concurrently. Residual window: between moving
/// the old object aside and publishing the replacement the target name does
/// not exist, so a reader can see it absent, a concurrent creator of the name
/// wins (the replacement then fails with `AlreadyExists`, the old file is put
/// back when its name is still free), and a crash leaves the old content under
/// a `.mini-agent-*` sibling name instead of losing it.
#[cfg(windows)]
pub(crate) fn windows_exchange_open_file_relative(
    directory: &std::fs::File,
    replacement: &std::fs::File,
    replacement_name: &std::ffi::OsStr,
    target: &std::ffi::OsStr,
) -> std::io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ,
    };

    let old = retry_windows_lock_violation(
        || {
            windows_open_leaf_relative(
                directory,
                target,
                DELETE,
                FILE_SHARE_READ | FILE_SHARE_DELETE,
            )
        },
        || false,
    )?;
    if old.metadata()?.file_attributes() & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)
        != 0
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "workspace replacement target is not a regular file",
        ));
    }
    let aside = std::ffi::OsString::from(format!(".mini-agent-{}", uuid::Uuid::new_v4()));
    retry_windows_lock_violation(
        || windows_rename_open_file_relative(directory, &old, &aside, false),
        || false,
    )?;
    let publish = retry_windows_lock_violation(
        || windows_rename_open_file_relative(directory, replacement, target, false),
        || false,
    );
    if let Err(error) = publish {
        // Put the verified old object back; create-only, so a file somebody
        // created meanwhile is never overwritten (the old content then stays
        // under `aside`, reported by the error).
        return match windows_rename_open_file_relative(directory, &old, target, false) {
            Ok(()) => Err(error),
            Err(restore) => Err(std::io::Error::new(
                error.kind(),
                format!(
                    "{error}; the previous file was kept as {} ({restore})",
                    aside.to_string_lossy()
                ),
            )),
        };
    }
    windows_rename_open_file_relative(directory, &old, replacement_name, false).map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!(
                "{error}; the previous file was kept as {}",
                aside.to_string_lossy()
            ),
        )
    })
}

/// Delete the object behind `file` (opened with DELETE access). POSIX
/// semantics unlink the name at once even while other handles (scanners,
/// indexers, readers) keep the object alive; older systems fall back to the
/// classic delete-on-close disposition.
#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_mark_open_file_deleted(file: &std::fs::File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO,
        FILE_DISPOSITION_INFO_EX, FileDispositionInfo, FileDispositionInfoEx,
        SetFileInformationByHandle,
    };
    let extended = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    };
    // SAFETY: `file` owns a live handle with DELETE access and `extended` has
    // the layout required by FileDispositionInfoEx.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle().cast(),
            FileDispositionInfoEx,
            (&extended as *const FILE_DISPOSITION_INFO_EX).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    if ok != 0 {
        return Ok(());
    }
    let information = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: as above, with the FileDispositionInfo layout.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle().cast(),
            FileDispositionInfo,
            (&information as *const FILE_DISPOSITION_INFO).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Open the regular file named `target` in a retained directory by handle with
/// a share mode that denies concurrent writers (`FILE_SHARE_READ |
/// FILE_SHARE_DELETE`), then verify on that handle that it is the approved
/// object (`expected`) holding the approved bytes (`base`). Because writers are
/// excluded for as long as the handle lives, the verification cannot be
/// invalidated before the handle is moved or deleted.
#[cfg(windows)]
fn windows_open_verified_leaf_relative(
    directory: &std::fs::File,
    target: &std::ffi::OsStr,
    expected: &CheckedMetadata,
    base: &ContentDigest,
    path: &Path,
    cancellation_requested: impl Fn() -> bool,
) -> std::io::Result<std::fs::File> {
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_SHARE_DELETE, FILE_SHARE_READ};
    let old = retry_windows_lock_violation(
        || {
            windows_open_leaf_relative(
                directory,
                target,
                DELETE,
                FILE_SHARE_READ | FILE_SHARE_DELETE,
            )
        },
        cancellation_requested,
    )?;
    let actual = checked_file_metadata(&old)?;
    if !actual.is_file() || actual.file_type().is_symlink() {
        return Err(path_changed_error(path));
    }
    ensure_same_file(path, expected, &actual)?;
    if !base.matches_file(&old)? {
        return Err(stale_content_error(path));
    }
    Ok(old)
}

/// Put `old` back under `target` create-only after a failed step. A name that
/// was created meanwhile is never overwritten; the previous file then stays
/// under `aside`, which the returned error names.
#[cfg(windows)]
fn windows_restore_aside(
    directory: &std::fs::File,
    old: &std::fs::File,
    target: &std::ffi::OsStr,
    aside: &std::ffi::OsStr,
    error: std::io::Error,
) -> std::io::Error {
    match retry_windows_lock_violation(
        || windows_rename_open_file_relative(directory, old, target, false),
        || false,
    ) {
        Ok(()) => error,
        Err(restore) => std::io::Error::new(
            error.kind(),
            format!(
                "{error}; the previous file was kept as {} ({restore})",
                aside.to_string_lossy()
            ),
        ),
    }
}

/// By-handle checked replacement of `target` by `replacement` (an open handle
/// with DELETE access to the new file) inside a retained directory.
///
/// The old file is opened without following a reparse point and with writers
/// excluded, verified against `expected` and `base`, moved aside by that same
/// handle, and the replacement is published create-only. A failed publication
/// puts the old object back create-only. The old object is deleted last. A
/// concurrent writer therefore either holds the file open (the open is
/// refused) or changed it before the verification (the replacement is refused);
/// no name-based check-then-replace gap remains. Residual window: between the
/// move aside and the publication the target name does not exist.
#[cfg(windows)]
pub(crate) fn windows_checked_replace_leaf_relative(
    directory: &std::fs::File,
    replacement: &std::fs::File,
    target: &std::ffi::OsStr,
    expected: &CheckedMetadata,
    base: &ContentDigest,
    path: &Path,
    cancellation_requested: impl Fn() -> bool,
) -> std::io::Result<()> {
    let old = windows_open_verified_leaf_relative(
        directory,
        target,
        expected,
        base,
        path,
        &cancellation_requested,
    )?;
    let aside = std::ffi::OsString::from(format!(".mini-agent-{}", uuid::Uuid::new_v4()));
    retry_windows_lock_violation(
        || windows_rename_open_file_relative(directory, &old, &aside, false),
        &cancellation_requested,
    )?;
    let publish = retry_windows_lock_violation(
        || windows_rename_open_file_relative(directory, replacement, target, false),
        || false,
    );
    if let Err(error) = publish {
        return Err(windows_restore_aside(
            directory, &old, target, &aside, error,
        ));
    }
    // The replacement is published; the displaced object is no longer named by
    // anything the user can see. Failing to delete it only leaves a hidden file.
    let _ = windows_mark_open_file_deleted(&old);
    Ok(())
}

/// By-handle checked retirement of `target`: verify as for replacement, move
/// the exact verified object aside (freeing the name at once) and delete it.
#[cfg(windows)]
pub(crate) fn windows_retire_leaf_relative(
    directory: &std::fs::File,
    target: &std::ffi::OsStr,
    expected: &CheckedMetadata,
    base: &ContentDigest,
    path: &Path,
) -> std::io::Result<()> {
    let old =
        windows_open_verified_leaf_relative(directory, target, expected, base, path, || false)?;
    let aside = std::ffi::OsString::from(format!(".mini-agent-{}", uuid::Uuid::new_v4()));
    retry_windows_lock_violation(
        || windows_rename_open_file_relative(directory, &old, &aside, false),
        || false,
    )?;
    if let Err(error) = windows_mark_open_file_deleted(&old) {
        return Err(windows_restore_aside(
            directory, &old, target, &aside, error,
        ));
    }
    Ok(())
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments, unsafe_code)]
fn atomic_write_platform(
    canonical_root: &Path,
    relative_parent: &Path,
    leaf: &std::ffi::OsStr,
    contents: &[u8],
    approved_root: &CheckedMetadata,
    approved_parent: Option<&CheckedMetadata>,
    expected_content: Option<&ContentDigest>,
    mode: AtomicWriteMode,
    durability: AtomicWriteDurability,
    failure: AtomicWriteFailure,
    cancellation: &AtomicWriteCancellation,
) -> std::io::Result<()> {
    // Fault injection is test-only; production builds never read it.
    #[cfg(not(test))]
    let _ = failure;
    use std::io::Write;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_CREATE, FILE_NON_DIRECTORY_FILE, FILE_OPEN_REPARSE_POINT,
        FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
    };
    use windows_sys::Win32::Foundation::{
        GENERIC_WRITE, OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, UNICODE_STRING,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_NORMAL, FILE_DISPOSITION_INFO, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, FileDispositionInfo,
        SYNCHRONIZE, SetFileInformationByHandle,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

    fn delete_open_file(file: &std::fs::File) {
        let information = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: `file` owns a live handle with DELETE access and
        // `information` has the layout required by FileDispositionInfo.
        let _ = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle().cast(),
                FileDispositionInfo,
                (&information as *const FILE_DISPOSITION_INFO).cast(),
                std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        };
    }

    fn rename_open_file(
        directory: &std::fs::File,
        file: &std::fs::File,
        name: &std::ffi::OsStr,
        replace: bool,
        cancellation: &AtomicWriteCancellation,
    ) -> std::io::Result<()> {
        let operation = || {
            let result = windows_rename_open_file_relative(directory, file, name, replace);
            #[cfg(test)]
            if result.as_ref().err().is_some_and(is_windows_lock_violation)
                && let Some(probe) = &cancellation.0.publication_probe
                && probe.point == AtomicWriteProbePoint::AfterRetry
            {
                probe.pause();
            }
            result
        };
        #[cfg(test)]
        if cancellation
            .0
            .publication_probe
            .as_ref()
            .is_some_and(|probe| probe.point == AtomicWriteProbePoint::AfterRetry)
        {
            let clock = std::cell::Cell::new(std::time::Instant::now());
            return retry_windows_lock_violation_with(
                operation,
                || cancellation.cancellation_requested(),
                || clock.get(),
                |delay| clock.set(clock.get() + delay),
            );
        }
        retry_windows_lock_violation(operation, || cancellation.cancellation_requested())
    }

    fn open_verified_directory(
        path: &Path,
        expected: &CheckedMetadata,
    ) -> std::io::Result<std::fs::File> {
        let directory = std::fs::OpenOptions::new()
            .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let opened = checked_file_metadata(&directory)?;
        if !opened.is_dir() {
            return Err(path_changed_error(path));
        }
        ensure_same_file(path, expected, &opened)?;
        Ok(directory)
    }

    fn create_relative_temp(
        directory: &std::fs::File,
        name: &std::ffi::OsStr,
    ) -> std::io::Result<std::fs::File> {
        let mut name: Vec<u16> = name.encode_wide().collect();
        let name_bytes = name
            .len()
            .checked_mul(std::mem::size_of::<u16>())
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "atomic temp name is too long",
                )
            })?;
        if name.is_empty() || name_bytes > u16::MAX as usize {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "atomic temp name is invalid",
            ));
        }
        let object_name = UNICODE_STRING {
            Length: name_bytes as u16,
            MaximumLength: name_bytes as u16,
            Buffer: name.as_mut_ptr(),
        };
        let object_attributes = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: directory.as_raw_handle().cast(),
            ObjectName: &object_name,
            Attributes: OBJ_CASE_INSENSITIVE,
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        let mut io_status = IO_STATUS_BLOCK::default();
        let mut handle = std::ptr::null_mut();
        // SAFETY: all structures and the UTF-16 name remain live for the call;
        // RootDirectory is an identity-verified directory handle; FILE_CREATE
        // provides exclusive creation relative to that handle. Metadata is
        // validated on this retained object before private bytes are written;
        // GENERIC_WRITE does not include FILE_READ_ATTRIBUTES on Windows.
        let status = unsafe {
            NtCreateFile(
                &mut handle,
                GENERIC_WRITE | DELETE | SYNCHRONIZE | FILE_READ_ATTRIBUTES,
                &object_attributes,
                &mut io_status,
                std::ptr::null(),
                FILE_ATTRIBUTE_NORMAL,
                0,
                FILE_CREATE,
                FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
                std::ptr::null(),
                0,
            )
        };
        if status < 0 {
            #[cfg(test)]
            eprintln!(
                "WINDOWS_ATOMIC_WRITE_NATIVE_FAILURE stage=temp_create ntstatus=0x{:08x}",
                status as u32
            );
            // SAFETY: the conversion accepts any NTSTATUS returned by NtCreateFile.
            let code = unsafe { RtlNtStatusToDosError(status) };
            return Err(std::io::Error::from_raw_os_error(code as i32));
        }
        if handle.is_null() {
            return Err(std::io::Error::other(
                "relative temp creation returned no handle",
            ));
        }
        // SAFETY: successful NtCreateFile returned a new owned handle.
        Ok(unsafe { std::fs::File::from_raw_handle(handle.cast()) })
    }

    cancellation.check()?;
    ensure_same_file(
        canonical_root,
        approved_root,
        &observe_windows_atomic!("root_metadata", checked_path_metadata(canonical_root))?,
    )?;
    let parent = canonical_root.join(relative_parent);
    let parent_metadata =
        observe_windows_atomic!("parent_metadata", checked_path_metadata(&parent))?;
    if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
        return Err(path_changed_error(&parent));
    }
    if let Some(approved) = approved_parent {
        ensure_same_file(&parent, approved, &parent_metadata)?;
    }
    let directory = observe_windows_atomic!(
        "open_verified_directory",
        open_verified_directory(&parent, &parent_metadata)
    )?;
    if let Some(approved) = approved_parent {
        ensure_same_file(&parent, approved, &checked_file_metadata(&directory)?)?;
    }

    let target = parent.join(leaf);
    let initial_target: Option<CheckedMetadata> = match checked_path_metadata(&target) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(path_changed_error(&target));
        }
        Ok(_) if mode.create_only() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "atomic create target already exists",
            ));
        }
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return observe_windows_atomic!("initial_target_metadata", Err(error)),
    };
    observe_windows_atomic!(
        "parent_identity_before_create",
        ensure_same_file(&parent, &parent_metadata, &checked_path_metadata(&parent)?)
    )?;

    #[cfg(test)]
    cancellation.probe_before_temp_creation();

    // NtCreateFile binds exclusive temp creation directly to the held,
    // identity-verified directory handle. No mutable pathname or attacker
    // directory ACL participates in the temp file's creation.
    let mut bound_file = None;
    for _ in 0..128 {
        let temp_name = format!(".zswrite.{}.tmp", uuid::Uuid::new_v4().simple());
        let file = match observe_windows_atomic!(
            "temp_create",
            create_relative_temp(&directory, std::ffi::OsStr::new(&temp_name))
        ) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        bound_file = Some(file);
        break;
    }
    let mut file = bound_file.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not allocate a unique atomic-write temp file",
        )
    })?;

    if mode.private() {
        // Initialize only this exclusive empty image, before private bytes.
        // The central helper installs the explicit current-user owner and
        // protected DACL on the retained object, including elevated tokens.
        if let Err(error) = observe_windows_atomic!(
            "temp_private_setup",
            private::prepare_new_private_file(&file)
        ) {
            delete_open_file(&file);
            return Err(error);
        }
    }

    #[cfg(test)]
    if failure == AtomicWriteFailure::Write {
        delete_open_file(&file);
        return Err(std::io::Error::other("injected atomic-write failure"));
    }
    // NTFS journals the rename itself; syncing the contents first makes the
    // published file durable (FlushFileBuffers).
    let write_result = observe_windows_atomic!("temp_write", file.write_all(contents))
        .and_then(|()| observe_windows_atomic!("temp_flush", file.flush()))
        .and_then(|()| {
            if durability == AtomicWriteDurability::Sync {
                observe_windows_atomic!("temp_sync", file.sync_all())
                    .inspect(|_| record_durable_sync())
            } else {
                Ok(())
            }
        });
    if let Err(error) = write_result {
        delete_open_file(&file);
        return Err(error);
    }
    if let Err(error) = cancellation.check() {
        delete_open_file(&file);
        return Err(error);
    }
    #[cfg(test)]
    if failure == AtomicWriteFailure::Rename {
        delete_open_file(&file);
        return Err(std::io::Error::other("injected atomic-rename failure"));
    }

    // When the directory is still reachable at its approved path, preserve
    // the same-target check used by the Unix implementation. If the directory
    // itself was renamed, the created file's current parent remains authoritative.
    let parent_still_reachable = checked_path_metadata(&parent)
        .is_ok_and(|current| current.identity == parent_metadata.identity);
    if parent_still_reachable {
        let current_target = match checked_path_metadata(&target) {
            Ok(metadata) => Some(metadata),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                delete_open_file(&file);
                return observe_windows_atomic!("current_target_metadata", Err(error));
            }
        };
        let same_target = match (initial_target.as_ref(), current_target.as_ref()) {
            (None, None) => true,
            (Some(before), Some(after)) => before.identity == after.identity,
            _ => false,
        };
        if !same_target {
            delete_open_file(&file);
            return Err(path_changed_error(&target));
        }
        // See the Unix implementation: identity alone cannot detect an
        // in-place rewrite of the approved file.
        if let Some(expected) = expected_content {
            let unchanged = match std::fs::File::open(&target) {
                Ok(current) => expected.matches_file(&current),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error),
            };
            match unchanged {
                Ok(true) => {}
                Ok(false) => {
                    delete_open_file(&file);
                    return Err(stale_content_error(&target));
                }
                Err(error) => {
                    delete_open_file(&file);
                    return Err(error);
                }
            }
        }
    }

    // An approved replacement of an existing file is bound to the verified
    // object by handle instead of checking the name and then replacing it.
    let checked_replace = match (initial_target.as_ref(), expected_content) {
        (Some(initial), Some(base)) if !mode.create_only() => Some((initial, base)),
        (None, Some(_)) if !mode.create_only() => {
            delete_open_file(&file);
            return Err(stale_content_error(&target));
        }
        _ => None,
    };
    let publish_result = observe_windows_atomic!(
        "publication",
        cancellation.publish(|| {
            observe_windows_atomic!("rename", {
                if let Some((initial, base)) = checked_replace {
                    windows_checked_replace_leaf_relative(
                        &directory,
                        &file,
                        leaf,
                        initial,
                        base,
                        &target,
                        || cancellation.cancellation_requested(),
                    )
                } else {
                    rename_open_file(&directory, &file, leaf, !mode.create_only(), cancellation)
                }
            })
        })
    );
    if let Err(error) = publish_result {
        delete_open_file(&file);
        return Err(error);
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
#[allow(clippy::too_many_arguments)]
fn atomic_write_platform(
    canonical_root: &Path,
    relative_parent: &Path,
    leaf: &std::ffi::OsStr,
    contents: &[u8],
    approved_root: &CheckedMetadata,
    approved_parent: Option<&CheckedMetadata>,
    expected_content: Option<&ContentDigest>,
    mode: AtomicWriteMode,
    durability: AtomicWriteDurability,
    failure: AtomicWriteFailure,
    cancellation: &AtomicWriteCancellation,
) -> std::io::Result<()> {
    use std::io::Write;

    let _ = failure;
    fn remove_if_owned(path: &Path, identity: &CheckedMetadata) {
        let still_ours = checked_path_metadata(path)
            .is_ok_and(|metadata| identity.identity == metadata.identity);
        if still_ours {
            let _ = std::fs::remove_file(path);
        }
    }

    cancellation.check()?;
    let parent = canonical_root.join(relative_parent);
    ensure_same_file(
        canonical_root,
        approved_root,
        &checked_path_metadata(canonical_root)?,
    )?;
    let parent_metadata = checked_path_metadata(&parent)?;
    if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
        return Err(path_changed_error(&parent));
    }
    if let Some(approved) = approved_parent {
        ensure_same_file(&parent, approved, &parent_metadata)?;
    }

    let target = parent.join(leaf);
    match std::fs::symlink_metadata(&target) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(path_changed_error(&target));
        }
        Ok(_) if mode.create_only() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "atomic create target already exists",
            ));
        }
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "atomic replacement is unsupported on this platform",
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let temp = parent.join(format!(".zswrite.{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let temp_identity = checked_file_metadata(&file)?;
    #[cfg(test)]
    let write_result = if failure == AtomicWriteFailure::Write {
        Err(std::io::Error::other("injected atomic-write failure"))
    } else {
        file.write_all(contents).and_then(|()| file.flush())
    };
    #[cfg(not(test))]
    let write_result = file.write_all(contents).and_then(|()| file.flush());
    if let Err(error) = write_result {
        drop(file);
        remove_if_owned(&temp, &temp_identity);
        return Err(error);
    }
    if durability == AtomicWriteDurability::Sync
        && let Err(error) = file.sync_all()
    {
        drop(file);
        remove_if_owned(&temp, &temp_identity);
        return Err(error);
    }
    if let Err(error) = cancellation.check() {
        drop(file);
        remove_if_owned(&temp, &temp_identity);
        return Err(error);
    }
    drop(file);

    let current_parent = match checked_path_metadata(&parent) {
        Ok(metadata) => metadata,
        Err(error) => {
            remove_if_owned(&temp, &temp_identity);
            return Err(error);
        }
    };
    if current_parent.file_type().is_symlink()
        || ensure_same_file(&parent, &parent_metadata, &current_parent).is_err()
    {
        remove_if_owned(&temp, &temp_identity);
        return Err(path_changed_error(&target));
    }
    match std::fs::symlink_metadata(&target) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Ok(_) => {
            remove_if_owned(&temp, &temp_identity);
            return Err(path_changed_error(&target));
        }
        Err(error) => {
            remove_if_owned(&temp, &temp_identity);
            return Err(error);
        }
    }
    if !checked_path_metadata(&temp)
        .is_ok_and(|metadata| temp_identity.identity == metadata.identity)
    {
        return Err(path_changed_error(&target));
    }
    #[cfg(test)]
    if failure == AtomicWriteFailure::Rename {
        remove_if_owned(&temp, &temp_identity);
        return Err(std::io::Error::other("injected atomic-rename failure"));
    }
    if let Err(error) = cancellation.publish(|| std::fs::rename(&temp, &target)) {
        remove_if_owned(&temp, &temp_identity);
        return Err(error);
    }
    if durability == AtomicWriteDurability::Sync {
        // Best effort: not every platform can open a directory to sync it.
        let _ = std::fs::File::open(&parent).and_then(|directory| directory.sync_all());
    }
    Ok(())
}

/// Follow a symlink (or chain of symlinks) to the file it ultimately points at,
/// so an atomic write replaces that file rather than the link.
///
/// Relative link targets are resolved against the directory of the link that
/// produced them, matching POSIX semantics. The number of hops is bounded (as
/// the kernel bounds `MAXSYMLINKS`) to avoid looping on a cyclic link. If `path`
/// is not a symlink, or a link is broken/unreadable, the best path resolved so
/// far is returned — so a plain file, a new file, or a broken link all behave
/// sensibly (we just write to that path).
pub(crate) async fn resolve_symlink_target(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    for _ in 0..40 {
        match tokio::fs::symlink_metadata(&current).await {
            Ok(meta) if meta.file_type().is_symlink() => match tokio::fs::read_link(&current).await
            {
                Ok(target) => {
                    current = if target.is_absolute() {
                        target
                    } else if let Some(parent) = current.parent() {
                        parent.join(target)
                    } else {
                        target
                    };
                }
                Err(_) => break,
            },
            _ => break,
        }
    }
    current
}

pub fn expand_tilde(s: &str) -> String {
    let Some(home) = crate::paths::process_home_dir() else {
        return s.to_string();
    };

    if s == "~" || s == "$HOME" {
        return home.to_string_lossy().to_string();
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return expand_home_relative(&home, rest)
            .to_string_lossy()
            .to_string();
    }
    if let Some(rest) = s.strip_prefix("$HOME/") {
        return expand_home_relative(&home, rest)
            .to_string_lossy()
            .to_string();
    }
    s.to_string()
}

/// Resolve a path relative to `home` without allowing parent components to
/// traverse above it.
fn expand_home_relative(home: &Path, relative: &str) -> PathBuf {
    let mut expanded = home.to_path_buf();
    let mut depth = 0;

    for component in Path::new(relative).components() {
        match component {
            std::path::Component::Normal(part) => {
                expanded.push(part);
                depth += 1;
            }
            std::path::Component::ParentDir if depth > 0 => {
                expanded.pop();
                depth -= 1;
            }
            std::path::Component::ParentDir
            | std::path::Component::CurDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {}
        }
    }

    expanded
}

pub(crate) use private::prepare_new_private_file;
#[cfg(all(windows, feature = "mcp"))]
pub(crate) use private::prepare_new_private_file_from_security_handle;

#[cfg(test)]
mod tests {
    use super::*;

    use crate::tests::support::temp::TempDir;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn atomic_create_publication_collision_keeps_winner_and_reports_already_exists() {
        let directory = TempDir::new_canonical("atomic-create-collision");
        let path = directory.path().join("writer.lock");
        let (cancellation, probe) =
            AtomicWriteCancellation::with_blocking_publication_probe_for_test();

        std::thread::scope(|scope| {
            let contender = scope.spawn(|| {
                atomic_write_within_sync_impl(
                    directory.path(),
                    &path,
                    b"contender",
                    None,
                    None,
                    AtomicWriteMode::CreateNew,
                    AtomicWriteDurability::Sync,
                    AtomicWriteFailure::None,
                    &cancellation,
                )
            });
            probe.wait_until_reached();
            let winner = atomic_create_sync(&path, b"winner");
            probe.resume();

            winner.expect("publish the winner while the contender is paused before rename");
            let error = contender.join().unwrap().unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists, "{error}");
            assert_eq!(error.raw_os_error(), Some(libc::EEXIST));
        });

        assert_eq!(std::fs::read(&path).unwrap(), b"winner");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn lexical_normalize_table() {
        let case = |input: &str, expected: &str| {
            assert_eq!(
                lexical_normalize(Path::new(input)),
                PathBuf::from(expected),
                "{input}"
            );
        };
        case("/a/b/../c/./d", "/a/c/d");
        case("/a/../..", "/");
        case("/..", "/");
        case("a/./b/../c", "a/c");
        case("../docs/x", "../docs/x");
        case("a/../../x", "../x");
        case("../../a", "../../a");
        case("", "");
        case(".", "");
        #[cfg(windows)]
        {
            case(r"C:\a\..\..\b", r"C:\b");
        }
        assert_eq!(
            absolute_lexical_from_base(Path::new("/base"), Path::new("x/../y")),
            PathBuf::from("/base/y")
        );
        assert_eq!(
            absolute_lexical_from_base(Path::new("/base"), Path::new("/abs/./z")),
            PathBuf::from("/abs/z")
        );
    }

    #[test]
    fn content_digest_file_checks_preserve_shared_cursors() {
        use std::io::{Seek, SeekFrom};
        let temp = TempDir::new("digest-cursor");
        let path = temp.path().join("document");
        let content = vec![b'a'; 128 * 1024];
        std::fs::write(&path, &content).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        file.seek(SeekFrom::Start(7)).unwrap();
        let digest = ContentDigest::of(&content);
        assert!(digest.matches_file(&file).unwrap());
        assert_eq!(file.stream_position().unwrap(), 7);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let barrier = barrier.clone();
                let file = file.try_clone().unwrap();
                std::thread::spawn(move || {
                    barrier.wait();
                    for _ in 0..8 {
                        assert!(digest.matches_file(&file).unwrap());
                    }
                })
            })
            .collect();
        for reader in readers {
            reader.join().unwrap();
        }
        assert_eq!(file.stream_position().unwrap(), 7);
    }

    #[test]
    fn content_digest_reader_stops_at_one_sentinel_byte() {
        struct InterruptedOnce<R> {
            inner: R,
            interrupted: bool,
        }
        impl<R: std::io::Read> std::io::Read for InterruptedOnce<R> {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                if std::mem::take(&mut self.interrupted) {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                self.inner.read(buffer)
            }
        }
        for len in [0, 1, 65_535, 65_536, 65_537] {
            let digest = ContentDigest::of(&vec![b'a'; len]);
            for extra in [0, 1, 65_536] {
                let mut reader = InterruptedOnce {
                    inner: std::io::Cursor::new(vec![b'a'; len + extra]),
                    interrupted: true,
                };
                assert_eq!(digest.matches_reader(&mut reader).unwrap(), extra == 0);
                assert_eq!(reader.inner.position(), (len + extra.min(1)) as u64);
            }
            let mut short = std::io::Cursor::new(vec![b'a'; len.saturating_sub(1)]);
            assert_eq!(digest.matches_reader(&mut short).unwrap(), len == 0);
            let mut changed = std::io::Cursor::new(vec![b'b'; len]);
            assert_eq!(digest.matches_reader(&mut changed).unwrap(), len == 0);
        }
    }

    #[test]
    fn windows_file_identity_uses_stable_handle_information() {
        let source = include_str!("fs.rs");
        assert!(source.contains("GetFileInformationByHandleEx"));
        assert!(source.contains("FileIdInfo"));
        assert!(source.contains("file_id: [u8; 16]"));
        assert!(source.contains("file_id == [0; 16]"));
        assert!(source.contains("access_mode(0)"));
        assert!(source.contains("spawn_blocking(move || checked_owned_file(file, metadata))"));
        assert!(source.contains("struct CheckedMetadata"));
        let stable_identity = source
            .split("pub(crate) fn windows_file_identity")
            .nth(1)
            .and_then(|source| source.split("enum FileIdentity").next())
            .expect("Windows stable-handle identity implementation missing");
        assert!(!stable_identity.contains(concat!(".", "volume_serial_number()")));
        assert!(!stable_identity.contains(concat!(".", "file_index()")));
        assert!(!stable_identity.contains(concat!(".", "number_of_links()")));
    }

    #[cfg(windows)]
    #[test]
    fn windows_file_identity_preserves_full_kernel_identity_and_link_count() {
        let directory = TempDir::new("windows_identity");
        let original = directory.path().join("original.txt");
        let linked = directory.path().join("linked.txt");
        std::fs::write(&original, b"identity").expect("write original");
        std::fs::hard_link(&original, &linked).expect("create hard link");

        let original = std::fs::File::open(original).expect("open original");
        let linked = std::fs::File::open(linked).expect("open hard link");
        let original_identity = windows_file_identity(&original).expect("query original identity");
        let linked_identity = windows_file_identity(&linked).expect("query linked identity");

        assert_eq!(
            original_identity.volume_serial_number,
            linked_identity.volume_serial_number
        );
        assert_eq!(original_identity.file_id, linked_identity.file_id);
        assert_ne!(original_identity.file_id, [0; 16]);
        assert_eq!(windows_file_link_count(&original).unwrap(), 2);
        assert_eq!(windows_file_link_count(&linked).unwrap(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn windows_file_identity_rejects_unsupported_zero_identifier() {
        assert!(validated_windows_file_identity(7, [0; 16]).is_err());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn checked_metadata_keeps_unlinked_approved_object_alive_and_rejects_replacement() {
        let directory = TempDir::new("retained_handle");
        let path = directory.path().join("checked.txt");
        let moved = directory.path().join("moved.txt");
        std::fs::write(&path, b"approved object").expect("write original");
        let checked = checked_path_metadata(&path).expect("capture original identity");

        std::fs::rename(&path, &moved).expect("move original");
        std::fs::remove_file(&moved).expect("unlink original while retained handle is live");
        std::fs::write(&path, b"replacement").expect("write replacement");
        let replacement = checked_path_metadata(&path).expect("capture replacement identity");

        assert!(ensure_same_file(&path, &checked, &replacement).is_err());
        assert!(checked.handle.metadata().is_ok());
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<CheckedMetadata>();
    }

    #[cfg(unix)]
    #[test]
    fn checked_path_and_open_file_metadata_use_the_same_identity() {
        let directory = TempDir::new("path_and_file_identity");
        let path = directory.path().join("checked.txt");
        std::fs::write(&path, b"identity").expect("write checked file");

        let path_metadata = checked_path_metadata(&path).expect("capture path identity");
        let file = std::fs::File::open(&path).expect("open checked file");
        let file_metadata = checked_file_metadata(&file).expect("capture file identity");

        ensure_same_file(&path, &path_metadata, &file_metadata)
            .expect("path and open handle must identify the same file");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_real_identity_parser_validates_fixed_attribute_layout() {
        let mut buffer = vec![0u8; 24];
        buffer[..4].copy_from_slice(&24u32.to_ne_bytes());
        buffer[4..8].copy_from_slice(&11i32.to_ne_bytes());
        buffer[8..12].copy_from_slice(&22i32.to_ne_bytes());
        buffer[12..16].copy_from_slice(&1u32.to_ne_bytes());
        buffer[16..24].copy_from_slice(&33u64.to_ne_bytes());

        assert_eq!(
            parse_macos_real_file_identity(&buffer).unwrap(),
            MacOsRealFileIdentity {
                filesystem: [11, 22],
                object_type: 1,
                file_id: 33,
            }
        );
        buffer[..4].copy_from_slice(&23u32.to_ne_bytes());
        assert!(parse_macos_real_file_identity(&buffer).is_err());
        assert!(parse_macos_real_file_identity(&buffer[..20]).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_checked_identity_accepts_the_data_volume_alias() {
        let directory = TempDir::new("data_volume_alias");
        let path = directory.path().join("checked.txt");
        std::fs::write(&path, b"identity").expect("write checked file");
        let relative = path
            .strip_prefix("/")
            .expect("temporary directory must be absolute");
        let data_volume_path = Path::new("/System/Volumes/Data").join(relative);
        if !data_volume_path.exists() {
            return;
        }

        let lexical = checked_path_metadata(&path).expect("capture lexical identity");
        let data_volume =
            checked_path_metadata(&data_volume_path).expect("capture data-volume identity");
        ensure_same_file(&path, &lexical, &data_volume)
            .expect("firmlink aliases must preserve live filesystem and inode identity");
    }

    #[cfg(unix)]
    #[test]
    #[allow(unsafe_code)]
    fn checked_path_metadata_is_nonblocking_for_fifo() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::FileTypeExt;
        #[cfg(target_os = "linux")]
        use std::os::unix::fs::PermissionsExt;

        let directory = TempDir::new("metadata_handle");
        let fifo = directory.path().join("event.fifo");
        let fifo_name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: the path is NUL-terminated and points into a live CString.
        assert_eq!(unsafe { libc::mkfifo(fifo_name.as_ptr(), 0o600) }, 0);
        let fifo_metadata = checked_path_metadata(&fifo).expect("open FIFO metadata handle");
        assert!(fifo_metadata.file_type().is_fifo());

        #[cfg(target_os = "linux")]
        {
            let unreadable = directory.path().join("unreadable.txt");
            std::fs::write(&unreadable, b"metadata only").unwrap();
            std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
            let metadata = checked_path_metadata(&unreadable).expect("O_PATH needs no read access");
            assert!(metadata.is_file());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stable_path_metadata_reports_nofollow_symlink_as_path_changed() {
        use std::os::unix::fs::symlink;

        let directory = TempDir::new("stable_symlink_error");
        let target = directory.path().join("target.txt");
        let link = directory.path().join("link.txt");
        std::fs::write(&target, b"target").expect("write symlink target");
        symlink(&target, &link).expect("create symlink");

        let error = stable_path_metadata(&link)
            .await
            .expect_err("stable metadata must reject symlinks");
        assert!(is_path_changed_error(&error));
        assert!(error.to_string().contains("Path changed"));
    }

    #[cfg(unix)]
    #[test]
    fn private_file_symlink_rejection_preserves_owned_regular_file_error() {
        use std::os::unix::fs::symlink;

        let directory = TempDir::new("private_symlink_error");
        let target = directory.path().join("target.txt");
        let link = directory.path().join("link.txt");
        std::fs::write(&target, b"target").expect("write symlink target");
        symlink(&target, &link).expect("create symlink");

        let error = open_private_file(&link).expect_err("private open must reject symlinks");
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("owned regular file"));
    }

    #[test]
    fn expand_tilde_keeps_parent_traversal_within_home() {
        let home = dirs::home_dir().expect("test requires a home directory");

        assert_eq!(
            PathBuf::from(expand_tilde("~/../../etc/passwd")),
            home.join("etc/passwd")
        );
        assert_eq!(
            PathBuf::from(expand_tilde("~/../../../root/.ssh/id_rsa")),
            home.join("root/.ssh/id_rsa")
        );
        assert_eq!(
            PathBuf::from(expand_tilde("$HOME/../../../root/.ssh/id_rsa")),
            home.join("root/.ssh/id_rsa")
        );
    }

    #[test]
    fn expand_tilde_normalizes_parent_components_below_home() {
        let home = dirs::home_dir().expect("test requires a home directory");

        assert_eq!(
            PathBuf::from(expand_tilde("~/projects/mini-agent/../notes")),
            home.join("projects/notes")
        );
    }

    #[test]
    fn expand_tilde_does_not_treat_repeated_separator_as_absolute() {
        let home = dirs::home_dir().expect("test requires a home directory");

        assert_eq!(
            PathBuf::from(expand_tilde("~//etc/passwd")),
            home.join("etc/passwd")
        );
    }
}
