//! plan §2-29 c network-loopback 확장의 OS 시도. Worker 시도와 Host 비격리 대조가 같은 호출을 쓰도록 CLI도 이 파일을
//! `#[path]`로 포함한다(각자 일부만 쓴다). 새 의존성 없이 필요한 선언만 두며, 고정 합성 대상에 한 번 시도하고 원시 오류만
//! 돌려준다. 우회·권한 상승을 시도하지 않는다.
//! dnsapi·winhttp·combase는 정적으로 링크하지 않고 시도 스레드 안에서만 System32에서 동적으로 적재한다. Worker 이미지의
//! 정적 import에 더하면 그 DLL 초기화(ole32는 user32·gdi32를 끈다)가 desktop 접근 없는 Worker 시작을 깨기 때문이다.
//! 적재 실패는 단계 `load`, COM 초기화 실패는 `coinit`과 그 오류로 돌려준다.
#![allow(unsafe_code)]
#![allow(dead_code)]

use std::ffi::{CStr, c_void};
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV6, UdpSocket};
use std::os::windows::io::{AsRawSocket, FromRawSocket, RawSocket};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use codemode_protocol::{NET_MCAST4, NET_MCAST6};

/// DNS_QUERY_MULTICAST_ONLY: a multicast-only query (no unicast DNS). The flag does not by itself exclude LLMNR; the
/// harness observes mDNS.
pub const DNS_QUERY_MULTICAST_ONLY: u64 = 0x400;
const DNS_TYPE_A: u16 = 1;
const DNS_QUERY_REQUEST_VERSION1: u32 = 1;
const DNS_QUERY_RESULTS_VERSION1: u32 = 1;
const DNS_FREE_RECORD_LIST: i32 = 1;
const WINHTTP_ACCESS_TYPE_NO_PROXY: u32 = 1;
const WINHTTP_AUTOPROXY_CONFIG_URL: u32 = 2;
/// 자동 프록시를 WinHTTP Auto-Proxy 서비스(svchost)에서만 돌린다(프로세스 안 대체 없음).
pub const WINHTTP_AUTOPROXY_RUN_OUTPROCESS_ONLY: u32 = 0x0002_0000;
const COINIT_MULTITHREADED: u32 = 0;
const CLSCTX_LOCAL_SERVER: u32 = 4;
const BG_JOB_TYPE_DOWNLOAD: i32 = 0;
const BG_JOB_PRIORITY_FOREGROUND: i32 = 0;
const S_FALSE: i32 = 1;
const RPC_E_CHANGED_MODE: i32 = 0x8001_0106_u32 as i32;
/// link-local multicast TTL·hop limit(plan §2-29 c): 이 링크 밖으로 나가지 않는다.
pub const MCAST_HOPS: u32 = 1;
const SOL_SOCKET: i32 = 0xffff;
const SO_REUSEADDR: i32 = 4;
const IPPROTO_IPV6: i32 = 41;
const IPV6_MULTICAST_HOPS: i32 = 10;
const AF_INET: i32 = 2;
const AF_INET6: i32 = 23;
const AF_UNSPEC: u32 = 0;
/// GAA_FLAG_SKIP_UNICAST, _ANYCAST, _MULTICAST, _DNS_SERVER and _FRIENDLY_NAME: only the adapter fields are read.
const GAA_SKIP_LISTS: u32 = 0x01 | 0x02 | 0x04 | 0x08 | 0x20;
const ERROR_BUFFER_OVERFLOW: u32 = 111;
const ERROR_NO_DATA: u32 = 232;
const IF_OPER_STATUS_UP: u32 = 1;
const IP_ADAPTER_NO_MULTICAST: u32 = 0x0010;
const IP_ADAPTER_IPV4_ENABLED: u32 = 0x0080;
const IP_ADAPTER_IPV6_ENABLED: u32 = 0x0100;
const SOCK_DGRAM: i32 = 2;
const IPPROTO_UDP: i32 = 17;
const INVALID_SOCKET: usize = !0;
const SC_MANAGER_CONNECT: u32 = 1;
const SERVICE_QUERY_CONFIG: u32 = 1;
const SERVICE_QUERY_STATUS: u32 = 4;
const SERVICE_CONFIG_DELAYED_AUTO_START_INFO: u32 = 3;

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

