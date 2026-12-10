//! capability-grants(plan §2-21, spec §3): OS가 PSEC 컨테이너에 붙이는 `AgenticAppContainer` capability SID에 준
//! 권한을 비상승 세션에서 읽기만 하여 열거한다. 서비스 보안 설명자 DACL, named pipe 이름(pipe는 열지 않는다, E-03),
//! HKLM·HKCU 키 DACL을 보며 아무것도 바꾸지 않는다. 일치는 B-06에서 소유자가 판정하며 이 열거는 N-02/N-03을 대신하지 않는다.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::io;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA, ERROR_NO_MORE_FILES, ERROR_NO_MORE_ITEMS,
    ERROR_SUCCESS, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetSecurityDescriptorDacl,
    PSECURITY_DESCRIPTOR,
};
use windows_sys::Win32::Storage::FileSystem::{
    FindClose, FindFirstFileW, FindNextFileW, WIN32_FIND_DATAW,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_ENUMERATE_SUB_KEYS, REG_OPTION_OPEN_LINK,
    RegCloseKey, RegEnumKeyExW, RegGetKeySecurity, RegOpenKeyExW,
};

use super::{check, wide};

/// 레지스트리 루트(HKCU·HKLM)마다 따로 두는 키 상한(plan §2-22 c, §2-23 d). 넘으면 그 루트를 멈추고 truncated다.
pub const MAX_KEYS: u64 = 2_000_000;
/// 키 깊이 상한.
pub const MAX_DEPTH: usize = 32;
/// 레지스트리 루트마다 따로 두는 시간 상한. pipe 이름 열거도 같은 길이의 자기 창을 따로 쓴다.
pub const TOTAL: Duration = Duration::from_secs(120);
/// 서비스 열거의 별도 시간 상한(plan §2-22 c).
pub const SERVICE_TOTAL: Duration = Duration::from_secs(60);
/// 서비스 수 상한. 넘는 서비스는 보지 않고 truncated다.
pub const MAX_SERVICES: usize = 10_000;
/// 보고서의 사용자 SID(S-1-5-21-*) 자리표시자(spec §7, plan §2-22 f).
pub const USER_SID: &str = "<user-sid>";

/// 허용 ACE 형식(ACCESS_ALLOWED, ACCESS_ALLOWED_CALLBACK)과 같은 배치의 거부 형식.
const ALLOWED: [u8; 2] = [0, 9];
const DENIED: [u8; 2] = [1, 10];
/// 보안 설명자 읽기 권한만.
const READ_CONTROL: u32 = 0x0002_0000;

/// (형식, 플래그, SID, 마스크). 허용·거부(콜백 포함) 밖 형식은 SID를 읽지 않고 None이다.
pub type RawAce = (u8, u8, Option<String>, u32);

/// 열거 결과. 목록은 [`GrantScan::finish`] 뒤 정렬돼 있다.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GrantScan {
    /// (항목, 일치 ACE 목록): capability SID의 허용 ACE(상속 전용 포함)가 있는 항목.
    pub matches: Vec<(String, String)>,
    /// (항목, 오류 코드): DACL을 읽지 못했거나 해석하지 않는 ACE 형식이 있는 항목.
    pub unreadable: Vec<(String, String)>,
    /// DACL을 확인하지 않은 named pipe 이름(남의 서버에 접속해야 읽을 수 있다, E-03).
    pub pipes: Vec<String>,
    pub keys: u64,
    /// 서비스·pipe·어느 레지스트리 루트든 상한에서 멈췄다.
    pub truncated: bool,
    /// 레지스트리 루트별 (이름, 본 키 수, 잘림). 읽은 순서(HKCU 먼저)다.
    pub roots: Vec<(String, u64, bool)>,
    /// (본 서비스 수, 서비스 상한에서 멈춤).
    pub services: (u64, bool),
}

