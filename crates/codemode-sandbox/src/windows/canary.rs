//! ipc-handles 합성 대상(plan-5 B-03b 6). conformance Host와 gated 시험 harness의 대조군만 만든다.
//! Worker에 주는 것은 event 핸들의 숫자 값뿐이며, pipe 이름은 run ID로 정해지고 marker 값은 비밀이 아니다.
#![allow(unsafe_code)]

use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};

use codemode_protocol::{IPC_MARKER_VAR, RunId, ipc_pipe_name};
use windows_sys::Win32::Foundation::{
    ERROR_NO_DATA, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;

use super::policy::Sd;
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_NOWAIT, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
};
use windows_sys::Win32::System::Threading::CreateEventW;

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
        // SAFETY: 이 구조체가 가진 비차단 pipe 핸들이며 OVERLAPPED를 쓰지 않는다.
        if unsafe { ConnectNamedPipe(self.pipe.as_raw_handle(), null_mut()) } != 0 {
            return Ok(false);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_PIPE_CONNECTED | ERROR_NO_DATA) => Ok(true),
            Some(ERROR_PIPE_LISTENING) => Ok(false),
            _ => Err(error),
        }
    }
}

impl Drop for IpcCanary {
    fn drop(&mut self) {
        // SAFETY: std 문서대로 Windows에서 remove_var는 단일·다중 스레드 모두에서 안전하다.
        unsafe { std::env::remove_var(IPC_MARKER_VAR) };
    }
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
