//! 상승 Host 자기 강등(plan §2-25 b, spec §3). `codemode.exe`는 진입 즉시 다른 어떤 일보다 먼저(모든 하위 명령) 자기
//! 토큰을 본다. 상승했거나 고권한이면 자기 primary 토큰의 제한 토큰으로 같은 이미지·argv·cwd와 표시 하나만 더한 같은
//! 환경으로 자식을 다시 띄우고, 부모는 기다려 그 종료 코드만 돌려준다. 자식이 여전히 해당하거나 이미 표시가 있는 상승
//! 실행이면 다시 강등하지 않고 payload 전에 거부한다. 강등 단계 하나라도 실패하면 거부다.
#![allow(unsafe_code)]

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{
    HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, LocalFree, SetHandleInformation,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows_sys::Win32::Security::{
    CreateRestrictedToken, GetLengthSid, LUID_AND_ATTRIBUTES, SID_AND_ATTRIBUTES,
    SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DEFAULT_DACL,
    TOKEN_DUPLICATE, TOKEN_GROUPS, TOKEN_MANDATORY_LABEL, TOKEN_OWNER, TOKEN_PRIVILEGES,
    TOKEN_QUERY, TOKEN_USER, TokenDefaultDacl, TokenElevation, TokenElevationType, TokenGroups,
    TokenIntegrityLevel, TokenOwner, TokenPrivileges, TokenUser,
};
use windows_sys::Win32::System::Console::{
    CTRL_CLOSE_EVENT, GetStdHandle, PHANDLER_ROUTINE, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
    STD_OUTPUT_HANDLE, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::Environment::{
    FreeEnvironmentStringsW, GetCommandLineW, GetEnvironmentStringsW,
};
use windows_sys::Win32::System::SystemServices::{SE_GROUP_INTEGRITY, SE_GROUP_USE_FOR_DENY_ONLY};
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, EXTENDED_STARTUPINFO_PRESENT,
    GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcessToken,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, WaitForSingleObject,
};

use super::check;
use super::job::{Job, Limits};
use super::launcher::AttributeList;
use super::policy::Sd;
use super::process::{ALLOWED_PRIVILEGES, privilege_name, sid_string, token_info};

/// 강등한 자식에 더하는 유일한 환경 표시. launcher·Worker의 최소 환경에는 넘기지 않는다.
pub const MARKER: &str = "CODEMODE_DEMOTED";
const MARKER_ENTRY: &str = "CODEMODE_DEMOTED=1";
/// 고권한 그룹: Administrators, Power Users·Account·Server·Print·Backup Operators, Network Configuration Operators,
/// Hyper-V Administrators, NT AUTHORITY\Local account and member of Administrators group.
const HIGH_GROUPS: [&str; 9] = [
    "S-1-5-32-544",
    "S-1-5-32-547",
    "S-1-5-32-548",
    "S-1-5-32-549",
    "S-1-5-32-550",
    "S-1-5-32-551",
    "S-1-5-32-556",
    "S-1-5-32-578",
    "S-1-5-114",
];
/// 도메인 RID: Domain Admins, Schema Admins, Enterprise Admins, Group Policy Creator Owners.
const DOMAIN_RIDS: [&str; 4] = ["512", "518", "519", "520"];
/// Medium 무결성 RID와 레이블 SID.
const MEDIUM_RID: u32 = 0x2000;
const MEDIUM_SID: &str = "S-1-16-8192";
/// 강등할 자기 토큰을 여는 권한. CreateRestrictedToken의 새 핸들은 원래 핸들과 같은 권한을 가지므로, 뒤의
/// SetTokenInformation(무결성·소유자·기본 DACL)에 필요한 TOKEN_ADJUST_DEFAULT를 여기서 함께 연다.
const RELAUNCH_TOKEN_ACCESS: u32 =
    TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT;
/// TokenElevationTypeFull.
const ELEVATION_TYPE_FULL: u32 = 2;
/// CreateRestrictedToken 플래그: `DISABLE_MAX_PRIVILEGE` 없이 PrivilegesToDelete만으로 UAC 필터 토큰의 권한에 맞춘다.
const RESTRICT_FLAGS: u32 = 0;
/// 재실행 생성 플래그. `CREATE_NEW_PROCESS_GROUP`을 쓰지 않아 자식이 같은 콘솔 Ctrl-C를 받는다.
const RELAUNCH_FLAGS: u32 = EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT;
/// 부모의 콘솔 제어 처리기. `SetConsoleCtrlHandler(NULL, TRUE)`의 무시 플래그는 자식에 상속되므로 쓰지 않는다.
const PARENT_HANDLER: PHANDLER_ROUTINE = Some(parent_handler);
/// 강등한 자식의 프로세스 핸들 값(만들기 전 0). 부모 처리기가 CTRL_CLOSE에서 기다린다.
static CHILD: AtomicUsize = AtomicUsize::new(0);

/// 진입 때 읽은 Host 토큰(보고용, 키 밖).
#[derive(Clone, Debug, Default)]
pub struct HostToken {
    /// TokenElevation.
    pub elevated: bool,
    /// TokenElevationType(1 default, 2 full, 3 limited). 강등한 자식은 원래 종류를 물려받을 수 있어 기록만 한다.
    pub elevation_type: u32,
    /// TokenIntegrityLevel 레이블 SID.
    pub integrity: Option<String>,
    /// (SID 문자열, SE_GROUP_* 속성).
    pub groups: Vec<(String, u32)>,
    /// (권한 이름, SE_PRIVILEGE_* 속성).
    pub privileges: Vec<(String, u32)>,
    /// 진입 때 [`MARKER`]가 있었다.
    pub marked: bool,
}

impl HostToken {
    /// 기록용 Host 토큰 종류(D-1, 키 밖). 강등한 자식은 "demoted"다. 표시만으로는 아니다: 상승 부모의 제한 토큰이
    /// 물려준 Full 종류가 함께 있어야 하고, 손으로 넣은 표시(비상승 셸)는 "marker-without-elevation"이다.
    pub fn kind(&self) -> &'static str {
        match (self.marked, self.elevation_type) {
            (true, ELEVATION_TYPE_FULL) => "demoted",
            (true, _) => "marker-without-elevation",
            (false, ELEVATION_TYPE_FULL) => "full",
            (false, 3) => "limited",
            _ => "default",
        }
    }

    /// 고권한 그룹과 deny-only 여부(보고용).
    pub fn high_groups(&self) -> Vec<(&str, bool)> {
        self.groups
            .iter()
            .filter(|(sid, _)| high_group(sid))
            .map(|(sid, attrs)| (sid.as_str(), attrs & SE_GROUP_USE_FOR_DENY_ONLY as u32 != 0))
            .collect()
    }

    /// deny-only가 아닌 고권한 그룹. 강등의 SidsToDisable이다.
    pub fn active_high_groups(&self) -> Vec<&str> {
        self.high_groups()
            .into_iter()
            .filter(|(_, deny_only)| !deny_only)
            .map(|(sid, _)| sid)
            .collect()
    }

    /// 고정 Host 허용 목록 밖에 있는 권한(활성 여부 무관). 강등의 PrivilegesToDelete다.
    pub fn extra_privileges(&self) -> Vec<&str> {
        self.privileges
            .iter()
            .map(|(name, _)| name.as_str())
            .filter(|name| !ALLOWED_PRIVILEGES.contains(name))
            .collect()
    }

    /// 무결성이 Medium을 넘는다. 읽지 못했거나 해석하지 못하면 넘는 것으로 본다.
    fn above_medium(&self) -> bool {
        self.integrity
            .as_deref()
            .and_then(|sid| sid.strip_prefix("S-1-16-"))
            .and_then(|rid| rid.parse::<u32>().ok())
            .is_none_or(|rid| rid > MEDIUM_RID)
    }

    /// 강등 대상이다. TokenElevationType은 어디서나 기록만 한다(plan §2-26 c): 제한 사본이 Full 종류를 지닐 수 있어,
    /// 조건으로 쓰면 launcher나 lifecycle-fault-host 자식이 다시 강등한다.
    pub fn needs_demotion(&self) -> bool {
        self.elevated
            || !self.active_high_groups().is_empty()
            || !self.extra_privileges().is_empty()
            || self.above_medium()
    }
}

