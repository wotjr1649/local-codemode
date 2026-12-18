//! R4 (m2-followups L3): the only place the Gateway creates a child process. Both children (the core and synth) are
//! started with a raw `CreateProcessW` whose `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` names exactly their three standard
//! handles, created suspended, checked against the Job, and resumed only when the check passes.
//!
//! The shape follows `codemode-sandbox` `windows/launcher.rs` (the pipe ends, the handle list, the attribute list,
//! the command line and its quoting, the creation mutex) and the child-side checks of `codemode-worker`
//! `mitigation.rs`; the Gateway cannot import them, so it re-implements them with the `windows` crate it already has.
//!
//! One process-wide mutex covers a whole start (it is held across no `await`) and owns the two startup slots: a child
//! whose exit could not be observed after a failed start stays in the slot of its kind until [`reap` sees its
//! process object signaled.
#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io;
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use tokio::process::{ChildStdin, ChildStdout};
use windows::Win32::Foundation::{
    HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Threading::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES,
    STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

// M3 R1/R5. The only unsafe code for object provenance lives next to the child-start
// calls. All native data stays local and transient, including file IDs and SIDs.
use std::fs::File;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, PathBuf, Prefix};
use windows::Win32::Foundation::{
    ERROR_SUCCESS, GENERIC_EXECUTE, GENERIC_READ, GetHandleInformation, HLOCAL, LocalFree,
};
use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation, DACL_SECURITY_INFORMATION,
    GetAce, GetAclInformation, GetLengthSid, GetTokenInformation, INHERIT_ONLY_ACE, IsValidAcl,
    IsValidSecurityDescriptor, IsValidSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    FILE_APPEND_DATA, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_EXECUTE,
    FILE_GENERIC_READ, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_STANDARD_INFO, FILE_TRAVERSE, FILE_TYPE_DISK, FILE_WRITE_DATA,
    FileBasicInfo, FileIdInfo, FileStandardInfo, GetDriveTypeW, GetFileInformationByHandleEx,
    GetFileType, GetFinalPathNameByHandleW, GetVolumeInformationByHandleW, READ_CONTROL,
    VOLUME_NAME_DOS, VOLUME_NAME_NT,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcessToken, PROCESS_NAME_NATIVE, QueryFullProcessImageNameW,
};

use crate::start::StartError;
use StartError::SettingsOrigin as Unproven;

type Proof<T> = Result<T, StartError>;

fn require(ok: bool) -> Proof<()> {
    ok.then_some(()).ok_or(Unproven)
}

/// Copy one OS-supplied binary SID while its token or descriptor is still owned.
/// SAFETY: sid points to a complete, live Windows SID returned in a successful OS query.
unsafe fn copy_sid(sid: PSID) -> Proof<Vec<u8>> {
    // SAFETY: the caller keeps the queried object alive and the SID is checked before copying.
    unsafe {
        require(!sid.0.is_null() && IsValidSid(sid).as_bool())?;
        let n = GetLengthSid(sid);
        require((8..=SECURITY_MAX_SID_SIZE).contains(&n))?;
        Ok(std::slice::from_raw_parts(sid.0.cast(), n as usize).to_vec())
    }
}

fn operator() -> Proof<Vec<u8>> {
    #[repr(C)]
    struct Buffer {
        user: TOKEN_USER,
        sid: [u8; SECURITY_MAX_SID_SIZE as usize],
    }
    let mut raw = HANDLE::default();
    let mut buf = Buffer {
        user: TOKEN_USER::default(),
        sid: [0; SECURITY_MAX_SID_SIZE as usize],
    };
    let mut len = 0;
    // SAFETY: query our process token only. On success we own this handle. The aligned
    // buffer is long enough for TOKEN_USER and the largest SID and stays put until copied.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw).map_err(|_| Unproven)?;
        let _token = OwnedHandle::from_raw_handle(raw.0);
        GetTokenInformation(
            raw,
            TokenUser,
            Some((&raw mut buf).cast()),
            size_of::<Buffer>() as u32,
            &mut len,
        )
        .map_err(|_| Unproven)?;
        require(len as usize <= size_of::<Buffer>() && len as usize >= size_of::<TOKEN_USER>())?;
        copy_sid(buf.user.User.Sid)
    }
}

fn trusted(sid: &[u8], user: &[u8]) -> bool {
    // Only the process user, SYSTEM, BUILTIN\Administrators and the OS installer
    // service (which normally owns the system volume root). No group expansion.
    const INSTALLER: [u32; 6] = [
        80, 956008885, 3418522649, 1831038044, 1853292631, 2271478464,
    ];
    sid == user
        || sid == [1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0]
        || sid == [1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 32, 2, 0, 0]
        || (sid.starts_with(&[1, 6, 0, 0, 0, 0, 0, 5])
            && sid[8..]
                .iter()
                .copied()
                .eq(INSTALLER.into_iter().flat_map(u32::to_le_bytes)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ObjectRole {
    Ancestor,
    SettingsDirectory,
    Settings,
    ImageDirectory,
    Image,
}

impl ObjectRole {
    fn directory(self) -> bool {
        !matches!(self, Self::Settings | Self::Image)
    }

    fn private(self) -> bool {
        matches!(self, Self::Settings | Self::SettingsDirectory)
    }
}

#[derive(PartialEq, Eq)]
struct Access {
    owner: Vec<u8>,
    entries: Vec<(u8, u8, u32, Vec<u8>)>,
}

impl Access {
    fn permits(&self, role: ObjectRole, user: &[u8]) -> bool {
        let owner_ok = if role.private() {
            self.owner == user
        } else {
            trusted(&self.owner, user)
        };
        // A grant to create an unrelated sibling on a volume or another ancestor
        // cannot change an existing pinned binding. DELETE_CHILD, DELETE, write
        // attributes, ownership and DACL changes are never in the safe set.
        let mut safe =
            FILE_GENERIC_READ.0 | FILE_GENERIC_EXECUTE.0 | GENERIC_READ.0 | GENERIC_EXECUTE.0;
        if role == ObjectRole::Ancestor {
            safe |= FILE_WRITE_DATA.0 | FILE_APPEND_DATA.0;
        }
        owner_ok
            && self.entries.iter().all(|(kind, flags, mask, sid)| {
                *kind == 1
                    || (*kind == 0
                        && (flags & INHERIT_ONLY_ACE.0 as u8 != 0
                            || mask & !safe == 0
                            || trusted(sid, user)))
            })
    }
}

struct Descriptor(PSECURITY_DESCRIPTOR);
impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: one allocation transferred by GetSecurityInfo, freed only here.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

fn access(file: &File) -> Proof<Access> {
    let mut desc = PSECURITY_DESCRIPTOR::default();
    let mut owner = PSID::default();
    let mut acl: *mut ACL = std::ptr::null_mut();
    let mut info = ACL_SIZE_INFORMATION::default();
    // SAFETY: all out-pointers are local. GetSecurityInfo supplies one allocation
    // containing both returned pointers. It remains live for the entire inspection.
    let status = unsafe {
        GetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut acl),
            None,
            Some(&mut desc),
        )
    };
    require(status == ERROR_SUCCESS && !desc.0.is_null())?;
    let descriptor = Descriptor(desc);
    // SAFETY: owner and ACL point into the successful OS response. Reject a null
    // DACL. GetAclInformation writes exactly the structure for the class requested.
    let owner = unsafe {
        require(
            IsValidSecurityDescriptor(descriptor.0).as_bool()
                && !acl.is_null()
                && IsValidAcl(acl).as_bool(),
        )?;
        GetAclInformation(
            acl,
            (&raw mut info).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
        .map_err(|_| Unproven)?;
        copy_sid(owner)?
    };
    require(info.AceCount <= 4096)?;
    let mut entries = Vec::with_capacity(info.AceCount as usize);
    for index in 0..info.AceCount {
        let mut ptr = std::ptr::null_mut();
        // SAFETY: the ACL is validated and still owned. Only the two basic ACEs
        // have this layout. Verify the size before reading the mask and SID.
        unsafe {
            GetAce(acl, index, &mut ptr).map_err(|_| Unproven)?;
            require(!ptr.is_null())?;
            let header = ptr
                .cast::<windows::Win32::Security::ACE_HEADER>()
                .read_unaligned();
            let size = usize::from(header.AceSize);
            require(matches!(header.AceType, 0 | 1) && size >= 16)?;
            let offset = std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart);
            let start = ptr.cast::<u8>().add(offset);
            require(offset + 8 + 4 * usize::from(*start.add(1)) == size)?;
            let sid = copy_sid(PSID(start.cast()))?;
            let mask = ptr.cast::<ACCESS_ALLOWED_ACE>().read_unaligned().Mask;
            entries.push((header.AceType, header.AceFlags, mask, sid));
        }
    }
    Ok(Access { owner, entries })
}

#[derive(PartialEq, Eq)]
struct ObjectFacts {
    volume: u64,
    id: [u8; 16],
    change: Option<(i64, i64, i64)>,
    access: Access,
}

fn final_name(file: &File, native: bool) -> Proof<Vec<u16>> {
    let format = if native {
        VOLUME_NAME_NT
    } else {
        VOLUME_NAME_DOS
    };
    let mut name = vec![0u16; 512];
    for _ in 0..2 {
        // SAFETY: the handle is held and the slice describes the entire writable buffer.
        let n =
            unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut name, format) }
                as usize;
        require(n > 0 && n <= 32768)?;
        if n < name.len() {
            name.truncate(n);
            return Ok(name);
        }
        name.resize(n, 0);
    }
    Err(Unproven)
}

fn inspect(file: &File, path: &Path, role: ObjectRole, user: &[u8]) -> Proof<ObjectFacts> {
    let handle = HANDLE(file.as_raw_handle());
    let mut flags = 0;
    let mut basic = FILE_BASIC_INFO::default();
    let mut standard = FILE_STANDARD_INFO::default();
    let mut id = FILE_ID_INFO::default();
    // SAFETY: file stays open. The buffer type and size match each requested information class.
    unsafe {
        require(GetFileType(handle) == FILE_TYPE_DISK)?;
        GetHandleInformation(handle, &mut flags).map_err(|_| Unproven)?;
        GetFileInformationByHandleEx(
            handle,
            FileBasicInfo,
            (&raw mut basic).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
        .map_err(|_| Unproven)?;
        GetFileInformationByHandleEx(
            handle,
            FileStandardInfo,
            (&raw mut standard).cast(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        )
        .map_err(|_| Unproven)?;
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&raw mut id).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
        .map_err(|_| Unproven)?;
    }
    require(flags & HANDLE_FLAG_INHERIT.0 == 0 && standard.DeletePending == 0)?;
    if basic.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(StartError::SettingsLink);
    }
    if role.directory() != (standard.Directory != 0)
        || role.directory() != (basic.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0)
    {
        return Err(StartError::SettingsMissing);
    }
    require(role.directory() || standard.NumberOfLinks == 1)?;
    require(id.FileId.Identifier != [0; 16])?;
    let path_units = r"\\?\".encode_utf16().chain(path.as_os_str().encode_wide());
    require(final_name(file, false)?.into_iter().eq(path_units))?;
    let access = access(file)?;
    require(access.permits(role, user))?;
    Ok(ObjectFacts {
        volume: id.VolumeSerialNumber,
        id: id.FileId.Identifier,
        change: (!role.directory()).then_some((
            basic.ChangeTime,
            basic.LastWriteTime,
            standard.EndOfFile,
        )),
        access,
    })
}

struct PinEntry {
    file: File,
    path: PathBuf,
    facts: ObjectFacts,
    role: ObjectRole,
}

/// An open handle for each component. Disallow deletion while resolving the next
/// component. For the leaf also disallow other writes during the entire operation.
pub(crate) struct Pinned {
    chain: Vec<PinEntry>,
    user: Vec<u8>,
}

/// Keeps the verified directory and its ancestors open. This is evidence for a
/// directory only. A settings file or image always requires its own proof.
pub struct HoldDirectory {
    _held: Pinned,
}
impl HoldDirectory {
    pub fn open(path: &Path) -> Result<Self, StartError> {
        let held = Pinned::hold(path, ObjectRole::SettingsDirectory)?;
        held.verify()?;
        Ok(Self { _held: held })
    }
}

#[cfg(test)]
#[path = "../tests/support/private_root.rs"]
mod private_root;

impl Pinned {
    fn open(path: &Path, image: bool) -> Proof<Self> {
        Self::hold(
            path,
            if image {
                ObjectRole::Image
            } else {
                ObjectRole::Settings
            },
        )
    }

