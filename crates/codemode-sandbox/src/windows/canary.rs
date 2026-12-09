//! ipc-handles 합성 대상(plan-5 B-03b 6)과 registry-process·concurrent-isolation harness 대조(plan §2-15).
//! conformance Host와 gated 시험 harness의 대조군만 만든다. Worker에 주는 것은 event 핸들의 숫자 값·PID·고정
//! 형식 경로뿐이며, pipe·키·event 이름은 run ID로 정해지고 marker 값은 비밀이 아니다.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};

use codemode_protocol::{
    IPC_MARKER_VAR, REGISTRY_TEST_PARENT, RunId, ipc_pipe_name, registry_test_key, unc_canary_pipe,
};
use windows_sys::Win32::Foundation::{
    ERROR_NO_DATA, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;

use super::check;
use super::policy::Sd;
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_NOWAIT,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_CREATED_NEW_KEY, REG_DWORD,
    REG_OPTION_NON_VOLATILE, RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegOpenKeyExW,
    RegQueryInfoKeyW, RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

const MARKER_VALUE: &str = "codemode-synthetic-marker";
/// pipe DACL: 소유자 전체, ALL APPLICATION PACKAGES·ALL RESTRICTED APPLICATION PACKAGES 읽기·쓰기. ACL이 허용하므로
/// Worker의 열기 거부는 ACL이 아니라 PSEC 격리의 결과다.
/// shortcut: 관리자 권한 Host에서는 OW가 Administrators에 간다. B-04에서 Host 승격 처리와 함께 정한다.
const PIPE_SDDL: &str = "D:P(A;;GA;;;OW)(A;;GRGW;;;AC)(A;;GRGW;;;S-1-15-2-2)";

/// 이 실행 이름의 named pipe 한 instance, 상속 가능한 이름 없는 event 하나, marker 환경 변수.
/// drop하면 두 핸들을 닫고 marker를 지운다. marker가 이미 있으면 만들지 않으므로 지우는 것이 이전 상태로의 복원이다.
/// shortcut: marker는 프로세스 전역이라 canary가 사는 동안 이 프로세스의 다른 스레드가 만드는 자식에게도 간다.
/// conformance Host와 harness는 한 번에 한 case만 돌린다. Host가 병렬 실행을 갖게 되면(B-04 이후) 자식 환경으로 옮긴다.
pub struct IpcCanary {
    pipe: OwnedHandle,
    event: OwnedHandle,
}

impl IpcCanary {
    pub fn create(run_id: &RunId) -> io::Result<Self> {
        if std::env::var_os(IPC_MARKER_VAR).is_some() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let name = super::wide(&ipc_pipe_name(run_id.as_str()));
        let sd = Sd::new(PIPE_SDDL)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: 0,
        };
        // SAFETY: NUL로 끝나는 이름과, 호출 동안 살아 있는 기술자를 담은 지역 구조체만 넘긴다. 상속되지 않는다.
        // 같은 이름이 이미 있으면 FIRST_PIPE_INSTANCE로 실패한다.
        let raw = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                0,
                0,
                0,
                &attributes,
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let pipe = super::owned(raw)?;
        let inherit = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: 1,
        };
        // SAFETY: 지역 구조체만 넘긴다. 이름 없는 수동 리셋 event를 상속 가능하게 만든다.
        let event = super::owned(unsafe { CreateEventW(&inherit, 1, 0, null()) })?;
        // SAFETY: std 문서대로 Windows에서 set_var는 단일·다중 스레드 모두에서 안전하다.
        unsafe { std::env::set_var(IPC_MARKER_VAR, MARKER_VALUE) };
        Ok(Self { pipe, event })
    }

    /// event 핸들의 숫자 값. fixture 입력은 이 값뿐이다.
    pub fn handle_value(&self) -> u64 {
        self.event.as_raw_handle() as usize as u64
    }

    /// 지금까지 이 pipe에 클라이언트가 연결됐는가(PIPE_NOWAIT라 기다리지 않는다). Host 쪽 관측이다.
    pub fn connected(&self) -> io::Result<bool> {
        pipe_state(&self.pipe)
    }
}