fn high_group(sid: &str) -> bool {
    let sid = sid.to_ascii_uppercase();
    let domain = |s: &str| {
        let parts: Vec<&str> = s.split('-').collect();
        s.starts_with("S-1-5-21-") && parts.len() == 8 && DOMAIN_RIDS.contains(&parts[7])
    };
    HIGH_GROUPS.contains(&sid.as_str()) || domain(&sid)
}

/// 진입 판정.
#[derive(Debug, Eq, PartialEq)]
pub enum Decision {
    Run,
    Demote,
    Refuse,
}

/// 해당하지 않으면 그대로 돈다. 해당하면 표시가 없을 때만 강등하고, 표시가 있으면(강등한 자식이 여전히 해당하거나 이미
/// 표시가 있는 상승 실행) 다시 강등하지 않고 거부한다. 표시만으로 확인을 건너뛰지 않는다.
pub fn decide(token: &HostToken) -> Decision {
    match (token.needs_demotion(), token.marked) {
        (false, _) => Decision::Run,
        (true, false) => Decision::Demote,
        (true, true) => Decision::Refuse,
    }
}

/// 진입 결과.
#[derive(Debug, Eq, PartialEq)]
pub enum Outcome {
    /// 이 프로세스가 하위 명령을 그대로 돈다.
    Continue,
    /// 강등한 자식이 이 종료 코드로 끝났다. 부모는 그대로 돌려주고 끝난다.
    Exit(u32),
    /// payload 전 거부.
    Refused(&'static str),
}

static HOST: OnceLock<HostToken> = OnceLock::new();

/// [`entry`]가 이 프로세스를 그대로 돌게 했을 때 읽은 Host 토큰.
pub fn host_token() -> Option<&'static HostToken> {
    HOST.get()
}