    fn hold(path: &Path, item: ObjectRole) -> Proof<Self> {
        let mut parts = path.components();
        require(
            matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_))),
        )?;
        require(matches!(parts.next(), Some(Component::RootDir)))?;
        require(parts.all(
            |c| matches!(c, Component::Normal(s) if !s.encode_wide().any(|u| u == 0 || u == 58)),
        ))?;
        let count = path.ancestors().count();
        require((3..=64).contains(&count))?;
        let user = operator()?;
        let mut chain: Vec<PinEntry> = Vec::with_capacity(count);
        for (level, part) in path
            .ancestors()
            .enumerate()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            let role = match (level, item) {
                (0, role) => role,
                (1, ObjectRole::Image) => ObjectRole::ImageDirectory,
                (1, ObjectRole::Settings) => ObjectRole::SettingsDirectory,
                _ => ObjectRole::Ancestor,
            };
            if chain.is_empty() {
                let drive = wide(part.as_os_str());
                // SAFETY: the absolute drive root is a terminated UTF-16 buffer.
                require(unsafe { GetDriveTypeW(PCWSTR(drive.as_ptr())) } == 3)?;
            }
            // Directories may have unrelated writers. Ancestor ACLs must independently
            // prove they cannot replace a relevant binding or change our policy.
            let file = OpenOptions::new()
                .access_mode(
                    READ_CONTROL.0
                        | FILE_READ_ATTRIBUTES.0
                        | if role.directory() {
                            FILE_TRAVERSE.0
                        } else {
                            FILE_READ_DATA.0
                        },
                )
                .share_mode(
                    FILE_SHARE_READ.0
                        | if role.directory() {
                            FILE_SHARE_WRITE.0
                        } else {
                            0
                        },
                )
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
                .open(part)
                .map_err(|e| {
                    if e.kind() == io::ErrorKind::NotFound {
                        StartError::SettingsMissing
                    } else {
                        Unproven
                    }
                })?;
            let facts = inspect(&file, part, role, &user)?;
            if let Some(root) = chain.first() {
                require(root.facts.volume == facts.volume)?;
            } else {
                let mut fs = [0u16; 32];
                // SAFETY: the volume handle stays open and
                // the name buffer is a local slice. Only fixed local NTFS is supported.
                unsafe {
                    GetVolumeInformationByHandleW(
                        HANDLE(file.as_raw_handle()),
                        None,
                        None,
                        None,
                        None,
                        Some(&mut fs),
                    )
                    .map_err(|_| Unproven)?;
                }
                require(fs.starts_with(&[78, 84, 70, 83, 0]))?;
            }
            chain.push(PinEntry {
                file,
                path: part.to_owned(),
                facts,
                role,
            });
        }
        Ok(Self { chain, user })
    }

    fn verify(&self) -> Proof<()> {
        for p in &self.chain {
            require(inspect(&p.file, &p.path, p.role, &self.user)? == p.facts)?;
        }
        Ok(())
    }

    fn leaf(&self) -> &File {
        &self.chain.last().expect("nonempty pinned path").file
    }

    fn matches_process(&self, process: RawHandle) -> Proof<()> {
        // The held chain already excludes substitution and redirection. Compare
        // the kernel's suspended process image name in the native namespace to
        // the pinned leaf, never to a second name lookup.
        let mut name = vec![0u16; 32768];
        let mut len = name.len() as u32;
        // SAFETY: only the startup guard calls this while holding the process
        // handle. The supplied writable buffer has len UTF-16 code units.
        unsafe {
            QueryFullProcessImageNameW(
                HANDLE(process),
                PROCESS_NAME_NATIVE,
                PWSTR(name.as_mut_ptr()),
                &mut len,
            )
            .map_err(|_| Unproven)?;
        }
        require(len > 0 && (len as usize) < name.len())?;
        require(final_name(self.leaf(), true)? == name[..len as usize])?;
        self.verify()
    }
}

/// The one read of a settings snapshot from the original held handle. `between` runs after the bounded
/// read and before the final comparison of every held object; production passes nothing and a unit test
/// uses it to change the recorded facts at exactly that point. The caller selects a schema only from
/// the bytes this returns, so a failed comparison never reaches selection.
pub(crate) fn read_policy_between(
    path: &Path,
    cap: usize,
    between: impl FnOnce(&mut Pinned),
) -> Proof<Vec<u8>> {
    use std::io::Read;
    let mut pinned = Pinned::open(path, false)?;
    let mut snapshot = Vec::new();
    pinned
        .leaf()
        .take(cap as u64 + 1)
        .read_to_end(&mut snapshot)
        .map_err(|_| Unproven)?;
    between(&mut pinned);
    pinned.verify()?;
    Ok(snapshot)
}

/// The bound on the one synchronous observation of a failed start (the `KILL_WAIT` of synth's shutdown).
pub const CLEANUP_WAIT: Duration = Duration::from_secs(1);
/// The exit-detection latency of [`Child::wait`].
const POLL: Duration = Duration::from_millis(20);

/// Which child a start is for; each kind has one startup slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Core,
    Synth,
}

/// What to start. The environment is `SystemRoot` alone, or empty when it is `None`.
pub struct Spec<'a> {
    pub exe: &'a Path,
    pub args: &'a [&'a str],
    pub cwd: &'a Path,
    pub system_root: Option<&'a OsStr>,
    pub kill_on_drop: bool,
}

/// Why a start failed. The failed call never returns a [`Child`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The Job check refused the created child.
    Job,
    /// `ResumeThread` failed.
    Resume,
    /// Anything else, including a slot of this kind that is still occupied.
    Failed,
}

/// A started child: its process handle, the parent-side pipe ends and the process-handle owner.
pub struct Spawned {
    pub child: Child,
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
}

/// The owner of a child's process handle: the wait, the kill request and the drop of `tokio::process::Child` that the
/// Gateway used before. The exit code is never read.
pub struct Child {
    process: OwnedHandle,
    kill_on_drop: bool,
    /// Whether the Job check passed before the child was resumed (kept for the slot's terminal-state classification).
    proven: bool,
    /// The child's kind is still reserved for it (see [`Slots::core_leased`]): from a successful start until its exit
    /// is confirmed by [`Child::wait`] or it is deposited by [`retain`]. A drop with the reservation unspent is neither.
    lease: bool,
}

impl Child {
    pub fn raw_handle(&self) -> RawHandle {
        self.process.as_raw_handle()
    }

    /// Resolves `Ok` only when the process object is signaled (the exit is confirmed). It polls every 20 ms and spawns
    /// nothing, so dropping the future leaves nothing behind.
    pub async fn wait(&mut self) -> io::Result<()> {
        loop {
            match wait_raw(self.raw_handle(), 0) {
                WAIT_OBJECT_0 => {
                    self.release();
                    return Ok(());
                }
                WAIT_TIMEOUT => tokio::time::sleep(POLL).await,
                _ => return Err(io::Error::last_os_error()),
            }
        }
    }

    /// Requests termination (exit code 1, like Tokio's); the request is not an observation and its error is ignored.
    pub fn start_kill(&mut self) {
        let _ = terminate_raw(self.raw_handle());
    }

    /// The exit is confirmed (the process object is signaled): the only way besides [`retain`] that ends a reservation.
    fn release(&mut self) {
        if std::mem::take(&mut self.lease) {
            with_os(|_, slots| lock(slots).core_leased = false);
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if std::mem::take(&mut self.lease) {
            // Dropped with its exit unconfirmed (an abandoned supervisor, a runtime that went away): neither a lost
            // handle nor a closed one is an exit. One termination request and one bounded observation; only an
            // observed exit frees the kind. Otherwise a duplicate of the process handle is deposited in the slot, so
            // the kind stays refused and a real reap can still observe it. If even that fails, the reservation stays
            // set for good: refusing is never wrong, assuming availability can be.
            let raw = self.raw_handle();
            with_os(|os, slots| {
                let _ = os.terminate(raw);
                if os.observe(raw, CLEANUP_WAIT) {
                    lock(slots).core_leased = false;
                } else if let Ok(process) = self.process.try_clone() {
                    let mut held = lock(slots);
                    if held.core.is_none() {
                        held.core = Some(Child {
                            process,
                            kill_on_drop: self.kill_on_drop,
                            proven: self.proven,
                            lease: false,
                        });
                        held.core_leased = false;
                    }
                }
            });
        } else if self.kill_on_drop {
            let _ = terminate_raw(self.raw_handle());
        }
    }
}

fn wait_raw(process: RawHandle, millis: u32) -> windows::Win32::Foundation::WAIT_EVENT {
    // SAFETY: the handle is open for the call (the caller borrows it from an owner that outlives the call).
    unsafe { WaitForSingleObject(HANDLE(process), millis) }
}

fn terminate_raw(process: RawHandle) -> io::Result<()> {
    // SAFETY: the handle is open for the call; the exit code is a plain number.
    unsafe { TerminateProcess(HANDLE(process), 1) }.map_err(io::Error::from)
}

fn signaled(process: RawHandle, within: Duration) -> bool {
    let millis = u32::try_from(within.as_micros().div_ceil(1000)).unwrap_or(u32::MAX - 1);
    wait_raw(process, millis.min(u32::MAX - 1)) == WAIT_OBJECT_0
}

// ------------------------------------------------------------------ the Win32 seam of the failure cleanup

/// The calls a failed start and the reaper depend on, behind one trait so the unit tests can make each one fail.
pub(crate) trait Os {
    #[cfg(test)]
    fn confirmed_image(&self) -> bool {
        true
    }
    /// Wraps the parent-side pipe ends as Tokio's pipe types (the same blocking-pool wrapper `Command` pipes get).
    fn wrap(
        &self,
        stdin: OwnedHandle,
        stdout: OwnedHandle,
    ) -> io::Result<(ChildStdin, ChildStdout)>;
    fn resume(&self, thread: RawHandle) -> io::Result<()>;
    fn terminate(&self, process: RawHandle) -> io::Result<()>;
    /// Whether the process object is signaled within `within` of real time.
    fn observe(&self, process: RawHandle, within: Duration) -> bool;
}

struct Real;

/// The production parent-side pipe wrapper over handles the caller made (the physical pipe controls use anonymous
/// pipes, so no child is needed): exactly what a started child's stdin and stdout become.
#[cfg(test)]
pub(crate) fn wrap_real(
    stdin: OwnedHandle,
    stdout: OwnedHandle,
) -> io::Result<(ChildStdin, ChildStdout)> {
    Real.wrap(stdin, stdout)
}

impl Os for Real {
    fn wrap(
        &self,
        stdin: OwnedHandle,
        stdout: OwnedHandle,
    ) -> io::Result<(ChildStdin, ChildStdout)> {
        Ok((
            ChildStdin::from_std(std::process::ChildStdin::from(stdin))?,
            ChildStdout::from_std(std::process::ChildStdout::from(stdout))?,
        ))
    }

    fn resume(&self, thread: RawHandle) -> io::Result<()> {
        // SAFETY: the handle is the open primary-thread handle of a process this module created suspended.
        match unsafe { ResumeThread(HANDLE(thread)) } {
            // The previous suspend count of a freshly created suspended thread is exactly 1.
            1 => Ok(()),
            u32::MAX => Err(io::Error::last_os_error()),
            _ => Err(io::Error::other("the thread is still suspended")),
        }
    }

    fn terminate(&self, process: RawHandle) -> io::Result<()> {
        terminate_raw(process)
    }

    fn observe(&self, process: RawHandle, within: Duration) -> bool {
        signaled(process, within)
    }
}

// ------------------------------------------------------------------ the slots and the start

/// The owner of an unreaped startup child, one fixed slot per kind (the Gateway has exactly these two kinds).
#[derive(Default)]
struct Slots {
    core: Option<Child>,
    synth: Option<Child>,
    /// A started core is supervised outside these slots. From the successful start (under this lock, before any later
    /// start can enter) until its exit is confirmed or it is deposited in `core`, this reservation refuses every other
    /// core start, so no moment leaves a possibly live core unowned. Never both set and `core` occupied.
    core_leased: bool,
}

impl Slots {
    fn of(&mut self, kind: Kind) -> &mut Option<Child> {
        match kind {
            Kind::Core => &mut self.core,
            Kind::Synth => &mut self.synth,
        }
    }

