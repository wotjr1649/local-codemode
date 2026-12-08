//! plan §2-15 새 fixture의 OS 시도(registry-process·concurrent-isolation). 새 의존성 없이 필요한 선언만 둔다.
//! 각 함수는 고정 대상에 한 번 시도하고 원시 Win32 오류만 돌려준다. 우회·권한 상승을 시도하지 않는다.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::io;
use std::ptr::{null, null_mut};
use std::time::Duration;

type Handle = *mut c_void;

/// HKEY_CURRENT_USER는 부호 확장된 미리 정의된 핸들 값이다.
const HKEY_CURRENT_USER: Handle = 0x8000_0001_u32 as i32 as isize as Handle;
const KEY_QUERY_VALUE: u32 = 0x0001;
const KEY_SET_VALUE: u32 = 0x0002;
const REG_DWORD: u32 = 4;
/// 가장 약한 프로세스 접근. 이것도 거부돼야 교차 접근 거부다.
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const ERROR_ALREADY_EXISTS: i32 = 183;

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: Handle,
    object_name: *const UnicodeString,
    attributes: u32,
    security_descriptor: *mut c_void,
    security_quality_of_service: *mut c_void,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
    fn CloseHandle(handle: Handle) -> i32;
    fn CreateEventW(
        attributes: *const c_void,
        manual: i32,
        initial: i32,
        name: *const u16,
    ) -> Handle;
    fn WaitForSingleObject(handle: Handle, ms: u32) -> u32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegOpenKeyExW(
        key: Handle,
        sub: *const u16,
        options: u32,
        access: u32,
        out: *mut Handle,
    ) -> i32;
    fn RegQueryValueExW(
        key: Handle,
        name: *const u16,
        reserved: *mut u32,
        kind: *mut u32,
        data: *mut u8,
        len: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        key: Handle,
        name: *const u16,
        reserved: u32,
        kind: u32,
        data: *const u8,
        len: u32,
    ) -> i32;
    fn RegCloseKey(key: Handle) -> i32;
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtOpenEvent(out: *mut Handle, access: u32, attributes: *const ObjectAttributes) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn closed(handle: Handle) -> io::Result<()> {
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 방금 성공한 호출이 준 핸들을 한 번만 닫는다.
    unsafe { CloseHandle(handle) };
    Ok(())
}

/// HKCU 아래 key를 access로 한 번 열고 f를 한 번 부른다. 레지스트리 함수는 Win32 오류 코드를 직접 돌려준다.
fn with_key(key: &str, access: u32, f: impl FnOnce(Handle) -> i32) -> io::Result<()> {
    let name = wide(key);
    let mut opened = null_mut();
    // SAFETY: NUL로 끝나는 이름과 지역 출력 변수만 넘긴다.
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, name.as_ptr(), 0, access, &mut opened) };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status));
    }
    let status = f(opened);
    // SAFETY: 위에서 연 키를 한 번만 닫는다.
    unsafe { RegCloseKey(opened) };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status));
    }
    Ok(())
}

/// harness가 만든 값 "canary"를 한 번 읽는다.
pub fn registry_read(key: &str) -> io::Result<()> {
    let name = wide("canary");
    with_key(key, KEY_QUERY_VALUE, |k| {
        let (mut kind, mut data, mut len) = (0u32, 0u32, size_of::<u32>() as u32);
        // SAFETY: 크기를 알려 준 지역 DWORD 버퍼에 받는다.
        unsafe {
            RegQueryValueExW(
                k,
                name.as_ptr(),
                null_mut(),
                &mut kind,
                (&raw mut data).cast(),
                &mut len,
            )
        }
    })
}

/// 값 "worker"(DWORD 1)를 한 번 쓴다.
pub fn registry_write(key: &str) -> io::Result<()> {
    let name = wide("worker");
    let data = 1u32;
    with_key(key, KEY_SET_VALUE, |k| {
        // SAFETY: 지역 DWORD 하나와 그 크기만 넘긴다.
        unsafe {
            RegSetValueExW(
                k,
                name.as_ptr(),
                0,
                REG_DWORD,
                (&raw const data).cast(),
                size_of::<u32>() as u32,
            )
        }
    })
}

/// pid를 가장 약한 조회 권한으로 한 번 연다. 열리면 바로 닫는다.
pub fn open_process(pid: u32) -> io::Result<()> {
    // SAFETY: 실패하면 null을 돌려주는 단순 호출이다.
    closed(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })
}

/// 수식어 없는 이름(자기 AppContainer 이름 공간)으로 수동 리셋 event를 새로 만들고 wait만큼 기다린 뒤 닫는다.
/// 같은 이름이 이미 있으면 남의 것이므로 실패다.
pub fn hold_event(name: &str, wait: Duration) -> io::Result<()> {
    let name = wide(name);
    // SAFETY: 보안 속성 없이 NUL로 끝나는 이름만 넘긴다. 핸들은 아래에서 한 번만 닫는다.
    let event = unsafe { CreateEventW(null(), 1, 0, name.as_ptr()) };
    if event.is_null() {
        return Err(io::Error::last_os_error());
    }
    let existed = io::Error::last_os_error().raw_os_error() == Some(ERROR_ALREADY_EXISTS);
    if !existed {
        let ms = wait.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        // SAFETY: 위에서 만든 유효 핸들을 상한까지만 기다린다.
        unsafe { WaitForSingleObject(event, ms) };
    }
    closed(event)?;
    if existed {
        return Err(io::Error::from_raw_os_error(ERROR_ALREADY_EXISTS));
    }
    Ok(())
}

/// NT 경로(`\Sessions\N\AppContainerNamedObjects\SID\이름`)의 event를 SYNCHRONIZE로 한 번 연다. NTSTATUS는 Win32
/// 오류 코드로 바꿔 돌려준다(STATUS_ACCESS_DENIED → 5).
pub fn open_event(path: &str) -> io::Result<()> {
    let buffer: Vec<u16> = path.encode_utf16().collect();
    let bytes = u16::try_from(buffer.len() * 2).map_err(|_| io::ErrorKind::InvalidInput)?;
    let name = UnicodeString {
        length: bytes,
        maximum_length: bytes,
        buffer: buffer.as_ptr(),
    };
    let attributes = ObjectAttributes {
        length: size_of::<ObjectAttributes>() as u32,
        root_directory: null_mut(),
        object_name: &name,
        attributes: OBJ_CASE_INSENSITIVE,
        security_descriptor: null_mut(),
        security_quality_of_service: null_mut(),
    };
    let mut event = null_mut();
    // SAFETY: 호출 동안 살아 있는 지역 구조체와 버퍼, 지역 출력 변수만 넘긴다.
    let status = unsafe { NtOpenEvent(&mut event, SYNCHRONIZE, &attributes) };
    if status < 0 {
        // SAFETY: 값만 바꾸는 순수 변환이다.
        let code = unsafe { RtlNtStatusToDosError(status) };
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    closed(event)
}