/// `codemode.exe` 진입 확인. `main`이 스레드를 만들기 전, 다른 어떤 일보다 먼저 한 번 부른다.
pub fn entry() -> Outcome {
    let marked = std::env::var_os(MARKER).is_some();
    // 표시는 이 프로세스에서만 본다. launcher·Worker·자기 이미지 자식 어디에도 넘기지 않는다.
    // SAFETY: main 첫 문장에서 다른 스레드가 생기기 전에 한 번 부른다(환경 동시 접근 없음).
    unsafe { std::env::remove_var(MARKER) };
    outcome(read_token(marked), relaunch)
}

/// 판정과 강등 결과를 진입 결과로 바꾼다. 토큰을 읽지 못함·강등 실패는 모두 거부이고, 표시가 있는 실행은 다시
/// 강등하지 않는다.
fn outcome(
    token: io::Result<HostToken>,
    relaunch: impl FnOnce(&HostToken) -> io::Result<u32>,
) -> Outcome {
    let Ok(token) = token else {
        return Outcome::Refused("host token unreadable");
    };
    match decide(&token) {
        Decision::Run => {
            let _ = HOST.set(token);
            Outcome::Continue
        }
        Decision::Refuse => {
            Outcome::Refused("host still elevated or high-privileged with the demotion marker")
        }
        Decision::Demote => {
            relaunch(&token).map_or(Outcome::Refused("host demotion failed"), Outcome::Exit)
        }
    }
}

/// 자식 종료 코드를 그대로 프로세스 종료 코드로 돌려준다(32비트 그대로).
pub fn exit_code(raw: u32) -> i32 {
    raw as i32
}

fn own_token(access: u32) -> io::Result<OwnedHandle> {
    let mut raw = null_mut();
    // SAFETY: 현재 프로세스 의사 핸들과 지역 출력 변수만 넘긴다.
    check(unsafe { OpenProcessToken(GetCurrentProcess(), access, &mut raw) })?;
    // SAFETY: 성공한 호출이 돌려준 핸들의 유일한 소유자가 된다.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn read_token(marked: bool) -> io::Result<HostToken> {
    // SAFETY: 현재 프로세스 의사 핸들은 닫을 필요가 없다.
    let facts = super::process::token_facts(unsafe { GetCurrentProcess() })?;
    let token = own_token(TOKEN_QUERY)?;
    let elevation = token_info(token.as_raw_handle(), TokenElevation)?;
    let kind = token_info(token.as_raw_handle(), TokenElevationType)?;
    // SAFETY: 두 버퍼는 TokenElevation(TOKEN_ELEVATION)·TokenElevationType(u32)으로 채운 정렬 버퍼다.
    let (elevated, elevation_type) = unsafe {
        (
            *elevation.as_ptr().cast::<u32>() != 0,
            *kind.as_ptr().cast::<u32>(),
        )
    };
    Ok(HostToken {
        elevated,
        elevation_type,
        integrity: facts.integrity,
        groups: facts.groups,
        privileges: facts.privileges,
        marked,
    })
}

/// 강등한 자식 토큰의 기본 DACL: 사용자 SID와 SYSTEM만 전체 권한.
fn default_dacl_sddl(user: &str) -> String {
    format!("D:(A;;GA;;;{user})(A;;GA;;;SY)")
}