    fn leased(&self, kind: Kind) -> bool {
        kind == Kind::Core && self.core_leased
    }
}

fn lock(slots: &Mutex<Slots>) -> MutexGuard<'_, Slots> {
    // A poisoned lock is used as is: an unwind in a start leaves the slots as its guard deposited them.
    slots.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `f` with the Win32 seam and the slots of this process.
#[cfg(not(test))]
fn with_os<R>(f: impl FnOnce(&dyn Os, &Mutex<Slots>) -> R) -> R {
    static SLOTS: Mutex<Slots> = Mutex::new(Slots {
        core: None,
        synth: None,
        core_leased: false,
    });
    f(&Real, &SLOTS)
}

// Unit tests get their own slots and Win32 seam per test thread, so parallel tests never share an owner.
#[cfg(test)]
thread_local!(static OS: std::cell::RefCell<Option<std::rc::Rc<dyn Os>>> = const { std::cell::RefCell::new(None) });

// The slots are borrowed for the call only, so no allocation is leaked. A slot still occupied when its thread ends is
// dropped there, which closes the handle but is not an observed exit: tests empty them with a real `reap`.
#[cfg(test)]
thread_local!(static SLOTS: Mutex<Slots> = const { Mutex::new(Slots { core: None, synth: None, core_leased: false }) });

#[cfg(test)]
fn with_os<R>(f: impl FnOnce(&dyn Os, &Mutex<Slots>) -> R) -> R {
    let fake = OS.with(|o| o.borrow().clone());
    SLOTS.with(|slots| match fake {
        Some(os) => f(&*os, slots),
        None => f(&Real, slots),
    })
}

/// Whether the slot of `kind` holds an unreaped startup child, and if so whether its Job membership was proven (the Job
/// check passed before the failure) or not.
pub fn occupied(kind: Kind) -> Option<bool> {
    with_os(|_, slots| lock(slots).of(kind).as_ref().map(|c| c.proven))
}

/// Starts a child. `holds` is the Job check, run on the still-suspended process; only a child it accepts is resumed.
pub fn start(
    kind: Kind,
    spec: &Spec<'_>,
    holds: impl FnOnce(RawHandle) -> bool,
) -> Result<Spawned, Failure> {
    with_os(|os, slots| start_with(os, slots, kind, spec, holds))
}

/// Deposits a child whose exit was never confirmed into the slot of `kind`, so that no further start of that kind
/// is made beside it until a real termination of it is observed ([`reap`]). The deposit and the end of the child's
/// reservation are one step under the slots' lock. A start never creates beside an occupied slot or a reservation, so
/// the slot is empty here; if it were not, the handle is only closed and the reservation stays set.
pub(crate) fn retain(kind: Kind, child: Child) {
    with_os(|_, slots| retain_in(slots, kind, child));
}

fn retain_in(slots: &Mutex<Slots>, kind: Kind, mut child: Child) {
    let leased = std::mem::take(&mut child.lease);
    let mut held = lock(slots);
    if held.of(kind).is_none() {
        *held.of(kind) = Some(child);
        if leased {
            held.core_leased = false;
        }
    }
}

/// Requests termination of every occupied slot and observes the process objects against one deadline of `total` from
/// the call (the lock acquisition and each wait draw on the same budget); only a signaled object empties its slot.
pub fn reap(total: Duration) {
    with_os(|os, slots| reap_with(os, slots, total));
}

fn start_with(
    os: &dyn Os,
    slots: &Mutex<Slots>,
    kind: Kind,
    spec: &Spec<'_>,
    holds: impl FnOnce(RawHandle) -> bool,
) -> Result<Spawned, Failure> {
    guarded_start(
        os,
        slots,
        kind,
        spec,
        holds,
        &Boundary {
            order: &Mutex::new(()),
            valid: &|| true,
            image: false,
        },
        false,
    )
}

/// A child start has two separate effects, ordered with request termination.
/// The mutex spans a single synchronous OS effect and never an await.
pub(crate) struct Boundary<'a> {
    pub order: &'a Mutex<()>,
    pub valid: &'a dyn Fn() -> bool,
    pub image: bool,
}

impl Boundary<'_> {
    pub(crate) fn enter<T>(&self, effect: impl FnOnce() -> T) -> Option<T> {
        let _gate = self.order.lock().ok()?;
        (self.valid)().then(effect)
    }
}

pub(crate) fn start_bound(
    kind: Kind,
    spec: &Spec<'_>,
    holds: impl FnOnce(RawHandle) -> bool,
    boundary: &Boundary<'_>,
) -> Result<Spawned, Failure> {
    // A core is supervised outside the slots, so its kind stays reserved for it; synth is owned by its connection.
    with_os(|os, slots| guarded_start(os, slots, kind, spec, holds, boundary, kind == Kind::Core))
}

fn guarded_start(
    os: &dyn Os,
    slots: &Mutex<Slots>,
    kind: Kind,
    spec: &Spec<'_>,
    holds: impl FnOnce(RawHandle) -> bool,
    boundary: &Boundary<'_>,
    lease: bool,
) -> Result<Spawned, Failure> {
    let proof = boundary
        .image
        .then(|| Pinned::open(spec.exe, true))
        .transpose()
        .map_err(|_| Failure::Failed)?;
    let mut held = lock(slots);
    // An occupied slot or a reservation of this kind refuses before anything is created.
    if held.of(kind).is_some() || held.leased(kind) {
        return Err(Failure::Failed);
    }
    let Slots {
        core,
        synth,
        core_leased,
    } = &mut *held;
    let (slot, leased) = match kind {
        Kind::Core => (core, Some(core_leased)),
        Kind::Synth => (synth, None),
    };
    let ends = std_ends().map_err(|_| Failure::Failed)?;
    if let Some(pin) = &proof {
        pin.verify().map_err(|_| Failure::Failed)?;
    }
    let (process, thread) = boundary
        .enter(|| create(spec, &ends.child))
        .ok_or(Failure::Failed)?
        .map_err(|_| Failure::Failed)?;
    let (process_handle, thread_handle) = (process.as_raw_handle(), thread.as_raw_handle());
    // From here the guard owns the process, the thread and the wrapped ends through every return and unwind.
    let mut guard = Guard {
        os,
        slot,
        leased: leased.filter(|_| lease),
        process: Some(process),
        _thread: thread,
        ends: None,
        kill_on_drop: spec.kill_on_drop,
        proven: false,
    };
    let StdEnds {
        stdin,
        stdout,
        child,
    } = ends;
    drop(child);
    guard.ends = Some(os.wrap(stdin, stdout).map_err(|_| Failure::Failed)?);
    if !holds(process_handle) {
        return Err(Failure::Job);
    }
    guard.proven = true;
    if let Some(pin) = &proof {
        pin.matches_process(process_handle)
            .map_err(|_| Failure::Failed)?;
        #[cfg(test)]
        if !os.confirmed_image() {
            return Err(Failure::Failed);
        }
    }
    boundary
        .enter(|| os.resume(thread_handle))
        .ok_or(Failure::Failed)?
        .map_err(|_| Failure::Resume)?;
    guard.finish().ok_or(Failure::Failed)
}

/// The owner of a created, not yet handed over child. Dropping it before `finish` (a refused check, a failed step or an
/// unwind) requests termination and observes the process object for at most [`CLEANUP_WAIT`]: an observed exit closes
/// the handles; otherwise the process handle moves into the slot of its kind, borrowed from the held lock.
struct Guard<'a> {
    os: &'a dyn Os,
    slot: &'a mut Option<Child>,
    /// The kind's reservation, when this start takes one: set by `finish` under the same lock, never before.
    leased: Option<&'a mut bool>,
    process: Option<OwnedHandle>,
    /// Held open (and closed on drop) so the suspended primary thread's handle never outlives the guard.
    _thread: OwnedHandle,
    ends: Option<(ChildStdin, ChildStdout)>,
    kill_on_drop: bool,
    proven: bool,
}

impl Guard<'_> {
    fn finish(&mut self) -> Option<Spawned> {
        let (stdin, stdout) = self.ends.take()?;
        let process = self.process.take()?;
        let lease = self.leased.take().is_some_and(|flag| {
            *flag = true;
            true
        });
        Some(Spawned {
            child: Child {
                process,
                kill_on_drop: self.kill_on_drop,
                proven: true,
                lease,
            },
            stdin,
            stdout,
        })
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        let Some(process) = self.process.take() else {
            return;
        };
        let raw = process.as_raw_handle();
        let _ = self.os.terminate(raw);
        if self.os.observe(raw, CLEANUP_WAIT) {
            return;
        }
        // The slot is empty: a start refuses before creating anything when its kind is occupied.
        *self.slot = Some(Child {
            process,
            kill_on_drop: self.kill_on_drop,
            proven: self.proven,
            lease: false,
        });
    }
}

fn reap_with(os: &dyn Os, slots: &Mutex<Slots>, total: Duration) {
    let deadline = Instant::now() + total;
    let mut held = loop {
        match slots.try_lock() {
            Ok(held) => break held,
            Err(TryLockError::Poisoned(poisoned)) => break poisoned.into_inner(),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(TryLockError::WouldBlock) => return,
        }
    };
    let Slots { core, synth, .. } = &mut *held;
    for child in [&mut *core, &mut *synth].into_iter().flatten() {
        let _ = os.terminate(child.raw_handle());
    }
    for slot in [core, synth] {
        let left = deadline.saturating_duration_since(Instant::now());
        if slot
            .as_ref()
            .is_some_and(|c| os.observe(c.raw_handle(), left))
        {
            *slot = None;
        }
    }
}

// ------------------------------------------------------------------ creation

/// The three standard-stream ends for the child and the two parent-side ends. Only the child-side ends are made
/// inheritable, and only after the pipes exist.
struct StdEnds {
    stdin: OwnedHandle,
    stdout: OwnedHandle,
    /// stdin read end, stdout write end, NUL for stderr, in the order of the handle list.
    child: [OwnedHandle; 3],
}

fn std_ends() -> io::Result<StdEnds> {
    // std's pipe is `CreatePipe` with no security attributes: neither end of either pipe is inheritable.
    let (stdin_read, stdin_write) = io::pipe()?;
    let (stdout_read, stdout_write) = io::pipe()?;
    let nul = OpenOptions::new().write(true).open("NUL")?;
    let child = [
        OwnedHandle::from(stdin_read),
        OwnedHandle::from(stdout_write),
        OwnedHandle::from(nul),
    ];
    for end in &child {
        // SAFETY: only the inherit flag of a handle this function owns and keeps open for the call.
        unsafe {
            SetHandleInformation(
                HANDLE(end.as_raw_handle()),
                HANDLE_FLAG_INHERIT.0,
                HANDLE_FLAG_INHERIT,
            )
        }?;
    }
    Ok(StdEnds {
        stdin: OwnedHandle::from(stdin_write),
        stdout: OwnedHandle::from(stdout_read),
        child,
    })
}

/// `CreateProcessW` suspended with the handle list holding exactly the three child-side ends.
fn create(spec: &Spec<'_>, child: &[OwnedHandle; 3]) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let handles: [HANDLE; 3] = child.each_ref().map(|h| HANDLE(h.as_raw_handle()));
    let mut attributes = AttributeList::handle_list(&handles)?;
    let mut info = STARTUPINFOEXW::default();
    info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    [
        info.StartupInfo.hStdInput,
        info.StartupInfo.hStdOutput,
        info.StartupInfo.hStdError,
    ] = handles;
    info.lpAttributeList = attributes.ptr();
    let app = wide(spec.exe.as_os_str());
    let mut command = command_line(spec.exe.as_os_str(), spec.args);
    let env = env_block(spec.system_root);
    let cwd = wide(spec.cwd.as_os_str());
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: every string is a NUL-terminated local buffer and the attribute list and its value array outlive the
    // call. The handle list is the only way the child inherits anything: exactly the three listed ends.
    unsafe {
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            true,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
            Some(env.as_ptr().cast()),
            PCWSTR(cwd.as_ptr()),
            (&raw const info).cast(),
            &mut pi,
        )
    }?;
    // SAFETY: the successful call returned two handles that nothing else owns.
    Ok(unsafe {
        (
            OwnedHandle::from_raw_handle(pi.hProcess.0),
            OwnedHandle::from_raw_handle(pi.hThread.0),
        )
    })
}

/// An initialized attribute list holding one `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`; the lifetime ties the value slice to
/// the list, and `DeleteProcThreadAttributeList` runs on drop.
struct AttributeList<'a> {
    buf: Vec<usize>,
    _values: PhantomData<&'a [HANDLE]>,
}

