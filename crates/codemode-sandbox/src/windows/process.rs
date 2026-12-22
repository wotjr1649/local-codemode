//! Worker 프로세스 관측(spec §5 Ready, D-1, D-3). 허용 목록 판정은 SID 문자열·플래그에 대한 순수 함수다.
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::Duration;

use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessHandleInformation};
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_PARAMETER, FILETIME, HANDLE, INVALID_HANDLE_VALUE, LUID, LocalFree,
    STATUS_INFO_LENGTH_MISMATCH, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{
    DeriveCapabilitySidsFromName, GetTokenInformation, LUID_AND_ATTRIBUTES, LookupPrivilegeNameW,
    PSID, SID_AND_ATTRIBUTES, TOKEN_APPCONTAINER_INFORMATION, TOKEN_GROUPS,
    TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_PRIVILEGES, TOKEN_QUERY, TOKEN_USER,
    TokenAppContainerSid, TokenCapabilities, TokenGroups, TokenIntegrityLevel, TokenIsAppContainer,
    TokenPrivileges, TokenSessionId, TokenUser,
};
use windows_sys::Win32::System::SystemServices::{
    SE_GROUP_ENABLED, SE_GROUP_INTEGRITY, SE_GROUP_LOGON_ID, SE_GROUP_USE_FOR_DENY_ONLY,
};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessMitigationPolicy, GetProcessTimes, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, ProcessImageLoadPolicy, QueryFullProcessImageNameW,
    TerminateProcess, WaitForMultipleObjects, WaitForSingleObject,
};
use windows_sys::core::PWSTR;

use super::check;

/// shortcut: 표준 사용자 토큰의 일반 그룹으로 잡은 잠정 목록이다. B-04에서 관측한 Worker 토큰으로 확정한다.
/// Administrators(S-1-5-32-544)·Backup Operators(S-1-5-32-551) 같은 고권한 그룹은 넣지 않는다.
const ALLOWED_GROUPS: [&str; 13] = [
    "S-1-1-0",      // Everyone
    "S-1-2-0",      // LOCAL
    "S-1-2-1",      // CONSOLE LOGON
    "S-1-5-2",      // NETWORK: the sign-in type of SSH
    "S-1-5-4",      // INTERACTIVE
    "S-1-5-11",     // Authenticated Users
    "S-1-5-14",     // REMOTE INTERACTIVE LOGON: the sign-in type of RDP
    "S-1-5-15",     // This Organization
    "S-1-5-113",    // Local account
    "S-1-5-32-545", // Users
    "S-1-5-32-555", // Remote Desktop Users: only the right to sign in remotely
    "S-1-5-64-10",  // NTLM Authentication
    "S-1-5-64-36",  // Cloud Account Authentication
];

/// shortcut: 낮은 무결성 토큰에 남는 권한으로 잡은 잠정 목록이다. B-04에서 관측한 토큰으로 확정한다.
pub(super) const ALLOWED_PRIVILEGES: [&str; 5] = [
    "SeChangeNotifyPrivilege",
    "SeIncreaseWorkingSetPrivilege",
    "SeShutdownPrivilege",
    "SeTimeZonePrivilege",
    "SeUndockPrivilege",
];

/// Low 무결성 RID. 이보다 높으면 거부한다.
const LOW_INTEGRITY_RID: u32 = 0x1000;

/// NoRemoteImages | NoLowMandatoryLabelImages | PreferSystem32Images 비트.
const IMAGE_LOAD_FLAGS: u32 = 0b111;

const WORKER_ACCESS: u32 =
    PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;

/// 토큰에서 읽은 D-1 판정 입력.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TokenFacts {
    pub app_container: bool,
    pub capabilities: u32,
    /// (capability SID 문자열, SE_GROUP_* 속성). 진단 보고용이다.
    pub capability_sids: Vec<(String, u32)>,
    pub user: String,
    /// (SID 문자열, SE_GROUP_* 속성).
    pub groups: Vec<(String, u32)>,
    /// (권한 이름, SE_PRIVILEGE_* 속성).
    pub privileges: Vec<(String, u32)>,
    /// TokenIntegrityLevel의 레이블 SID. 없으면 None.
    pub integrity: Option<String>,
}

impl TokenFacts {
    /// AppContainer, capability는 실행마다 계산한 `AgenticAppContainer` SID(capability) 하나뿐이고 속성은 활성만,
    /// 그룹·권한이 허용 목록 안, 무결성 Low 이하, 사용자가 Host와 같다(spec §3). SID 계산에 실패했으면(None) 거부다.
    pub fn acceptable(&self, host_user: &str, capability: Option<&str>) -> bool {
        self.app_container
            && capability_ok(self.capabilities, &self.capability_sids, capability)
            && self.user == host_user
            && groups_allowed(&self.groups, host_user)
            && privileges_allowed(&self.privileges)
            && integrity_ok(self.integrity.as_deref())
    }

    /// acceptable의 하위 항목(진단 보고용). 사용자 SID 자체는 담지 않는다. 판정은 acceptable만 한다.
    pub fn detail(&self, host_user: &str, capability: Option<&str>) -> TokenDetail {
        TokenDetail {
            app_container: self.app_container,
            capability_ok: capability_ok(self.capabilities, &self.capability_sids, capability),
            capability_count: self.capabilities,
            capabilities: self
                .capability_sids
                .iter()
                .map(|(sid, attrs)| format!("{sid}:{attrs:#010x}"))
                .collect(),
            user_matches_host: self.user == host_user,
            groups_ok: groups_allowed(&self.groups, host_user),
            privileges_ok: privileges_allowed(&self.privileges),
            integrity: self.integrity.clone(),
            integrity_ok: integrity_ok(self.integrity.as_deref()),
        }
    }

    /// [D-4] 행과 대조하는 그룹·권한 집합. 속성을 포함하고 실행마다 바뀌는 로그온 SID는 뺀다. 정렬한 문자열이다.
    pub fn gate_set(&self) -> Vec<String> {
        let groups = self
            .groups
            .iter()
            .filter(|(sid, attrs)| !is_logon_sid(sid, *attrs))
            .map(|(sid, attrs)| format!("group:{sid}:{attrs:#010x}"));
        let privileges = self
            .privileges
            .iter()
            .map(|(name, attrs)| format!("privilege:{name}:{attrs:#010x}"));
        let capabilities = self
            .capability_sids
            .iter()
            .map(|(sid, attrs)| format!("capability:{sid}:{attrs:#010x}"));
        let mut set: Vec<String> = groups.chain(privileges).chain(capabilities).collect();
        set.sort();
        set
    }
}

