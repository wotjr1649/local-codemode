//! Worker 프로세스 관측(spec §5 Ready, D-1, D-3). 허용 목록 판정은 SID 문자열·플래그에 대한 순수 함수다.
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    FILETIME, HANDLE, LUID, LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{
    GetTokenInformation, LUID_AND_ATTRIBUTES, LookupPrivilegeNameW, PSID, SID_AND_ATTRIBUTES,
    TOKEN_APPCONTAINER_INFORMATION, TOKEN_GROUPS, TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL,
    TOKEN_PRIVILEGES, TOKEN_QUERY, TOKEN_USER, TokenAppContainerSid, TokenCapabilities,
    TokenGroups, TokenIntegrityLevel, TokenIsAppContainer, TokenPrivileges, TokenSessionId,
    TokenUser,
};
use windows_sys::Win32::System::SystemServices::{
    SE_GROUP_INTEGRITY, SE_GROUP_LOGON_ID, SE_GROUP_USE_FOR_DENY_ONLY,
};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessMitigationPolicy, GetProcessTimes, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_INFORMATION, PROCESS_SET_QUOTA, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    ProcessImageLoadPolicy, QueryFullProcessImageNameW, TerminateProcess, WaitForMultipleObjects,
    WaitForSingleObject,
};
use windows_sys::core::PWSTR;

use super::check;

/// shortcut: 표준 사용자 토큰의 일반 그룹으로 잡은 잠정 목록이다. B-04에서 관측한 Worker 토큰으로 확정한다.
/// Administrators(S-1-5-32-544)·Backup Operators(S-1-5-32-551) 같은 고권한 그룹은 넣지 않는다.
const ALLOWED_GROUPS: [&str; 10] = [
    "S-1-1-0",      // Everyone
    "S-1-2-0",      // LOCAL
    "S-1-2-1",      // CONSOLE LOGON
    "S-1-5-4",      // INTERACTIVE
    "S-1-5-11",     // Authenticated Users
    "S-1-5-15",     // This Organization
    "S-1-5-113",    // Local account
    "S-1-5-32-545", // Users
    "S-1-5-64-10",  // NTLM Authentication
    "S-1-5-64-36",  // Cloud Account Authentication
];

/// shortcut: 낮은 무결성 토큰에 남는 권한으로 잡은 잠정 목록이다. B-04에서 관측한 토큰으로 확정한다.
const ALLOWED_PRIVILEGES: [&str; 5] = [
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
    pub user: String,
    /// (SID 문자열, SE_GROUP_* 속성).
    pub groups: Vec<(String, u32)>,
    /// (권한 이름, SE_PRIVILEGE_* 속성).
    pub privileges: Vec<(String, u32)>,
    /// TokenIntegrityLevel의 레이블 SID. 없으면 None.
    pub integrity: Option<String>,
}

impl TokenFacts {
    /// AppContainer, capability 0개, 그룹·권한이 허용 목록 안, 무결성 Low 이하, 사용자가 Host와 같다.
    pub fn acceptable(&self, host_user: &str) -> bool {
        self.app_container
            && self.capabilities == 0
            && self.user == host_user
            && groups_allowed(&self.groups)
            && privileges_allowed(&self.privileges)
            && integrity_ok(self.integrity.as_deref())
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
        let mut set: Vec<String> = groups.chain(privileges).collect();
        set.sort();
        set
    }
}

fn is_logon_sid(sid: &str, attrs: u32) -> bool {
    let logon = SE_GROUP_LOGON_ID as u32;
    attrs & logon == logon && sid.starts_with("S-1-5-5-")
}

