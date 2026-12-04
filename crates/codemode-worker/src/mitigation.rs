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