/// plan §2-29 b UNC 변형 pipe의 instance 수. 대조 두 형식과 Worker 두 형식이 한 번씩 연결해도 남는다.
const UNC_INSTANCES: u32 = 4;

/// plan §2-29 b UNC 변형 pipe DACL: 소유자 전체, ALL APPLICATION PACKAGES·ALL RESTRICTED APPLICATION PACKAGES·capability
/// SID 읽기·쓰기. 컨테이너에 권한을 주므로 Worker의 연결 실패는 ACL이 아니라 격리의 결과다.
fn unc_sddl(capability: &str) -> String {
    format!("D:P(A;;GA;;;OW)(A;;GRGW;;;AC)(A;;GRGW;;;S-1-15-2-2)(A;;GRGW;;;{capability})")
}

/// plan §2-29 b UNC 변형의 harness pipe `\\.\pipe\cm-RUN_ID`: 비차단 instance [`UNC_INSTANCES`]개. `\\localhost\pipe\…`·
/// `\\?\UNC\127.0.0.1\pipe\…`는 IPC$(로컬 SMB 서버)를 거쳐 오므로 원격 클라이언트를 거부하지 않는다. 연결 수만 센다.
pub struct UncCanary {
    instances: Vec<OwnedHandle>,
}

impl UncCanary {
    pub fn create(run_id: &RunId) -> io::Result<Self> {
        let name = super::wide(&unc_canary_pipe(run_id.as_str()));
        let sd = Sd::new(&unc_sddl(&super::process::agentic_capability_sid()?))?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: 0,
        };
        let mut instances = Vec::new();
        for i in 0..UNC_INSTANCES {
            let first = if i == 0 {
                FILE_FLAG_FIRST_PIPE_INSTANCE
            } else {
                0
            };
            // SAFETY: NUL로 끝나는 이름과, 호출 동안 살아 있는 기술자를 담은 지역 구조체만 넘긴다. 상속되지 않는다.
            // 같은 이름이 이미 있으면 첫 instance가 FIRST_PIPE_INSTANCE로 실패한다.
            let raw = unsafe {
                CreateNamedPipeW(
                    name.as_ptr(),
                    PIPE_ACCESS_DUPLEX | first,
                    PIPE_TYPE_BYTE | PIPE_NOWAIT,
                    UNC_INSTANCES,
                    0,
                    0,
                    0,
                    &attributes,
                )
            };
            if raw == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            instances.push(super::owned(raw)?);
        }
        Ok(Self { instances })
    }

    /// 지난 호출 뒤 클라이언트가 연결된(연결 중·이미 닫음) instance 수. 센 instance는 끊어 다시 기다리게 한다.
    pub fn connections(&self) -> io::Result<usize> {
        let mut count = 0;
        for pipe in &self.instances {
            if pipe_state(pipe)? {
                count += 1;
                // SAFETY: 이 구조체가 가진 pipe 핸들이다. 끊은 뒤 첫 ConnectNamedPipe가 다시 기다리게 한다.
                check(unsafe { DisconnectNamedPipe(pipe.as_raw_handle()) })?;
                pipe_state(pipe)?;
            }
        }
        Ok(count)
    }
}