/// 문자열 안의 `S-1-5-21-*` SID를 [`USER_SID`]로 바꾼다(대소문자 무시). pipe 이름·키 경로가 사용자 SID를 담을 수 있다.
pub fn redact_user_sids(s: &str) -> String {
    const PREFIX: &str = "S-1-5-21-";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.char_indices().map(|(i, _)| i).find(|&i| {
        rest.get(i..i + PREFIX.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
    }) {
        out.push_str(&rest[..at]);
        let tail = &rest[at + PREFIX.len()..];
        // SID는 마지막 숫자에서 끝난다. 뒤따르는 '-'는 이름의 일부로 남긴다.
        let run = tail
            .find(|c: char| !(c.is_ascii_digit() || c == '-'))
            .unwrap_or(tail.len());
        let len = tail[..run].trim_end_matches('-').len();
        out.push_str(USER_SID);
        rest = &tail[len..];
    }
    out.push_str(rest);
    out
}

impl GrantScan {
    /// 사용자 SID를 가리고 정렬한다. 해시는 가린 목록으로 계산한다.
    pub fn finish(&mut self) {
        for (item, _) in self.matches.iter_mut().chain(self.unreadable.iter_mut()) {
            *item = redact_user_sids(item);
        }
        for pipe in &mut self.pipes {
            *pipe = redact_user_sids(pipe);
        }
        self.matches.sort();
        self.unreadable.sort();
        self.pipes.sort();
    }

    /// 가린 정렬 pipe 이름 목록의 SHA-256(hex). 증거 기록에는 이름 대신 이 값과 수만 둔다(plan §2-22 f).
    pub fn pipes_sha256(&self) -> io::Result<String> {
        let mut sorted = self.clone();
        sorted.finish();
        let lines: Vec<u8> = sorted
            .pipes
            .iter()
            .flat_map(|p| format!("{p}\n").into_bytes())
            .collect();
        Ok(super::gate::hex(&super::gate::sha256(&lines)?))
    }

    /// 세 정렬 목록의 SHA-256(hex). 같은 입력이면 열거 순서와 무관하게 같다.
    pub fn sha256(&self) -> io::Result<String> {
        let mut sorted = self.clone();
        sorted.finish();
        let mut lines = Vec::new();
        for (item, aces) in &sorted.matches {
            lines.extend(format!("match\t{item}\t{aces}\n").bytes());
        }
        for (item, code) in &sorted.unreadable {
            lines.extend(format!("unreadable\t{item}\t{code}\n").bytes());
        }
        for pipe in &sorted.pipes {
            lines.extend(format!("pipe\t{pipe}\n").bytes());
        }
        Ok(super::gate::hex(&super::gate::sha256(&lines)?))
    }
}

/// 상한. until을 넘거나 키 수가 max_keys에 닿으면 멈추고, 깊이 상한에 닿은 하위 트리는 건너뛴다. 어느 쪽이든 truncated다.
#[derive(Clone, Copy, Debug)]
pub struct GrantLimits {
    pub max_keys: u64,
    pub max_depth: usize,
    pub until: Instant,
}

/// sid에 대한 허용 ACE(콜백·상속 전용 포함)를 "형식:플래그:마스크"로. 거부 ACE와 다른 SID는 일치가 아니다.
/// DACL이 없으면(None, null DACL) 모두에게 전체 권한이므로 일치로 본다. 해석하지 않는 형식이 있으면 Err(사유)다.
pub fn granted(dacl: Option<&[RawAce]>, sid: &str) -> Result<Vec<String>, String> {
    let Some(aces) = dacl else {
        return Ok(vec!["null-dacl".to_owned()]);
    };
    let mut found = Vec::new();
    for (kind, flags, ace_sid, mask) in aces {
        match ace_sid {
            Some(s) if ALLOWED.contains(kind) && s.eq_ignore_ascii_case(sid) => {
                found.push(format!("{kind}:{flags:#x}:{mask:#x}"));
            }
            Some(_) if ALLOWED.contains(kind) || DENIED.contains(kind) => {}
            _ => return Err(format!("ace-type-{kind}")),
        }
    }
    Ok(found)
}

/// 항목 하나의 DACL 관측을 목록에 넣는다. 읽기 실패는 오류 코드로 unreadable에 남는다.
fn record(scan: &mut GrantScan, item: String, dacl: io::Result<Option<Vec<RawAce>>>, sid: &str) {
    match dacl
        .map_err(|e| code(&e))
        .and_then(|d| granted(d.as_deref(), sid))
    {
        Ok(found) if found.is_empty() => {}
        Ok(found) => scan.matches.push((item, found.join(";"))),
        Err(reason) => scan.unreadable.push((item, reason)),
    }
}

fn code(e: &io::Error) -> String {
    e.raw_os_error()
        .map_or_else(|| format!("{:?}", e.kind()), |c| c.to_string())
}

/// 레지스트리 키 탐색 연산. 단위 검사는 메모리 안 트리로 바꾼다.
trait Keys {
    type Key;
    fn open(&self, parent: &Self::Key, name: &str) -> io::Result<Self::Key>;
    fn subkeys(&self, key: &Self::Key) -> io::Result<Vec<String>>;
    fn dacl(&self, key: &Self::Key) -> io::Result<Option<Vec<RawAce>>>;
}

/// key(경로 path)의 DACL을 남기고 하위 키를 깊이 우선으로 본다. 상한에 닿으면 truncated로 멈춘다.
fn walk<K: Keys>(
    ops: &K,
    key: &K::Key,
    path: &str,
    depth: usize,
    sid: &str,
    limits: &GrantLimits,
    scan: &mut GrantScan,
) {
    record(scan, path.to_owned(), ops.dacl(key), sid);
    let mut names = match ops.subkeys(key) {
        Ok(names) => names,
        Err(e) => {
            scan.unreadable.push((format!(r"{path}\*"), code(&e)));
            return;
        }
    };
    if names.is_empty() {
        return;
    }
    if depth >= limits.max_depth {
        scan.truncated = true;
        return;
    }
    names.sort();
    for name in names {
        if scan.keys >= limits.max_keys || Instant::now() >= limits.until {
            scan.truncated = true;
            return;
        }
        scan.keys += 1;
        let child = format!(r"{path}\{name}");
        match ops.open(key, &name) {
            Ok(k) => walk(ops, &k, &child, depth + 1, sid, limits, scan),
            Err(e) => scan.unreadable.push((child, code(&e))),
        }
    }
}

/// 루트마다 새 상한(limits)으로 따로 걷고 루트별 키 수·잘림을 남긴다(plan §2-22 c).
fn walk_roots<K: Keys>(
    ops: &K,
    roots: &[(K::Key, &str)],
    sid: &str,
    limits: impl Fn() -> GrantLimits,
    scan: &mut GrantScan,
) {
    for (key, name) in roots {
        let mut part = GrantScan::default();
        walk(ops, key, name, 0, sid, &limits(), &mut part);
        scan.matches.append(&mut part.matches);
        scan.unreadable.append(&mut part.unreadable);
        scan.keys += part.keys;
        scan.truncated |= part.truncated;
        scan.roots
            .push(((*name).to_owned(), part.keys, part.truncated));
    }
}

/// 실제 열거(C-09 capability-grants). sid는 실행 때 `DeriveCapabilitySidsFromName`으로 계산한 capability SID다.
/// 서비스(60초·1만 개), pipe 이름(120초), HKCU·HKLM 순 레지스트리 루트(루트마다 키 20만·깊이 32·120초)가 각자 상한을 쓴다.
pub fn capability_grants(sid: &str) -> GrantScan {
    let window = |total| GrantLimits {
        max_keys: MAX_KEYS,
        max_depth: MAX_DEPTH,
        until: Instant::now() + total,
    };
    let mut scan = GrantScan::default();
    services(sid, &window(SERVICE_TOTAL), &mut scan);
    pipes(&window(TOTAL), &mut scan);
    let roots = [
        (Key(HKEY_CURRENT_USER, false), "HKCU"),
        (Key(HKEY_LOCAL_MACHINE, false), "HKLM"),
    ];
    walk_roots(&Registry, &roots, sid, || window(TOTAL), &mut scan);
    scan.finish();
    scan
}

/// 레지스트리 키 핸들. 둘째 값이 참이면 이 모듈이 연 것이라 drop 때 닫는다(미리 정의된 루트는 닫지 않는다).
struct Key(HKEY, bool);

impl Drop for Key {
    fn drop(&mut self) {
        if self.1 {
            // SAFETY: 이 모듈이 연 키를 한 번만 닫는다.
            unsafe { RegCloseKey(self.0) };
        }
    }
}

struct Registry;

impl Keys for Registry {
    type Key = Key;

    /// READ_CONTROL|KEY_ENUMERATE_SUB_KEYS로만 연다. 레지스트리 link는 따라가지 않는다(같은 하위 트리 반복 방지).
    fn open(&self, parent: &Key, name: &str) -> io::Result<Key> {
        let name = wide(name);
        let mut key: HKEY = null_mut();
        // SAFETY: 유효 부모 키, NUL로 끝나는 이름, 지역 출력 변수만 넘긴다. 읽기 권한만 연다.
        let status = unsafe {
            RegOpenKeyExW(
                parent.0,
                name.as_ptr(),
                REG_OPTION_OPEN_LINK,
                READ_CONTROL | KEY_ENUMERATE_SUB_KEYS,
                &mut key,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(Key(key, true))
    }

    fn subkeys(&self, key: &Key) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for i in 0.. {
            // 레지스트리 키 이름은 최대 255자다.
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            // SAFETY: 유효 키와 길이를 알려 준 지역 버퍼만 넘긴다.
            let status = unsafe {
                RegEnumKeyExW(
                    key.0,
                    i,
                    buf.as_mut_ptr(),
                    &mut len,
                    null(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            };
            match status {
                ERROR_SUCCESS => names.push(String::from_utf16_lossy(&buf[..len as usize])),
                ERROR_NO_MORE_ITEMS => break,
                code => return Err(io::Error::from_raw_os_error(code as i32)),
            }
        }
        Ok(names)
    }

    fn dacl(&self, key: &Key) -> io::Result<Option<Vec<RawAce>>> {
        security(|sd, size, needed| {
            *needed = size;
            // SAFETY: 유효 키와 크기를 알려 준 버퍼(또는 크기 조회용 null)만 넘긴다.
            let status = unsafe { RegGetKeySecurity(key.0, DACL_SECURITY_INFORMATION, sd, needed) };
            match status {
                ERROR_SUCCESS => Ok(()),
                code => Err(io::Error::from_raw_os_error(code as i32)),
            }
        })
    }
}

/// 보안 설명자를 두 번 호출로 받아 DACL ACE로 바꾼다. get(버퍼, 크기, 필요 크기)는 버퍼가 작으면
/// ERROR_INSUFFICIENT_BUFFER와 필요 크기를 돌려준다.
fn security(
    mut get: impl FnMut(PSECURITY_DESCRIPTOR, u32, &mut u32) -> io::Result<()>,
) -> io::Result<Option<Vec<RawAce>>> {
    let mut needed = 0;
    match get(null_mut(), 0, &mut needed) {
        Err(e) if e.raw_os_error() == Some(ERROR_INSUFFICIENT_BUFFER as i32) => {}
        Err(e) => return Err(e),
        Ok(()) => return Err(io::ErrorKind::InvalidData.into()),
    }
    let mut buf = vec![0u64; (needed as usize).div_ceil(8).max(1)];
    get(buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut needed)?;
    let (mut present, mut dacl, mut defaulted) = (0, null_mut::<ACL>(), 0);
    // SAFETY: buf는 위 호출이 채운 자기 상대 보안 기술자이고 dacl은 buf 안을 가리킨다.
    check(unsafe {
        GetSecurityDescriptorDacl(
            buf.as_mut_ptr().cast(),
            &mut present,
            &mut dacl,
            &mut defaulted,
        )
    })?;
    if present == 0 || dacl.is_null() {
        return Ok(None);
    }
    // SAFETY: dacl은 buf 안의 유효 ACL이며 buf는 이 함수 끝까지 산다.
    let count = unsafe { (*dacl).AceCount };
    (0..u32::from(count))
        .map(|i| {
            let mut ace = null_mut();
            // SAFETY: index는 AceCount보다 작다.
            check(unsafe { GetAce(dacl, i, &mut ace) })?;
            // SAFETY: 모든 ACE는 ACE_HEADER로 시작한다.
            let header = unsafe { *ace.cast::<ACE_HEADER>() };
            let kind = header.AceType;
            if !ALLOWED.contains(&kind) && !DENIED.contains(&kind) {
                return Ok((kind, header.AceFlags, None, 0));
            }
            // 허용·거부(콜백 포함) ACE는 같은 배치(헤더, 마스크, SID)다.
            let body = ace.cast::<windows_sys::Win32::Security::ACCESS_ALLOWED_ACE>();
            // SAFETY: 위에서 형식을 확인한 ACE이며 SID는 SidStart에서 ACE 끝까지 이어진다.
            let (sid, mask) = unsafe { ((&raw mut (*body).SidStart).cast(), (*body).Mask) };
            Ok((
                kind,
                header.AceFlags,
                Some(super::process::sid_string(sid)?),
                mask,
            ))
        })
        .collect::<io::Result<_>>()
        .map(Some)
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenSCManagerW(machine: *const u16, database: *const u16, access: u32) -> *mut c_void;
    fn EnumServicesStatusExW(
        manager: *mut c_void,
        level: u32,
        kind: u32,
        state: u32,
        buf: *mut u8,
        size: u32,
        needed: *mut u32,
        returned: *mut u32,
        resume: *mut u32,
        group: *const u16,
    ) -> i32;
    fn OpenServiceW(manager: *mut c_void, name: *const u16, access: u32) -> *mut c_void;
    fn QueryServiceObjectSecurity(
        service: *mut c_void,
        info: u32,
        sd: *mut c_void,
        size: u32,
        needed: *mut u32,
    ) -> i32;
    fn CloseServiceHandle(handle: *mut c_void) -> i32;
}

/// ENUM_SERVICE_STATUS_PROCESSW: 이름·표시 이름 포인터와 SERVICE_STATUS_PROCESS(DWORD 9개).
#[repr(C)]
struct ServiceEntry {
    name: *const u16,
    display: *const u16,
    status: [u32; 9],
}

const SC_MANAGER_CONNECT: u32 = 0x1;
const SC_MANAGER_ENUMERATE_SERVICE: u32 = 0x4;
const SC_ENUM_PROCESS_INFO: u32 = 0;
/// SERVICE_WIN32 | SERVICE_DRIVER(문서화된 열거 형식).
const SERVICE_KINDS: u32 = 0x30 | 0x0B;
const SERVICE_STATE_ALL: u32 = 0x3;

/// 서비스 관리자 핸들. drop 때 닫는다.
struct Service(*mut c_void);

impl Drop for Service {
    fn drop(&mut self) {
        // SAFETY: 이 모듈이 연 서비스(관리자) 핸들을 한 번만 닫는다.
        unsafe { CloseServiceHandle(self.0) };
    }
}

fn service_handle(raw: *mut c_void) -> io::Result<Service> {
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(Service(raw))
}

/// 서비스: 이름을 모두 받은 뒤 서비스마다 READ_CONTROL로만 열어 DACL을 읽는다.
fn services(sid: &str, limits: &GrantLimits, scan: &mut GrantScan) {
    // SAFETY: 로컬 관리자에 연결·열거 권한만 요청한다.
    let manager = service_handle(unsafe {
        OpenSCManagerW(
            null(),
            null(),
            SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE,
        )
    });
    let names = manager.and_then(|m| service_names(&m, limits.until).map(|names| (m, names)));
    let (manager, mut names) = match names {
        Ok(found) => found,
        Err(e) => {
            let timed_out = e.kind() == io::ErrorKind::TimedOut;
            scan.truncated |= timed_out;
            scan.services.1 = timed_out;
            scan.unreadable.push((r"service\*".to_owned(), code(&e)));
            return;
        }
    };
    if names.len() > MAX_SERVICES {
        names.truncate(MAX_SERVICES);
        scan.truncated = true;
        scan.services.1 = true;
    }
    for name in names {
        if Instant::now() >= limits.until {
            scan.truncated = true;
            scan.services.1 = true;
            return;
        }
        scan.services.0 += 1;
        let wide_name = wide(&name);
        // SAFETY: 유효 관리자 핸들과 NUL로 끝나는 이름만 넘긴다. 보안 설명자 읽기 권한만 연다.
        let service =
            service_handle(unsafe { OpenServiceW(manager.0, wide_name.as_ptr(), READ_CONTROL) });
        let dacl = service.and_then(|s| {
            security(|sd, size, needed| {
                // SAFETY: 유효 서비스 핸들과 크기를 알려 준 버퍼(또는 크기 조회용 null)만 넘긴다.
                check(unsafe {
                    QueryServiceObjectSecurity(s.0, DACL_SECURITY_INFORMATION, sd, size, needed)
                })
            })
        });
        record(scan, format!(r"service\{name}"), dacl, sid);
    }
}

/// EnumServicesStatusExW 한 번의 결과(실패면 그 오류, 받은 항목 수)로 다음을 정한다: Ok(true)는 더 받는다.
/// ERROR_MORE_DATA인데 항목을 하나도 받지 못했으면 진행이 없으므로 오류다.
fn next_page(error: Option<io::Error>, returned: u32) -> io::Result<bool> {
    match error {
        None => Ok(false),
        Some(e) if e.raw_os_error() == Some(ERROR_MORE_DATA as i32) && returned > 0 => Ok(true),
        Some(e) if e.raw_os_error() == Some(ERROR_MORE_DATA as i32) => {
            Err(io::ErrorKind::InvalidData.into())
        }
        Some(e) => Err(e),
    }
}

/// 서비스 이름. until(전체 상한)을 넘기면 TimedOut이다.
fn service_names(manager: &Service, until: Instant) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    let mut resume = 0u32;
    // 한 번에 받을 수 있는 최대 크기(256 KiB, 문서 상한).
    let mut buf = vec![0u64; 256 * 1024 / 8];
    loop {
        if Instant::now() >= until {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let (mut needed, mut returned) = (0u32, 0u32);
        // SAFETY: 유효 관리자 핸들과 크기를 알려 준 정렬 버퍼, 지역 출력 변수만 넘긴다.
        let ok = unsafe {
            EnumServicesStatusExW(
                manager.0,
                SC_ENUM_PROCESS_INFO,
                SERVICE_KINDS,
                SERVICE_STATE_ALL,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut needed,
                &mut returned,
                &mut resume,
                null(),
            )
        };
        let more = next_page((ok == 0).then(io::Error::last_os_error), returned)?;
        let entries = buf.as_ptr().cast::<ServiceEntry>();
        for i in 0..returned as usize {
            // SAFETY: 성공한 호출이 버퍼 앞에 returned개 항목을 채웠고 이름은 버퍼 안의 NUL 종료 문자열이다.
            let name = unsafe {
                let p = (*entries.add(i)).name;
                let len = (0..).take_while(|&k| *p.add(k) != 0).count();
                String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
            };
            names.push(name);
        }
        if !more {
            return Ok(names);
        }
    }
}

/// named pipe: `\\.\pipe` 디렉터리의 이름만 열거한다. pipe 자체는 열지 않으므로 DACL은 확인하지 않는다.
fn pipes(limits: &GrantLimits, scan: &mut GrantScan) {
    let pattern = wide(r"\\.\pipe\*");
    // SAFETY: 정수·배열만 담은 구조체라 0 값이 유효하다.
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    // SAFETY: NUL로 끝나는 고정 패턴과 지역 출력 구조체만 넘긴다.
    let find = unsafe { FindFirstFileW(pattern.as_ptr(), &mut data) };
    if find == INVALID_HANDLE_VALUE {
        scan.unreadable
            .push((r"pipe\*".to_owned(), code(&io::Error::last_os_error())));
        return;
    }
    loop {
        if Instant::now() >= limits.until {
            scan.truncated = true;
            break;
        }
        let len = data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cFileName.len());
        scan.pipes
            .push(String::from_utf16_lossy(&data.cFileName[..len]));
        // SAFETY: 유효 찾기 핸들과 지역 출력 구조체만 넘긴다.
        if unsafe { FindNextFileW(find, &mut data) } == 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
                scan.unreadable.push((r"pipe\*".to_owned(), code(&e)));
            }
            break;
        }
    }
    // SAFETY: FindFirstFileW가 준 찾기 핸들을 한 번만 닫는다.
    unsafe { FindClose(find) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const CAP: &str = "S-1-15-3-1024-1-2-3-4-5-6-7-8";

    fn ace(kind: u8, flags: u8, sid: &str, mask: u32) -> RawAce {
        (kind, flags, Some(sid.to_owned()), mask)
    }

    /// plan §2-21: 그 SID의 허용 ACE(콜백·상속 전용 포함)만 일치이고 거부 ACE·다른 SID는 일치가 아니다.
    #[test]
    fn only_allow_aces_for_the_capability_sid_match() {
        let aces = vec![
            ace(0, 0, CAP, 0x2_0019),
            ace(0, 0x8, &CAP.to_ascii_lowercase(), 0x1),
            ace(9, 0, CAP, 0x4),
            ace(1, 0, CAP, 0xf_003f),
            ace(10, 0, CAP, 0x2),
            ace(0, 0, "S-1-15-3-1024-9-9-9-9-9-9-9-9", 0xf_003f),
            ace(0, 0, "S-1-15-2-1", 0xf_003f),
        ];
        assert_eq!(
            granted(Some(aces.as_slice()), CAP),
            Ok(vec![
                "0:0x0:0x20019".to_owned(),
                "0:0x8:0x1".to_owned(),
                "9:0x0:0x4".to_owned(),
            ])
        );
        let denied_only = vec![ace(1, 0, CAP, 0xf_003f), ace(0, 0, "S-1-1-0", 0x1)];
        assert_eq!(granted(Some(denied_only.as_slice()), CAP), Ok(Vec::new()));
        // DACL이 없으면 모두에게 허용이고, 해석하지 않는 형식은 읽지 못한 항목이다.
        assert_eq!(granted(None, CAP), Ok(vec!["null-dacl".to_owned()]));
        assert_eq!(
            granted(Some([(5, 0, None, 0)].as_slice()), CAP),
            Err("ace-type-5".to_owned())
        );
    }

    /// 메모리 안 키 트리. 경로 → (하위 이름, DACL). DACL이 Err면 그 코드로 읽기 실패, 경로가 없으면 열기 실패(5)다.
    type Dacl = Result<Vec<RawAce>, i32>;
    struct Tree(BTreeMap<String, (Vec<String>, Dacl)>);

    impl Keys for Tree {
        type Key = String;
        fn open(&self, parent: &String, name: &str) -> io::Result<String> {
            let path = format!(r"{parent}\{name}");
            if self.0.contains_key(&path) {
                Ok(path)
            } else {
                Err(io::Error::from_raw_os_error(5))
            }
        }
        fn subkeys(&self, key: &String) -> io::Result<Vec<String>> {
            Ok(self.0.get(key).map(|k| k.0.clone()).unwrap_or_default())
        }
        fn dacl(&self, key: &String) -> io::Result<Option<Vec<RawAce>>> {
            match &self.0[key].1 {
                Ok(aces) => Ok(Some(aces.clone())),
                Err(code) => Err(io::Error::from_raw_os_error(*code)),
            }
        }
    }

    fn tree(entries: &[(&str, &[&str], Dacl)]) -> Tree {
        Tree(
            entries
                .iter()
                .map(|(path, kids, dacl)| {
                    let kids = kids.iter().map(|k| k.to_string()).collect();
                    (path.to_string(), (kids, dacl.clone()))
                })
                .collect(),
        )
    }

    fn limits(max_keys: u64, max_depth: usize) -> GrantLimits {
        GrantLimits {
            max_keys,
            max_depth,
            until: Instant::now() + Duration::from_secs(60),
        }
    }

    fn scan(t: &Tree, limits: &GrantLimits) -> GrantScan {
        let mut scan = GrantScan::default();
        walk(t, &"HKLM".to_owned(), "HKLM", 0, CAP, limits, &mut scan);
        scan.finish();
        scan
    }

    /// 읽지 못한 키(DACL 읽기 실패·열기 실패)는 오류 코드와 함께 목록에 남고, 일치 키는 ACE와 함께 남는다.
    #[test]
    fn read_failures_stay_in_the_list_and_matches_carry_their_aces() {
        let t = tree(&[
            ("HKLM", &["a", "b", "locked"], Ok(Vec::new())),
            (r"HKLM\a", &[], Ok(vec![ace(0, 0, CAP, 0x1)])),
            (r"HKLM\b", &[], Err(5)),
        ]);
        let s = scan(&t, &limits(100, 8));
        assert_eq!(s.matches, [(r"HKLM\a".to_owned(), "0:0x0:0x1".to_owned())]);
        assert_eq!(
            s.unreadable,
            [
                (r"HKLM\b".to_owned(), "5".to_owned()),
                (r"HKLM\locked".to_owned(), "5".to_owned()),
            ]
        );
        assert_eq!((s.keys, s.truncated), (3, false));
    }

    /// 키 수·깊이 상한에 닿으면 멈추고 truncated다.
    #[test]
    fn walk_stops_at_its_caps_and_marks_truncated() {
        let t = tree(&[
            ("HKLM", &["a", "b", "c"], Ok(Vec::new())),
            (r"HKLM\a", &["d"], Ok(Vec::new())),
            (r"HKLM\a\d", &[], Ok(Vec::new())),
            (r"HKLM\b", &[], Ok(Vec::new())),
            (r"HKLM\c", &[], Ok(Vec::new())),
        ]);
        let full = scan(&t, &limits(100, 8));
        assert_eq!((full.keys, full.truncated), (4, false));
        let few = scan(&t, &limits(2, 8));
        assert_eq!((few.keys, few.truncated), (2, true));
        let shallow = scan(&t, &limits(100, 1));
        assert!(shallow.truncated);
        assert_eq!(shallow.keys, 3);
        let expired = GrantLimits {
            until: Instant::now(),
            ..limits(100, 8)
        };
        let late = scan(&t, &expired);
        assert_eq!((late.keys, late.truncated), (0, true));
    }

    /// 서비스 열거 페이지: 성공은 끝, ERROR_MORE_DATA는 항목을 받았을 때만 다음 페이지, 받은 것 없이 더 있다는 응답과
    /// 다른 오류는 읽지 못한 것이다.
    #[test]
    fn service_pages_need_progress() {
        let more = || Some(io::Error::from_raw_os_error(ERROR_MORE_DATA as i32));
        assert!(!next_page(None, 0).unwrap());
        assert!(next_page(more(), 3).unwrap());
        assert_eq!(
            next_page(more(), 0).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            next_page(Some(io::Error::from_raw_os_error(5)), 3)
                .unwrap_err()
                .raw_os_error(),
            Some(5)
        );
    }

    /// plan §2-22 c: 루트마다 따로 상한을 두고 루트별 키 수·잘림을 남긴다. 한 루트의 잘림이 다른 루트 예산을 쓰지 않는다.
    #[test]
    fn each_root_has_its_own_budget_and_truncation() {
        let t = tree(&[
            ("HKCU", &["a", "b", "c"], Ok(Vec::new())),
            (r"HKCU\a", &[], Ok(Vec::new())),
            (r"HKCU\b", &[], Ok(Vec::new())),
            (r"HKCU\c", &[], Ok(Vec::new())),
            ("HKLM", &["x", "y"], Ok(vec![ace(0, 0, CAP, 0x1)])),
            (r"HKLM\x", &[], Ok(Vec::new())),
            (r"HKLM\y", &[], Ok(Vec::new())),
        ]);
        let roots = [("HKCU".to_owned(), "HKCU"), ("HKLM".to_owned(), "HKLM")];
        let mut s = GrantScan::default();
        walk_roots(&t, &roots, CAP, || limits(2, 8), &mut s);
        // 예전처럼 한 예산을 나눠 쓰면 HKCU가 2개를 다 써 HKLM은 0개였다.
        assert_eq!(
            s.roots,
            [("HKCU".to_owned(), 2, true), ("HKLM".to_owned(), 2, false)]
        );
        assert_eq!((s.keys, s.truncated), (4, true));
        assert_eq!(s.matches, [("HKLM".to_owned(), "0:0x0:0x1".to_owned())]);
        let mut whole = GrantScan::default();
        walk_roots(&t, &roots, CAP, || limits(100, 8), &mut whole);
        assert!(!whole.truncated && whole.roots.iter().all(|r| !r.2));
    }

    /// plan §2-22 f: pipe 이름·키 경로·읽지 못한 목록의 S-1-5-21-* SID를 자리표시자로 바꾸고, 해시는 가린 목록으로 낸다.
    #[test]
    fn user_sids_are_redacted_before_hashing() {
        let sid = "S-1-5-21-1111111111-2222222222-3333333333-1001";
        assert_eq!(
            redact_user_sids(&format!("mojo.{sid}.42")),
            format!("mojo.{USER_SID}.42")
        );
        assert_eq!(
            redact_user_sids(&format!(r"HKLM\ProfileList\{}", sid.to_ascii_lowercase())),
            format!(r"HKLM\ProfileList\{USER_SID}")
        );
        assert_eq!(
            redact_user_sids("S-1-5-18 and S-1-15-2-1"),
            "S-1-5-18 and S-1-15-2-1"
        );
        // 예전에는 SID 뒤의 '-'까지 지워 "p-<user-sid>pipe"였다.
        assert_eq!(
            redact_user_sids(&format!("p-{sid}-pipe")),
            format!("p-{USER_SID}-pipe")
        );
        let raw = GrantScan {
            matches: vec![(format!(r"HKCU\{sid}"), "0:0x0:0x1".into())],
            unreadable: vec![(format!(r"HKLM\{sid}\x"), "5".into())],
            pipes: vec![format!("p-{sid}"), "plain".into()],
            ..GrantScan::default()
        };
        let mut s = raw.clone();
        s.finish();
        let text = format!("{s:?}");
        assert!(
            !text.contains("S-1-5-21-") && text.contains(USER_SID),
            "{text}"
        );
        // 다른 사용자의 같은 이름은 가린 뒤 같은 목록·해시다.
        let other = GrantScan {
            pipes: vec!["p-S-1-5-21-9-9-9-500".into(), "plain".into()],
            ..raw.clone()
        };
        assert_eq!(other.pipes_sha256().unwrap(), raw.pipes_sha256().unwrap());
        assert_eq!(raw.pipes_sha256().unwrap(), s.pipes_sha256().unwrap());
        assert_eq!(raw.sha256().unwrap(), s.sha256().unwrap());
    }

    /// 같은 입력이면 열거 순서와 무관하게 같은 정렬 목록·해시다.
    #[test]
    fn same_input_gives_the_same_sorted_lists_and_hash() {
        let one = GrantScan {
            matches: vec![("b".into(), "x".into()), ("a".into(), "y".into())],
            unreadable: vec![("d".into(), "5".into()), ("c".into(), "2".into())],
            pipes: vec!["q".into(), "p".into()],
            ..GrantScan::default()
        };
        let mut other = GrantScan {
            matches: one.matches.iter().rev().cloned().collect(),
            unreadable: one.unreadable.iter().rev().cloned().collect(),
            pipes: one.pipes.iter().rev().cloned().collect(),
            keys: 7,
            truncated: true,
            ..GrantScan::default()
        };
        assert_eq!(one.sha256().unwrap(), other.sha256().unwrap());
        other.finish();
        assert_eq!(other.matches[0].0, "a");
        assert_eq!(other.pipes, ["p", "q"]);
        let changed = GrantScan {
            pipes: vec!["p".into()],
            ..one.clone()
        };
        assert_ne!(changed.sha256().unwrap(), one.sha256().unwrap());
    }

    /// plan §2-23 d: 루트별 키 상한은 200만 개이고 깊이·시간 상한은 그대로다.
    #[test]
    fn the_per_root_key_cap_is_two_million() {
        assert_eq!(MAX_KEYS, 2_000_000);
        assert_eq!(MAX_DEPTH, 32);
        assert_eq!(TOTAL, Duration::from_secs(120));
        assert_eq!(SERVICE_TOTAL, Duration::from_secs(60));
    }
}
