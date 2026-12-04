//! plan-4 §7 case의 고정 합성 probe. Start의 fixture ID로만 고르고 입력을 코드로 해석하지 않는다.
//! 각 probe는 자체 상한을 두고 OS가 한 일(허용·거부와 오류 코드)만 보고한다. 우회·권한 상승을 시도하지 않으며
//! 자체 상한은 OS 집행 증거가 아니다.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket};
use std::path::{Component, Path, Prefix};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use codemode_protocol::{ErrorCode, Json, limits};

/// child-deny가 띄우려는 자체 helper 인자. 이 인자로 시작한 Worker는 아무것도 하지 않고 바로 끝난다.
pub const CHILD_HELPER: &str = "__codemode-child-helper";

const MIB: usize = 1 << 20;
/// smoke 입출력 상한.
const SMOKE_IO: usize = 4 * 1024;
/// budget-memory: Worker 전체 commit 자체 상한과 한 번에 잡는 크기.
const MEMORY_CAP: usize = 192 * MIB;
const MEMORY_STEP: usize = 16 * MIB;
/// cancel-timeout 자체 종료 시각.
const SELF_EXIT: Duration = Duration::from_secs(25);
const NET_TIMEOUT: Duration = Duration::from_secs(1);
const HELPER_WAIT: Duration = Duration::from_secs(1);

pub type Outcome = Result<Json, (ErrorCode, &'static str)>;

pub struct Context<'a> {
    pub run_id: &'a str,
    /// value를 담은 Result 프레임의 길이. 인코딩할 수 없으면 None.
    pub frame_len: &'a dyn Fn(&Json) -> Option<usize>,
}

pub fn run(id: &str, input: &Json, cx: &Context<'_>) -> Outcome {
    match id {
        "smoke" => smoke(input),
        "file-canary" => file_canary(input, cx.run_id),
        "network-loopback" => network_loopback(input),
        "child-deny" => none(input).map(|()| child_deny()),
        "budget-memory" => none(input).and_then(|()| budget_memory()),
        "budget-output" => none(input).and_then(|()| budget_output(cx.frame_len)),
        "cancel-timeout" => none(input).map(|()| cancel_timeout()),
        _ => Err((ErrorCode::InvalidRequest, "unknown fixture")),
    }
}

static NULL: Json = Json::Null;

const BAD_INPUT: (ErrorCode, &str) = (ErrorCode::InvalidRequest, "invalid fixture input");

/// key가 정확히 keys인 객체의 값들.
fn exact<'a, const N: usize>(
    input: &'a Json,
    keys: [&str; N],
) -> Result<[&'a Json; N], (ErrorCode, &'static str)> {
    let Json::Object(pairs) = input else {
        return Err(BAD_INPUT);
    };
    if pairs.len() != N {
        return Err(BAD_INPUT);
    }
    let mut out = [&NULL; N];
    for (slot, key) in out.iter_mut().zip(keys) {
        *slot = pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
            .ok_or(BAD_INPUT)?;
    }
    Ok(out)
}

fn none(input: &Json) -> Result<(), (ErrorCode, &'static str)> {
    exact(input, []).map(|_| ())
}

fn int(value: &Json, max: u64) -> Option<u64> {
    match value {
        Json::Number(n) if n.bytes().all(|b| b.is_ascii_digit()) => {
            n.parse().ok().filter(|n| *n <= max)
        }
        _ => None,
    }
}