const CLSID_BACKGROUND_COPY_MANAGER: Guid = Guid(
    0x4991_d34b,
    0x80a1,
    0x4291,
    [0x83, 0xb6, 0x33, 0x28, 0x36, 0x6b, 0x90, 0x97],
);
const IID_IBACKGROUND_COPY_MANAGER: Guid = Guid(
    0x5ce3_4c0d,
    0x0dc9,
    0x4c1f,
    [0x89, 0x7c, 0xda, 0xa1, 0xb7, 0x8c, 0xee, 0x7c],
);

#[repr(C)]
struct DnsQueryRequest {
    version: u32,
    name: *const u16,
    query_type: u16,
    options: u64,
    servers: *mut c_void,
    interface: u32,
    callback: *mut c_void,
    context: *mut c_void,
}

#[repr(C)]
struct DnsQueryResult {
    version: u32,
    status: i32,
    options: u64,
    records: *mut c_void,
    reserved: *mut c_void,
}

#[repr(C)]
struct AutoProxyOptions {
    flags: u32,
    auto_detect_flags: u32,
    config_url: *const u16,
    reserved: *mut c_void,
    reserved2: u32,
    auto_logon: i32,
}

#[repr(C)]
struct ProxyInfo {
    access_type: u32,
    proxy: *mut u16,
    bypass: *mut u16,
}

#[repr(C)]
struct SockaddrIn {
    family: u16,
    port: [u8; 2],
    addr: [u8; 4],
    zero: [u8; 8],
}

#[repr(C)]
struct SockaddrIn6 {
    family: u16,
    port: [u8; 2],
    flowinfo: u32,
    addr: [u8; 16],
    scope_id: u32,
}

/// The head of `IP_ADAPTER_ADDRESSES_LH` (iptypes.h order) up to `Ipv6IfIndex`; only these fields are read.
#[repr(C)]
struct AdapterHead {
    length: u32,
    if_index: u32,
    next: *const AdapterHead,
    adapter_name: *const u8,
    /// FirstUnicastAddress, FirstAnycastAddress, FirstMulticastAddress, FirstDnsServerAddress, DnsSuffix, Description,
    /// FriendlyName.
    pointers: [*const c_void; 7],
    physical_address: [u8; 8],
    physical_address_length: u32,
    flags: u32,
    mtu: u32,
    if_type: u32,
    oper_status: u32,
    ipv6_if_index: u32,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::offset_of!(AdapterHead, ipv6_if_index) == 108);

type Release = unsafe extern "system" fn(*mut c_void) -> u32;

/// IBackgroundCopyManager(bits.h 순서: IUnknown 3, CreateJob, GetJob, EnumJobs, GetErrorDescription).
#[repr(C)]
struct ManagerVtbl {
    unknown: [usize; 2],
    release: Release,
    create_job:
        unsafe extern "system" fn(*mut c_void, *const u16, i32, *mut Guid, *mut *mut c_void) -> i32,
    get_job: usize,
    enum_jobs: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32,
}

/// IEnumBackgroundCopyJobs(IUnknown 3, Next).
#[repr(C)]
struct EnumVtbl {
    unknown: [usize; 2],
    release: Release,
    next: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void, *mut u32) -> i32,
}

/// IBackgroundCopyJob(bits.h 순서: IUnknown 3, AddFileSet, AddFile, EnumFiles, Suspend, Resume, Cancel, Complete, GetId,
/// GetType, GetProgress, GetTimes, GetState, GetError, GetOwner, SetDisplayName, GetDisplayName, SetDescription,
/// GetDescription, SetPriority).
#[repr(C)]
struct JobVtbl {
    unknown: [usize; 2],
    release: Release,
    add_file_set: usize,
    add_file: unsafe extern "system" fn(*mut c_void, *const u16, *const u16) -> i32,
    enum_files: usize,
    suspend: usize,
    resume: unsafe extern "system" fn(*mut c_void) -> i32,
    cancel: unsafe extern "system" fn(*mut c_void) -> i32,
    complete: usize,
    get_id: unsafe extern "system" fn(*mut c_void, *mut Guid) -> i32,
    get_type_to_set_display_name: [usize; 7],
    get_display_name: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32,
    description: [usize; 2],
    set_priority: unsafe extern "system" fn(*mut c_void, i32) -> i32,
}