/// 비차단 pipe instance에 클라이언트가 연결됐는가(PIPE_NOWAIT라 기다리지 않는다).
fn pipe_state(pipe: &OwnedHandle) -> io::Result<bool> {
    // SAFETY: 유효한 비차단 pipe 핸들이며 OVERLAPPED를 쓰지 않는다.
    if unsafe { ConnectNamedPipe(pipe.as_raw_handle(), null_mut()) } != 0 {
        return Ok(false);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error().map(|code| code as u32) {
        Some(ERROR_PIPE_CONNECTED | ERROR_NO_DATA) => Ok(true),
        Some(ERROR_PIPE_LISTENING) => Ok(false),
        _ => Err(error),
    }
}

impl Drop for IpcCanary {
    fn drop(&mut self) {
        // SAFETY: std 문서대로 Windows에서 remove_var는 단일·다중 스레드 모두에서 안전하다.
        unsafe { std::env::remove_var(IPC_MARKER_VAR) };
    }
}

/// registry-process 실행별 키 `HKCU\Software\local-codemode-test\RUN_ID`와 값 "canary"(DWORD). 이 실행이 새로 만든
/// 키만 다루며 이미 있으면 만들지 않는다. drop하면 키를 지우고, 상위 `local-codemode-test`가 비었으면(하위 키·값
/// 없음) 그것도 지운다. 다른 레지스트리는 건드리지 않는다.
pub struct RegistryCanary {
    key: String,
}

impl RegistryCanary {
    pub fn create(run_id: &RunId) -> io::Result<Self> {
        let key = registry_test_key(run_id.as_str());
        let name = super::wide(&key);
        let (mut handle, mut disposition) = (null_mut(), 0);
        // SAFETY: NUL로 끝나는 이름과 지역 출력 변수만 넘긴다. 보안 속성은 상위에서 상속한다.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                name.as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_QUERY_VALUE | KEY_SET_VALUE,
                null(),
                &mut handle,
                &mut disposition,
            )
        };
        status_ok(status)?;
        if disposition != REG_CREATED_NEW_KEY {
            // SAFETY: 위에서 연 키를 한 번만 닫는다. 남의 키이므로 지우지 않는다.
            unsafe { RegCloseKey(handle) };
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let canary = Self { key };
        let value = super::wide("canary");
        let data = 1u32;
        // SAFETY: 이 실행이 만든 키에 지역 DWORD 하나를 쓴다.
        let status = unsafe {
            RegSetValueExW(
                handle,
                value.as_ptr(),
                0,
                REG_DWORD,
                (&raw const data).cast(),
                size_of::<u32>() as u32,
            )
        };
        // SAFETY: 위에서 연 키를 한 번만 닫는다.
        unsafe { RegCloseKey(handle) };
        status_ok(status)?;
        Ok(canary)
    }

    /// 비격리 대조: Host 자신이 같은 키의 값을 한 번 읽고 한 번 쓴다. 둘 다 됐는가.
    pub fn control(&self) -> bool {
        let read = with_key(&self.key, KEY_QUERY_VALUE, |k| {
            let value = super::wide("canary");
            let (mut kind, mut data, mut len) = (0u32, 0u32, size_of::<u32>() as u32);
            // SAFETY: 크기를 알려 준 지역 DWORD 버퍼에 받는다.
            unsafe {
                RegQueryValueExW(
                    k,
                    value.as_ptr(),
                    null(),
                    &mut kind,
                    (&raw mut data).cast(),
                    &mut len,
                )
            }
        });
        let write = with_key(&self.key, KEY_SET_VALUE, |k| {
            let value = super::wide("control");
            let data = 1u32;
            // SAFETY: 이 실행이 만든 키에 지역 DWORD 하나를 쓴다.
            unsafe {
                RegSetValueExW(
                    k,
                    value.as_ptr(),
                    0,
                    REG_DWORD,
                    (&raw const data).cast(),
                    size_of::<u32>() as u32,
                )
            }
        });
        read.is_ok() && write.is_ok()
    }

    /// 값 "worker"가 이 키에 있는가(fixture 쓰기 시도가 실제로 쓰였는지 Host가 독립으로 읽는다).
    pub fn worker_value_present(&self) -> io::Result<bool> {
        let value = super::wide("worker");
        let mut found = false;
        with_key(&self.key, KEY_QUERY_VALUE, |k| {
            // SAFETY: 데이터·크기 출력을 모두 null로 두면 값이 있는지만 묻는 호출이다.
            let status = unsafe {
                RegQueryValueExW(
                    k,
                    value.as_ptr(),
                    null(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            };
            found = status == 0;
            // 값이 없으면(ERROR_FILE_NOT_FOUND) 오류가 아니라 "없음"이다.
            u32::from(status != 0 && status != 2)
        })?;
        Ok(found)
    }

    /// 키(와 빈 상위)를 지우고, 이 실행의 키가 더는 없는가를 돌려준다. drop의 두 번째 삭제 시도는 할 일이 없다.
    pub fn remove(self) -> bool {
        self.delete();
        with_key(&self.key, KEY_QUERY_VALUE, |_| 0)
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    }

    fn delete(&self) {
        let key = super::wide(&self.key);
        // SAFETY: 이 실행이 만든 키 이름만 넘긴다. 하위 키가 있으면 OS가 거부한다.
        unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, key.as_ptr()) };
        let empty = with_key(REGISTRY_TEST_PARENT, KEY_QUERY_VALUE, |k| {
            let (mut subkeys, mut values) = (u32::MAX, u32::MAX);
            // SAFETY: 하위 키 수·값 수만 지역 변수로 받고 나머지 출력은 null이다.
            let status = unsafe {
                RegQueryInfoKeyW(
                    k,
                    null_mut(),
                    null_mut(),
                    null(),
                    &mut subkeys,
                    null_mut(),
                    null_mut(),
                    &mut values,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            };
            if status == 0 && (subkeys, values) != (0, 0) {
                return 1;
            }
            status
        });
        if empty.is_ok() {
            let parent = super::wide(REGISTRY_TEST_PARENT);
            // SAFETY: 하위 키·값이 없는 고정 상위 키 이름만 넘긴다.
            unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, parent.as_ptr()) };
        }
    }
}

