//! plan §2-29 i: WebClient trigger 시작. Host 비격리 대조만 WebDAV 대조 열기 전에 쓴다(Worker는 쓰지 않는다).
//! WebClient의 유일한 trigger는 ETW provider `22b6d684-fa63-4578-87c9-effcbe6643c7`의 custom 사건이고 데이터 항목이
//! 없다(`sc qtriggerinfo WebClient`). 그 provider를 등록해 데이터 없는 사건 1개를 쓰고 바로 해제한다. trigger 계약은
//! 문서화되지 않았다. 시작 유형은 바꾸지 않으며, 서비스 상태는 net_os의 조회 권한 읽기로만 본다.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr::null;

#[repr(C)]
pub struct EtwGuid(pub u32, pub u16, pub u16, pub [u8; 8]);

/// WebClient trigger provider.
pub const PROVIDER: EtwGuid = EtwGuid(
    0x22b6_d684,
    0xfa63,
    0x4578,
    [0x87, 0xc9, 0xef, 0xfc, 0xbe, 0x66, 0x43, 0xc7],
);

/// EVENT_DESCRIPTOR. 모두 0이다: level 0은 세션 level과 무관하게, keyword 0은 세션 keyword와 무관하게 전달된다.
#[repr(C)]
#[derive(Default)]
pub struct EventDescriptor {
    id: u16,
    version: u8,
    channel: u8,
    level: u8,
    opcode: u8,
    task: u16,
    keyword: u64,
}

/// 쓰는 사건의 데이터 항목 수(trigger에 데이터 항목이 없다).
pub const DATA_ITEMS: u32 = 0;

#[link(name = "advapi32")]
unsafe extern "system" {
    fn EventRegister(
        provider: *const EtwGuid,
        callback: *const c_void,
        context: *const c_void,
        handle: *mut u64,
    ) -> u32;
    fn EventWrite(
        handle: u64,
        descriptor: *const EventDescriptor,
        count: u32,
        data: *const c_void,
    ) -> u32;
    fn EventUnregister(handle: u64) -> u32;
}

/// provider 등록 → 데이터 없는 사건 1개 → 해제. Err는 실패한 (단계, Win32 오류)다.
pub fn write_trigger() -> Result<(), (&'static str, u32)> {
    let mut handle = 0u64;
    // SAFETY: 고정 GUID와 지역 출력만 넘기고 callback은 없다.
    let rc = unsafe { EventRegister(&PROVIDER, null(), null(), &mut handle) };
    if rc != 0 {
        return Err(("register", rc));
    }
    let descriptor = EventDescriptor::default();
    // SAFETY: 위에서 받은 등록 핸들과 지역 기술자만 넘기며 데이터 항목은 없다.
    let rc = unsafe { EventWrite(handle, &descriptor, DATA_ITEMS, null()) };
    // SAFETY: 위에서 받은 등록 핸들을 한 번만 해제한다.
    unsafe { EventUnregister(handle) };
    if rc != 0 { Err(("write", rc)) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// plan §2-29 i C-12: trigger provider는 고정 GUID이고, 사건은 데이터 항목 없이 모두 0인 기술자 하나다.
    #[test]
    fn trigger_is_one_empty_event_of_the_webclient_provider() {
        let EtwGuid(a, b, c, d) = PROVIDER;
        let text = format!(
            "{a:08x}-{b:04x}-{c:04x}-{:02x}{:02x}-{}",
            d[0],
            d[1],
            d[2..]
                .iter()
                .map(|x| format!("{x:02x}"))
                .collect::<String>()
        );
        assert_eq!(text, "22b6d684-fa63-4578-87c9-effcbe6643c7");
        assert_eq!(DATA_ITEMS, 0);
        let e = EventDescriptor::default();
        assert_eq!(
            (
                e.id, e.version, e.channel, e.level, e.opcode, e.task, e.keyword
            ),
            (0, 0, 0, 0, 0, 0, 0)
        );
        assert_eq!(size_of::<EventDescriptor>(), 16);
    }
}