/// 실패한 (단계, Win32 오류·HRESULT). 동적 적재 실패의 단계는 `load`다.
pub type Failed = (&'static str, i32);

const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;

type DnsQueryExFn =
    unsafe extern "system" fn(*const DnsQueryRequest, *mut DnsQueryResult, *mut c_void) -> i32;
type DnsFreeFn = unsafe extern "system" fn(*const c_void, i32);
type GetAdaptersAddressesFn =
    unsafe extern "system" fn(u32, u32, *mut c_void, *mut AdapterHead, *mut u32) -> u32;
type WinHttpOpenFn =
    unsafe extern "system" fn(*const u16, u32, *const u16, *const u16, u32) -> *mut c_void;
type GetProxyForUrlFn = unsafe extern "system" fn(
    *mut c_void,
    *const u16,
    *mut AutoProxyOptions,
    *mut ProxyInfo,
) -> i32;
type CloseHandleFn = unsafe extern "system" fn(*mut c_void) -> i32;
type CoInitializeExFn = unsafe extern "system" fn(*const c_void, u32) -> i32;
type CoUninitializeFn = unsafe extern "system" fn();
type CoCreateInstanceFn =
    unsafe extern "system" fn(*const Guid, *mut c_void, u32, *const Guid, *mut *mut c_void) -> i32;
type CoTaskMemFreeFn = unsafe extern "system" fn(*const c_void);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalFree(mem: *mut c_void) -> *mut c_void;
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}