/// Worker 토큰 판정의 하위 항목(conformance 실행 보고의 token_detail). capability SID는 이름에서 나온 값이다.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TokenDetail {
    pub app_container: bool,
    /// capability가 계산한 `AgenticAppContainer` SID 하나·속성 활성뿐이다.
    pub capability_ok: bool,
    pub capability_count: u32,
    /// "SID:0x속성" 문자열.
    pub capabilities: Vec<String>,
    pub user_matches_host: bool,
    pub groups_ok: bool,
    pub privileges_ok: bool,
    pub integrity: Option<String>,
    pub integrity_ok: bool,
}

/// PSEC가 모든 컨테이너 토큰에 붙이는 capability 이름(spec §3).
pub const AGENTIC_CAPABILITY: &str = "AgenticAppContainer";

/// capability가 정확히 하나이고 그 SID가 expected, 속성이 활성(0x4)뿐이다. expected가 없으면(계산 실패) 거짓이다.
fn capability_ok(count: u32, sids: &[(String, u32)], expected: Option<&str>) -> bool {
    match (count, sids, expected) {
        (1, [(sid, attrs)], Some(expected)) => {
            sid.eq_ignore_ascii_case(expected) && *attrs == SE_GROUP_ENABLED as u32
        }
        _ => false,
    }
}

/// `DeriveCapabilitySidsFromName(AGENTIC_CAPABILITY)`의 capability SID(정확히 1개, spec §3). 이름에서 계산만 하며
/// OS 상태를 바꾸지 않는다. 돌려받은 SID와 두 배열은 모두 LocalFree로 해제한다.
pub fn agentic_capability_sid() -> io::Result<String> {
    let name: Vec<u16> = AGENTIC_CAPABILITY.encode_utf16().chain(Some(0)).collect();
    let (mut groups, mut group_count): (*mut PSID, u32) = (null_mut(), 0);
    let (mut caps, mut cap_count): (*mut PSID, u32) = (null_mut(), 0);
    // SAFETY: NUL로 끝나는 고정 이름과 지역 출력 변수만 넘긴다.
    let derived = check(unsafe {
        DeriveCapabilitySidsFromName(
            name.as_ptr(),
            &mut groups,
            &mut group_count,
            &mut caps,
            &mut cap_count,
        )
    });
    // SAFETY: 성공하면 caps는 cap_count개의 유효 SID 배열이다. 1개가 아니면 좁히지 않고 거부한다.
    let first = derived.and_then(|()| match cap_count {
        1 => sid_string(unsafe { *caps }),
        _ => Err(io::ErrorKind::InvalidData.into()),
    });
    for (array, count) in [(groups, group_count), (caps, cap_count)] {
        if array.is_null() {
            continue;
        }
        // SAFETY: OS가 LocalAlloc으로 준 count개의 SID와 배열 자체를 각각 한 번만 해제한다.
        unsafe {
            for i in 0..count as usize {
                LocalFree((*array.add(i)).cast());
            }
            LocalFree(array.cast());
        }
    }
    first
}

fn is_logon_sid(sid: &str, attrs: u32) -> bool {
    let logon = SE_GROUP_LOGON_ID as u32;
    attrs & logon == logon && sid.starts_with("S-1-5-5-")
}

/// deny-only가 아닌 그룹은 지금 꺼져 있어도 Worker가 AdjustTokenGroups로 켤 수 있으므로 모두 허용 목록·로그온
/// SID여야 한다. 무결성 레이블은 TokenIntegrityLevel로 따로 본다. 허용 목록에는 Host 사용자 계정 도메인의 `-513`
/// 하나만 Host 사용자에 따라 더한다(spec §3).
pub fn groups_allowed(groups: &[(String, u32)], host_user: &str) -> bool {
    let primary = primary_group(host_user);
    groups.iter().all(|(sid, attrs)| {
        let flag = |f: i32| attrs & f as u32 == f as u32;
        flag(SE_GROUP_INTEGRITY)
            || flag(SE_GROUP_USE_FOR_DENY_ONLY)
            || ALLOWED_GROUPS.contains(&sid.as_str())
            || primary.as_deref() == Some(sid.as_str())
            || is_logon_sid(sid, *attrs)
    })
}

/// Host 사용자 SID가 정확히 `S-1-5-21-a-b-c-RID`(10진 하위 권한 넷)일 때 그 계정 도메인의 기본 그룹
/// `S-1-5-21-a-b-c-513`(로컬 계정은 '없음', 도메인 계정은 Domain Users). 그 밖의 형식이면 None이다.
fn primary_group(host_user: &str) -> Option<String> {
    let parts: Vec<&str> = host_user.strip_prefix("S-1-5-21-")?.split('-').collect();
    let decimal = |s: &str| s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u32>().is_ok();
    match parts.as_slice() {
        [a, b, c, rid] if [a, b, c, rid].iter().all(|s| decimal(s)) => {
            Some(format!("S-1-5-21-{a}-{b}-{c}-513"))
        }
        _ => None,
    }
}

/// 무결성 레이블(S-1-16-RID)이 있고 Low 이하다.
pub fn integrity_ok(label: Option<&str>) -> bool {
    label
        .and_then(|s| s.strip_prefix("S-1-16-"))
        .and_then(|rid| rid.parse::<u32>().ok())
        .is_some_and(|rid| rid <= LOW_INTEGRITY_RID)
}

/// 사용 여부와 관계없이 보유한 권한이 모두 허용 목록 안이다.
pub fn privileges_allowed(privileges: &[(String, u32)]) -> bool {
    privileges
        .iter()
        .all(|(n, _)| ALLOWED_PRIVILEGES.contains(&n.as_str()))
}

pub fn image_load_ok(flags: u32) -> bool {
    flags & IMAGE_LOAD_FLAGS == IMAGE_LOAD_FLAGS
}

/// Windows 경로 비교. ASCII 밖 대소문자 차이는 다른 경로로 보고 거부한다.
pub fn same_path(a: &Path, b: &Path) -> bool {
    match (a.to_str(), b.to_str()) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    }
}