/// 강등: 자기 primary 토큰의 제한 토큰 → Medium → 소유자·기본 DACL → 같은 이미지로 재실행 → 기다려 종료 코드.
fn relaunch(t: &HostToken) -> io::Result<u32> {
    let token = own_token(RELAUNCH_TOKEN_ACCESS)?;
    let raw = token.as_raw_handle();
    let (groups, privileges, user) = (
        token_info(raw, TokenGroups)?,
        token_info(raw, TokenPrivileges)?,
        token_info(raw, TokenUser)?,
    );
    let (disable_sids, delete_names) = (t.active_high_groups(), t.extra_privileges());
    let g = groups.as_ptr().cast::<TOKEN_GROUPS>();
    let p = privileges.as_ptr().cast::<TOKEN_PRIVILEGES>();
    // SAFETY: 각 버퍼는 TokenGroups·TokenPrivileges로 채운 정렬 버퍼이고 Count개 항목이 버퍼 안에 이어진다.
    let (group_items, privilege_items): (&[SID_AND_ATTRIBUTES], &[LUID_AND_ATTRIBUTES]) = unsafe {
        (
            std::slice::from_raw_parts((&raw const (*g).Groups).cast(), (*g).GroupCount as usize),
            std::slice::from_raw_parts(
                (&raw const (*p).Privileges).cast(),
                (*p).PrivilegeCount as usize,
            ),
        )
    };
    let disable: Vec<SID_AND_ATTRIBUTES> = group_items
        .iter()
        .filter(|g| sid_string(g.Sid).is_ok_and(|s| disable_sids.contains(&s.as_str())))
        .map(|g| SID_AND_ATTRIBUTES {
            Sid: g.Sid,
            Attributes: 0,
        })
        .collect();
    let delete: Vec<LUID_AND_ATTRIBUTES> = privilege_items
        .iter()
        .filter(|l| privilege_name(&l.Luid).is_ok_and(|n| delete_names.contains(&n.as_str())))
        .map(|l| LUID_AND_ATTRIBUTES {
            Luid: l.Luid,
            Attributes: 0,
        })
        .collect();
    // 확인한 집합과 다시 읽은 토큰이 다르면 거부한다.
    if disable.len() != disable_sids.len() || delete.len() != delete_names.len() {
        return Err(io::Error::other("token changed during demotion"));
    }
    let mut restricted = null_mut();
    // SAFETY: TOKEN_DUPLICATE로 연 자기 토큰과, 호출 동안 살아 있는 지역 배열(SID는 groups 버퍼 안)만 넘긴다.
    check(unsafe {
        CreateRestrictedToken(
            raw,
            RESTRICT_FLAGS,
            disable.len() as u32,
            if disable.is_empty() {
                null()
            } else {
                disable.as_ptr()
            },
            delete.len() as u32,
            if delete.is_empty() {
                null()
            } else {
                delete.as_ptr()
            },
            0,
            null(),
            &mut restricted,
        )
    })?;
    // SAFETY: 성공한 호출이 돌려준 핸들의 유일한 소유자가 된다.
    let restricted = unsafe { OwnedHandle::from_raw_handle(restricted) };
    let r = restricted.as_raw_handle();
    set_medium(r)?;
    // SAFETY: TokenUser로 채운 버퍼이고 SID는 버퍼 안에 있다.
    let user_sid = unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let owner = TOKEN_OWNER { Owner: user_sid };
    // SAFETY: 제한 토큰 핸들과 호출 동안 살아 있는 지역 구조체(SID는 user 버퍼 안)만 넘긴다.
    check(unsafe {
        SetTokenInformation(
            r,
            TokenOwner,
            (&raw const owner).cast(),
            size_of::<TOKEN_OWNER>() as u32,
        )
    })?;
    let sd = Sd::new(&default_dacl_sddl(&sid_string(user_sid)?))?;
    let default = TOKEN_DEFAULT_DACL {
        DefaultDacl: sd.dacl()?,
    };
    // SAFETY: 제한 토큰 핸들과, sd가 살아 있는 동안 유효한 DACL을 담은 지역 구조체만 넘긴다.
    check(unsafe {
        SetTokenInformation(
            r,
            TokenDefaultDacl,
            (&raw const default).cast(),
            size_of::<TOKEN_DEFAULT_DACL>() as u32,
        )
    })?;
    spawn_and_wait(r)
}

fn set_medium(token: HANDLE) -> io::Result<()> {
    let text: Vec<u16> = MEDIUM_SID.encode_utf16().chain(Some(0)).collect();
    let mut sid = null_mut();
    // SAFETY: NUL로 끝나는 문자열과 지역 출력 변수만 넘긴다. sid는 아래에서 LocalFree로 해제한다.
    check(unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut sid) })?;
    let label = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: sid,
            Attributes: SE_GROUP_INTEGRITY as u32,
        },
    };
    // SAFETY: 유효 SID를 담은 지역 레이블과 그 SID 길이를 더한 크기를 넘긴다.
    let set = check(unsafe {
        SetTokenInformation(
            token,
            TokenIntegrityLevel,
            (&raw const label).cast(),
            size_of::<TOKEN_MANDATORY_LABEL>() as u32 + GetLengthSid(sid),
        )
    });
    // SAFETY: ConvertStringSidToSidW가 LocalAlloc으로 준 SID를 한 번만 해제한다.
    unsafe { LocalFree(sid) };
    set
}

/// 있는 표준 핸들만(null·INVALID 제외, 중복 제거). 재실행이 상속하는 유일한 핸들이다.
fn handle_list(std_handles: [HANDLE; 3]) -> Vec<HANDLE> {
    let mut list: Vec<HANDLE> = Vec::new();
    for h in std_handles {
        if !h.is_null() && h != INVALID_HANDLE_VALUE && !list.contains(&h) {
            list.push(h);
        }
    }
    list
}

/// 재실행 attribute: kill-on-close Job(생성 때 배정)과, 있으면 표준 핸들만의 상속 목록. 그 밖은 없다.
fn attributes<'a>(jobs: &'a [HANDLE], handles: &'a [HANDLE]) -> Vec<(u32, &'a [HANDLE])> {
    let mut plan = vec![(PROC_THREAD_ATTRIBUTE_JOB_LIST, jobs)];
    if !handles.is_empty() {
        plan.push((PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles));
    }
    plan
}