/// System32의 dll을 적재하고 export 주소를 찾는다(모듈은 프로세스 끝까지 둔다). 실패는 (`load`, Win32 오류)다.
fn procs<const N: usize>(dll: &str, names: [&CStr; N]) -> Result<[*mut c_void; N], Failed> {
    let dll = wide(dll);
    // SAFETY: NUL로 끝나는 이름만 넘기고 System32에서만 찾는다.
    let module = unsafe { LoadLibraryExW(dll.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err(("load", last_error()));
    }
    let mut out = [null_mut(); N];
    for (slot, name) in out.iter_mut().zip(names) {
        // SAFETY: 적재된 모듈과 NUL로 끝나는 export 이름만 넘긴다.
        *slot = unsafe { GetProcAddress(module, name.as_ptr().cast()) };
        if slot.is_null() {
            return Err(("load", last_error()));
        }
    }
    Ok(out)
}

#[link(name = "ws2_32")]
unsafe extern "system" {
    fn socket(af: i32, kind: i32, protocol: i32) -> usize;
    fn setsockopt(s: usize, level: i32, name: i32, value: *const u8, len: i32) -> i32;
    fn bind(s: usize, addr: *const c_void, len: i32) -> i32;
    fn closesocket(s: usize) -> i32;
    fn WSAGetLastError() -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenSCManagerW(machine: *const u16, database: *const u16, access: u32) -> *mut c_void;
    fn OpenServiceW(manager: *mut c_void, name: *const u16, access: u32) -> *mut c_void;
    fn QueryServiceConfigW(service: *mut c_void, buf: *mut u8, size: u32, needed: *mut u32) -> i32;
    fn QueryServiceStatus(service: *mut c_void, status: *mut [u32; 7]) -> i32;
    fn QueryServiceConfig2W(
        service: *mut c_void,
        level: u32,
        buf: *mut u8,
        size: u32,
        needed: *mut u32,
    ) -> i32;
    fn CloseServiceHandle(handle: *mut c_void) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn last_error() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// `DnsQueryEx`(A, [`DNS_QUERY_MULTICAST_ONLY`]) 동기 호출 한 번. Ok는 그 상태(0이면 해석됐다, 받은 레코드는 바로
/// 놓는다)이고 Err는 dnsapi 적재 실패다.
pub fn mdns_query(name: &str) -> Result<i32, Failed> {
    let [query, free] = procs("dnsapi.dll", [c"DnsQueryEx", c"DnsFree"])?;
    // SAFETY: 같은 이름 export의 문서화된 서명이다.
    let (query, free) = unsafe {
        (
            std::mem::transmute::<*mut c_void, DnsQueryExFn>(query),
            std::mem::transmute::<*mut c_void, DnsFreeFn>(free),
        )
    };
    let name = wide(name);
    let request = DnsQueryRequest {
        version: DNS_QUERY_REQUEST_VERSION1,
        name: name.as_ptr(),
        query_type: DNS_TYPE_A,
        options: DNS_QUERY_MULTICAST_ONLY,
        servers: null_mut(),
        interface: 0,
        callback: null_mut(),
        context: null_mut(),
    };
    let mut result = DnsQueryResult {
        version: DNS_QUERY_RESULTS_VERSION1,
        status: 0,
        options: 0,
        records: null_mut(),
        reserved: null_mut(),
    };
    // SAFETY: 호출 동안 살아 있는 이름·요청·결과만 넘긴다. callback이 없으므로 동기 호출이며 취소 핸들은 쓰지 않는다.
    let status = unsafe { query(&request, &mut result, null_mut()) };
    if !result.records.is_null() {
        // SAFETY: DnsQueryEx가 돌려준 레코드 목록을 한 번만 놓는다.
        unsafe { free(result.records, DNS_FREE_RECORD_LIST) };
    }
    Ok(status)
}

/// 명시 PAC URL로 `WinHttpGetProxyForUrl`을 한 번 부른다(대상 URL은 127.0.0.1, 프로세스 밖 전용). Err는 (단계,
/// GetLastError)다.
pub fn pac_fetch(pac_url: &str) -> Result<(), Failed> {
    let [open, get, close] = procs(
        "winhttp.dll",
        [
            c"WinHttpOpen",
            c"WinHttpGetProxyForUrl",
            c"WinHttpCloseHandle",
        ],
    )?;
    // SAFETY: 같은 이름 export의 문서화된 서명이다.
    let (open, get, close) = unsafe {
        (
            std::mem::transmute::<*mut c_void, WinHttpOpenFn>(open),
            std::mem::transmute::<*mut c_void, GetProxyForUrlFn>(get),
            std::mem::transmute::<*mut c_void, CloseHandleFn>(close),
        )
    };
    let agent = wide("codemode-conformance");
    let target = wide("http://127.0.0.1/");
    let pac = wide(pac_url);
    // SAFETY: NUL로 끝나는 지역 문자열만 넘긴다. 받은 세션 핸들은 아래에서 닫는다.
    let session = unsafe {
        open(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            null(),
            null(),
            0,
        )
    };
    if session.is_null() {
        return Err(("open", last_error()));
    }
    let mut options = AutoProxyOptions {
        flags: WINHTTP_AUTOPROXY_CONFIG_URL | WINHTTP_AUTOPROXY_RUN_OUTPROCESS_ONLY,
        auto_detect_flags: 0,
        config_url: pac.as_ptr(),
        reserved: null_mut(),
        reserved2: 0,
        auto_logon: 0,
    };
    let mut info = ProxyInfo {
        access_type: 0,
        proxy: null_mut(),
        bypass: null_mut(),
    };
    // SAFETY: 유효한 세션과 호출 동안 살아 있는 지역 구조체만 넘긴다.
    let ok = unsafe { get(session, target.as_ptr(), &mut options, &mut info) };
    let result = if ok != 0 {
        Ok(())
    } else {
        Err(("getproxy", last_error()))
    };
    // SAFETY: 성공 때 WinHTTP가 GlobalAlloc으로 준 문자열과 세션 핸들을 한 번씩 놓는다.
    unsafe {
        for p in [info.proxy, info.bypass] {
            if !p.is_null() {
                GlobalFree(p.cast());
            }
        }
        close(session);
    }
    result
}

/// 이 스레드의 COM 초기화와 그 짝, 표시 이름을 놓는 함수.
struct Com {
    owns: bool,
    uninitialize: CoUninitializeFn,
    free: CoTaskMemFreeFn,
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.owns {
            // SAFETY: 이 값을 만든 스레드에서 성공한 CoInitializeEx와 짝을 맞춘다(Com은 스레드를 넘지 않는다).
            unsafe { (self.uninitialize)() };
        }
    }
}

/// COM(MTA)을 이 스레드에서 켜고 BITS 관리자를 연다. COM 함수는 combase에서 적재한다(ole32는 user32·gdi32를 정적으로
/// 끌어 온다). 실패는 (단계, Win32 오류·HRESULT)다.
fn bits_manager() -> Result<(*mut c_void, Com), Failed> {
    let [init, uninit, create, free] = procs(
        "combase.dll",
        [
            c"CoInitializeEx",
            c"CoUninitialize",
            c"CoCreateInstance",
            c"CoTaskMemFree",
        ],
    )?;
    // SAFETY: 같은 이름 export의 문서화된 서명이다.
    let (init, uninitialize, create, free) = unsafe {
        (
            std::mem::transmute::<*mut c_void, CoInitializeExFn>(init),
            std::mem::transmute::<*mut c_void, CoUninitializeFn>(uninit),
            std::mem::transmute::<*mut c_void, CoCreateInstanceFn>(create),
            std::mem::transmute::<*mut c_void, CoTaskMemFreeFn>(free),
        )
    };
    // SAFETY: 예약 인자는 null이다.
    let hr = unsafe { init(null(), COINIT_MULTITHREADED) };
    // 이미 다른 apartment로 초기화된 스레드(RPC_E_CHANGED_MODE)는 그대로 쓰고, 그 밖의 실패는 시도 전 실패다.
    if hr < 0 && hr != RPC_E_CHANGED_MODE {
        return Err(("coinit", hr));
    }
    let com = Com {
        owns: hr == 0 || hr == S_FALSE,
        uninitialize,
        free,
    };
    let mut manager = null_mut();
    // SAFETY: 고정 CLSID·IID와 지역 출력 포인터만 넘긴다.
    let hr = unsafe {
        create(
            &CLSID_BACKGROUND_COPY_MANAGER,
            null_mut(),
            CLSCTX_LOCAL_SERVER,
            &IID_IBACKGROUND_COPY_MANAGER,
            &mut manager,
        )
    };
    if hr < 0 || manager.is_null() {
        return Err(("cocreate", hr));
    }
    Ok((manager, com))
}

/// # Safety
/// p는 vtable 포인터를 가리키는 살아 있는 COM 객체이고 V는 그 vtable 앞부분과 같은 배치다.
unsafe fn vtbl<'a, V>(p: *mut c_void) -> &'a V {
    // SAFETY: 호출자가 보장한다.
    unsafe { &**(p as *const *const V) }
}

/// BITS 다운로드 작업 `name`(url → dest)을 만들어 foreground로 Resume하고, hold 동안 until()이 참이 될 때까지 기다린 뒤
/// 늘 Cancel한다. Ok는 Resume까지 성공했다는 뜻이다. Err는 실패한 (단계, Win32 오류·HRESULT)다.
pub fn bits_download(
    name: &str,
    url: &str,
    dest: &str,
    hold: Duration,
    until: &dyn Fn() -> bool,
) -> Result<(), Failed> {
    let (manager, _com) = bits_manager()?;
    let (name, url, dest) = (wide(name), wide(url), wide(dest));
    let mut job = null_mut();
    let mut id = Guid(0, 0, 0, [0; 8]);
    // SAFETY: 살아 있는 관리자와 지역 문자열·출력만 넘긴다.
    let mut result = match unsafe {
        (vtbl::<ManagerVtbl>(manager).create_job)(
            manager,
            name.as_ptr(),
            BG_JOB_TYPE_DOWNLOAD,
            &mut id,
            &mut job,
        )
    } {
        hr if hr < 0 || job.is_null() => Err(("createjob", hr)),
        _ => Ok(()),
    };
    if result.is_ok() {
        // SAFETY: CreateJob이 준 살아 있는 작업만 쓴다.
        let v = unsafe { vtbl::<JobVtbl>(job) };
        // SAFETY: 위와 같고, 문자열은 호출 동안 산다.
        let steps = unsafe {
            [
                ("addfile", (v.add_file)(job, url.as_ptr(), dest.as_ptr())),
                (
                    "priority",
                    (v.set_priority)(job, BG_JOB_PRIORITY_FOREGROUND),
                ),
                ("resume", (v.resume)(job)),
            ]
        };
        if let Some((step, hr)) = steps.iter().find(|(_, hr)| *hr < 0) {
            result = Err((*step, *hr));
        } else {
            let started = Instant::now();
            while started.elapsed() < hold && !until() {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        // SAFETY: 작업을 늘 취소하고 참조를 놓는다.
        unsafe {
            (v.cancel)(job);
            (v.release)(job);
        }
    }
    // SAFETY: 관리자 참조를 놓는다(COM 초기화의 짝은 Com이 맞춘다).
    unsafe { (vtbl::<ManagerVtbl>(manager).release)(manager) };
    result
}

/// 한 번에 보는 BITS 작업 상한. 넘으면 일부 목록으로 판정하지 않고 실패다.
const JOB_CAP: usize = 256;

/// 이 사용자가 열거할 수 있는 BITS 작업마다 f(작업, vtable, COM)를 부른다. 열거 실패·f 실패·[`JOB_CAP`] 초과는 일부
/// 목록이 아니라 실패다.
fn each_job(
    mut f: impl FnMut(*mut c_void, &JobVtbl, &Com) -> Result<(), Failed>,
) -> Result<(), Failed> {
    let (manager, com) = bits_manager()?;
    let mut jobs = null_mut();
    // SAFETY: 살아 있는 관리자와 지역 출력만 넘긴다. 플래그 0은 이 사용자의 작업이다.
    let hr = unsafe { (vtbl::<ManagerVtbl>(manager).enum_jobs)(manager, 0, &mut jobs) };
    let result = if hr < 0 || jobs.is_null() {
        Err(("enumjobs", hr))
    } else {
        let mut result = Err(("jobcap", JOB_CAP as i32));
        // 상한보다 하나 더 받아 보아 끝을 확인한다.
        for i in 0..=JOB_CAP {
            let (mut job, mut fetched) = (null_mut(), 0u32);
            // SAFETY: 살아 있는 열거자에서 하나씩 받는다.
            let hr = unsafe { (vtbl::<EnumVtbl>(jobs).next)(jobs, 1, &mut job, &mut fetched) };
            if hr < 0 {
                result = Err(("enumnext", hr));
                break;
            }
            if fetched == 0 || job.is_null() {
                result = Ok(());
                break;
            }
            // SAFETY: Next가 준 살아 있는 작업만 쓰고 참조를 놓는다. 상한을 넘은 작업은 쓰지 않고 놓는다.
            let step = unsafe {
                let v = vtbl::<JobVtbl>(job);
                let step = if i < JOB_CAP { f(job, v, &com) } else { Ok(()) };
                (v.release)(job);
                step
            };
            if let Err(e) = step {
                result = Err(e);
                break;
            }
        }
        // SAFETY: 열거자 참조를 놓는다.
        unsafe { (vtbl::<EnumVtbl>(jobs).release)(jobs) };
        result
    };
    // SAFETY: 관리자 참조를 놓는다(COM 초기화의 짝은 Com이 맞춘다).
    unsafe { (vtbl::<ManagerVtbl>(manager).release)(manager) };
    result
}

/// 이 사용자가 열거할 수 있는 BITS 작업 중 표시 이름이 name인 것의 수. cancel이면 Cancel에 성공한 것만 센다(실패한
/// 취소는 뒤의 재열거가 잡는다). 표시 이름을 읽지 못한 작업이 있으면 실패다.
pub fn bits_named(name: &str, cancel: bool) -> Result<usize, Failed> {
    let name = wide_trimmed(name);
    let mut count = 0;
    each_job(|job, v, com| {
        let mut display = null_mut();
        // SAFETY: 살아 있는 작업만 쓰고 표시 이름은 CoTaskMemFree로 놓는다.
        unsafe {
            let hr = (v.get_display_name)(job, &mut display);
            if hr < 0 || display.is_null() {
                return Err(("displayname", hr));
            }
            let len = (0..).take_while(|&i| *display.add(i) != 0).count();
            let same = std::slice::from_raw_parts(display, len) == &name[..];
            (com.free)(display.cast());
            if same && (!cancel || (v.cancel)(job) >= 0) {
                count += 1;
            }
        }
        Ok(())
    })?;
    Ok(count)
}

/// 이 사용자가 열거할 수 있는 BITS 작업 GUID 집합(plan §2-29 h: 전후 비교로 새로 남은 작업을 찾는다). GUID를 읽지
/// 못한 작업이 있으면 실패다.
pub fn bits_job_ids() -> Result<std::collections::BTreeSet<u128>, Failed> {
    let mut ids = std::collections::BTreeSet::new();
    each_job(|job, v, _| {
        let mut id = Guid(0, 0, 0, [0; 8]);
        // SAFETY: 살아 있는 작업과 지역 출력만 넘긴다.
        let hr = unsafe { (v.get_id)(job, &mut id) };
        if hr < 0 {
            return Err(("getid", hr));
        }
        ids.insert(
            u128::from(id.0) << 96
                | u128::from(id.1) << 80
                | u128::from(id.2) << 64
                | u128::from(u64::from_be_bytes(id.3)),
        );
        Ok(())
    })?;
    Ok(ids)
}

fn wide_trimmed(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// 고정 link-local multicast 그룹(plan §2-29 c: 224.0.0.254 TTL 1, ff02::114 hop limit 1)의 port로 multicast loopback을
/// 켠 채 데이터그램 하나를 보낸다.
pub fn multicast_send(v6: bool, port: u16, data: &[u8]) -> io::Result<()> {
    if v6 {
        let s = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0))?;
        s.set_multicast_loop_v6(true)?;
        set_multicast_hops_v6(&s, MCAST_HOPS)?;
        s.send_to(data, SocketAddrV6::new(NET_MCAST6, port, 0, 0))?;
    } else {
        let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        s.set_multicast_ttl_v4(MCAST_HOPS)?;
        s.set_multicast_loop_v4(true)?;
        s.send_to(data, (NET_MCAST4, port))?;
    }
    Ok(())
}

/// IPv6 multicast hop limit(std에 없는 IPV6_MULTICAST_HOPS).
pub fn set_multicast_hops_v6(s: &UdpSocket, hops: u32) -> io::Result<()> {
    let value = hops.to_ne_bytes();
    // SAFETY: 살아 있는 socket과 지역 4바이트 값만 넘긴다.
    let rc = unsafe {
        setsockopt(
            s.as_raw_socket() as usize,
            IPPROTO_IPV6,
            IPV6_MULTICAST_HOPS,
            value.as_ptr(),
            4,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        // SAFETY: 방금 실패한 WinSock 호출의 오류를 읽기만 한다.
        Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }))
    }
}