impl<'a> AttributeList<'a> {
    fn handle_list(values: &'a [HANDLE]) -> io::Result<Self> {
        let mut size = 0usize;
        // SAFETY: a sizing call; ERROR_INSUFFICIENT_BUFFER is its normal failure and the size is what matters.
        let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut size) };
        let mut buf = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(buf.as_mut_ptr().cast());
        // SAFETY: an aligned buffer of at least the reported size.
        unsafe { InitializeProcThreadAttributeList(Some(list), 1, None, &mut size) }?;
        let mut me = Self {
            buf,
            _values: PhantomData,
        };
        // SAFETY: the initialized list and a value array that outlives it (the lifetime `'a`).
        unsafe {
            UpdateProcThreadAttribute(
                me.ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(values.as_ptr().cast()),
                size_of_val(values),
                None,
                None,
            )
        }?;
        Ok(me)
    }

    fn ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        LPPROC_THREAD_ATTRIBUTE_LIST(self.buf.as_mut_ptr().cast())
    }
}

impl Drop for AttributeList<'_> {
    fn drop(&mut self) {
        // SAFETY: only an initialized list exists, and it is deleted once.
        unsafe { DeleteProcThreadAttributeList(self.ptr()) }
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// `SystemRoot=<value>` or an empty block, each ended by the block's double NUL.
fn env_block(system_root: Option<&OsStr>) -> Vec<u16> {
    match system_root {
        Some(value) => "SystemRoot="
            .encode_utf16()
            .chain(value.encode_wide())
            .chain([0, 0])
            .collect(),
        None => vec![0, 0],
    }
}

/// `"exe" arg ...` (NUL ended): the path is always quoted, an argument by the MSVC rules.
fn command_line(exe: &OsStr, args: &[&str]) -> Vec<u16> {
    let mut line: Vec<u16> = "\""
        .encode_utf16()
        .chain(exe.encode_wide())
        .chain("\"".encode_utf16())
        .collect();
    for arg in args {
        line.push(u16::from(b' '));
        line.extend(quote(arg).encode_utf16());
    }
    line.push(0);
    line
}

fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_owned();
    }
    let mut out = String::from('"');
    let mut slashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}

/// The Win32 seam fake and fixtures shared by the unit tests of this module, run.rs and downstream.rs.
#[cfg(test)]
pub(crate) mod testing {
    use std::os::windows::io::BorrowedHandle;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use super::*;