/// 환경 블록 항목(각각 NUL 끝, 마지막 빈 문자열 제외)에 표시 하나만 더한 블록(NUL 두 개로 끝).
fn with_marker(entries: &[u16]) -> Vec<u16> {
    entries
        .iter()
        .copied()
        .chain(MARKER_ENTRY.encode_utf16())
        .chain([0, 0])
        .collect()
}

/// 현재 환경 블록의 항목 부분(드라이브별 cwd 같은 `=` 항목 포함, 그대로).
fn environment() -> io::Result<Vec<u16>> {
    // SAFETY: 실패하면 null이다.
    let block = unsafe { GetEnvironmentStringsW() };
    if block.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut len = 0;
    // SAFETY: 블록은 빈 문자열(연속 NUL)로 끝난다.
    unsafe {
        while !(*block.add(len) == 0 && (len == 0 || *block.add(len - 1) == 0)) {
            len += 1;
        }
    }
    // SAFETY: 위에서 센 길이 안이다.
    let entries = unsafe { std::slice::from_raw_parts(block, len) }.to_vec();
    // SAFETY: GetEnvironmentStringsW가 준 블록을 한 번만 해제한다.
    unsafe { FreeEnvironmentStringsW(block) };
    Ok(entries)
}

/// 이 프로세스의 명령줄 그대로(NUL 끝, CreateProcessAsUserW가 고칠 수 있는 복사본).
fn command_line() -> Vec<u16> {
    // SAFETY: 프로세스 수명 동안 유효한 NUL 끝 문자열이다.
    unsafe {
        let line = GetCommandLineW();
        let len = (0..).take_while(|&i| *line.add(i) != 0).count();
        std::slice::from_raw_parts(line, len)
            .iter()
            .copied()
            .chain(Some(0))
            .collect()
    }
}

/// # Safety
/// 콘솔 제어 처리기로만 불린다.
unsafe extern "system" fn parent_handler(ctrl: u32) -> windows_sys::core::BOOL {
    parent_ctrl(ctrl, CHILD.load(Ordering::SeqCst) as HANDLE)
}

/// plan §2-26 a: CTRL_C·CTRL_BREAK에는 바로 TRUE다. CTRL_CLOSE는 처리기가 돌아오면 부모가 끝나고 kill-on-close Job이
/// Cancel 중인 자식을 끝내므로, 자식이 끝날 때까지 돌아오지 않는다(OS 한도가 먼저 오면 OS가 끝낸다).
fn parent_ctrl(ctrl: u32, child: HANDLE) -> windows_sys::core::BOOL {
    if ctrl == CTRL_CLOSE_EVENT && !child.is_null() {
        // SAFETY: 부모가 끝날 때까지 닫지 않는 자식 프로세스 핸들을 기다린다.
        unsafe { WaitForSingleObject(child, INFINITE) };
    }
    1
}