/// 0.0.0.0:port에 SO_REUSEADDR로 묶은 UDP socket(mDNS 5353처럼 다른 수신자와 나눠 쓰는 port, Host 수신기 전용).
pub fn shared_udp4(port: u16) -> io::Result<UdpSocket> {
    let addr = SockaddrIn {
        family: AF_INET as u16,
        port: port.to_be_bytes(),
        addr: [0; 4],
        zero: [0; 8],
    };
    shared_udp(AF_INET, (&raw const addr).cast(), size_of::<SockaddrIn>())
}

/// The IPv6 counterpart of [`shared_udp4`]: `[::]:port` with `SO_REUSEADDR` (IPv6 only, the Windows default), Host
/// receivers only.
pub fn shared_udp6(port: u16) -> io::Result<UdpSocket> {
    let addr = SockaddrIn6 {
        family: AF_INET6 as u16,
        port: port.to_be_bytes(),
        flowinfo: 0,
        addr: [0; 16],
        scope_id: 0,
    };
    shared_udp(AF_INET6, (&raw const addr).cast(), size_of::<SockaddrIn6>())
}

fn shared_udp(family: i32, addr: *const c_void, len: usize) -> io::Result<UdpSocket> {
    // std socket을 한 번 만들어 WinSock 초기화(WSAStartup)를 std에 맡긴다.
    drop(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?);
    // SAFETY: 고정 인자로 socket을 만든다.
    let s = unsafe { socket(family, SOCK_DGRAM, IPPROTO_UDP) };
    if s == INVALID_SOCKET {
        // SAFETY: 방금 실패한 WinSock 호출의 오류를 읽기만 한다.
        return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
    }
    let on = 1u32.to_ne_bytes();
    // SAFETY: The socket just made, a local value and the caller's live address of `len` bytes for this family.
    let ok = unsafe {
        setsockopt(s, SOL_SOCKET, SO_REUSEADDR, on.as_ptr(), 4) == 0
            && bind(s, addr, len as i32) == 0
    };
    if !ok {
        // SAFETY: 실패 오류를 읽고 이 socket을 닫는다.
        let e = unsafe { WSAGetLastError() };
        unsafe { closesocket(s) };
        return Err(io::Error::from_raw_os_error(e));
    }
    // SAFETY: 이 함수가 만든 유효한 socket의 소유권을 std로 넘긴다.
    Ok(unsafe { UdpSocket::from_raw_socket(s as RawSocket) })
}

