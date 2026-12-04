//! 최대 크기(1 MiB) 프레임을 파싱했을 때 결과 트리가 Host 힙을 입력의 몇 배까지 차지하는지 잰다.
//! 워크스페이스가 unsafe를 금지하므로 할당기를 감싸지 않고, 결과 트리의 실제 capacity를 합산한다.
//! 할당기 자체 오버헤드, 파서의 일시 버퍼(객체별 중복 key 집합), decode의 사본은 포함하지 않는다.
//! decode 최고치는 대략 이 값의 두 배이고 작은 할당이 많을수록 실제 힙은 더 크다.
//! 아래 상한은 회귀를 잡기 위한 관측값 기반 경계이며 제품 한도가 아니다.

use std::mem::size_of;

use codemode_protocol::limits::MAX_FRAME;
use codemode_protocol::{Json, parse};

/// 트리가 보유한 힙 바이트(반복문으로 계산).
fn retained(root: &Json) -> usize {
    let mut total = 0;
    let mut stack = vec![root];
    while let Some(value) = stack.pop() {
        match value {
            Json::Number(text) | Json::String(text) => total += text.capacity(),
            Json::Array(items) => {
                total += items.capacity() * size_of::<Json>();
                stack.extend(items.iter());
            }
            Json::Object(pairs) => {
                total += pairs.capacity() * size_of::<(String, Json)>();
                for (key, child) in pairs {
                    total += key.capacity();
                    stack.push(child);
                }
            }
            Json::Null | Json::Bool(_) => {}
        }
    }
    total
}

/// 본문이 limit 바이트를 넘지 않을 때까지 item을 반복한 JSON 배열.
fn array_of(item: &str, limit: usize) -> String {
    let n = (limit - 2) / (item.len() + 1);
    format!("[{}]", vec![item; n].join(","))
}

#[test]
fn max_frame_retained_amplification_is_bounded() {
    let limit = MAX_FRAME as usize;
    let mut keys = Vec::new();
    let mut used = 2;
    for i in 0.. {
        let item = format!(r#""k{i}":0"#);
        used += item.len() + 1;
        if used > limit {
            break;
        }
        keys.push(item);
    }
    let cases = [
        ("numbers", array_of("0", limit)),
        ("empty arrays", array_of("[]", limit)),
        ("empty objects", array_of("{}", limit)),
        ("empty strings", array_of(r#""""#, limit)),
        ("object keys", format!("{{{}}}", keys.join(","))),
        ("long string", format!(r#""{}""#, "a".repeat(limit - 2))),
        ("one-item arrays", array_of("[0]", limit)),
        ("one-key objects", array_of(r#"{"":0}"#, limit)),
        (
            "depth-31 chains",
            array_of(&format!("{}0{}", "[".repeat(30), "]".repeat(30)), limit),
        ),
    ];
    let mut worst = 0.0f64;
    for (name, text) in &cases {
        assert!(text.len() <= limit, "{name}");
        let bytes = retained(&parse(text.as_bytes()).unwrap());
        let ratio = bytes as f64 / text.len() as f64;
        worst = worst.max(ratio);
        println!(
            "{name:>14}: input {:>7} B, retained {:>9} B, x{ratio:.1}",
            text.len(),
            bytes
        );
    }
    println!(
        "size_of::<Json>() = {} B, worst x{worst:.1}",
        size_of::<Json>()
    );
    assert!(
        worst < 24.0,
        "amplification x{worst:.1} exceeds the regression bound"
    );
}