fn spawn_and_wait(token: HANDLE) -> io::Result<u32> {
    // SAFETY: 현재 프로세스 의사 핸들은 닫을 필요가 없다.
    let image = super::process::image_path(unsafe { GetCurrentProcess() })?;
    let app: Vec<u16> = image.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut command = command_line();
    let env = with_marker(&environment()?);
    let cwd: Vec<u16> = std::env::current_dir()?
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: 표준 핸들 값만 읽는다.
    let std_handles =
        [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|n| unsafe { GetStdHandle(n) });
    let handles = handle_list(std_handles);
    for h in &handles {
        // SAFETY: 이 프로세스의 표준 핸들에 상속 플래그만 켠다(HANDLE_LIST는 상속 가능한 핸들만 받는다).
        check(unsafe { SetHandleInformation(*h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) })?;
    }
    // 부모가 죽으면 자식도 끝나도록 kill-on-close Job에 생성 때부터 넣는다.
    let job = Job::create(Limits::kill_on_close())?;
    let jobs = [job.raw()];
    let plan = attributes(&jobs, &handles);
    let mut attrs = AttributeList::new(plan.len() as u32)?;
    for (attribute, values) in plan {
        attrs.set(attribute, values)?;
    }
    let mut info = STARTUPINFOEXW::default();
    info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    [
        info.StartupInfo.hStdInput,
        info.StartupInfo.hStdOutput,
        info.StartupInfo.hStdError,
    ] = std_handles;
    info.lpAttributeList = attrs.ptr();
    // 부모는 Ctrl-C를 처리했다고만 답하고 자식이 Cancel로 끝낸다.
    // SAFETY: 프로세스 수명 동안 유효한 함수 포인터를 등록한다.
    check(unsafe { SetConsoleCtrlHandler(PARENT_HANDLER, 1) })?;
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: 제한 토큰, NUL로 끝나는 지역 문자열·환경 블록, 호출 뒤까지 살아 있는 attribute list와 그 값만 넘긴다.
    check(unsafe {
        CreateProcessAsUserW(
            token,
            app.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            i32::from(!handles.is_empty()),
            RELAUNCH_FLAGS,
            env.as_ptr().cast(),
            cwd.as_ptr(),
            (&raw const info).cast(),
            &mut pi,
        )
    })?;
    // SAFETY: 성공한 호출이 돌려준 두 핸들의 유일한 소유자가 된다.
    let (process, _thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(pi.hProcess),
            OwnedHandle::from_raw_handle(pi.hThread),
        )
    };
    CHILD.store(process.as_raw_handle() as usize, Ordering::SeqCst);
    // SAFETY: 이 함수가 소유한 프로세스 핸들을 기다린다.
    let waited = unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) } == WAIT_OBJECT_0;
    let mut code = 0;
    // SAFETY: 이 함수가 소유한 프로세스 핸들과 지역 출력 변수만 넘긴다.
    let read = waited && unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } != 0;
    let error = io::Error::last_os_error();
    // 처리기가 닫힌 핸들 값을 기다리지 않도록 핸들을 닫기 전에 지운다(모든 경로).
    CHILD.store(0, Ordering::SeqCst);
    drop(process);
    drop(job);
    if read { Ok(code) } else { Err(error) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::DISABLE_MAX_PRIVILEGE;
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT};
    use windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;

    const ENABLED: u32 = 0x7;
    const DENY_ONLY: u32 = 0x10;
    const USER: &str = "S-1-5-21-1-2-3-1001";

    /// UAC 필터 Host: Administrators·S-1-5-114 deny-only, 허용 다섯 권한, Medium.
    fn filtered() -> HostToken {
        HostToken {
            elevated: false,
            elevation_type: 3,
            integrity: Some(MEDIUM_SID.to_owned()),
            groups: vec![
                ("S-1-1-0".to_owned(), ENABLED),
                ("S-1-5-32-544".to_owned(), DENY_ONLY),
                ("S-1-5-114".to_owned(), DENY_ONLY),
                ("S-1-5-21-1-2-3-513".to_owned(), ENABLED),
            ],
            privileges: ALLOWED_PRIVILEGES
                .iter()
                .map(|p| ((*p).to_owned(), 0))
                .collect(),
            marked: false,
        }
    }

    fn with(f: impl FnOnce(&mut HostToken)) -> HostToken {
        let mut t = filtered();
        f(&mut t);
        t
    }

    /// plan §2-25 b: 감지 행렬. 하나라도 해당하면 강등, 표시가 있으면 거부다.
    #[test]
    fn detection_matrix() {
        assert_eq!(decide(&filtered()), Decision::Run);
        assert_eq!(decide(&with(|t| t.elevation_type = 1)), Decision::Run);
        // 낮은 무결성(launcher의 AppContainer)과 허용 목록 안 권한의 비활성·활성 모두 그대로 돈다.
        assert_eq!(
            decide(&with(|t| t.integrity = Some("S-1-16-4096".into()))),
            Decision::Run
        );
        let demote: Vec<HostToken> = [
            with(|t| t.elevated = true),
            with(|t| t.integrity = Some("S-1-16-12288".into())),
            with(|t| t.integrity = Some("S-1-16-8448".into())),
            with(|t| t.integrity = Some("S-1-16-16384".into())),
            with(|t| t.integrity = None),
            with(|t| t.integrity = Some("S-1-16-x".into())),
            with(|t| t.privileges.push(("SeDebugPrivilege".into(), 0))),
            with(|t| t.privileges.push(("SeBackupPrivilege".into(), 3))),
        ]
        .into_iter()
        .chain(
            HIGH_GROUPS
                .iter()
                .map(|sid| with(|t| t.groups.push(((*sid).into(), ENABLED)))),
        )
        .chain(
            ["512", "518", "519", "520"]
                .map(|rid| with(|t| t.groups.push((format!("S-1-5-21-1-2-3-{rid}"), ENABLED)))),
        )
        .chain([
            with(|t| t.groups[1].1 = ENABLED),
            with(|t| t.groups[2].1 = 0x4),
        ])
        .collect();
        for t in &demote {
            assert_eq!(decide(t), Decision::Demote, "{t:?}");
            // 표시가 있으면 다시 강등하지 않고 거부한다(재귀 없음, 표시로 우회 불가).
            let marked = HostToken {
                marked: true,
                ..t.clone()
            };
            assert_eq!(decide(&marked), Decision::Refuse, "{marked:?}");
        }
        // plan §2-26 c: TokenElevationType Full만으로는 강등하지 않는다(표시 유무 무관).
        for marked in [false, true] {
            let full = with(|t| {
                t.elevation_type = ELEVATION_TYPE_FULL;
                t.marked = marked;
            });
            assert_eq!(decide(&full), Decision::Run, "{full:?}");
        }
        // deny-only 고권한 그룹, 도메인의 다른 RID, 다른 모양의 SID는 해당하지 않는다.
        for sid in [
            "S-1-5-21-1-2-3-1512",
            "S-1-5-21-1-2-512",
            "S-1-5-21-1-2-3-4-512",
            "S-1-5-32-545",
        ] {
            assert_eq!(
                decide(&with(|t| t.groups.push((sid.into(), ENABLED)))),
                Decision::Run,
                "{sid}"
            );
        }
        for sid in HIGH_GROUPS {
            assert_eq!(
                decide(&with(|t| t.groups.push((sid.into(), DENY_ONLY)))),
                Decision::Run
            );
        }
        // 표시가 있어도 해당하지 않으면 그대로 돈다(이 실행만 거부하지 않는다).
        assert_eq!(decide(&with(|t| t.marked = true)), Decision::Run);
    }

    /// plan §2-25 b: 토큰 구성 값. DISABLE_MAX_PRIVILEGE 없음, PrivilegesToDelete = 허용 목록 밖(비활성 포함),
    /// SidsToDisable = 활성 고권한 그룹, Medium, 소유자·기본 DACL = 사용자(+SYSTEM).
    #[test]
    fn restricted_token_configuration() {
        // 제한 토큰은 연 핸들의 권한을 물려받으므로 무결성·소유자·기본 DACL 설정에 ADJUST_DEFAULT가 있어야 한다.
        assert_eq!(
            RELAUNCH_TOKEN_ACCESS,
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT
        );
        assert_eq!(
            RELAUNCH_TOKEN_ACCESS & TOKEN_ADJUST_DEFAULT,
            TOKEN_ADJUST_DEFAULT
        );
        assert_eq!(RESTRICT_FLAGS & DISABLE_MAX_PRIVILEGE, 0);
        assert_eq!(RESTRICT_FLAGS, 0);
        let t = with(|t| {
            t.elevated = true;
            t.groups[1].1 = ENABLED;
            t.groups.push(("S-1-5-32-551".into(), ENABLED));
            t.groups.push(("S-1-5-21-1-2-3-512".into(), ENABLED));
            t.privileges.push(("SeDebugPrivilege".into(), 0));
            t.privileges.push(("SeBackupPrivilege".into(), 3));
        });
        assert_eq!(
            t.active_high_groups(),
            ["S-1-5-32-544", "S-1-5-32-551", "S-1-5-21-1-2-3-512"]
        );
        assert_eq!(
            t.extra_privileges(),
            ["SeDebugPrivilege", "SeBackupPrivilege"]
        );
        assert!(filtered().extra_privileges().is_empty());
        assert!(filtered().active_high_groups().is_empty());
        assert_eq!(MEDIUM_SID, "S-1-16-8192");
        assert_eq!(MEDIUM_RID, 0x2000);
        let sddl = default_dacl_sddl(USER);
        assert_eq!(sddl, format!("D:(A;;GA;;;{USER})(A;;GA;;;SY)"));
        let sids: Vec<String> = Sd::new(&sddl)
            .unwrap()
            .aces()
            .unwrap()
            .into_iter()
            .map(|(kind, sid, _)| format!("{kind}:{sid}"))
            .collect();
        assert_eq!(sids, [format!("0:{USER}"), "0:S-1-5-18".to_owned()]);
    }

    /// plan §2-25 b: 토큰 읽기·강등 실패는 거부, 강등 성공은 자식 종료 코드 그대로, 표시가 있는 상승 실행은
    /// 강등을 부르지 않고 거부한다.
    #[test]
    fn outcome_refuses_on_failure_and_forwards_exit_code() {
        let called = std::cell::Cell::new(0);
        let relaunch = |code: io::Result<u32>| {
            let called = &called;
            move |_: &HostToken| {
                called.set(called.get() + 1);
                code
            }
        };
        let elevated = with(|t| t.elevated = true);
        assert!(matches!(
            outcome(Err(io::ErrorKind::PermissionDenied.into()), relaunch(Ok(0))),
            Outcome::Refused(_)
        ));
        assert!(matches!(
            outcome(Ok(elevated.clone()), relaunch(Err(io::Error::other("x")))),
            Outcome::Refused(_)
        ));
        assert_eq!(
            outcome(Ok(elevated.clone()), relaunch(Ok(0xC000_013A))),
            Outcome::Exit(0xC000_013A)
        );
        assert_eq!(called.get(), 2);
        let marked = HostToken {
            marked: true,
            ..elevated
        };
        assert!(matches!(
            outcome(Ok(marked), relaunch(Ok(0))),
            Outcome::Refused(_)
        ));
        assert_eq!(outcome(Ok(filtered()), relaunch(Ok(0))), Outcome::Continue);
        assert_eq!(called.get(), 2);
        assert_eq!(exit_code(0xC000_013A), -1_073_741_510);
        assert_eq!(exit_code(3), 3);
    }

    /// plan §2-25 b: 재실행은 Job 배정과 표준 핸들만의 상속 목록, 새 프로세스 그룹 없음, 환경은 표시 하나만 더한다.
    #[test]
    fn relaunch_inherits_only_std_handles_and_joins_the_job() {
        let (a, b) = (4 as HANDLE, 8 as HANDLE);
        assert_eq!(handle_list([a, b, b]), [a, b]);
        assert_eq!(handle_list([null_mut(), INVALID_HANDLE_VALUE, a]), [a]);
        assert!(handle_list([null_mut(); 3]).is_empty());
        let jobs = [16 as HANDLE];
        let handles = [a, b];
        let plan = attributes(&jobs, &handles);
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0], (PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs[..]));
        assert_eq!(plan[1], (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &handles[..]));
        assert_eq!(
            attributes(&jobs, &[]),
            [(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs[..])]
        );
        assert_eq!(RELAUNCH_FLAGS & CREATE_NEW_PROCESS_GROUP, 0);
        assert_eq!(
            RELAUNCH_FLAGS,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT
        );
        let env: Vec<u16> = "A=1\0=C:=C:\\x\0".encode_utf16().collect();
        let block = with_marker(&env);
        assert_eq!(
            String::from_utf16(&block).unwrap(),
            "A=1\0=C:=C:\\x\0CODEMODE_DEMOTED=1\0\0"
        );
        assert_eq!(
            String::from_utf16(&with_marker(&[])).unwrap(),
            "CODEMODE_DEMOTED=1\0\0"
        );
        assert_eq!(MARKER_ENTRY, format!("{MARKER}=1"));
    }

    /// plan §2-25 b: 부모 처리기는 등록된 함수가 TRUE를 돌려준다(NULL 무시 플래그 아님). 자식이 아직 없으면 CTRL_CLOSE도
    /// 바로 돌아온다.
    #[test]
    fn parent_handler_returns_true_and_is_not_the_ignore_flag() {
        let handler =
            PARENT_HANDLER.expect("a real handler, not SetConsoleCtrlHandler(NULL, TRUE)");
        assert_eq!(CHILD.load(Ordering::SeqCst), 0);
        for event in [CTRL_C_EVENT, CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT] {
            // SAFETY: 부작용 없는 처리기를 직접 부른다.
            assert_eq!(unsafe { handler(event) }, 1);
        }
    }

    /// plan §2-26 a: 강등 부모의 CTRL_CLOSE는 자식(여기서는 대기 가능한 event로 대신한다)이 끝나기 전에 돌아오지 않고,
    /// CTRL_C·CTRL_BREAK는 자식을 기다리지 않는다.
    #[test]
    fn parent_close_waits_for_the_child() {
        let child = super::super::control::tests::Event::new();
        for event in [CTRL_C_EVENT, CTRL_BREAK_EVENT] {
            assert_eq!(parent_ctrl(event, child.raw()), 1);
        }
        let raw = child.raw() as usize;
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            tx.send(parent_ctrl(CTRL_CLOSE_EVENT, raw as HANDLE))
                .unwrap();
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(200))
                .is_err()
        );
        child.set();
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(1));
        waiter.join().unwrap();
    }

    /// plan §2-25 b: 기록용 종류. 표시가 있는 자식은 "demoted"다.
    /// 실제 현재 프로세스 토큰을 읽기만 한다(프로세스 생성 없음). 비상승 Medium 세션에서는 Run이어야 한다.
    #[test]
    fn reads_the_real_current_process_token() {
        let token = read_token(false).unwrap_or_else(|e| panic!("host token unreadable: {e:?}"));
        assert!(token.integrity.is_some());
        assert!(!token.groups.is_empty());
        if !token.elevated && token.integrity.as_deref() == Some(MEDIUM_SID) {
            assert_eq!(decide(&token), Decision::Run, "{token:?}");
        }
    }

    #[test]
    fn host_token_kind_records_demoted() {
        let marked_full = with(|t| {
            t.marked = true;
            t.elevation_type = ELEVATION_TYPE_FULL;
        });
        assert_eq!(marked_full.kind(), "demoted");
        // 비상승 셸에서 손으로 넣은 표시는 강등의 증거가 아니다.
        assert_eq!(with(|t| t.marked = true).kind(), "marker-without-elevation");
        assert_eq!(
            with(|t| {
                t.marked = true;
                t.elevation_type = 1;
            })
            .kind(),
            "marker-without-elevation"
        );
        assert_eq!(
            with(|t| t.elevation_type = ELEVATION_TYPE_FULL).kind(),
            "full"
        );
        assert_eq!(filtered().kind(), "limited");
        assert_eq!(with(|t| t.elevation_type = 1).kind(), "default");
        assert_eq!(
            with(|t| t.groups[1].1 = ENABLED).high_groups(),
            [("S-1-5-32-544", false), ("S-1-5-114", true)]
        );
    }
}