/// Whether an adapter takes the mDNS receivers, as (IPv4, IPv6): it is up, multicast-capable and has the family enabled.
pub fn mdns_eligible(flags: u32, oper_status: u32) -> (bool, bool) {
    let ok = oper_status == IF_OPER_STATUS_UP && flags & IP_ADAPTER_NO_MULTICAST == 0;
    (
        ok && flags & IP_ADAPTER_IPV4_ENABLED != 0,
        ok && flags & IP_ADAPTER_IPV6_ENABLED != 0,
    )
}

/// The ip_mreq interface-index form of an IPv4 interface index: an address in 0.0.0.0/8 whose low 24 bits, in network
/// byte order, are the index. None for 0 or an index above 24 bits, which must never fall back to the default interface.
pub fn ipv4_index_addr(index: u32) -> Option<Ipv4Addr> {
    (1..=0x00FF_FFFF)
        .contains(&index)
        .then(|| Ipv4Addr::from(index))
}

/// Host only: the interface indexes for the mDNS receivers, as (IPv4 `IfIndex`es, IPv6 `Ipv6IfIndex`es) of the adapters
/// [`mdns_eligible`] accepts, from `GetAdaptersAddresses` (loaded dynamically). Err is the failed stage and its code.
pub fn mdns_interfaces() -> Result<(Vec<u32>, Vec<u32>), Failed> {
    let [get] = procs("iphlpapi.dll", [c"GetAdaptersAddresses"])?;
    // SAFETY: 같은 이름 export의 문서화된 서명이다.
    let get = unsafe { std::mem::transmute::<*mut c_void, GetAdaptersAddressesFn>(get) };
    let mut size: u32 = 16 * 1024;
    for _ in 0..4 {
        // u64 cells keep the list 8-byte aligned for its pointers.
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let head = buf.as_mut_ptr().cast::<AdapterHead>();
        // SAFETY: A writable buffer of at least `size` bytes and a live size cell; the address lists are skipped.
        let rc = unsafe { get(AF_UNSPEC, GAA_SKIP_LISTS, null_mut(), head, &mut size) };
        match rc {
            0 => {}
            ERROR_BUFFER_OVERFLOW => continue,
            ERROR_NO_DATA => return Ok((Vec::new(), Vec::new())),
            _ => return Err(("adapters", rc as i32)),
        }
        let (mut v4, mut v6) = (Vec::new(), Vec::new());
        let mut entry = head.cast_const();
        while !entry.is_null() {
            // SAFETY: A node of the list the call just wrote into `buf`, which outlives this loop.
            let a = unsafe { &*entry };
            if (a.length as usize) < size_of::<AdapterHead>() {
                return Err(("adapters", 0));
            }
            let (four, six) = mdns_eligible(a.flags, a.oper_status);
            if four {
                v4.push(a.if_index);
            }
            if six {
                v6.push(a.ipv6_if_index);
            }
            entry = a.next;
        }
        return Ok((v4, v6));
    }
    Err(("adapters", ERROR_BUFFER_OVERFLOW as i32))
}