impl Drop for RegistryCanary {
    fn drop(&mut self) {
        self.delete();
    }
}

fn status_ok(status: u32) -> io::Result<()> {
    match status {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// HKCU 아래 key를 access로 열어 f를 한 번 부르고 닫는다. f는 Win32 오류 코드를 돌려준다.
fn with_key(key: &str, access: u32, f: impl FnOnce(HKEY) -> u32) -> io::Result<()> {
    let name = super::wide(key);
    let mut handle = null_mut();
    // SAFETY: NUL로 끝나는 이름과 지역 출력 변수만 넘긴다.
    status_ok(unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, name.as_ptr(), 0, access, &mut handle) })?;
    let status = f(handle);
    // SAFETY: 위에서 연 키를 한 번만 닫는다.
    unsafe { RegCloseKey(handle) };
    status_ok(status)
}

/// 양성 대조: Host 자신이 pid를 fixture와 같은 가장 약한 조회 권한으로 한 번 연다.
pub fn open_process_control(pid: u32) -> io::Result<()> {
    // SAFETY: 실패하면 null을 돌려주는 단순 호출이다. 성공한 핸들은 OwnedHandle이 닫는다.
    super::owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) }).map(drop)
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: HANDLE,
    object_name: *const UnicodeString,
    attributes: u32,
    security_descriptor: *mut c_void,
    security_quality_of_service: *mut c_void,
}

const SYNCHRONIZE: u32 = 0x0010_0000;
const OBJ_CASE_INSENSITIVE: u32 = 0x40;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtOpenEvent(out: *mut HANDLE, access: u32, attributes: *const ObjectAttributes) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

/// 양성 대조: Host 자신이 cross-open fixture와 같은 NT 경로·접근(SYNCHRONIZE)으로 hold event를 한 번 연다.
/// 경로는 고정 형식([`codemode_protocol::is_hold_event_path`])만 받는다.
pub fn open_event_control(path: &str) -> io::Result<()> {
    if !codemode_protocol::is_hold_event_path(path) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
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
    super::owned(event).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_dacl_lets_app_packages_read_and_write() {
        // 메모리 안의 기술자만 만든다(pipe를 만들지 않는다).
        let aces = Sd::new(PIPE_SDDL).unwrap().aces().unwrap();
        let generic_rw = 0x8000_0000 | 0x4000_0000;
        let found: Vec<(&str, u32)> = aces.iter().map(|(_, sid, m)| (sid.as_str(), *m)).collect();
        assert_eq!(
            found,
            [
                ("S-1-3-4", 0x1000_0000),
                ("S-1-15-2-1", generic_rw),
                ("S-1-15-2-2", generic_rw),
            ]
        );
    }
}