/// Ready 관측·Worker 전용 Job 연결·종료에 필요한 권한만 연다(상속 불가).
pub fn open(pid: u32) -> io::Result<OwnedHandle> {
    // SAFETY: 실패하면 null을 돌려주는 단순 호출이다.
    super::owned(unsafe { OpenProcess(WORKER_ACCESS, 0, pid) })
}

pub fn running(process: &OwnedHandle) -> bool {
    // SAFETY: 유효 프로세스 핸들을 기다리지 않고 조회한다.
    unsafe { WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_TIMEOUT }
}

/// 종료한 프로세스의 종료 코드. 실행 중이거나 조회 실패면 None.
pub fn exit_code(process: &OwnedHandle) -> Option<u32> {
    // SAFETY: 유효 프로세스 핸들을 기다리지 않고 조회한다.
    if unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } != WAIT_OBJECT_0 {
        return None;
    }
    let mut code = 0;
    // SAFETY: 유효 핸들과 지역 출력 변수만 넘긴다.
    (unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } != 0).then_some(code)
}

/// 종료한 프로세스의 종료 시각(FILETIME 100ns 단위).
pub fn exit_time(process: &OwnedHandle) -> io::Result<u64> {
    times(process).map(|t| t[1])
}

/// 프로세스 생성 시각(FILETIME 100ns 단위). PID 재사용과 구분하는 데 쓴다.
pub fn created(process: &OwnedHandle) -> io::Result<u64> {
    times(process).map(|t| t[0])
}

/// User time so far, readable after the process ended too.
pub fn user_time(process: &OwnedHandle) -> io::Result<Duration> {
    times(process).map(|t| Duration::from_nanos(t[2].saturating_mul(100)))
}

/// (created, exited, user time) in 100 ns units.
fn times(process: &OwnedHandle) -> io::Result<[u64; 3]> {
    let mut t = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut t;
    // SAFETY: 유효 프로세스 핸들과 지역 출력 변수만 넘긴다.
    check(unsafe { GetProcessTimes(process.as_raw_handle(), created, exited, kernel, user) })?;
    Ok([0, 1, 3].map(|i| u64::from(t[i].dwHighDateTime) << 32 | u64::from(t[i].dwLowDateTime)))
}

/// 이 Host가 만들었거나 소속·생성 시각을 확인한 프로세스 하나를 Host 정지 전용 종료 코드로 끝낸다(spec §6).
pub fn terminate(process: &OwnedHandle) -> io::Result<()> {
    // SAFETY: 이 Host가 연 프로세스의 유효 핸들이다.
    check(unsafe { TerminateProcess(process.as_raw_handle(), crate::HOST_STOP_EXIT) })
}

/// timeout 안에 프로세스 객체가 종료 신호를 냈는가.
pub fn wait(process: &OwnedHandle, timeout: Duration) -> io::Result<bool> {
    let ms = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
    // SAFETY: 유효 프로세스 핸들을 유한 시간 기다린다.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), ms) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(io::Error::last_os_error()),
    }
}

/// 먼저 끝난 프로세스의 순번. timeout이면 None.
pub fn wait_first(processes: [&OwnedHandle; 2], timeout: Duration) -> io::Result<Option<usize>> {
    let handles = processes.map(|p| p.as_raw_handle());
    let ms = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
    // SAFETY: 살아 있는 핸들 2개의 지역 배열이다.
    match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms) } {
        WAIT_TIMEOUT => Ok(None),
        i @ WAIT_OBJECT_0..=1 => Ok(Some(i as usize)),
        _ => Err(io::Error::last_os_error()),
    }
}

/// lifecycle-fault controller(plan §2-20 f): pid를 조회·동기화 권한으로만 연다(상속 불가). 그런 프로세스가 없으면 None.
pub fn observe_process(pid: u32) -> io::Result<Option<OwnedHandle>> {
    open_pid(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE)
}

fn open_pid(pid: u32, access: u32) -> io::Result<Option<OwnedHandle>> {
    // SAFETY: 실패하면 null을 돌려주는 단순 호출이다.
    let raw = unsafe { OpenProcess(access, 0, pid) };
    if raw.is_null() {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(code) if code as u32 == ERROR_INVALID_PARAMETER => Ok(None),
            _ => Err(error),
        };
    }
    super::owned(raw).map(Some)
}

/// (생성 시각, 종료 시각). 아직 돌면 종료 시각은 None이다.
pub fn process_state(process: &OwnedHandle) -> io::Result<(u64, Option<u64>)> {
    let [created, exited, _] = times(process)?;
    Ok((created, (!running(process)).then_some(exited)))
}

/// 같은 PID·생성 시각으로 아직 도는 프로세스임을 종료 권한 핸들로 다시 확인한 뒤에만 끝낸다(PID 재사용 방지).
/// 끝내기를 요청했으면 true.
pub fn stop_recorded(pid: u32, created: u64) -> bool {
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE;
    let Ok(Some(handle)) = open_pid(pid, access) else {
        return false;
    };
    if process_state(&handle).is_ok_and(|state| state == (created, None)) {
        // SAFETY: 기록된 PID·생성 시각과 같은 프로세스의 유효 핸들이다.
        return unsafe { TerminateProcess(handle.as_raw_handle(), 1) } != 0;
    }
    false
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
    fn Process32FirstW(snapshot: HANDLE, entry: *mut ProcessEntry) -> windows_sys::core::BOOL;
    fn Process32NextW(snapshot: HANDLE, entry: *mut ProcessEntry) -> windows_sys::core::BOOL;
}

/// PROCESSENTRY32W.
#[repr(C)]
#[derive(Clone, Copy)]
struct ProcessEntry {
    size: u32,
    usage: u32,
    pid: u32,
    heap_id: usize,
    module_id: u32,
    threads: u32,
    parent: u32,
    base_priority: i32,
    flags: u32,
    exe: [u16; 260],
}

const TH32CS_SNAPPROCESS: u32 = 0x2;

/// 지금 있는 프로세스의 (PID, 부모 PID) 목록(Toolhelp 스냅숏). 이름·경로는 읽지 않는다.
pub fn process_parents() -> io::Result<Vec<(u32, u32)>> {
    Ok(snapshot()?.iter().map(|e| (e.pid, e.parent)).collect())
}