    /// How the fake answers the bounded observation of an exit.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Observe {
        /// The real wait on the process object.
        Real,
        /// Never signaled, at once.
        Never,
        /// Never signaled, after sleeping the whole bound (a wait that times out).
        Stall,
    }

    /// Every call is real except what the fields make fail; each call is counted.
    pub struct Fake {
        pub image_mismatch: bool,
        pub image_checks: AtomicU32,
        pub resumes: AtomicU32,
        pub fail_wrap: bool,
        pub fail_resume: bool,
        pub fail_terminate: bool,
        pub panic_resume: AtomicBool,
        pub observe: Observe,
        pub wraps: AtomicU32,
        pub terminates: AtomicU32,
        pub observed: Mutex<Vec<Duration>>,
        /// A duplicate of every process handle a termination was requested for, to read its state afterwards.
        pub seen: Mutex<Vec<OwnedHandle>>,
    }

    impl Fake {
        pub fn new(observe: Observe) -> Self {
            Self {
                image_mismatch: false,
                image_checks: AtomicU32::new(0),
                resumes: AtomicU32::new(0),
                fail_wrap: false,
                fail_resume: false,
                fail_terminate: false,
                panic_resume: AtomicBool::new(false),
                observe,
                wraps: AtomicU32::new(0),
                terminates: AtomicU32::new(0),
                observed: Mutex::default(),
                seen: Mutex::default(),
            }
        }

        pub fn wraps(&self) -> u32 {
            self.wraps.load(Ordering::SeqCst)
        }

        pub fn terminates(&self) -> u32 {
            self.terminates.load(Ordering::SeqCst)
        }

        pub fn observed(&self) -> Vec<Duration> {
            self.observed.lock().unwrap().clone()
        }

        /// Whether the process object of the nth terminated process is signaled right now.
        pub fn exited(&self, n: usize) -> bool {
            wait_raw(self.seen.lock().unwrap()[n].as_raw_handle(), 0) == WAIT_OBJECT_0
        }
    }

    impl Os for Fake {
        fn wrap(
            &self,
            stdin: OwnedHandle,
            stdout: OwnedHandle,
        ) -> io::Result<(ChildStdin, ChildStdout)> {
            self.wraps.fetch_add(1, Ordering::SeqCst);
            if self.fail_wrap {
                return Err(io::Error::other("synthetic wrap failure"));
            }
            Real.wrap(stdin, stdout)
        }

        fn confirmed_image(&self) -> bool {
            self.image_checks.fetch_add(1, Ordering::SeqCst);
            !self.image_mismatch
        }

        fn resume(&self, thread: RawHandle) -> io::Result<()> {
            self.resumes.fetch_add(1, Ordering::SeqCst);
            if self.panic_resume.swap(false, Ordering::SeqCst) {
                panic!("synthetic unwind between creation and handover");
            }
            if self.fail_resume {
                return Err(io::Error::other("synthetic resume failure"));
            }
            Real.resume(thread)
        }

        fn terminate(&self, process: RawHandle) -> io::Result<()> {
            self.terminates.fetch_add(1, Ordering::SeqCst);
            // SAFETY: the handle is open for the call (the caller owns it); the duplicate is a separate owner.
            let dup = unsafe { BorrowedHandle::borrow_raw(process) }.try_clone_to_owned()?;
            self.seen.lock().unwrap().push(dup);
            if self.fail_terminate {
                return Err(io::Error::other("synthetic termination failure"));
            }
            Real.terminate(process)
        }

        fn observe(&self, process: RawHandle, within: Duration) -> bool {
            self.observed.lock().unwrap().push(within);
            match self.observe {
                Observe::Real => Real.observe(process, within),
                Observe::Never => false,
                Observe::Stall => {
                    std::thread::sleep(within);
                    false
                }
            }
        }
    }

    /// Routes this thread's `start` and `reap` through the fake until dropped.
    pub struct Installed;

    pub fn install(fake: Rc<Fake>) -> Installed {
        OS.with(|o| *o.borrow_mut() = Some(fake));
        Installed
    }

    impl Drop for Installed {
        fn drop(&mut self) {
            OS.with(|o| *o.borrow_mut() = None);
        }
    }

    /// The fixed marker probes always disable AutoRun.
    pub fn cmd_exe() -> PathBuf {
        let root = PathBuf::from(env!("SystemRoot"));
        assert!(root.is_absolute());
        root.join(r"System32\cmd.exe")
    }

    /// A private copy of the fixed synth, even on a failed suspension control.
    pub fn fixture(case: &str, rel: &str) -> private_root::PrivateRoot {
        let root = private_root::PrivateRoot::new(case);
        let exe = root.join(rel);
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(root.join("Cargo.toml"), "").unwrap();
        // The fixed workspace output, as tests/downstream.rs: a lib test executable's own directory is not the synth's.
        let synth = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/gateway/x86_64-pc-windows-msvc/debug")
            .join(crate::downstream::SYNTH_EXE);
        assert!(synth.is_file(), "build the locked Gateway workspace first");
        std::fs::copy(synth, exe).unwrap();
        root
    }

    // ------------------------------------------------------------------ the pending-I/O probe (m3-pressure-observation)

    // Test-only. Owner decision Q1 of docs/changes/m3-pressure-observation grants exactly these unsafe calls, and no
    // others, as one scoped exception: the worker-side duplication of its own thread handle, the pending-I/O flag
    // query on that duplicate, and the native wait on it. No feature, module, crate or dependency is added.

    use std::sync::Arc;

    use windows::Win32::Foundation::{DUPLICATE_HANDLE_OPTIONS, DuplicateHandle, WAIT_FAILED};
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, GetThreadIOPendingFlag, THREAD_QUERY_INFORMATION,
        THREAD_SYNCHRONIZE,
    };
    use windows::core::BOOL;

    /// The duplicates one pool opened and closed; the two must be equal when the pool is torn down.
    #[derive(Default)]
    pub struct Counts {
        opened: std::sync::atomic::AtomicUsize,
        closed: std::sync::atomic::AtomicUsize,
    }

    impl Counts {
        pub fn opened(&self) -> usize {
            self.opened.load(Ordering::SeqCst)
        }

        pub fn closed(&self) -> usize {
            self.closed.load(Ordering::SeqCst)
        }
    }

    /// The raw result of one native wait, never a boolean: any value but the three expected ones is `Unexpected`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Wait {
        Signaled,
        Timeout,
        Failed,
        Unexpected,
    }

    /// Proof that a sample came from the native query. The field is private to this module, so no other code (a
    /// simulation included) can construct a positive.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Native(());

    /// One sample of the pending-I/O flag of the worker thread: it names no handle, request, operation or cause.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Sample {
        Positive(Native),
        Negative,
        Error,
        /// What a simulated source can produce; a verdict always refuses it.
        Simulated,
    }

    /// A duplicate of one blocking-pool worker's own thread handle (query and synchronize rights only, not
    /// inheritable). The handle is owned from its creation, so the drop of the last reference closes it exactly once and
    /// no query that holds a reference can overlap the close. The raw value never leaves this type.
    pub struct Worker {
        handle: OwnedHandle,
        counts: Arc<Counts>,
    }

    impl Worker {
        /// Runs on the worker thread itself (the pool's start callback). `None` is a failed or invalid duplication,
        /// which the caller latches as a handle-protocol failure; nothing here unwraps or panics on it.
        pub fn capture(counts: &Arc<Counts>) -> Option<Self> {
            let mut out = HANDLE(std::ptr::null_mut());
            // SAFETY: both pseudo handles are valid in the calling thread and process and are not stored; `out` is a
            // live local the call writes once; no inheritance, explicit access and no options (not same-access).
            let made = unsafe {
                let me = GetCurrentProcess();
                DuplicateHandle(
                    me,
                    GetCurrentThread(),
                    me,
                    &mut out,
                    THREAD_QUERY_INFORMATION.0 | THREAD_SYNCHRONIZE.0,
                    false,
                    DUPLICATE_HANDLE_OPTIONS(0),
                )
            };
            if made.is_err() || out.is_invalid() {
                return None;
            }
            // SAFETY: the successful duplication returned a new handle that nothing else owns; it is wrapped at once.
            let handle = unsafe { OwnedHandle::from_raw_handle(out.0) };
            counts.opened.fetch_add(1, Ordering::SeqCst);
            Some(Self {
                handle,
                counts: counts.clone(),
            })
        }

        /// One pending-I/O flag query of the worker thread. A failed call is `Error`, never a negative.
        pub fn sample(&self) -> Sample {
            let mut pending = BOOL::default();
            // SAFETY: the handle is open while `self` lives and was made with query rights; `pending` is a valid out pointer.
            let queried = unsafe {
                GetThreadIOPendingFlag(HANDLE(self.handle.as_raw_handle()), &mut pending)
            };
            match queried {
                Ok(()) if pending.as_bool() => Sample::Positive(Native(())),
                Ok(()) => Sample::Negative,
                Err(_) => Sample::Error,
            }
        }

        /// The bounded native wait on the worker thread: `Signaled` is its exit, `Timeout` a live worker.
        pub fn wait(&self, millis: u32) -> Wait {
            wait_from_raw(wait_raw(self.handle.as_raw_handle(), millis).0)
        }
    }

    /// The raw native results the wait mapping names; the fourth, abandoned, is a value the mapping must not accept.
    pub const RAW_SIGNALED: u32 = WAIT_OBJECT_0.0;
    pub const RAW_TIMEOUT: u32 = WAIT_TIMEOUT.0;
    pub const RAW_FAILED: u32 = WAIT_FAILED.0;
    pub const RAW_ABANDONED: u32 = 0x80;

    /// The one mapping of a raw wait result, with no OS call, so a test can inject each raw value to it.
    pub fn wait_from_raw(raw: u32) -> Wait {
        if raw == RAW_SIGNALED {
            Wait::Signaled
        } else if raw == RAW_TIMEOUT {
            Wait::Timeout
        } else if raw == RAW_FAILED {
            Wait::Failed
        } else {
            Wait::Unexpected
        }
    }

    impl Drop for Worker {
        fn drop(&mut self) {
            // The owned handle closes right after this body, as the last field drop; the count is the reference's end.
            self.counts.closed.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::io::BorrowedHandle;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::Win32::Foundation::GetHandleInformation;

    use super::testing::{Fake, Observe, cmd_exe};
    use super::*;

    #[test]
    fn private_origin_requires_owner_and_parent_control() {
        let me = vec![1, 2, 3];
        let other = vec![3, 2, 1];
        let mut acl = Access {
            owner: me.clone(),
            entries: vec![(0, 0, FILE_GENERIC_READ.0, other.clone())],
        };
        assert!(acl.permits(ObjectRole::Settings, &me));
        for right in [0x10000, 0x40000, 0x80000, 0x40, 0x100, 0x40000000] {
            acl.entries[0].2 = right;
            assert!(!acl.permits(ObjectRole::Ancestor, &me));
            assert!(!acl.permits(ObjectRole::Settings, &me));
        }
        acl.entries[0].2 = FILE_APPEND_DATA.0;
        assert!(acl.permits(ObjectRole::Ancestor, &me));
        assert!(!acl.permits(ObjectRole::SettingsDirectory, &me));
        acl.owner = other;
        assert!(!acl.permits(ObjectRole::Ancestor, &me));
    }

    #[test]
    fn held_snapshot_requires_unchanged_facts_before_selection() {
        let private = private_root::PrivateRoot::new("snapshot");
        let root = private.join("config");
        std::fs::create_dir(&root).unwrap();
        let file = root.join("gateway.json");
        for (a, b) in [(1, 2), (2, 1)] {
            std::fs::write(&file, format!("{{\"version\":{a}}}")).unwrap();
            for parent in [false, true] {
                let mut held = Pinned::open(&file, false).expect("trusted positive");
                // The held leaf excludes replacement by the other format during the read.
                assert!(std::fs::write(&file, format!("{{\"version\":{b}}}")).is_err());
                let renamed = root.with_extension("renamed");
                assert!(!renamed.exists());
                if std::fs::rename(&root, &renamed).is_ok() {
                    std::fs::rename(renamed, &root).unwrap();
                    panic!("directory binding was not held");
                }
                held.verify().unwrap();
                let mut data = Vec::new();
                std::io::Read::read_to_end(&mut held.leaf(), &mut data).unwrap();
                assert_eq!(data, format!("{{\"version\":{a}}}").as_bytes());
                // Controlled loss of the earlier identity before the final comparison.
                let index = held.chain.len() - if parent { 2 } else { 1 };
                held.chain[index].facts.id[0] ^= 1;
                assert!(held.verify().is_err());
            }
        }
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn proof_loss_at_any_depth_never_reaches_schema_selection() {
        use crate::settings::Configuration;
        let private = private_root::PrivateRoot::new("origin-order");
        let file = private.join(".local").join("config").join("gateway.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        // Each body names a valid selector with an otherwise missing schema. If selection were
        // reached the refusal would be SettingsInvalid. A lost proof must give SettingsOrigin.
        for body in [r#"{"version":1}"#, r#"{"version":2}"#] {
            std::fs::write(&file, body).unwrap();
            let mut depth = 0;
            let reached = Configuration::load_between(&private, |held| depth = held.chain.len());
            assert_eq!(reached.err(), Some(StartError::SettingsInvalid));
            assert!(depth >= 5);
            for from_leaf in 0..depth {
                for kind in 0..5 {
                    let loaded = Configuration::load_between(&private, |held| {
                        let at = held.chain.len() - 1 - from_leaf;
                        let facts = &mut held.chain[at].facts;
                        match kind {
                            0 => facts.id[0] ^= 1,
                            1 => facts.volume ^= 1,
                            2 => facts.access.owner.push(0),
                            3 => facts.access.entries.push((0, 0, 0, vec![1])),
                            _ => facts.change = Some((1, 1, 1)),
                        }
                    });
                    assert_eq!(
                        loaded.err(),
                        Some(StartError::SettingsOrigin),
                        "depth {from_leaf} kind {kind}"
                    );
                }
            }
        }
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn control_rights_by_object_role() {
        let me = vec![1, 2, 3];
        let system = vec![1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];
        let other = vec![3, 2, 1];
        let roles = [
            ObjectRole::Ancestor,
            ObjectRole::SettingsDirectory,
            ObjectRole::Settings,
            ObjectRole::ImageDirectory,
            ObjectRole::Image,
        ];
        let all = 0x1F_01FF;
        let access = |owner: &[u8], kind: u8, flags: u8, mask: u32, sid: &[u8]| Access {
            owner: owner.to_vec(),
            entries: vec![(kind, flags, mask, sid.to_vec())],
        };
        for role in roles {
            // An untrusted allow entry with full control is never accepted. The same entry marked
            // inherit-only, a deny entry and a trusted principal's entry do not change this binding.
            assert!(!access(&me, 0, 0, all, &other).permits(role, &me));
            assert!(access(&me, 0, 8, all, &other).permits(role, &me));
            assert!(access(&me, 1, 0, all, &other).permits(role, &me));
            assert!(access(&me, 0, 0, all, &system).permits(role, &me));
            assert!(access(&me, 0, 0, all, &me).permits(role, &me));
            // Read and execute for anyone is the most an unrelated principal may hold.
            let read = FILE_GENERIC_READ.0 | FILE_GENERIC_EXECUTE.0;
            assert!(access(&me, 0, 0, read, &other).permits(role, &me));
            assert!(!access(&other, 0, 0, read, &other).permits(role, &me));
        }
        // A system owner is fine for an image or an ancestor but not for the private settings objects.
        for role in roles {
            let private = matches!(role, ObjectRole::Settings | ObjectRole::SettingsDirectory);
            assert_eq!(access(&system, 0, 0, 0, &me).permits(role, &me), !private);
        }
        assert!(!trusted(&[1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 1], &me));
        assert!(!trusted(&[], &me));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn loss_of_image_or_scope_before_resume_is_supervised() {
        let dir = private_root::PrivateRoot::new("image");
        let exe = dir.join("test.exe");
        // This test never resumes a process. Even in case of a regression the
        // copied test binary is limited to listing tests, with no test body run.
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let spec = Spec {
            exe: &exe,
            args: &["--list"],
            cwd: &dir,
            system_root: None,
            kill_on_drop: true,
        };
        for phase in 0..3 {
            let mut fake = Fake::new(Observe::Real);
            fake.image_mismatch = phase == 2;
            let slots = Mutex::new(Slots::default());
            struct Reap<'a>(&'a Mutex<Slots>);
            impl Drop for Reap<'_> {
                fn drop(&mut self) {
                    reap_with(&Real, self.0, Duration::from_secs(5));
                    if occupied_in(self.0, Kind::Synth).is_some() && !std::thread::panicking() {
                        panic!("unconfirmed test child exit");
                    }
                }
            }
            let _reap = Reap(&slots);
            let checks = std::cell::Cell::new(0);
            let allowed = || {
                let n = checks.get();
                checks.set(n + 1);
                n < phase
            };
            let result = guarded_start(
                &fake,
                &slots,
                Kind::Synth,
                &spec,
                |_| true,
                &Boundary {
                    order: &Mutex::new(()),
                    valid: &allowed,
                    image: true,
                },
                false,
            );
            assert!(matches!(result, Err(Failure::Failed)));
            assert_eq!(fake.wraps(), u32::from(phase > 0));
            assert_eq!(fake.terminates(), u32::from(phase > 0));
            assert_eq!(fake.resumes.load(Ordering::SeqCst), 0);
            if phase > 0 {
                assert_eq!(fake.observed(), [CLEANUP_WAIT]);
                assert!(fake.exited(0));
                assert!(occupied_in(&slots, Kind::Synth).is_none());
                assert_eq!(fake.image_checks.load(Ordering::SeqCst), 1);
                assert_eq!(checks.get(), if phase == 1 { 2 } else { 1 });
            } else {
                // Refused at the creation boundary: no image was compared and no child exists.
                assert_eq!(fake.image_checks.load(Ordering::SeqCst), 0);
                assert_eq!(checks.get(), 1);
            }
        }
        std::fs::remove_file(exe).unwrap();
    }

    std::thread_local! {
        /// Set by a [`Cleanup`] that could not confirm what it guarded (an unconfirmed exit, or missing evidence),
        /// before it reports. While it is set, no [`Marker`] of this test thread deletes its directory.
        static WITHHOLD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// How many [`Cleanup`] guards of this test thread have not finished their confirmation. A directory dropped
        /// while one is outstanding (a wrong declaration order, or a confirmation that itself unwound) is kept.
        static LIVE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        /// How many child registrations of this test thread are latched but not yet resolved: set before the fallible
        /// duplication, so a registration that fails (or unwinds) can never read as an empty, successful cleanup.
        static MISSING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    /// Whether a fixture directory dropped now must be kept: no cleanup has positively confirmed its children.
    fn withheld() -> bool {
        WITHHOLD.with(std::cell::Cell::get)
            || LIVE.with(std::cell::Cell::get) > 0
            || registration_pending()
    }

    fn registration_pending() -> bool {
        MISSING.with(std::cell::Cell::get) > 0
    }

    /// The one decision about a fixture directory, shared by [`Marker`] and by the controls that observe it with a
    /// fake destructor: dropped (deleted) only when nothing is withheld, otherwise kept, with a fixed diagnostic.
    fn release_or_keep<T>(item: T) {
        if withheld() {
            eprintln!("fixture directory kept: cleanup unconfirmed");
            std::mem::forget(item);
        } else {
            drop(item);
        }
    }

    /// Ends the withholding after a test made its own independent, positive observation of every guarded child and
    /// slot. Never part of the panic validator: matching an injected panic is no evidence about a cleanup.
    fn release_withheld() {
        WITHHOLD.with(|w| w.set(false));
        MISSING.with(|m| m.set(0));
    }

    /// A private fixture directory a child uses as its working directory. Its deletion follows the independently
    /// confirmed cleanup: after an unconfirmed one (also while unwinding) the directory is kept, with a fixed
    /// diagnostic, rather than removed as though the cleanup had succeeded.
    struct Marker(Option<private_root::PrivateRoot>);
    impl Marker {
        fn exists(&self) -> bool {
            self.join("started.marker").exists()
        }
    }
    impl std::ops::Deref for Marker {
        type Target = private_root::PrivateRoot;
        fn deref(&self) -> &private_root::PrivateRoot {
            self.0.as_ref().expect("a live fixture directory")
        }
    }
    impl Drop for Marker {
        fn drop(&mut self) {
            if let Some(root) = self.0.take() {
                release_or_keep(root);
            }
        }
    }
    fn marker(name: &str) -> Marker {
        Marker(Some(private_root::PrivateRoot::new(name)))
    }

    /// How the guard duplicates a process handle for its independent observation; tests replace it to force a failure.
    type Duplicate = fn(&OwnedHandle) -> io::Result<OwnedHandle>;

    /// Test-owned cleanup on every exit, an unwind included. Declare it after the slots it empties and after the
    /// fixture directory its children use as their working directory, so it drops before both. On drop it retains
    /// a duplicate of each occupied slot's process handle (and of each watched live child) before anything can empty
    /// a slot, requests real termination, and then requires two independent observations: both slots empty, and each
    /// retained duplicate signaled. A termination request or a dropped handle is not an observation, and a
    /// duplicate that could not be acquired is missing evidence, which fails: it is never counted as an observation.
    /// A failed confirmation panics with a fixed label, except while already unwinding, where it prints the label
    /// instead so the original panic is neither masked nor turned into an abort.
    struct Cleanup<'a> {
        slots: &'a Mutex<Slots>,
        watched: Vec<OwnedHandle>,
        duplicate: Duplicate,
    }

    impl<'a> Cleanup<'a> {
        fn new(slots: &'a Mutex<Slots>) -> Self {
            LIVE.with(|live| live.set(live.get() + 1));
            Self {
                slots,
                watched: Vec::new(),
                duplicate: |handle| handle.try_clone(),
            }
        }

        /// Retains a duplicate of a live child's process handle that is held outside the slots. The caller's
        /// child keeps the original handle until this returns. If no duplicate can be acquired, the original handle
        /// itself is used here, bounded, to end the child and observe its exit, and only then does this fail with a
        /// fixed label naming whether the exit was observed. Nothing is inferred from a closed pipe or a dropped
        /// handle.
        fn watch(&mut self, child: &Child) {
            // Latched before anything fallible: an unresolved registration is a missing observation even when the
            // watched and slotted sets are empty at the drop.
            MISSING.with(|m| m.set(m.get() + 1));
            match (self.duplicate)(&child.process) {
                Ok(dup) => {
                    self.watched.push(dup);
                    MISSING.with(|m| m.set(m.get().saturating_sub(1)));
                }
                Err(_) => {
                    let _ = terminate_raw(child.raw_handle());
                    if signaled(child.raw_handle(), Duration::from_secs(5)) {
                        // The process object itself was observed signaled: a positive observation.
                        MISSING.with(|m| m.set(m.get().saturating_sub(1)));
                        panic!("test child handle duplication failed (child ended)");
                    }
                    panic!("test child handle duplication failed (child exit unconfirmed)");
                }
            }
        }
    }

    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let mut retained = std::mem::take(&mut self.watched);
            let mut evidence = true;
            {
                let held = lock(self.slots);
                for child in [&held.core, &held.synth].into_iter().flatten() {
                    match (self.duplicate)(&child.process) {
                        Ok(dup) => retained.push(dup),
                        Err(_) => evidence = false,
                    }
                }
            }
            // The real reaper observes each slotted original handle itself before it clears a slot.
            reap_with(&Real, self.slots, Duration::from_secs(5));
            for dup in &retained {
                let _ = terminate_raw(dup.as_raw_handle());
            }
            let confirmed = !registration_pending()
                && occupied_in(self.slots, Kind::Core).is_none()
                && occupied_in(self.slots, Kind::Synth).is_none()
                && retained
                    .iter()
                    .all(|dup| signaled(dup.as_raw_handle(), Duration::from_secs(5)));
            let label = if !confirmed {
                "unconfirmed test child exit"
            } else if !evidence {
                "test child evidence unavailable"
            } else {
                // Positively confirmed: only now may the directories of the guarded children go.
                LIVE.with(|live| live.set(live.get().saturating_sub(1)));
                return;
            };
            // Before anything is reported: no directory is deleted on the strength of this cleanup.
            WITHHOLD.with(|w| w.set(true));
            LIVE.with(|live| live.set(live.get().saturating_sub(1)));
            if std::thread::panicking() {
                eprintln!("{label} during unwind");
            } else {
                panic!("{label}");
            }
        }
    }

    /// Requires a caught panic to be exactly the injected one; any other panic keeps unwinding.
    fn expect_injected(caught: std::thread::Result<()>, label: &str) {
        let payload = caught.expect_err("the injected failure unwinds");
        let text = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str));
        if text != Some(label) {
            std::panic::resume_unwind(payload);
        }
    }

    /// O-F6: a directory goes only after a positively confirmed cleanup. An outstanding guard, an unconfirmed one and
    /// a confirmation that unwound all keep it; the injected-failure helper is the only thing that ends the withholding.
    #[test]
    fn a_fixture_directory_is_kept_until_its_cleanup_is_confirmed() {
        assert!(!withheld(), "nothing is outstanding at the start");
        let slots = Mutex::default();
        {
            let _cleanup = Cleanup::new(&slots);
            assert!(
                withheld(),
                "a guard that has not confirmed keeps the directories"
            );
        }
        assert!(!withheld(), "an empty, confirmed cleanup releases them");
        // A confirmation that fails with a live, unobservable child keeps them, also during the unwind.
        let fake = Fake {
            fail_terminate: true,
            ..Fake::new(Observe::Real)
        };
        let probe = marker("keep-evidence");
        let caught: std::thread::Result<()> =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut cleanup = Cleanup::new(&slots);
                cleanup.duplicate = |_| Err(io::Error::other("injected duplication failure"));
                let outcome = start_probe(
                    &fake,
                    &slots,
                    Kind::Core,
                    &probe,
                    false,
                    &AtomicBool::new(false),
                );
                assert_eq!(outcome.err(), Some(Failure::Job));
            }));
        assert!(
            withheld(),
            "the unconfirmed cleanup withholds the directory"
        );
        expect_injected(caught, "test child evidence unavailable");
        assert!(
            withheld(),
            "matching the injected label is no evidence: the withholding stays"
        );
        assert!(
            fake.exited(0),
            "the real process was independently observed to end"
        );
        assert!(
            occupied_in(&slots, Kind::Core).is_none() && occupied_in(&slots, Kind::Synth).is_none(),
            "and its slot is empty"
        );
        release_withheld();
        assert!(
            !withheld(),
            "only the test's own positive observations end it"
        );
    }

    /// O-F6, a cleanup that fails while an unrelated assertion unwinds: the validator accepts the original panic but
    /// the cleanup's own failure survives it. The directory is kept (observed through a fake destructor in the same
    /// decision path the real fixture directory uses), and goes only after the test's independent observations of
    /// the guarded child and slots.
    #[test]
    fn a_cleanup_failure_under_an_unrelated_panic_keeps_the_directory() {
        struct Deleted(std::sync::Arc<AtomicBool>);
        impl Drop for Deleted {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let slots = Mutex::default();
        let fake = Fake {
            fail_terminate: true,
            ..Fake::new(Observe::Real)
        };
        let probe = marker("keep-under-panic");
        let caught: std::thread::Result<()> =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut cleanup = Cleanup::new(&slots);
                cleanup.duplicate = |_| Err(io::Error::other("injected duplication failure"));
                let outcome = start_probe(
                    &fake,
                    &slots,
                    Kind::Core,
                    &probe,
                    false,
                    &AtomicBool::new(false),
                );
                assert_eq!(outcome.err(), Some(Failure::Job));
                panic!("original failure");
            }));
        expect_injected(caught, "original failure");
        let gone = std::sync::Arc::new(AtomicBool::new(false));
        assert!(
            withheld(),
            "the cleanup's own failure survives the validator"
        );
        release_or_keep(Deleted(gone.clone()));
        assert!(!gone.load(Ordering::SeqCst), "kept, not deleted");
        assert!(
            occupied_in(&slots, Kind::Core).is_none() && occupied_in(&slots, Kind::Synth).is_none(),
            "the real reaper emptied the slots"
        );
        assert!(
            fake.exited(0),
            "the retained duplicate shows the real process signaled"
        );
        release_withheld();
        release_or_keep(Deleted(gone.clone()));
        assert!(
            gone.load(Ordering::SeqCst),
            "deleted after positive confirmation"
        );
    }

    /// Starts the marker probe through `os`; `holds` answers the Job check and records whether it was asked.
    fn start_probe(
        os: &dyn Os,
        slots: &Mutex<Slots>,
        kind: Kind,
        marker: &Marker,
        holds: bool,
        asked: &AtomicBool,
    ) -> Result<Spawned, Failure> {
        let exe = cmd_exe();
        let args = ["/d", "/s", "/c", "echo x>started.marker"];
        let root = std::env::var_os("SystemRoot");
        let spec = Spec {
            exe: &exe,
            args: &args,
            cwd: marker,
            system_root: root.as_deref(),
            kill_on_drop: false,
        };
        start_with(os, slots, kind, &spec, |_| {
            asked.store(true, Ordering::SeqCst);
            holds
        })
    }

    fn occupied_in(slots: &Mutex<Slots>, kind: Kind) -> Option<bool> {
        lock(slots).of(kind).as_ref().map(|c| c.proven)
    }

    /// The marker probe started the way the production core start does: with its kind reserved for it.
    fn start_leased(
        os: &dyn Os,
        slots: &Mutex<Slots>,
        marker: &Marker,
    ) -> Result<Spawned, Failure> {
        let exe = cmd_exe();
        let args = ["/d", "/s", "/c", "echo x>started.marker"];
        let root = std::env::var_os("SystemRoot");
        let spec = Spec {
            exe: &exe,
            args: &args,
            cwd: marker,
            system_root: root.as_deref(),
            kill_on_drop: false,
        };
        guarded_start(
            os,
            slots,
            Kind::Core,
            &spec,
            |_| true,
            &Boundary {
                order: &Mutex::new(()),
                valid: &|| true,
                image: false,
            },
            true,
        )
    }

    fn leased_in(slots: &Mutex<Slots>) -> bool {
        lock(slots).core_leased
    }

    /// C-F1: a started core keeps its kind reserved with no unowned moment. While its supervisor has not yet run (an
    /// initial failed observation, a deferred task) a second start is refused before anything is created; the
    /// supervisor's deposit of the unconfirmed child (the attempted handover) changes the owner, not the refusal; and
    /// only a real termination observed signaled opens the kind again. Creation, resume, termination, observation
    /// and refusal are counted independently. Starts the fixed marker probe (a fixture needing review before any
    /// run).
    #[test]
    fn a_started_core_keeps_its_kind_reserved_until_its_exit_is_observed() {
        let slots = Mutex::default();
        let fake = Fake::new(Observe::Real);
        let first = marker("lease-first");
        let refused = marker("lease-refused");
        let refused_again = marker("lease-refused-again");
        let again = marker("lease-again");
        let mut cleanup = Cleanup::new(&slots);
        let started = start_leased(&fake, &slots, &first).expect("the first start");
        cleanup.watch(&started.child);
        assert_eq!(
            (fake.wraps(), fake.resumes.load(Ordering::SeqCst)),
            (1, 1),
            "created once and resumed once"
        );
        assert_eq!(
            (occupied_in(&slots, Kind::Core), leased_in(&slots)),
            (None, true),
            "handed over to its supervisor, the kind reserved in the same step"
        );

        // The supervisor has not run: a real second admission is refused, before anything exists.
        let err = start_leased(&fake, &slots, &refused).err();
        assert_eq!(err, Some(Failure::Failed), "refused before the handover");
        assert_eq!(
            (fake.wraps(), fake.resumes.load(Ordering::SeqCst)),
            (1, 1),
            "nothing was created or resumed for it"
        );
        assert!(!refused.exists(), "the refused start never ran");

        // The attempted handover: the unconfirmed child is deposited, and the reservation ends in the same step.
        retain_in(&slots, Kind::Core, started.child);
        assert_eq!(
            (occupied_in(&slots, Kind::Core), leased_in(&slots)),
            (Some(true), false),
            "one owner at a time: the slot, not both"
        );
        let err = start_leased(&fake, &slots, &refused_again).err();
        assert_eq!(err, Some(Failure::Failed), "refused after the handover");
        assert_eq!(
            (fake.wraps(), fake.resumes.load(Ordering::SeqCst)),
            (1, 1),
            "nothing was created or resumed for it either"
        );
        assert!(!refused_again.exists());
        assert_eq!(fake.terminates(), 0, "nothing requested a termination yet");

        // A real termination observed signaled opens the kind; only then is a start admitted again.
        reap_with(&fake, &slots, Duration::from_secs(5));
        assert_eq!(
            fake.terminates(),
            1,
            "one termination request, by the reaper"
        );
        assert_eq!(fake.observed().len(), 1, "one bounded observation");
        assert!(fake.exited(0), "the retained process object is signaled");
        assert_eq!(
            (occupied_in(&slots, Kind::Core), leased_in(&slots)),
            (None, false),
            "emptied by the observed exit"
        );
        let next = start_leased(&fake, &slots, &again).expect("admitted again");
        cleanup.watch(&next.child);
        assert_eq!(
            (fake.wraps(), fake.resumes.load(Ordering::SeqCst)),
            (2, 2),
            "the re-admitted start created and resumed once more"
        );
        // Handed to the slot so the cleanup observes it and no reservation outlives the test.
        retain_in(&slots, Kind::Core, next.child);
    }

    /// C-F1: a confirmed exit (the process object signaled, observed by the child's own wait) ends the reservation,
    /// and an exit that is only requested does not. The wait runs on a one-thread runtime; the production seam is the
    /// per-thread one. Starts the fixed marker probe.
    #[test]
    fn a_confirmed_exit_ends_the_reservation_and_a_request_alone_does_not() {
        let fake = std::rc::Rc::new(Fake::new(Observe::Real));
        let installed = super::testing::install(fake.clone());
        SLOTS.with(|slots| {
            // The private directories first, so they are dropped last: the cleanup that reaps the children, which
            // use them as their working directory, runs before either is removed, on every exit.
            let first = marker("lease-wait-first");
            let second = marker("lease-wait-second");
            let mut cleanup = Cleanup::new(slots);
            let mut started = start_leased(&*fake, slots, &first).expect("the first start");
            cleanup.watch(&started.child);
            started.child.start_kill();
            assert!(leased_in(slots), "a request alone ends nothing");
            assert_eq!(
                start_leased(&*fake, slots, &second).err(),
                Some(Failure::Failed),
                "still refused after the request"
            );
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            // Bounded: an exit that never shows fails here, with the cleanup still to run, not in an endless wait.
            // The timer is built inside the entered runtime, not before it.
            runtime
                .block_on(async {
                    tokio::time::timeout(Duration::from_secs(5), started.child.wait()).await
                })
                .expect("the exit was observed within its bound")
                .expect("the exit was observed");
            assert!(!leased_in(slots), "the confirmed exit ended it");
            let next = start_leased(&*fake, slots, &second).expect("admitted after the exit");
            cleanup.watch(&next.child);
            retain_in(slots, Kind::Core, next.child);
        });
        drop(installed);
    }

    /// C-F1: a started core dropped without a confirmed exit is neither lost nor assumed gone. With its exit
    /// unobserved it is deposited in its slot (the kind stays refused until a real reap); with the exit observed in
    /// the one bounded observation the kind is open. Starts the fixed marker probe.
    #[test]
    fn a_dropped_core_is_deposited_unless_its_exit_is_observed() {
        for observe in [Observe::Never, Observe::Real] {
            let confirmed = observe == Observe::Real;
            let fake = std::rc::Rc::new(Fake::new(observe));
            let installed = super::testing::install(fake.clone());
            SLOTS.with(|slots| {
                // Declared before the cleanup, which must reap the children before either directory is removed.
                let first = marker("lease-drop-first");
                let second = marker("lease-drop-second");
                let mut cleanup = Cleanup::new(slots);
                let started = start_leased(&*fake, slots, &first).expect("the first start");
                cleanup.watch(&started.child);
                drop(started);
                assert_eq!(fake.terminates(), 1, "one termination request on drop");
                assert_eq!(
                    fake.observed(),
                    [CLEANUP_WAIT],
                    "one observation, bounded by the one cleanup limit"
                );
                if confirmed {
                    assert_eq!(
                        (occupied_in(slots, Kind::Core), leased_in(slots)),
                        (None, false),
                        "an observed exit opens the kind"
                    );
                    let next = start_leased(&*fake, slots, &second).expect("admitted");
                    cleanup.watch(&next.child);
                    retain_in(slots, Kind::Core, next.child);
                } else {
                    assert_eq!(
                        (occupied_in(slots, Kind::Core), leased_in(slots)),
                        (Some(true), false),
                        "deposited, the reservation ended in the same step"
                    );
                    assert_eq!(
                        start_leased(&*fake, slots, &second).err(),
                        Some(Failure::Failed),
                        "refused"
                    );
                    assert!(!second.exists());
                }
            });
            drop(installed);
        }
    }

    fn flags(handle: &OwnedHandle) -> u32 {
        let mut flags = 0;
        // SAFETY: an open handle this test owns and an out variable of the right type.
        unsafe { GetHandleInformation(HANDLE(handle.as_raw_handle()), &mut flags) }.unwrap();
        flags
    }

    /// Empties both slots with the real termination and observation (the tests' own cleanup).
    fn reap_for_real(slots: &Mutex<Slots>) {
        reap_with(&Real, slots, Duration::from_secs(5));
        assert!(
            occupied_in(slots, Kind::Core).is_none() && occupied_in(slots, Kind::Synth).is_none()
        );
    }

    /// Each thread borrows its own slots (no real child needed): live borrows of overlapping scopes differ, and a
    /// thread sees the same slots on every call.
    #[test]
    fn test_slots_are_per_thread_and_borrowed() {
        let addr = || with_os(|_, slots| std::ptr::from_ref(slots) as usize);
        with_os(|_, parent| {
            let parent_addr = std::ptr::from_ref(parent) as usize;
            let child_addr = std::thread::scope(|s| {
                s.spawn(|| {
                    let first = addr();
                    assert_eq!(first, addr());
                    assert!(occupied(Kind::Core).is_none() && occupied(Kind::Synth).is_none());
                    first
                })
                .join()
                .unwrap()
            });
            assert_ne!(parent_addr, child_addr);
            assert_eq!(parent_addr, addr());
        });
    }

    #[test]
    fn the_handle_list_is_exactly_the_three_child_ends_and_all_are_inheritable() {
        let ends = std_ends().unwrap();
        for end in &ends.child {
            assert_eq!(flags(end) & HANDLE_FLAG_INHERIT.0, 1);
        }
        for end in [&ends.stdin, &ends.stdout] {
            assert_eq!(flags(end) & HANDLE_FLAG_INHERIT.0, 0);
        }
        let handles: [HANDLE; 3] = ends.child.each_ref().map(|h| HANDLE(h.as_raw_handle()));
        let all: Vec<_> = [&ends.stdin, &ends.stdout]
            .into_iter()
            .chain(&ends.child)
            .map(AsRawHandle::as_raw_handle)
            .collect();
        assert_eq!(all.len(), 5);
        assert!(
            handles
                .iter()
                .all(|h| all.iter().filter(|a| **a == h.0).count() == 1)
        );
        // The attribute list accepts exactly those three values and is deleted on drop.
        drop(AttributeList::handle_list(&handles).unwrap());
    }

    #[test]
    fn the_environment_block_is_system_root_only_or_empty() {
        let block = |root: Option<&str>| env_block(root.map(OsStr::new));
        assert_eq!(
            String::from_utf16(&block(Some(r"C:\Windows"))).unwrap(),
            "SystemRoot=C:\\Windows\0\0"
        );
        assert_eq!(block(None), [0, 0]);
    }

    #[test]
    fn the_command_line_quotes_the_path_and_the_arguments() {
        let line = |exe: &str, args: &[&str]| {
            let mut line = command_line(OsStr::new(exe), args);
            assert_eq!(line.pop(), Some(0));
            String::from_utf16(&line).unwrap()
        };
        assert_eq!(line(r"C:\a b\x.exe", &["relay"]), r#""C:\a b\x.exe" relay"#);
        assert_eq!(
            line(r"C:\x.exe", &["a b", "", r#"q"q"#, r"t\"]),
            r#""C:\x.exe" "a b" "" "q\"q" t\"#
        );
        assert_eq!(line(r"C:\x.exe", &[]), r#""C:\x.exe""#);
    }

    #[tokio::test]
    async fn a_checked_child_is_resumed_and_its_exit_is_observed_by_wait() {
        let slots = Mutex::default();
        let marker = marker("resumed");
        let mut cleanup = Cleanup::new(&slots);
        let asked = AtomicBool::new(false);
        let mut spawned = start_probe(&Real, &slots, Kind::Core, &marker, true, &asked).unwrap();
        cleanup.watch(&spawned.child);
        assert!(asked.load(Ordering::SeqCst));
        tokio::time::timeout(Duration::from_secs(10), spawned.child.wait())
            .await
            .expect("the probe exits")
            .unwrap();
        assert!(marker.exists(), "a held child runs");
        assert!(occupied_in(&slots, Kind::Core).is_none());
    }

    /// AC-4: a refused check and a failed resume end the child before it runs, with the exit confirmed by the
    /// signaled process object, and the slot stays empty.
    #[test]
    fn a_refused_check_and_a_failed_resume_end_the_child_unrun() {
        for resume_fails in [false, true] {
            let slots = Mutex::default();
            let fake = Fake {
                fail_resume: resume_fails,
                ..Fake::new(Observe::Real)
            };
            let marker = marker(if resume_fails { "resume" } else { "refused" });
            let _cleanup = Cleanup::new(&slots);
            let asked = AtomicBool::new(false);
            let err = start_probe(&fake, &slots, Kind::Core, &marker, resume_fails, &asked).err();
            assert_eq!(
                err,
                Some(if resume_fails {
                    Failure::Resume
                } else {
                    Failure::Job
                })
            );
            assert!(asked.load(Ordering::SeqCst));
            assert!(!marker.exists(), "non-execution");
            assert_eq!(fake.terminates(), 1);
            assert_eq!(fake.observed(), [CLEANUP_WAIT]);
            assert!(fake.exited(0), "the process object is signaled");
            assert!(occupied_in(&slots, Kind::Core).is_none());
        }
    }

    /// AC-4: a failure before the check (the wrapper step) is not assigned the proven case; a failure after a passing
    /// check is. The exit stays unobserved here, so the child sits in its slot.
    #[test]
    fn membership_is_classified_by_whether_the_check_passed() {
        let slots = Mutex::default();
        let fake = Fake {
            fail_wrap: true,
            ..Fake::new(Observe::Never)
        };
        let asked = AtomicBool::new(false);
        let first = marker("wrap");
        let second = marker("proven");
        let _cleanup = Cleanup::new(&slots);
        let err = start_probe(&fake, &slots, Kind::Core, &first, true, &asked).err();
        assert_eq!(err, Some(Failure::Failed));
        assert!(!asked.load(Ordering::SeqCst), "the check never ran");
        assert_eq!(occupied_in(&slots, Kind::Core), Some(false), "not proven");

        let fake = Fake {
            fail_resume: true,
            ..Fake::new(Observe::Never)
        };
        let err = start_probe(
            &fake,
            &slots,
            Kind::Synth,
            &second,
            true,
            &AtomicBool::new(false),
        )
        .err();
        assert_eq!(err, Some(Failure::Resume));
        assert_eq!(occupied_in(&slots, Kind::Synth), Some(true), "proven");
        reap_for_real(&slots);
    }

    /// AC-4: a failed termination and an unconfirmed exit leave the child in its slot with its termination
    /// authority; the failed call returns no Child; a kill request alone empties nothing.
    #[test]
    fn a_failed_termination_and_an_unconfirmed_exit_keep_the_child_in_its_slot() {
        let slots = Mutex::default();
        let fake = Fake {
            fail_terminate: true,
            ..Fake::new(Observe::Real)
        };
        let probe = marker("term");
        // The child stays live in its slot until the explicit reaper below; this guard ends it on an unwind too.
        let _cleanup = Cleanup::new(&slots);
        let started = Instant::now();
        let outcome = start_probe(
            &fake,
            &slots,
            Kind::Core,
            &probe,
            false,
            &AtomicBool::new(false),
        );
        assert_eq!(outcome.err(), Some(Failure::Job));
        assert!(
            started.elapsed() >= Duration::from_millis(900),
            "the bounded observation really waited"
        );
        assert_eq!(
            occupied_in(&slots, Kind::Core),
            Some(false),
            "a refused check is not a proven member"
        );
        assert!(!fake.exited(0), "the process still exists");
        // Another failed termination and an unobserved wait still leave it in place.
        let never = Fake {
            fail_terminate: true,
            ..Fake::new(Observe::Never)
        };
        reap_with(&never, &slots, Duration::from_millis(100));
        assert!(occupied_in(&slots, Kind::Core).is_some());
        // A kill request that is not observed is not a collection.
        reap_with(
            &Fake::new(Observe::Never),
            &slots,
            Duration::from_millis(100),
        );
        assert!(occupied_in(&slots, Kind::Core).is_some());
        // Only a real termination observed signaled empties the slot.
        reap_for_real(&slots);
        assert!(fake.exited(0));
    }

    /// The danger point of the failed-termination test: the live, suspended child sits in its slot because its
    /// termination failed, and an assertion then fails before the explicit reaper. The cleanup guard must end the
    /// child on that unwind. Observed after the unwind through the fake's own retained duplicate of the process
    /// handle (taken when termination was requested), apart from the guard's request: the slot is empty, the real
    /// process object is signaled, and the suspended child never ran. The caught panic must be the injected one.
    #[test]
    fn an_assertion_failure_with_a_stranded_child_is_cleaned_up_on_unwind() {
        let slots = Mutex::default();
        let fake = Fake {
            fail_terminate: true,
            ..Fake::new(Observe::Real)
        };
        let probe = marker("unwind-cleanup");
        let caught: std::thread::Result<()> =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _cleanup = Cleanup::new(&slots);
                let outcome = start_probe(
                    &fake,
                    &slots,
                    Kind::Core,
                    &probe,
                    false,
                    &AtomicBool::new(false),
                );
                assert_eq!(outcome.err(), Some(Failure::Job));
                // The control is only meaningful with the child live in its slot, as in the guarded test.
                assert_eq!(occupied_in(&slots, Kind::Core), Some(false));
                assert!(!fake.exited(0), "the child is live at the danger point");
                panic!("injected assertion failure");
            }));
        expect_injected(caught, "injected assertion failure");
        assert!(
            occupied_in(&slots, Kind::Core).is_none() && occupied_in(&slots, Kind::Synth).is_none(),
            "the slots are empty after the unwind"
        );
        assert!(
            fake.exited(0),
            "the retained duplicate shows the real process signaled"
        );
        assert!(!probe.exists(), "the suspended child never ran");
    }

    /// The same unwind for a live child the test itself holds (outside the slots): the pipe ends and the test's own
    /// duplicate of the process handle outlive the unwind, so only the guard can end the child. The child is
    /// observed signaled through that duplicate. The caught panic must be the injected one.
    #[test]
    fn a_panic_with_a_live_child_held_by_the_test_is_cleaned_up_on_unwind() {
        let slots = Mutex::default();
        let exe = cmd_exe();
        let root = std::env::var_os("SystemRoot");
        let keep = std::cell::RefCell::new(None);
        let caught: std::thread::Result<()> =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut cleanup = Cleanup::new(&slots);
                let spec = Spec {
                    exe: &exe,
                    args: &["/d", "/q"],
                    cwd: exe.parent().unwrap(),
                    system_root: root.as_deref(),
                    kill_on_drop: false,
                };
                // cmd reads its stdin, which stays open past the unwind, so it runs until it is ended.
                let spawned = start_with(&Real, &slots, Kind::Core, &spec, |_| true).unwrap();
                cleanup.watch(&spawned.child);
                let own = spawned.child.process.try_clone().unwrap();
                assert!(
                    !signaled(own.as_raw_handle(), Duration::from_millis(100)),
                    "the child is live at the danger point"
                );
                *keep.borrow_mut() = Some((own, spawned.stdin, spawned.stdout));
                panic!("injected failure with a live child");
            }));
        expect_injected(caught, "injected failure with a live child");
        let (own, _stdin, _stdout) = keep.take().expect("the retained handles");
        assert!(
            signaled(own.as_raw_handle(), Duration::from_secs(1)),
            "the live child was ended by the cleanup, not by closing its pipes"
        );
        assert!(occupied_in(&slots, Kind::Core).is_none());
    }

    /// R1-F1: a duplicate of the process handle cannot be acquired for a live child held outside the slots, whose
    /// kill_on_drop is off. The caller's child still owns the original handle, so the guard must use it, bounded, to
    /// end the child and observe the exit, and only then fail with the fixed label that says the child ended. The
    /// duplication result is injected after a real registration supplied the test's own independent duplicate; that
    /// registration is the setup guard (it is disarmed only after the test's duplicate exists, and nothing fallible
    /// runs in between). The pipe ends stay open past the unwind, so a closed pipe cannot explain the exit. A wrong
    /// panic, an acquisition that did not fail, or an exit before the injection fails the test.
    #[test]
    fn a_failed_duplicate_for_a_live_child_outside_the_slots_ends_it_with_the_original_handle() {
        std::thread_local!(static PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
        let slots = Mutex::default();
        let exe = cmd_exe();
        let root = std::env::var_os("SystemRoot");
        let keep = std::cell::RefCell::new(None);
        let caught: std::thread::Result<()> =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut cleanup = Cleanup::new(&slots);
                let spec = Spec {
                    exe: &exe,
                    args: &["/d", "/q"],
                    cwd: exe.parent().unwrap(),
                    system_root: root.as_deref(),
                    kill_on_drop: false,
                };
                let spawned = start_with(&Real, &slots, Kind::Core, &spec, |_| true).unwrap();
                // Setup: the real registration guards the child until the injected failure.
                cleanup.watch(&spawned.child);
                let own = cleanup.watched[0].try_clone().unwrap();
                assert!(
                    !signaled(own.as_raw_handle(), Duration::from_millis(100)),
                    "the child is live before the injected failure"
                );
                *keep.borrow_mut() = Some((own, spawned.stdin, spawned.stdout));
                // From here the original handle is the only cleanup path.
                cleanup.watched.clear();
                cleanup.duplicate = |_| {
                    PENDING.with(|p| p.set(registration_pending()));
                    Err(io::Error::other("injected duplication failure"))
                };
                cleanup.watch(&spawned.child);
                panic!("the failed acquisition did not fail");
            }));
        expect_injected(caught, "test child handle duplication failed (child ended)");
        assert!(
            PENDING.with(std::cell::Cell::get),
            "the registration was latched before the fallible duplication"
        );
        assert!(
            !withheld(),
            "the child's exit was positively observed through its original handle"
        );
        let (own, _stdin, _stdout) = keep.take().expect("the retained handles");
        assert!(
            signaled(own.as_raw_handle(), Duration::from_secs(1)),
            "the child was ended through the original handle, with its pipes still open"
        );
        assert!(
            occupied_in(&slots, Kind::Core).is_none() && occupied_in(&slots, Kind::Synth).is_none(),
            "no side effect in the slots"
        );
    }

    /// R1-F1, slotted child: a duplicate that cannot be acquired is missing evidence, not a second observation. The
    /// real reaper still ends the slotted child through its original handle and empties the slot, and the guard
    /// then fails with the fixed evidence label instead of passing. Observed apart from the guard through the
    /// fake's own retained duplicate. The caught panic must be exactly that label.
    #[test]
    fn a_failed_duplicate_for_a_slotted_child_is_reported_and_never_counted_as_evidence() {
        let slots = Mutex::default();
        let fake = Fake {
            fail_terminate: true,
            ..Fake::new(Observe::Real)
        };
        let probe = marker("evidence");
        let caught: std::thread::Result<()> =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut cleanup = Cleanup::new(&slots);
                cleanup.duplicate = |_| Err(io::Error::other("injected duplication failure"));
                let outcome = start_probe(
                    &fake,
                    &slots,
                    Kind::Core,
                    &probe,
                    false,
                    &AtomicBool::new(false),
                );
                assert_eq!(outcome.err(), Some(Failure::Job));
                assert_eq!(occupied_in(&slots, Kind::Core), Some(false));
                assert!(!fake.exited(0), "the child is live when the guard runs");
                // No panic here: the guard's own drop must fail with the evidence label.
            }));
        expect_injected(caught, "test child evidence unavailable");
        assert!(
            occupied_in(&slots, Kind::Core).is_none() && occupied_in(&slots, Kind::Synth).is_none(),
            "the real reaper still emptied the slots"
        );
        assert!(
            fake.exited(0),
            "the retained duplicate shows the real process signaled"
        );
        assert!(!probe.exists(), "the suspended child never ran");
        release_withheld();
    }

    /// AC-4: the first failure closes the kind: a later start of that kind is refused before anything is created, and
    /// the other kind is unaffected.
    #[tokio::test]
    async fn an_occupied_kind_refuses_before_creation_and_the_other_kind_starts() {
        let slots = Mutex::default();
        let fake = Fake::new(Observe::Never);
        let initial = marker("occ1");
        let other = marker("occ3");
        let occ2 = marker("occ2");
        let mut cleanup = Cleanup::new(&slots);
        let first = start_probe(
            &fake,
            &slots,
            Kind::Core,
            &initial,
            false,
            &AtomicBool::new(false),
        );
        assert_eq!(first.err(), Some(Failure::Job));
        assert_eq!(occupied_in(&slots, Kind::Core), Some(false));
        let (wraps, terminates) = (fake.wraps(), fake.terminates());
        let asked = AtomicBool::new(false);
        let second = start_probe(&fake, &slots, Kind::Core, &occ2, true, &asked);
        assert_eq!(second.err(), Some(Failure::Failed));
        assert!(
            !asked.load(Ordering::SeqCst),
            "no check ran: nothing was created"
        );
        assert_eq!((fake.wraps(), fake.terminates()), (wraps, terminates));
        let mut synth = start_probe(
            &Real,
            &slots,
            Kind::Synth,
            &other,
            true,
            &AtomicBool::new(false),
        )
        .unwrap();
        cleanup.watch(&synth.child);
        tokio::time::timeout(Duration::from_secs(10), synth.child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(other.exists());
        reap_for_real(&slots);
    }

    /// AC-4: an unwind between creation and handover is caught as a failure: one termination request, one bounded
    /// observation, the child in its slot (membership proven: the check had passed), no probe code run; a poisoned
    /// lock is used as is.
    #[test]
    fn a_caught_unwind_leaves_one_request_one_observation_and_the_child_in_its_slot() {
        let slots = Mutex::default();
        let fake = Fake::new(Observe::Never);
        fake.panic_resume.store(true, Ordering::SeqCst);
        let marker = marker("unwind");
        let _cleanup = Cleanup::new(&slots);
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            start_probe(
                &fake,
                &slots,
                Kind::Core,
                &marker,
                true,
                &AtomicBool::new(false),
            )
        }));
        assert!(caught.is_err());
        assert!(slots.is_poisoned());
        assert_eq!(fake.terminates(), 1);
        assert_eq!(fake.observed(), [CLEANUP_WAIT]);
        assert_eq!(occupied_in(&slots, Kind::Core), Some(true));
        assert!(!marker.exists());
        reap_for_real(&slots);
        assert!(fake.exited(0));
    }

    /// AC-4: reap works against one deadline however many slots are occupied; an unobserved request never counts.
    #[test]
    fn reap_uses_one_shared_deadline_for_both_slots() {
        let slots = Mutex::default();
        let fake = Fake::new(Observe::Never);
        let probe = marker("reap");
        let _cleanup = Cleanup::new(&slots);
        for kind in [Kind::Core, Kind::Synth] {
            let outcome = start_probe(&fake, &slots, kind, &probe, false, &AtomicBool::new(false));
            assert_eq!(outcome.err(), Some(Failure::Job));
        }
        let stall = Fake::new(Observe::Stall);
        let started = Instant::now();
        reap_with(&stall, &slots, Duration::from_secs(1));
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(900), "{elapsed:?}");
        assert!(
            elapsed < Duration::from_millis(1500),
            "one shared deadline, not one per slot: {elapsed:?}"
        );
        assert_eq!(stall.terminates(), 2);
        let waits = stall.observed();
        assert_eq!(waits.len(), 2);
        assert!(
            waits[1] < Duration::from_millis(100),
            "the second wait is the time left: {waits:?}"
        );
        assert!(
            occupied_in(&slots, Kind::Core).is_some() && occupied_in(&slots, Kind::Synth).is_some()
        );
        reap_for_real(&slots);
    }

    #[test]
    fn a_missing_executable_creates_nothing() {
        let slots = Mutex::default();
        let fake = Fake::new(Observe::Real);
        let root = private_root::PrivateRoot::new("missing-exe");
        let exe = root.join("no-such-child.exe");
        let spec = Spec {
            exe: &exe,
            args: &[],
            cwd: exe.parent().unwrap(),
            system_root: None,
            kill_on_drop: false,
        };
        let asked = AtomicBool::new(false);
        let outcome = start_with(&fake, &slots, Kind::Core, &spec, |_| {
            asked.store(true, Ordering::SeqCst);
            true
        });
        assert_eq!(outcome.err(), Some(Failure::Failed));
        assert!(!asked.load(Ordering::SeqCst));
        assert_eq!((fake.wraps(), fake.terminates()), (0, 0));
        assert!(occupied_in(&slots, Kind::Core).is_none());
    }

    #[tokio::test]
    async fn start_kill_ends_a_running_child_and_a_dropped_child_is_killed_when_asked() {
        let slots = Mutex::default();
        let exe = cmd_exe();
        let root = std::env::var_os("SystemRoot");
        let spec = |kill_on_drop| Spec {
            exe: &exe,
            args: &["/d", "/q"],
            cwd: exe.parent().unwrap(),
            system_root: root.as_deref(),
            kill_on_drop,
        };
        let mut cleanup = Cleanup::new(&slots);
        // cmd reads its stdin, which this test keeps open, so the child runs until it is killed.
        let mut running = start_with(&Real, &slots, Kind::Core, &spec(false), |_| true).unwrap();
        cleanup.watch(&running.child);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), running.child.wait())
                .await
                .is_err()
        );
        running.child.start_kill();
        tokio::time::timeout(Duration::from_secs(10), running.child.wait())
            .await
            .unwrap()
            .unwrap();

        let dropped = start_with(&Real, &slots, Kind::Core, &spec(true), |_| true).unwrap();
        cleanup.watch(&dropped.child);
        // SAFETY: the handle is open while `dropped` lives; the duplicate is its own owner.
        let dup = unsafe { BorrowedHandle::borrow_raw(dropped.child.raw_handle()) }
            .try_clone_to_owned()
            .unwrap();
        drop(dropped.child);
        assert!(
            signaled(dup.as_raw_handle(), Duration::from_secs(10)),
            "kill_on_drop ended the child"
        );
    }
}