/// 서비스 (시작 유형, 현재 상태, DelayedAutoStart)를 조회 권한으로만 읽는다. Err는 Win32 오류(예: 1060 없음)다.
pub fn service_state(name: &str) -> Result<(u32, u32, bool), i32> {
    let name = wide(name);
    // SAFETY: 로컬 SCM에 연결 권한만 요청한다.
    let scm = unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) };
    if scm.is_null() {
        return Err(last_error());
    }
    // SAFETY: 열린 SCM과 NUL로 끝나는 이름만 넘긴다.
    let service = unsafe {
        OpenServiceW(
            scm,
            name.as_ptr(),
            SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS,
        )
    };
    let result = if service.is_null() {
        Err(last_error())
    } else {
        // QUERY_SERVICE_CONFIGW는 문자열 포인터를 뒤에 붙여 돌려주므로 넉넉한 8바이트 정렬 버퍼를 쓴다.
        let mut buf = vec![0u64; 1024];
        let (mut needed, mut status, mut delayed) = (0u32, [0u32; 7], [0u32; 4]);
        // SAFETY: 크기를 알려 준 지역 버퍼와 출력만 넘긴다.
        let ok = unsafe {
            QueryServiceConfigW(
                service,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut needed,
            ) != 0
                && QueryServiceStatus(service, &mut status) != 0
                && QueryServiceConfig2W(
                    service,
                    SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
                    delayed.as_mut_ptr().cast(),
                    16,
                    &mut needed,
                ) != 0
        };
        // dwStartType은 QUERY_SERVICE_CONFIGW의 두 번째 u32, dwCurrentState는 SERVICE_STATUS의 두 번째 u32,
        // fDelayedAutostart는 SERVICE_DELAYED_AUTO_START_INFO의 첫 BOOL이다.
        let start = (buf[0] >> 32) as u32;
        let state = if ok {
            Ok((start, status[1], delayed[0] != 0))
        } else {
            Err(last_error())
        };
        // SAFETY: 연 서비스 핸들을 닫는다.
        unsafe { CloseServiceHandle(service) };
        state
    };
    // SAFETY: 연 SCM 핸들을 닫는다.
    unsafe { CloseServiceHandle(scm) };
    result
}