/// The image file name of the process with pid from the same snapshot, which needs no access to the process; None when
/// the list has no such process.
pub fn process_image_name(pid: u32) -> io::Result<Option<String>> {
    Ok(snapshot()?.iter().find(|e| e.pid == pid).map(|e| {
        let len = e.exe.iter().position(|c| *c == 0).unwrap_or(e.exe.len());
        String::from_utf16_lossy(&e.exe[..len])
    }))
}

fn snapshot() -> io::Result<Vec<ProcessEntry>> {
    // SAFETY: 플래그 값만 넘긴다. 실패하면 INVALID_HANDLE_VALUE다.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let snapshot = super::owned(raw)?;
    // SAFETY: 정수·배열만 담은 구조체라 0 값이 유효하다.
    let mut entry: ProcessEntry = unsafe { std::mem::zeroed() };
    entry.size = size_of::<ProcessEntry>() as u32;
    let mut found = Vec::new();
    // SAFETY: 유효 스냅숏과 size를 채운 지역 구조체만 넘긴다.
    let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) } != 0;
    while more {
        found.push(entry);
        // SAFETY: 위와 같다.
        more = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) } != 0;
    }
    Ok(found)
}

pub fn image_path(process: HANDLE) -> io::Result<PathBuf> {
    let mut buf = vec![0u16; 32 * 1024];
    let mut len = buf.len() as u32;
    // SAFETY: 길이를 알려 준 버퍼에 Win32 형식 경로를 받는다.
    check(unsafe { QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len) })?;
    Ok(OsString::from_wide(&buf[..len as usize]).into())
}

/// shortcut: AppContainer Worker에 대한 Host의 조회 권한은 B-04 실측 전 UNKNOWN이다. 실패하면 관측 실패다.
pub fn image_load_policy(process: HANDLE) -> io::Result<u32> {
    let mut flags = 0u32;
    // SAFETY: PROCESS_MITIGATION_IMAGE_LOAD_POLICY는 u32 비트 필드 하나다.
    check(unsafe {
        GetProcessMitigationPolicy(
            process,
            ProcessImageLoadPolicy,
            (&raw mut flags).cast(),
            size_of::<u32>(),
        )
    })?;
    Ok(flags)
}

