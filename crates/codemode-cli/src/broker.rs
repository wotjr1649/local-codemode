//! Mock Broker 등록·인가(run-code-slice spec §4). 등록 파일 `.local/config/mock-broker.json`의 명시 허용 목록으로만
//! 인가하고, 컴파일된 카탈로그(서버 `mock`의 두 도구) 밖은 등록할 수 없다. 도구는 파일·네트워크·프로세스에 닿지 않는다.

use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::Duration;

use codemode_protocol::{CallOutcome, Json, parse};
use codemode_sandbox::Broker;

/// reparse point 자체를 연다(따라가지 않는다).
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
/// 등록 파일 크기 상한(관문 인정표와 같다).
const MAX_BYTES: u64 = 64 * 1024;

/// 컴파일된 카탈로그. `annotated`는 annotations `readOnlyHint:true`를 가진 echo와 같은 동작의 도구다. annotations는
/// 인가 입력이 아니므로 여기에 싣지 않는다.
pub const CATALOG: [(&str, &str); 2] = [("mock", "echo"), ("mock", "annotated")];

/// 실행 시작 때 한 번 읽어 고정한 허용 목록.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct Registration {
    allow: Vec<(String, String)>,
}

impl Registration {
    /// root는 실행 중인 codemode.exe의 canonical 경로에서만 정한다(`repo_root`). 파일이 없으면 빈 목록이다.
    /// 설정 디렉터리나 파일이 link·reparse·디렉터리면 거부한다.
    pub fn load(root: &Path) -> Result<Self, &'static str> {
        let config = root.join(r".local\config");
        match config.symlink_metadata() {
            Ok(meta) if plain(meta.file_attributes(), true) => {}
            Ok(_) => return Err("mock broker config path is a link or reparse point"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(_) => return Err("mock broker config path unreadable"),
        }
        let opened = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(config.join("mock-broker.json"));
        let mut file = match opened {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(_) => return Err("mock broker registration unreadable"),
        };
        let attributes = file
            .metadata()
            .map_err(|_| "mock broker registration unreadable")?
            .file_attributes();
        if !plain(attributes, false) {
            return Err("mock broker registration is a link, reparse point or directory");
        }
        let mut bytes = Vec::new();
        (&mut file)
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "mock broker registration unreadable")?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err("mock broker registration over 64 KiB");
        }
        Self::parse(&bytes)
    }

    /// `{"version":1,"allow":[{"server_id":…,"tool_id":…}]}`. 모르는 필드·중복·카탈로그 밖 항목은 거부한다.
    pub fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        const SCHEMA: &str = "mock broker registration schema";
        let root = parse(bytes).map_err(|_| "mock broker registration is not strict JSON")?;
        let [version, allow] = exact(&root, ["version", "allow"]).ok_or(SCHEMA)?;
        if *version != Json::Number("1".into()) {
            return Err("mock broker registration version");
        }
        let Json::Array(entries) = allow else {
            return Err(SCHEMA);
        };
        let mut found = Vec::new();
        for entry in entries {
            let [Json::String(server), Json::String(tool)] =
                exact(entry, ["server_id", "tool_id"]).ok_or(SCHEMA)?
            else {
                return Err(SCHEMA);
            };
            if !CATALOG.contains(&(server.as_str(), tool.as_str())) {
                return Err("mock broker registration names a tool outside the catalog");
            }
            let pair = (server.clone(), tool.clone());
            if found.contains(&pair) {
                return Err("mock broker registration has a duplicate entry");
            }
            found.push(pair);
        }
        Ok(Self { allow: found })
    }
}

/// 객체가 정확히 keys만 가지면 그 순서의 값.
fn exact<'a, const N: usize>(value: &'a Json, keys: [&str; N]) -> Option<[&'a Json; N]> {
    let Json::Object(pairs) = value else {
        return None;
    };
    if pairs.len() != N {
        return None;
    }
    let get = |key: &str| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v);
    let values: Vec<&Json> = keys.iter().map(|k| get(k)).collect::<Option<_>>()?;
    values.try_into().ok()
}

/// reparse가 아니고 기대한 종류(디렉터리 또는 파일)다.
fn plain(attributes: u32, directory: bool) -> bool {
    attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
        && (attributes & FILE_ATTRIBUTE_DIRECTORY != 0) == directory
}

/// spec §4 판정. 입력에 annotations·설명·도구 출력·Worker 표시가 없다. allow 항목이 없는 서버는 등록되지 않았다.
pub fn authorize(registration: &Registration, server_id: &str, tool_id: &str) -> bool {
    registration
        .allow
        .iter()
        .any(|(s, t)| s == server_id && t == tool_id)
}