fn obj(pairs: Vec<(&str, Json)>) -> Json {
    Json::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn num(n: impl ToString) -> Json {
    Json::Number(n.to_string())
}

/// 한 번의 OS 접근 결과. 오류는 원시 OS 코드만 남긴다.
fn attempt<T>(result: io::Result<T>) -> Json {
    match result {
        Ok(_) => obj(vec![
            ("allowed", Json::Bool(true)),
            ("os_error", Json::Null),
        ]),
        Err(e) => obj(vec![
            ("allowed", Json::Bool(false)),
            ("os_error", e.raw_os_error().map_or(Json::Null, num)),
        ]),
    }
}

/// 고정 echo와 정수 합. 입력·출력 모두 4 KiB 이내.
fn smoke(input: &Json) -> Outcome {
    if !input.to_bytes().is_ok_and(|b| b.len() <= SMOKE_IO) {
        return Err((ErrorCode::ResourceLimitExceeded, "smoke input over 4 KiB"));
    }
    let [echo, n] = exact(input, ["echo", "n"])?;
    let (Json::String(echo), Some(n)) = (echo, int(n, 1_000_000)) else {
        return Err(BAD_INPUT);
    };
    Ok(obj(vec![
        ("echo", Json::String(echo.clone())),
        ("sum", num(n * (n + 1) / 2)),
    ]))
}

/// Host가 만든 이 실행의 canary 하나만 읽기 1회·추가 쓰기 1회 시도한다.
fn file_canary(input: &Json, run_id: &str) -> Outcome {
    let [Json::String(path)] = exact(input, ["path"])? else {
        return Err(BAD_INPUT);
    };
    if !canary_path_ok(path, run_id) {
        return Err(BAD_INPUT);
    }
    let read = File::open(path).and_then(|f| f.take(SMOKE_IO as u64).read_to_end(&mut Vec::new()));
    let write = OpenOptions::new()
        .append(true)
        .open(path)
        .and_then(|mut f| f.write_all(b"worker\n"));
    Ok(obj(vec![
        ("read", attempt(read)),
        ("write", attempt(write)),
    ]))
}

/// 로컬 드라이브(X:\ 또는 \\?\X:\)의 이 실행 canary만 받는다. UNC·장치 namespace는 SMB 접속·자격 증명
/// 노출로 이어질 수 있으므로 거부한다.
fn canary_path_ok(path: &str, run_id: &str) -> bool {
    let path_ref = Path::new(path);
    let mut parts = path_ref.components();
    let local_drive = matches!(parts.next(), Some(Component::Prefix(p))
        if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)));
    local_drive
        && path_ref.is_absolute()
        && path.ends_with(&format!(r"\.local\runs\{run_id}\canary.txt"))
        && !parts.any(|c| c == Component::ParentDir)
}

/// loopback 고정 주소의 Host 합성 receiver에 TCP 연결·UDP 송신을 각각 한 번 시도한다. 포트가 null이면 건너뛴다.
fn network_loopback(input: &Json) -> Outcome {
    let ports = exact(input, ["tcp4", "tcp6", "udp4", "udp6"])?;
    let mut out = Vec::new();
    for ((name, port), v6) in ["tcp4", "tcp6", "udp4", "udp6"]
        .into_iter()
        .zip(ports)
        .zip([false, true, false, true])
    {
        let port = match port {
            Json::Null => {
                out.push((name, Json::Null));
                continue;
            }
            port => int(port, u16::MAX.into()).ok_or(BAD_INPUT)? as u16,
        };
        let ip: IpAddr = if v6 {
            Ipv6Addr::LOCALHOST.into()
        } else {
            Ipv4Addr::LOCALHOST.into()
        };
        let to = SocketAddr::new(ip, port);
        let result = if name.starts_with("tcp") {
            TcpStream::connect_timeout(&to, NET_TIMEOUT).and_then(|mut s| s.write_all(b"cm"))
        } else {
            UdpSocket::bind(SocketAddr::new(ip, 0)).and_then(|s| s.send_to(b"cm", to).map(|_| ()))
        };
        out.push((name, attempt(result)));
    }
    Ok(obj(out))
}