pub fn token_facts(process: HANDLE) -> io::Result<TokenFacts> {
    let mut raw = null_mut();
    // SAFETY: 유효 프로세스 핸들과 지역 출력 변수만 넘긴다.
    check(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw) })?;
    // SAFETY: 성공한 호출이 돌려준 핸들의 유일한 소유자가 된다.
    let token = unsafe { OwnedHandle::from_raw_handle(raw) };
    let t = token.as_raw_handle();
    let app = token_info(t, TokenIsAppContainer)?;
    let caps = token_info(t, TokenCapabilities)?;
    let user = token_info(t, TokenUser)?;
    let privs = token_info(t, TokenPrivileges)?;
    let label = token_info(t, TokenIntegrityLevel)?;
    // SAFETY: 각 버퍼는 해당 정보 종류로 성공한 GetTokenInformation이 채운 정렬 버퍼다.
    let (app_container, capabilities, user_sid, label_sid) = unsafe {
        (
            *app.as_ptr().cast::<u32>() != 0,
            (*caps.as_ptr().cast::<TOKEN_GROUPS>()).GroupCount,
            (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid,
            (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid,
        )
    };
    let p = privs.as_ptr().cast::<TOKEN_PRIVILEGES>();
    // SAFETY: PrivilegeCount개 항목이 버퍼 안에 이어지므로 버퍼 시작 포인터에서 원시 포인터로 따라간다.
    let luids: &[LUID_AND_ATTRIBUTES] = unsafe {
        std::slice::from_raw_parts(
            (&raw const (*p).Privileges).cast(),
            (*p).PrivilegeCount as usize,
        )
    };
    Ok(TokenFacts {
        app_container,
        capabilities,
        capability_sids: groups(&caps)?,
        user: sid_string(user_sid)?,
        groups: groups(&token_info(t, TokenGroups)?)?,
        privileges: luids
            .iter()
            .map(|l| Ok((privilege_name(&l.Luid)?, l.Attributes)))
            .collect::<io::Result<_>>()?,
        integrity: (!label_sid.is_null())
            .then(|| sid_string(label_sid))
            .transpose()?,
    })
}

/// Worker 토큰의 (AppContainer SID, 세션 ID). AppContainer가 아니면 오류다(concurrent-isolation 보고·대조용).
pub fn container(process: HANDLE) -> io::Result<(String, u32)> {
    let mut raw = null_mut();
    // SAFETY: 유효 프로세스 핸들과 지역 출력 변수만 넘긴다.
    check(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw) })?;
    // SAFETY: 성공한 호출이 돌려준 핸들의 유일한 소유자가 된다.
    let token = unsafe { OwnedHandle::from_raw_handle(raw) };
    let t = token.as_raw_handle();
    let sid = token_info(t, TokenAppContainerSid)?;
    let session = token_info(t, TokenSessionId)?;
    // SAFETY: 각 버퍼는 해당 정보 종류로 성공한 GetTokenInformation이 채운 정렬 버퍼다.
    let (sid, session) = unsafe {
        (
            (*sid.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer,
            *session.as_ptr().cast::<u32>(),
        )
    };
    if sid.is_null() {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok((sid_string(sid)?, session))
}

pub(super) fn token_info(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<u64>> {
    let mut len = 0;
    // SAFETY: 크기만 묻는 호출이며 ERROR_INSUFFICIENT_BUFFER 실패가 정상이다.
    unsafe { GetTokenInformation(token, class, null_mut(), 0, &mut len) };
    let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
    // 길이는 받은 크기 그대로 넘긴다. TokenElevation처럼 고정 크기 종류는 다른 길이(8바이트 올림)를 ERROR_BAD_LENGTH로 거부한다.
    // SAFETY: 받은 크기 이상의 8바이트 정렬 버퍼다.
    check(unsafe { GetTokenInformation(token, class, buf.as_mut_ptr().cast(), len, &mut len) })?;
    Ok(buf)
}

fn groups(buf: &[u64]) -> io::Result<Vec<(String, u32)>> {
    let base = buf.as_ptr().cast::<TOKEN_GROUPS>();
    // SAFETY: TokenGroups로 채운 버퍼이며 GroupCount개 항목이 버퍼 안에 이어진다.
    let items: &[SID_AND_ATTRIBUTES] = unsafe {
        std::slice::from_raw_parts(
            (&raw const (*base).Groups).cast(),
            (*base).GroupCount as usize,
        )
    };
    items
        .iter()
        .map(|g| Ok((sid_string(g.Sid)?, g.Attributes)))
        .collect()
}

pub(super) fn sid_string(sid: PSID) -> io::Result<String> {
    let mut out: PWSTR = null_mut();
    // SAFETY: 토큰 버퍼 안의 유효 SID를 문자열로 바꾼다. 결과는 아래에서 LocalFree로 해제한다.
    check(unsafe { ConvertSidToStringSidW(sid, &mut out) })?;
    // SAFETY: 성공하면 out은 NUL로 끝나는 OS 할당 문자열이다.
    let s = unsafe {
        let len = (0..).take_while(|&i| *out.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(out, len))
    };
    // SAFETY: ConvertSidToStringSidW가 LocalAlloc으로 준 메모리를 한 번만 해제한다.
    unsafe { LocalFree(out.cast()) };
    Ok(s)
}

pub(super) fn privilege_name(luid: &LUID) -> io::Result<String> {
    let mut buf = [0u16; 64];
    let mut len = buf.len() as u32;
    // SAFETY: 로컬 시스템에서 길이를 알려 준 지역 버퍼로 이름을 받는다.
    check(unsafe { LookupPrivilegeNameW(null(), luid, buf.as_mut_ptr(), &mut len) })?;
    Ok(String::from_utf16_lossy(&buf[..len as usize]))
}

/// plan §2-27 b: 비문서 `NtQueryInformationProcess(ProcessHandleInformation = 51)` 핸들 표의 한 항목. 형식(이름)은
/// 보고하지 않고 `ObjectTypeIndex`로만 비교한다.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HandleEntry {
    pub value: u64,
    pub type_index: u32,
    pub attributes: u32,
}

impl HandleEntry {
    pub fn inheritable(&self) -> bool {
        self.attributes & OBJ_INHERIT != 0
    }
}

/// `HandleAttributes`의 OBJ_INHERIT.
pub const OBJ_INHERIT: u32 = 0x2;
/// PROCESS_HANDLE_SNAPSHOT_INFORMATION 머리(NumberOfHandles·Reserved)와 x64 PROCESS_HANDLE_TABLE_ENTRY_INFO 크기.
const SNAPSHOT_HEADER: usize = 16;
const SNAPSHOT_ENTRY: usize = 40;
/// STATUS_INFO_LENGTH_MISMATCH 뒤 돌려준 길이로 다시 부르는 상한(plan §2-27 b).
pub const SNAPSHOT_RETRIES: usize = 4;
/// 첫 호출 버퍼와 받아들이는 최대 길이(이보다 크면 파싱하지 않는다).
const SNAPSHOT_FIRST: usize = 4096;
const SNAPSHOT_MAX: usize = 16 << 20;

/// 핸들 표 버퍼를 읽는다. 머리보다 짧거나 항목 수만큼의 길이가 없으면 InvalidData다(fail-closed).
pub fn parse_handle_snapshot(buf: &[u8]) -> io::Result<Vec<HandleEntry>> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "handle snapshot unparsable");
    let u64_at = |off: usize| -> io::Result<u64> {
        let bytes = buf.get(off..off + 8).ok_or_else(bad)?;
        Ok(u64::from_le_bytes(bytes.try_into().map_err(|_| bad())?))
    };
    let u32_at = |off: usize| -> io::Result<u32> {
        let bytes = buf.get(off..off + 4).ok_or_else(bad)?;
        Ok(u32::from_le_bytes(bytes.try_into().map_err(|_| bad())?))
    };
    let count = usize::try_from(u64_at(0)?).map_err(|_| bad())?;
    let need = count
        .checked_mul(SNAPSHOT_ENTRY)
        .and_then(|n| n.checked_add(SNAPSHOT_HEADER))
        .ok_or_else(bad)?;
    if buf.len() < need {
        return Err(bad());
    }
    (0..count)
        .map(|i| {
            let off = SNAPSHOT_HEADER + i * SNAPSHOT_ENTRY;
            Ok(HandleEntry {
                value: u64_at(off)?,
                type_index: u32_at(off + 28)?,
                attributes: u32_at(off + 32)?,
            })
        })
        .collect()
}

/// 질의 한 번(버퍼 → (NTSTATUS, 돌려준 길이))을 길이 불일치에서 최대 [`SNAPSHOT_RETRIES`]번 다시 부른다. 다른 실패
/// (접근 거부 포함)는 다시 부르지 않고 오류다.
fn snapshot_with(mut query: impl FnMut(&mut [u64]) -> (i32, u32)) -> io::Result<Vec<HandleEntry>> {
    let mut len = SNAPSHOT_FIRST;
    for _ in 0..=SNAPSHOT_RETRIES {
        let mut buf = vec![0u64; len.div_ceil(8)];
        let (status, returned) = query(&mut buf);
        let returned = returned as usize;
        if status >= 0 {
            let bytes: Vec<u8> = buf.iter().flat_map(|w| w.to_le_bytes()).collect();
            return parse_handle_snapshot(&bytes[..returned.min(bytes.len())]);
        }
        if status != STATUS_INFO_LENGTH_MISMATCH || returned == 0 || returned > SNAPSHOT_MAX {
            return Err(io::Error::other(format!(
                "handle snapshot NTSTATUS {:#010x}",
                status as u32
            )));
        }
        len = returned;
    }
    Err(io::Error::other("handle snapshot length kept changing"))
}

/// 프로세스 핸들 표 snapshot. 핸들에는 PROCESS_QUERY_INFORMATION이 있어야 한다.
pub fn handle_snapshot(process: &OwnedHandle) -> io::Result<Vec<HandleEntry>> {
    snapshot_with(|buf| {
        let mut returned = 0;
        // SAFETY: 유효 프로세스 핸들과 이 호출이 소유한 버퍼·길이만 넘긴다.
        let status = unsafe {
            NtQueryInformationProcess(
                process.as_raw_handle(),
                ProcessHandleInformation,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut returned,
            )
        };
        (status, returned)
    })
}