/// echo·annotated: `{content:[{type:"text", text:<args JSON>}], structuredContent:args}`.
fn mock(arguments: &Json) -> CallOutcome {
    let text = arguments
        .to_bytes()
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_default();
    let block = Json::Object(vec![
        ("type".to_owned(), Json::String("text".to_owned())),
        ("text".to_owned(), Json::String(text)),
    ]);
    CallOutcome::Response(Json::Object(vec![
        ("content".to_owned(), Json::Array(vec![block])),
        ("structuredContent".to_owned(), arguments.clone()),
    ]))
}

pub struct MockBroker(pub Registration);

impl Broker for MockBroker {
    const FORWARDS: bool = false;

    fn authorize(&self, server_id: &str, tool_id: &str) -> bool {
        authorize(&self.0, server_id, tool_id)
    }

    fn dispatch(
        &mut self,
        _server_id: &str,
        _tool_id: &str,
        arguments: &Json,
        _remaining: Duration,
    ) -> Option<CallOutcome> {
        Some(mock(arguments))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg(text: &str) -> Result<Registration, &'static str> {
        Registration::parse(text.as_bytes())
    }

    #[test]
    fn registration_accepts_only_the_closed_schema_and_catalog() {
        let ok = reg(r#"{"version":1,"allow":[{"server_id":"mock","tool_id":"echo"}]}"#).unwrap();
        assert!(authorize(&ok, "mock", "echo"));
        assert_eq!(
            reg(r#"{"version":1,"allow":[]}"#),
            Ok(Registration::default())
        );
        for bad in [
            r#"{"version":2,"allow":[]}"#,
            r#"{"version":1}"#,
            r#"{"version":1,"allow":[],"extra":true}"#,
            r#"{"version":1,"allow":[{"server_id":"mock","tool_id":"echo","note":"x"}]}"#,
            r#"{"version":1,"allow":[{"server_id":"mock","tool_id":"echo"},{"server_id":"mock","tool_id":"echo"}]}"#,
            r#"{"version":1,"allow":[{"server_id":"other","tool_id":"echo"}]}"#,
            r#"{"version":1,"allow":[{"server_id":"mock","tool_id":"shell"}]}"#,
            r#"{"version":1,"allow":[{"server_id":"mock","tool_id":1}]}"#,
            r#"{"version":1,"version":1,"allow":[]}"#,
        ] {
            assert!(reg(bad).is_err(), "{bad}");
        }
    }

    /// 파일이 없을 때의 빈 목록과 allow 항목이 없는 서버는 모두 거부한다. 인가는 server_id·tool_id만 본다: 같은
    /// 도구를 annotations(readOnlyHint)나 도구 출력의 권한 문구가 넓히지 못한다.
    #[test]
    fn authorization_is_the_explicit_allow_list_only() {
        let empty = Registration::default();
        for (s, t) in CATALOG {
            assert!(!authorize(&empty, s, t));
        }
        let echo = reg(r#"{"version":1,"allow":[{"server_id":"mock","tool_id":"echo"}]}"#).unwrap();
        assert!(!authorize(&echo, "mock", "annotated"));
        assert!(!authorize(&echo, "other", "echo"));
        assert!(!authorize(&echo, "mock", "ECHO"));
        let broker = MockBroker(echo);
        assert!(broker.authorize("mock", "echo"));
    }

    /// m2-run-code spec R5: the `run-code` path has no discovery, so the reserved pairs behind tools.search and
    /// tools.describe can be neither registered nor authorized.
    #[test]
    fn mock_broker_denies_the_reserved_pairs() {
        for tool in ["search_tools", "get_tool_definition"] {
            let text = format!(
                r#"{{"version":1,"allow":[{{"server_id":"__codemode__","tool_id":"{tool}"}}]}}"#
            );
            assert!(reg(&text).is_err(), "{tool}");
            let all = reg(r#"{"version":1,"allow":[{"server_id":"mock","tool_id":"echo"},{"server_id":"mock","tool_id":"annotated"}]}"#).unwrap();
            assert!(!MockBroker(all).authorize("__codemode__", tool), "{tool}");
        }
    }

    #[test]
    fn link_reparse_and_wrong_kind_attributes_are_refused() {
        assert!(plain(0x0020, false));
        assert!(plain(FILE_ATTRIBUTE_DIRECTORY, true));
        assert!(!plain(0x0020 | FILE_ATTRIBUTE_REPARSE_POINT, false));
        assert!(!plain(
            FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT,
            true
        ));
        assert!(!plain(FILE_ATTRIBUTE_DIRECTORY, false));
        assert!(!plain(0x0020, true));
    }

    #[test]
    fn echo_returns_text_and_structured_arguments() {
        let args = parse(br#"{"a":[1,"b"]}"#).unwrap();
        let CallOutcome::Response(result) = mock(&args) else {
            panic!()
        };
        assert_eq!(
            result.to_bytes().unwrap(),
            br#"{"content":[{"type":"text","text":"{\"a\":[1,\"b\"]}"}],"structuredContent":{"a":[1,"b"]}}"#
        );
    }
}