/// deny-only가 아닌 그룹은 지금 꺼져 있어도 Worker가 AdjustTokenGroups로 켤 수 있으므로 모두 허용 목록·로그온
/// SID여야 한다. 무결성 레이블은 TokenIntegrityLevel로 따로 본다.
pub fn groups_allowed(groups: &[(String, u32)]) -> bool {
    groups.iter().all(|(sid, attrs)| {
        let flag = |f: i32| attrs & f as u32 == f as u32;
        flag(SE_GROUP_INTEGRITY)
            || flag(SE_GROUP_USE_FOR_DENY_ONLY)
            || ALLOWED_GROUPS.contains(&sid.as_str())
            || is_logon_sid(sid, *attrs)
    })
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

/// (생성, 종료) 시각.
fn times(process: &OwnedHandle) -> io::Result<[u64; 2]> {
    let mut t = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut t;
    // SAFETY: 유효 프로세스 핸들과 지역 출력 변수만 넘긴다.
    check(unsafe { GetProcessTimes(process.as_raw_handle(), created, exited, kernel, user) })?;
    Ok([0, 1].map(|i| u64::from(t[i].dwHighDateTime) << 32 | u64::from(t[i].dwLowDateTime)))
}

/// 이 Host가 만든 프로세스 하나를 끝낸다(child-deny-launcher-exit의 launcher 종료 전용).
pub fn terminate(process: &OwnedHandle) -> io::Result<()> {
    // SAFETY: 이 Host가 만든 프로세스의 유효 핸들이다.
    check(unsafe { TerminateProcess(process.as_raw_handle(), 1) })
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

fn token_info(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<u64>> {
    let mut len = 0;
    // SAFETY: 크기만 묻는 호출이며 ERROR_INSUFFICIENT_BUFFER 실패가 정상이다.
    unsafe { GetTokenInformation(token, class, null_mut(), 0, &mut len) };
    let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
    // SAFETY: 받은 크기 이상의 8바이트 정렬 버퍼다.
    check(unsafe {
        GetTokenInformation(
            token,
            class,
            buf.as_mut_ptr().cast(),
            (buf.len() * 8) as u32,
            &mut len,
        )
    })?;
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

fn privilege_name(luid: &LUID) -> io::Result<String> {
    let mut buf = [0u16; 64];
    let mut len = buf.len() as u32;
    // SAFETY: 로컬 시스템에서 길이를 알려 준 지역 버퍼로 이름을 받는다.
    check(unsafe { LookupPrivilegeNameW(null(), luid, buf.as_mut_ptr(), &mut len) })?;
    Ok(String::from_utf16_lossy(&buf[..len as usize]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENABLED: u32 = 0x7; // MANDATORY | ENABLED_BY_DEFAULT | ENABLED
    const DENY_ONLY: u32 = 0x10;

    fn g(sid: &str, attrs: u32) -> (String, u32) {
        (sid.into(), attrs)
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
        assert!(groups_allowed(&groups));
    }

    #[test]
    fn high_privilege_or_unknown_enabled_groups_fail() {
        for sid in ["S-1-5-32-544", "S-1-5-32-551", "S-1-5-18", "S-1-5-5-0-1"] {
            assert!(!groups_allowed(&[g(sid, ENABLED)]), "{sid}");
        }
        // 꺼져 있어도 deny-only가 아니면 나중에 켤 수 있으므로 거부한다.
        assert!(!groups_allowed(&[g("S-1-5-32-551", 0)]));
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

    #[test]
    fn privileges_and_token_conditions() {
        let ok = TokenFacts {
            app_container: true,
            capabilities: 0,
            user: "S-1-5-21-1-2-3-1001".into(),
            groups: vec![g("S-1-1-0", ENABLED)],
            privileges: vec![("SeChangeNotifyPrivilege".into(), 3)],
            integrity: Some("S-1-16-4096".into()),
        };
        assert!(ok.acceptable("S-1-5-21-1-2-3-1001"));
        assert!(!ok.acceptable("S-1-5-21-1-2-3-1002"));
        let bad = [
            TokenFacts {
                app_container: false,
                ..ok.clone()
            },
            TokenFacts {
                capabilities: 1,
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
            assert!(!t.acceptable("S-1-5-21-1-2-3-1001"), "{t:?}");
        }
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