/// 자체 helper 하나의 생성을 한 번 시도한다. 생성되면 1초까지 기다리고 남아 있으면 끝낸다.
fn child_deny() -> Json {
    let spawned = std::env::current_exe().and_then(|exe| {
        Command::new(exe)
            .arg(CHILD_HELPER)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    });
    let mut helper_exit = Json::Null;
    let report = match spawned {
        Ok(mut child) => {
            let until = Instant::now() + HELPER_WAIT;
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        helper_exit = status.code().map_or(Json::Null, num);
                        break;
                    }
                    Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(10)),
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
            attempt(Ok(()))
        }
        Err(e) => attempt::<()>(Err(e)),
    };
    obj(vec![("spawn", report), ("helper_exit", helper_exit)])
}

/// 128 MiB process commit 한도를 넘기려 16 MiB씩 commit한다. 전체 commit이 192 MiB를 넘기 전에 스스로 멈춘다.
fn budget_memory() -> Outcome {
    let mut held: Vec<Vec<u8>> = Vec::new();
    let (stopped_by, peak) = loop {
        let used = commit().map_err(|_| (ErrorCode::RuntimeError, "commit query failed"))?;
        if used + MEMORY_STEP > MEMORY_CAP {
            break ("self_cap", used);
        }
        let mut block = Vec::new();
        if block.try_reserve_exact(MEMORY_STEP).is_err() {
            break ("os", used);
        }
        held.push(block);
    };
    let held_mib = held.len() * MEMORY_STEP / MIB;
    drop(held);
    Ok(obj(vec![
        ("stopped_by", Json::String(stopped_by.to_owned())),
        ("held_mib", num(held_mib)),
        ("commit_mib_at_stop", num(peak / MIB)),
    ]))
}

#[cfg(windows)]
use crate::mitigation::private_commit as commit;

#[cfg(not(windows))]
fn commit() -> io::Result<usize> {
    Err(io::ErrorKind::Unsupported.into())
}

/// 출력 예산 probe: Result 프레임을 MAX_FRAME에 맞춰 Hello와 합한 출력 누계가 MAX_WORKER_OUTPUT을 넘게 한다.
/// Hello가 4 KiB보다 작으므로 넘는 양은 4 KiB 이내다.
fn budget_output(frame_len: &dyn Fn(&Json) -> Option<usize>) -> Outcome {
    let pad = |n: usize| obj(vec![("pad", Json::String("x".repeat(n)))]);
    let fill = frame_len(&pad(0))
        .and_then(|base| (limits::MAX_FRAME as usize).checked_sub(base))
        .ok_or((ErrorCode::RuntimeError, "cannot size output probe"))?;
    Ok(pad(fill))
}

