//! D-3: 프레임을 읽기 전에 Worker가 스스로 이미지 로딩 완화를 적용한다. 새 의존성 없이 필요한 선언만 둔다.
//! 정적 import와 시작 초기화 로딩은 이보다 먼저 일어나므로 산출물의 import가 OS DLL뿐인지 따로 확인한다.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::io;
use std::sync::OnceLock;

/// PROCESS_MITIGATION_POLICY::ProcessImageLoadPolicy.
const PROCESS_IMAGE_LOAD_POLICY: i32 = 10;
/// NoRemoteImages | NoLowMandatoryLabelImages | PreferSystem32Images 비트.
const IMAGE_LOAD_FLAGS: u32 = 0b111;
const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetProcessMitigationPolicy(policy: i32, buffer: *const c_void, length: usize) -> i32;
    fn SetDefaultDllDirectories(flags: u32) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
    fn GetStdHandle(which: u32) -> *mut c_void;
    fn SetHandleInformation(handle: *mut c_void, mask: u32, flags: u32) -> i32;
    fn GetHandleInformation(handle: *mut c_void, flags: *mut u32) -> i32;
    fn GetProcessHandleCount(process: *mut c_void, count: *mut u32) -> i32;
    fn GetProcessMitigationPolicy(
        process: *mut c_void,
        policy: i32,
        buffer: *mut c_void,
        length: usize,
    ) -> i32;
    fn K32GetProcessMemoryInfo(process: *mut c_void, counters: *mut MemoryCounters, cb: u32)
    -> i32;
}

/// PROCESS_MEMORY_COUNTERS.
#[repr(C)]
#[derive(Default)]
struct MemoryCounters {
    cb: u32,
    page_faults: u32,
    peak_working_set: usize,
    working_set: usize,
    quota_peak_paged: usize,
    quota_paged: usize,
    quota_peak_non_paged: usize,
    quota_non_paged: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

/// 이 프로세스의 현재 commit(PagefileUsage, 바이트). budget probe가 자체 상한을 지키는 데만 쓴다.
pub fn private_commit() -> io::Result<usize> {
    let mut counters = MemoryCounters {
        cb: size_of::<MemoryCounters>() as u32,
        ..Default::default()
    };
    // SAFETY: 현재 프로세스 의사 핸들과 cb를 채운 지역 구조체만 넘긴다.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(counters.pagefile_usage)
}

/// STD_INPUT/OUTPUT/ERROR_HANDLE(-10, -11, -12).
const STD_HANDLES: [u32; 3] = [-10i32 as u32, -11i32 as u32, -12i32 as u32];
const HANDLE_FLAG_INHERIT: u32 = 1;

/// PROCESS_MITIGATION_POLICY::ProcessStrictHandleCheckPolicy.
const PROCESS_STRICT_HANDLE_CHECK_POLICY: i32 = 3;

/// 상속을 끄기 전의 표준 핸들 (값, 플래그). 플래그를 읽지 못했으면 None.
static STD_AT_START: OnceLock<[(u64, Option<u32>); 3]> = OnceLock::new();

/// 전용 IPC pipe 끝을 상속 불가로 만들어, 생성이 허용될 경우의 자식(child-deny helper)에게 넘어가지 않게 한다.
/// 끄기 전의 값과 플래그를 ipc-handles 보고용으로 남긴다.
/// shortcut: 표준 핸들 셋만 닫는다. SDK가 넘긴 다른 상속 핸들의 존재는 B-04 ipc-handles에서 확인한다.
pub fn stop_std_inheritance() -> io::Result<()> {
    let _ = STD_AT_START.set(STD_HANDLES.map(|which| {
        // SAFETY: 표준 핸들 값을 읽기만 한다. 아래 SetHandleInformation과 같은 핸들의 플래그를 먼저 읽는다.
        let value = unsafe { GetStdHandle(which) } as usize as u64;
        (value, handle_flags(value).ok())
    }));
    for which in STD_HANDLES {
        // SAFETY: 표준 핸들 조회와 그 핸들의 상속 플래그 해제만 한다. 핸들을 닫지 않는다.
        let ok = unsafe { SetHandleInformation(GetStdHandle(which), HANDLE_FLAG_INHERIT, 0) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// ipc-handles: 이 프로세스에서 value라는 핸들 값의 플래그(HANDLE_FLAG_INHERIT 등). 그런 핸들이 없으면 OS 오류다.
pub fn handle_flags(value: u64) -> io::Result<u32> {
    let mut flags = 0;
    // SAFETY: 숫자 값이 가리키는 핸들의 플래그를 읽기만 한다. 핸들을 쓰거나 닫지 않으며, 없는 값이면 OS가 실패를 돌려준다.
    let ok = unsafe { GetHandleInformation(value as usize as *mut c_void, &mut flags) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(flags)
}

/// ipc-handles: 이 프로세스가 가진 핸들 수.
pub fn handle_count() -> io::Result<u32> {
    let mut count = 0;
    // SAFETY: 현재 프로세스 의사 핸들과 지역 출력 변수만 넘긴다.
    if unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(count)
}

/// ipc-handles: 시작 때(상속을 끄기 전) 표준 입력·출력·오류 핸들의 (값, 플래그). 기록 전이면 None.
pub fn std_at_start() -> Option<[(u64, Option<u32>); 3]> {
    STD_AT_START.get().copied()
}

/// ipc-handles: 잘못된 핸들 값 사용이 예외를 일으키는가(StrictHandleCheck). 켜져 있으면 값 탐색이 Worker를 끝낸다.
pub fn strict_handle_check() -> io::Result<bool> {
    let mut flags = 0u32;
    // SAFETY: PROCESS_MITIGATION_STRICT_HANDLE_CHECK_POLICY는 u32 비트 필드 하나이며 크기를 함께 넘긴다.
    let ok = unsafe {
        GetProcessMitigationPolicy(
            GetCurrentProcess(),
            PROCESS_STRICT_HANDLE_CHECK_POLICY,
            (&raw mut flags).cast(),
            size_of::<u32>(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // RaiseExceptionOnInvalidHandleReference 비트.
    Ok(flags & 1 != 0)
}

pub fn apply() -> io::Result<()> {
    let flags = IMAGE_LOAD_FLAGS;
    // SAFETY: PROCESS_MITIGATION_IMAGE_LOAD_POLICY는 u32 비트 필드 하나이며 크기를 함께 넘긴다.
    let ok = unsafe {
        SetProcessMitigationPolicy(
            PROCESS_IMAGE_LOAD_POLICY,
            (&raw const flags).cast(),
            size_of::<u32>(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 플래그 값만 넘긴다.
    if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