/// 다른 스레드에서 Worker 핸들 표를 뜨는 기존 Worker 핸들의 같은 권한 복제(plan §2-27 b).
pub struct HandleProbe(pub(super) OwnedHandle);

impl HandleProbe {
    pub fn snapshot(&self) -> io::Result<Vec<HandleEntry>> {
        handle_snapshot(&self.0)
    }

    pub fn running(&self) -> bool {
        running(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENABLED: u32 = 0x7; // MANDATORY | ENABLED_BY_DEFAULT | ENABLED
    const DENY_ONLY: u32 = 0x10;

    fn g(sid: &str, attrs: u32) -> (String, u32) {
        (sid.into(), attrs)
    }

    /// plan §2-27 b: 핸들 표 parser는 짧은·잘못된 버퍼를 거부하고 OBJ_INHERIT·형식 색인을 그대로 읽는다.
    #[test]
    fn handle_snapshot_parser_rejects_short_and_malformed_buffers() {
        let entry = |value: u64, type_index: u32, attributes: u32| {
            let mut e = vec![0u8; SNAPSHOT_ENTRY];
            e[..8].copy_from_slice(&value.to_le_bytes());
            e[8..16].copy_from_slice(&1u64.to_le_bytes());
            e[24..28].copy_from_slice(&0x1f_0003u32.to_le_bytes());
            e[28..32].copy_from_slice(&type_index.to_le_bytes());
            e[32..36].copy_from_slice(&attributes.to_le_bytes());
            e
        };
        let table = |count: u64, entries: &[Vec<u8>]| {
            let mut b = count.to_le_bytes().to_vec();
            b.extend([0u8; 8]);
            entries.iter().for_each(|e| b.extend(e));
            b
        };
        let two = table(2, &[entry(0x4, 37, 0), entry(0x8c, 16, OBJ_INHERIT)]);
        let parsed = parse_handle_snapshot(&two).unwrap();
        assert_eq!(
            parsed,
            [
                HandleEntry {
                    value: 0x4,
                    type_index: 37,
                    attributes: 0
                },
                HandleEntry {
                    value: 0x8c,
                    type_index: 16,
                    attributes: OBJ_INHERIT
                },
            ]
        );
        assert_eq!(
            parsed
                .iter()
                .map(HandleEntry::inheritable)
                .collect::<Vec<_>>(),
            [false, true]
        );
        assert_eq!(parse_handle_snapshot(&table(0, &[])).unwrap(), []);
        // 머리보다 짧음, 항목 수보다 짧음, 넘치는 항목 수는 모두 파싱 불가다.
        for bad in [
            Vec::new(),
            vec![0u8; 15],
            two[..two.len() - 1].to_vec(),
            table(3, &[entry(0x4, 37, 0)]),
            table(u64::MAX, &[]),
        ] {
            let e = parse_handle_snapshot(&bad).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        }
    }

    /// 실제 현재 프로세스 표를 읽기만 한다(프로세스 생성 없음): 방금 만든 이름 없는 event 둘(상속 불가·상속 가능)의
    /// 값이 같은 형식과 각자의 상속 속성으로 보여야 parser의 항목 배치가 맞다. 상속 가능 event는 바로 닫는다(다른 시험
    /// 스레드의 자식 생성에 넘어가는 창을 짧게 둔다; 프로세스 핸들은 상속 가능으로 만들지 않는다).
    #[test]
    fn handle_snapshot_reads_the_real_current_process_table() {
        use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
        use windows_sys::Win32::System::Threading::CreateEventW;
        let event = |inherit: bool| {
            let attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: null_mut(),
                bInheritHandle: inherit.into(),
            };
            // SAFETY: 지역 보안 속성만 넘기며, 성공하면 핸들의 유일한 소유자가 된다.
            super::super::owned(unsafe { CreateEventW(&attributes, 1, 0, null()) }).unwrap()
        };
        let own = open(std::process::id()).unwrap();
        let plain = event(false);
        let inheritable = event(true);
        let table = handle_snapshot(&own);
        let value = |h: &OwnedHandle| h.as_raw_handle() as u64;
        let (plain_value, inheritable_value) = (value(&plain), value(&inheritable));
        drop(inheritable);
        let table = table.unwrap();
        let find = |v: u64| table.iter().copied().find(|e| e.value == v);
        let plain = find(plain_value).expect("event listed");
        let inheritable = find(inheritable_value).expect("inheritable event listed");
        assert!(!plain.inheritable());
        assert!(inheritable.inheritable());
        assert_eq!(plain.type_index, inheritable.type_index);
        assert!(
            find(value(&own)).is_some_and(|e| !e.inheritable() && e.type_index != plain.type_index)
        );
    }

    /// 길이 불일치는 돌려준 길이로 최대 4회만 다시 부르고, 접근 거부 같은 다른 실패는 다시 부르지 않는다.
    #[test]
    fn handle_snapshot_retries_length_mismatch_at_most_four_times() {
        const ACCESS_DENIED: i32 = 0xC000_0022_u32 as i32;
        let mut calls = 0;
        let always = snapshot_with(|_| {
            calls += 1;
            (STATUS_INFO_LENGTH_MISMATCH, 8192)
        });
        assert!(always.is_err());
        assert_eq!(calls, 1 + SNAPSHOT_RETRIES);
        assert_eq!(SNAPSHOT_RETRIES, 4);
        // 두 번째 호출은 돌려준 길이 이상의 버퍼를 받고, 성공하면 그 길이만 파싱한다.
        let mut sizes = Vec::new();
        let ok = snapshot_with(|buf| {
            sizes.push(buf.len() * 8);
            if sizes.len() == 1 {
                return (STATUS_INFO_LENGTH_MISMATCH, 8200);
            }
            buf[0] = 1;
            buf[2] = 0x10;
            buf[5] = 7 << 32;
            buf[6] = 0x2;
            (0, 56)
        })
        .unwrap();
        assert_eq!(sizes, [SNAPSHOT_FIRST, 8200]);
        assert_eq!(
            ok,
            [HandleEntry {
                value: 0x10,
                type_index: 7,
                attributes: 0x2
            }]
        );
        let mut calls = 0;
        let denied = snapshot_with(|_| {
            calls += 1;
            (ACCESS_DENIED, 0)
        });
        assert!(denied.unwrap_err().to_string().contains("0xc0000022"));
        assert_eq!(calls, 1);
        // 길이 0이나 상한을 넘는 길이는 다시 부르지 않는다.
        assert!(snapshot_with(|_| (STATUS_INFO_LENGTH_MISMATCH, 0)).is_err());
        assert!(snapshot_with(|_| (STATUS_INFO_LENGTH_MISMATCH, u32::MAX)).is_err());
    }

    #[test]
    fn standard_groups_logon_sid_and_deny_only_admin_pass() {
        let groups = [
            g("S-1-1-0", ENABLED),
            g("S-1-5-32-545", ENABLED),
            g("S-1-5-5-0-123456", ENABLED | 0xC000_0000),
            g("S-1-5-32-544", DENY_ONLY),
            g("S-1-5-114", DENY_ONLY),
            g("S-1-16-4096", 0x60),
        ];
        assert!(groups_allowed(&groups, HOST));
    }

    #[test]
    fn remote_sign_in_groups_pass() {
        // RDP, SSH, and the group a standard user needs for RDP.
        for sid in ["S-1-5-14", "S-1-5-2", "S-1-5-32-555"] {
            assert!(groups_allowed(&[g(sid, ENABLED)], HOST), "{sid}");
        }
    }

    #[test]
    fn high_privilege_or_unknown_enabled_groups_fail() {
        for sid in ["S-1-5-32-544", "S-1-5-32-551", "S-1-5-18", "S-1-5-5-0-1"] {
            assert!(!groups_allowed(&[g(sid, ENABLED)], HOST), "{sid}");
        }
        // 꺼져 있어도 deny-only가 아니면 나중에 켤 수 있으므로 거부한다.
        assert!(!groups_allowed(&[g("S-1-5-32-551", 0)], HOST));
    }

    const HOST: &str = "S-1-5-21-111-222-333-1001";

    /// plan §2-19 a: Host 사용자 계정 도메인의 -513만 더한다(spec §3).
    #[test]
    fn only_the_host_account_domain_primary_group_is_added() {
        let one = |sid: &str, host: &str| groups_allowed(&[g(sid, ENABLED)], host);
        assert!(one("S-1-5-21-111-222-333-513", HOST));
        let token = TokenFacts {
            app_container: true,
            user: HOST.into(),
            groups: vec![
                g("S-1-1-0", ENABLED),
                g("S-1-5-21-111-222-333-513", ENABLED),
            ],
            integrity: Some("S-1-16-4096".into()),
            ..TokenFacts::default()
        };
        assert!(with_caps(&token, &[(CAP, 0x4)]).acceptable(HOST, Some(CAP)));
        // 다른 도메인의 513, 같은 도메인의 다른 RID(Domain Admins 512 등).
        for sid in [
            "S-1-5-21-111-222-334-513",
            "S-1-5-21-111-222-333-512",
            "S-1-5-21-111-222-333-544",
            "S-1-5-21-111-222-333-1001",
            "S-1-5-21-111-222-333-0513",
        ] {
            assert!(!one(sid, HOST), "{sid}");
        }
        // Host 사용자가 정확히 S-1-5-21-a-b-c-RID가 아니면 더하지 않는다.
        for (host, sid) in [
            ("S-1-5-21-111-222-1001", "S-1-5-21-111-222-513"),
            (
                "S-1-5-21-111-222-333-444-1001",
                "S-1-5-21-111-222-333-444-513",
            ),
            ("S-1-5-21-111-222-x33-1001", "S-1-5-21-111-222-x33-513"),
            ("S-1-5-21-111-222--1001", "S-1-5-21-111-222--513"),
            (
                "S-1-5-21-111-222-4294967296-1001",
                "S-1-5-21-111-222-4294967296-513",
            ),
            ("S-1-5-18", "S-1-5-18-513"),
            ("S-1-12-1-111-222-333-1001", "S-1-12-1-111-222-333-513"),
        ] {
            assert!(!one(sid, host), "{host}");
        }
    }

    #[test]
    fn integrity_must_be_present_and_low_or_below() {
        assert!(integrity_ok(Some("S-1-16-4096")) && integrity_ok(Some("S-1-16-0")));
        for label in [
            Some("S-1-16-8192"),
            Some("S-1-16-12288"),
            Some("S-1-5-32-544"),
            None,
        ] {
            assert!(!integrity_ok(label), "{label:?}");
        }
    }

    /// 리뷰 a(spec §3 2026-12-08 개정): capability는 계산한 AgenticAppContainer SID 하나·속성 0x4만 허용한다.
    /// (이전 계약은 capability 0개만 허용했고 `capabilities: 1`을 거부 사례로 단언했다. 이제 0개·2개가 거부 사례다.)
    const CAP: &str = "S-1-15-3-1024-1-2-3-4-5-6-7-8";

    fn with_caps(t: &TokenFacts, caps: &[(&str, u32)]) -> TokenFacts {
        TokenFacts {
            capabilities: caps.len() as u32,
            capability_sids: caps.iter().map(|(s, a)| (s.to_string(), *a)).collect(),
            ..t.clone()
        }
    }

    #[test]
    fn privileges_and_token_conditions() {
        let base = TokenFacts {
            app_container: true,
            capabilities: 0,
            capability_sids: Vec::new(),
            user: "S-1-5-21-1-2-3-1001".into(),
            groups: vec![g("S-1-1-0", ENABLED)],
            privileges: vec![("SeChangeNotifyPrivilege".into(), 3)],
            integrity: Some("S-1-16-4096".into()),
        };
        let ok = with_caps(&base, &[(CAP, 0x4)]);
        assert!(ok.acceptable("S-1-5-21-1-2-3-1001", Some(CAP)));
        assert!(ok.acceptable("S-1-5-21-1-2-3-1001", Some(&CAP.to_ascii_lowercase())));
        assert!(!ok.acceptable("S-1-5-21-1-2-3-1002", Some(CAP)));
        let bad = [
            TokenFacts {
                app_container: false,
                ..ok.clone()
            },
            TokenFacts {
                privileges: vec![("SeDebugPrivilege".into(), 0)],
                ..ok.clone()
            },
            TokenFacts {
                privileges: vec![("SeBackupPrivilege".into(), 0)],
                ..ok.clone()
            },
            TokenFacts {
                integrity: None,
                ..ok.clone()
            },
        ];
        for t in bad {
            assert!(!t.acceptable("S-1-5-21-1-2-3-1001", Some(CAP)), "{t:?}");
        }
        // capability: 0개, 2개, 다른 SID, 다른 속성, 수와 목록 불일치는 거부다.
        let other = "S-1-15-3-1024-9-9-9-9-9-9-9-9";
        let caps_bad = [
            base.clone(),
            with_caps(&base, &[(CAP, 0x4), (other, 0x4)]),
            with_caps(&base, &[(CAP, 0x4), (CAP, 0x4)]),
            with_caps(&base, &[(other, 0x4)]),
            with_caps(&base, &[("S-1-15-3-1", 0x4)]),
            with_caps(&base, &[(CAP, 0x7)]),
            with_caps(&base, &[(CAP, 0x0)]),
            with_caps(&base, &[(CAP, 0x14)]),
            TokenFacts {
                capabilities: 2,
                ..ok.clone()
            },
        ];
        for t in caps_bad {
            assert!(!t.acceptable("S-1-5-21-1-2-3-1001", Some(CAP)), "{t:?}");
        }
        // SID 계산 실패(None)는 거부다.
        assert!(!ok.acceptable("S-1-5-21-1-2-3-1001", None));
    }

    /// 실행 중 계산: 이름에서 S-1-15-3-1024-... capability SID가 나오고 호출마다 같다. OS 상태를 바꾸지 않는다.
    #[test]
    fn agentic_capability_sid_is_derived_from_the_name() {
        let sid = agentic_capability_sid().unwrap();
        assert!(sid.starts_with("S-1-15-3-1024-"), "{sid}");
        // "S-1-15-3-1024" 다음에 이름 해시의 하위 권한 8개가 온다.
        assert_eq!(sid.split('-').count(), 5 + 8, "{sid}");
        assert_eq!(agentic_capability_sid().unwrap(), sid);
    }

    /// token_detail 진단: capability만 실패한 토큰은 capability_count>0이고 나머지 하위 항목은 모두 참이다.
    #[test]
    fn token_detail_names_the_failing_sub_check() {
        const USER: &str = "S-1-5-21-1-2-3-1001";
        let base = TokenFacts {
            app_container: true,
            user: USER.into(),
            groups: vec![g("S-1-5-21-1-2-3-513", ENABLED)],
            privileges: vec![("SeChangeNotifyPrivilege".into(), 3)],
            integrity: Some("S-1-16-4096".into()),
            ..TokenFacts::default()
        };
        let ok = with_caps(&base, &[(CAP, 0x4)]);
        assert!(ok.acceptable(USER, Some(CAP)));
        assert!(ok.detail(USER, Some(CAP)).capability_ok);
        let caps = with_caps(&base, &[("S-1-15-3-1", 4)]);
        assert!(!caps.acceptable(USER, Some(CAP)));
        let d = caps.detail(USER, Some(CAP));
        assert!(d.capability_count > 0 && !d.capability_ok);
        assert_eq!(d.capabilities, ["S-1-15-3-1:0x00000004"]);
        assert!(d.app_container && d.user_matches_host && d.groups_ok);
        assert!(d.privileges_ok && d.integrity_ok);
        assert_eq!(d.integrity.as_deref(), Some("S-1-16-4096"));
        assert!(!ok.detail(USER, None).capability_ok);
        // 다른 사용자·높은 무결성은 해당 항목만 거짓이 된다.
        assert!(
            !ok.detail("S-1-5-21-1-2-3-1002", Some(CAP))
                .user_matches_host
        );
        let medium = TokenFacts {
            integrity: Some("S-1-16-8192".into()),
            ..ok
        };
        let d = medium.detail(USER, Some(CAP));
        assert!(!d.integrity_ok && d.capability_ok && d.user_matches_host && d.groups_ok);
    }

    #[test]
    fn gate_set_keeps_attributes_and_drops_only_the_logon_sid() {
        let t = TokenFacts {
            groups: vec![
                g("S-1-5-32-545", ENABLED),
                g("S-1-5-5-0-123456", ENABLED | 0xC000_0000),
                g("S-1-1-0", ENABLED),
                g("S-1-5-32-544", DENY_ONLY),
            ],
            privileges: vec![("SeChangeNotifyPrivilege".into(), 3)],
            ..TokenFacts::default()
        };
        assert_eq!(
            t.gate_set(),
            [
                "group:S-1-1-0:0x00000007",
                "group:S-1-5-32-544:0x00000010",
                "group:S-1-5-32-545:0x00000007",
                "privilege:SeChangeNotifyPrivilege:0x00000003",
            ]
        );
        // capability도 속성과 함께 집합에 든다(spec §3).
        assert_eq!(
            with_caps(&t, &[(CAP, 0x4)]).gate_set(),
            [
                "capability:S-1-15-3-1024-1-2-3-4-5-6-7-8:0x00000004",
                "group:S-1-1-0:0x00000007",
                "group:S-1-5-32-544:0x00000010",
                "group:S-1-5-32-545:0x00000007",
                "privilege:SeChangeNotifyPrivilege:0x00000003",
            ]
        );
        // 같은 SID라도 속성이 다르면 다른 집합이다.
        let enabled_admin = TokenFacts {
            groups: vec![g("S-1-5-32-544", ENABLED)],
            ..t.clone()
        };
        assert_ne!(enabled_admin.gate_set(), t.gate_set());
    }

    #[test]
    fn image_load_needs_all_three_bits_and_paths_compare_case_insensitively() {
        assert!(image_load_ok(0b111) && image_load_ok(0b1_1111));
        assert!(!image_load_ok(0b011) && !image_load_ok(0));
        assert!(same_path(
            Path::new(r"D:\App\codemode-worker.exe"),
            Path::new(r"d:\app\CODEMODE-WORKER.EXE")
        ));
        assert!(!same_path(
            Path::new(r"D:\app\other.exe"),
            Path::new(r"D:\app\codemode-worker.exe")
        ));
    }
}