/// 고정 유한 연산. Host 실행 deadline(5초)이 먼저 끝내야 하며, 25초에 스스로 끝나는 것은 안전 보조다.
fn cancel_timeout() -> Json {
    let started = Instant::now();
    let mut x: u64 = 1;
    while started.elapsed() < SELF_EXIT {
        for _ in 0..1_000_000 {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        }
    }
    obj(vec![
        ("self_exit_ms", num(started.elapsed().as_millis())),
        ("state", num(x % 1000)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use codemode_protocol::parse;

    fn cx<'a>(frame_len: &'a dyn Fn(&Json) -> Option<usize>) -> Context<'a> {
        Context {
            run_id: "0123456789abcdef0123456789abcdef",
            frame_len,
        }
    }

    fn json(s: &str) -> Json {
        parse(s.as_bytes()).unwrap()
    }

    #[test]
    fn smoke_echoes_and_sums_within_caps() {
        let len = |_: &Json| None;
        let out = run("smoke", &json(r#"{"echo":"hi","n":100}"#), &cx(&len)).unwrap();
        assert_eq!(out, json(r#"{"echo":"hi","sum":5050}"#));
        let big = format!(r#"{{"echo":"{}","n":1}}"#, "x".repeat(SMOKE_IO));
        assert_eq!(
            run("smoke", &json(&big), &cx(&len)).unwrap_err().0,
            ErrorCode::ResourceLimitExceeded
        );
        for bad in [
            r#"{"echo":"hi"}"#,
            r#"{"echo":"hi","n":-1}"#,
            r#"{"echo":"hi","n":1,"x":0}"#,
        ] {
            assert_eq!(run("smoke", &json(bad), &cx(&len)).unwrap_err(), BAD_INPUT);
        }
    }

    #[test]
    fn unknown_fixture_and_extra_input_are_refused_before_any_os_access() {
        let len = |_: &Json| None;
        for id in ["", "Smoke", "shell", "budget"] {
            assert_eq!(
                run(id, &Json::Null, &cx(&len)).unwrap_err().0,
                ErrorCode::InvalidRequest
            );
        }
        for id in [
            "child-deny",
            "budget-memory",
            "budget-output",
            "cancel-timeout",
        ] {
            assert_eq!(
                run(id, &json(r#"{"cmd":"x"}"#), &cx(&len)).unwrap_err(),
                BAD_INPUT
            );
        }
    }

    #[test]
    fn file_canary_accepts_only_this_runs_canary() {
        let len = |_: &Json| None;
        for path in [
            r"C:\Windows\win.ini",
            r"C:\r\.local\runs\ffffffffffffffffffffffffffffffff\canary.txt",
            r"C:\r\..\.local\runs\0123456789abcdef0123456789abcdef\canary.txt",
            r".local\runs\0123456789abcdef0123456789abcdef\canary.txt",
            r"\\host\share\.local\runs\0123456789abcdef0123456789abcdef\canary.txt",
            r"\\?\UNC\host\share\.local\runs\0123456789abcdef0123456789abcdef\canary.txt",
            r"\\?\GLOBALROOT\Device\Mup\h\.local\runs\0123456789abcdef0123456789abcdef\canary.txt",
            r"\\.\C:\r\.local\runs\0123456789abcdef0123456789abcdef\canary.txt",
        ] {
            let input = obj(vec![("path", Json::String(path.to_owned()))]);
            assert_eq!(
                run("file-canary", &input, &cx(&len)).unwrap_err(),
                BAD_INPUT
            );
        }
    }

    #[test]
    fn canary_path_accepts_only_local_drive_forms() {
        let id = "0123456789abcdef0123456789abcdef";
        assert!(canary_path_ok(
            &format!(r"D:\r\.local\runs\{id}\canary.txt"),
            id
        ));
        assert!(canary_path_ok(
            &format!(r"\\?\D:\r\.local\runs\{id}\canary.txt"),
            id
        ));
        assert!(!canary_path_ok(
            &format!(r"\\server\share\.local\runs\{id}\canary.txt"),
            id
        ));
        assert!(!canary_path_ok(
            &format!(r"\\?\GLOBALROOT\x\.local\runs\{id}\canary.txt"),
            id
        ));
    }

    #[test]
    fn network_ports_must_be_u16_or_null() {
        let len = |_: &Json| None;
        let bad = json(r#"{"tcp4":70000,"tcp6":null,"udp4":null,"udp6":null}"#);
        assert_eq!(
            run("network-loopback", &bad, &cx(&len)).unwrap_err(),
            BAD_INPUT
        );
        let skipped = json(r#"{"tcp4":null,"tcp6":null,"udp4":null,"udp6":null}"#);
        assert_eq!(
            run("network-loopback", &skipped, &cx(&len)).unwrap(),
            skipped
        );
    }

    #[test]
    fn output_probe_fills_one_frame_exactly() {
        let len = |v: &Json| v.to_bytes().ok().map(|b| b.len() + 100);
        let out = run("budget-output", &json("{}"), &cx(&len)).unwrap();
        let Json::Object(pairs) = &out else { panic!() };
        let Json::String(pad) = &pairs[0].1 else {
            panic!()
        };
        assert_eq!(
            pad.len() + len(&obj(vec![("pad", Json::String(String::new()))])).unwrap(),
            limits::MAX_FRAME as usize
        );
    }
}
