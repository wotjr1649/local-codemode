//! D-3: 프레임을 읽기 전에 Worker가 스스로 이미지 로딩 완화를 적용한다. 새 의존성 없이 필요한 선언만 둔다.
//! 정적 import와 시작 초기화 로딩은 이보다 먼저 일어나므로 산출물의 import가 OS DLL뿐인지 따로 확인한다.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::io;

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

/// 전용 IPC pipe 끝을 상속 불가로 만들어, 생성이 허용될 경우의 자식(child-deny helper)에게 넘어가지 않게 한다.
/// shortcut: 표준 핸들 셋만 닫는다. SDK가 넘긴 다른 상속 핸들의 존재는 B-04 ipc-handles에서 확인한다.
pub fn stop_std_inheritance() -> io::Result<()> {
    for which in STD_HANDLES {
        // SAFETY: 표준 핸들 조회와 그 핸들의 상속 플래그 해제만 한다. 핸들을 닫지 않는다.
        let ok = unsafe { SetHandleInformation(GetStdHandle(which), HANDLE_FLAG_INHERIT, 0) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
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
