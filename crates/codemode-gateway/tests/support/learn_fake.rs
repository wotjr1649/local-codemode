//! The fake Learn server of the synthetic M4 tests (m4-learn-readonly spec L12): scripted behaviors behind the
//! connector seam of `remote.rs`, over in-memory streams only. No socket is bound and nothing leaves the process.
//!
//! One scripted [`Step`] is consumed per dial, in order; a dial with no step left is refused. The fake keeps its own
//! request and connection log on the server side of the streams, so assertions never rest on the Gateway's counters.
//! Replies are composed from the golden vectors under `tests/vectors/learn/`: a head (`head/`) and a body
//! (`rpc/` or `sse/`). Two placeholders are filled when a reply is sent: `"@id"` (with its quotes) becomes the
//! JSON id of the request being answered, and `@len` in a head becomes the byte length of the body. `"@origin"`
//! becomes the Gateway's origin `_meta` key, so a forged one needs no copy of it. Nothing else is rewritten.
//!
//! Every vector read goes through [`vector`], which first verifies the whole directory once per process against the
//! owner-approved SHA-256 table below and panics on any mismatch, missing or unlisted file.

use std::future::pending;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use codemode_gateway::downstream::Launch;
use codemode_gateway::remote::{Connector, Stream};
use codemode_gateway::result::ORIGIN_KEY;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio::time::sleep;

/// The owner-approved vectors (stage 3a, 48 files, README.md included) and the SHA-256 of each.
const APPROVED: [(&str, &str); 48] = [
    (
        "README.md",
        "0e97d7d435055f42370108fc9a02dd4ce4b28ff4722da79e61a7e62e89170434",
    ),
    (
        "head/html-200.http",
        "dca0ed29269722575e80f9506c08b28ed4bf308c74642fa118223375400afae5",
    ),
    (
        "head/json-200-gzip.http",
        "5365565cd9a921ba9f908ec6921655de4e9ee4d23329269053203cf5dde96388",
    ),
    (
        "head/json-200-set-cookie.http",
        "d8c4050f5bfff0581e8a76d031e69f00f61874727e6e3a087e2ce8d89dea3e3c",
    ),
    (
        "head/json-200.http",
        "3f02ab14eabe236735f0e9ccb86f6fec5161d4bf554ff6f3afb541e3f7c94171",
    ),
    (
        "head/json-400.http",
        "6e798b1ac83ca6c968ee214a8deabe74c2e29caa7afa52d71de5e59dcd34229d",
    ),
    (
        "head/json-500-canary.http",
        "fc8fe4fd7f24a4c45d1f53ff34cd84940715dbb7838e5ac1ed8489347c3037bc",
    ),
    (
        "head/sse-200.http",
        "afaee328dedad7fbe84422a436ee75227c7cca20a33e3914999b5058050389fa",
    ),
    (
        "head/status-301.http",
        "21abc221241151e7654931c02371b501c19084a6ee31946450165bb0c8e3e022",
    ),
    (
        "head/status-307.http",
        "67120580d587cc6861668a108f04371ec9ae9e6c9bf7fcfd1e0daf571c27e317",
    ),
    (
        "head/status-308.http",
        "6a3adf7119a792ee00c8fd764b6350046e58a1e752801d02c8f606b128126346",
    ),
    (
        "head/status-401.http",
        "d0848aa203daa297f20015cada614c94116df5d4ba26db76aae376e97f4930fd",
    ),
    (
        "head/status-404.http",
        "c8d9b907227fc110f63fd3c155030f11b1ad20a3ae434d3f2c72c5de5f9dfb94",
    ),
    (
        "head/status-429.http",
        "df63ae3f85075c25445e8a6f73f2608147fef04b9c9778fb0f2e50f96de5ce44",
    ),
    (
        "head/status-503-retry-after.http",
        "9725ecd98944fa2a73197bafaae59a6742f258ae6bd494882826c94af9a3b295",
    ),
    (
        "request/1-discover.http",
        "1655cb68bf50928913a1cacb14a0b3b8af132dd4a7d3aa1e714b582a2e0324ff",
    ),
    (
        "request/2-list.http",
        "a5726aa45497bb002dce3250b7fdf60fcd93e080c4259793e7444b83763e643a",
    ),
    (
        "request/3-search.http",
        "1dec3d94e370e86a65c3aef1f6792ff4424cc8963091243a5fd18a0b876f66d0",
    ),
    (
        "request/4-fetch-byte.http",
        "2f25e8a9c1b6447e06eb5f12389cddd4ee1ea0ba22e63d3e8fac0dd1a22efd81",
    ),
    (
        "request/5-fetch-int16.http",
        "60a5654ffcf9b002664778417a5db1c0e7a71bac221c04c16fecf6824edd1f52",
    ),
    (
        "request/6-fetch-uint16.http",
        "da21c72ddf22d73076b04a19923695a6a340af6014b75e48b0c7d19dfaeb6eb1",
    ),
    (
        "rpc/call-forged-origin.json",
        "6e8af50e3ccafd8d8c80d4f0db3b3916109ca8ad8f82a79c4ba7e3e362584d3a",
    ),
    (
        "rpc/call-input-required.json",
        "936ac41be6dfd76724b663caca6ab62b63caf7f1b98caf40a8a4a248cd4077c6",
    ),
    (
        "rpc/call-is-error.json",
        "e765c71f11582a85f510bd4214254176b325c0c69768a605ef157fd3cf468121",
    ),
    (
        "rpc/call-structured.json",
        "a6e6b19d1811df17180ad62594da75b1e32fac33249bb32ba59d9b669df27770",
    ),
    (
        "rpc/call-task.json",
        "70d6f7414c83455ff50709a21169400f614f2c78228ffc0be36b89cd51818ba9",
    ),
    (
        "rpc/call-text-pretty.json",
        "70597b35377d05fd74400c6d63ca45605973b5a9e98d577fdb0c55a7bd08074f",
    ),
    (
        "rpc/call-text.json",
        "2803bbbb47d70d966ab07bf521afe460673045acf9fbf54be6eac84efeb5b941",
    ),
    (
        "rpc/call-urls.json",
        "275b042168f659c7abd2c57a857989a02024265566516c37868e329b2a6a455f",
    ),
    (
        "rpc/discover-ok.json",
        "1a9cfecfba7afe119c80d6a1e5d6cf151f512144fcbe235223b1f31e2d6a81b5",
    ),
    (
        "rpc/discover-other-revision.json",
        "96dc75d34ab1b451ad21d13bccadfc1e1350fdd0a8a95a08c83620b798e67e66",
    ),
    (
        "rpc/error-call.json",
        "c5d4e06aa9abdedb4ebda4d82e964635a219de0b951d4df725268fcc1fb862dc",
    ),
    (
        "rpc/error-canary.json",
        "1100a66a095d122435914773f20ccfd13222858eece985167ca39bcf6982c470",
    ),
    (
        "rpc/error-header-mismatch.json",
        "5c565eff15e04186a53eb44ba0ed86efe3a20f8c6ec501f540299072c591ab68",
    ),
    (
        "rpc/error-method-not-found.json",
        "b1cbe55185d67a2042d699c374b5ab6fbcbbba72103337ed2f83380b3b896adf",
    ),
    (
        "rpc/error-unsupported-version.json",
        "8f81d149838b2cfc918ded1c9d43aad77f47dfa519bfe59a8d299180c8ce5601",
    ),
    (
        "rpc/notification-list-changed.json",
        "2c1b62ff53c80ed410b54456808e3341c670d002f698c382bfc2cc0ca9f3affd",
    ),
    (
        "rpc/notification-message.json",
        "021d20002ba481b158755d86e68289adb8be7e2b21cca31215dd66e52346618d",
    ),
    (
        "rpc/tools-list-duplicate.json",
        "bbf82d2df302cd35d2b1905667988fdea54e64f8d4fca98be86c2a3d5fc92630",
    ),
    (
        "rpc/tools-list-hostile.json",
        "159afbd50470ad639c5d0c036d8aedd943a81c21165330476125608e206d2ddd",
    ),
    (
        "rpc/tools-list-missing.json",
        "6346b7ee0a6a5343629da6245141f584cd19347636b4732e922f11debaba33fd",
    ),
    (
        "rpc/tools-list-not-object.json",
        "738c55101b389e0893c883f9f6fdc60bf5c0b81b7ae377951637de9d426082bb",
    ),
    (
        "rpc/tools-list-x-mcp-header.json",
        "818c2999fe2e6af16541c29795c9b5892cd64e3688a46ad7637d384ef7bc9101",
    ),
    (
        "rpc/tools-list.json",
        "ab811b3e8f15a7f82baac8721d991a5950dfa04c21c9c8448b91a39bd5b20dd0",
    ),
    (
        "sse/list-changed-then-reply.txt",
        "53b19c95264f5a3b69f9be6f6116d0cd9173f6736d2fd4d58b0c4210425f9081",
    ),
    (
        "sse/notification-then-reply.txt",
        "57753cb45fdcdf6e4343d9aa2a4ff9affffe0b8fc924d4f88225b97377649510",
    ),
    (
        "sse/reply-over-several-data-lines.txt",
        "fc696c2abc23430561239c92728e81f80d62977d7880dd277a3a51e91a9b0e4e",
    ),
    (
        "sse/server-request-then-reply.txt",
        "a8b9b36925a658bcba974166a2f219f4640fa3e2c706ad4556512d2d65d27219",
    ),
];

pub fn sha256(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 64];
        for (word, bytes) in w.iter_mut().zip(block.chunks(4)) {
            *word = u32::from_be_bytes(bytes.try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut v = h;
        for (k, wi) in K.iter().zip(w) {
            let [a, b, c, d, e, f, g, hh] = v;
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(*k)
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
            v = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (x, y) in h.iter_mut().zip(v) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

/// Every file under `dir`, as a path relative to `base` with `/` separators.
fn walk(base: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("vector directory") {
        let path = entry.expect("vector entry").path();
        if path.is_dir() {
            walk(base, &path, out);
        } else {
            let rel = path.strip_prefix(base).unwrap().to_string_lossy();
            out.push(rel.replace('\\', "/"));
        }
    }
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/learn")
}

/// Checks the whole vector directory against [`APPROVED`] once: a changed, missing or unlisted file panics.
fn verify() {
    static CHECKED: OnceLock<()> = OnceLock::new();
    CHECKED.get_or_init(|| {
        let base = root();
        let mut found = Vec::new();
        walk(&base, &base, &mut found);
        found.sort();
        let listed: Vec<&str> = APPROVED.iter().map(|(f, _)| *f).collect();
        let mut sorted = listed.clone();
        sorted.sort_unstable();
        assert_eq!(
            found, sorted,
            "the vector directory is not the approved set"
        );
        for (file, hash) in APPROVED {
            let bytes =
                std::fs::read(base.join(file)).unwrap_or_else(|e| panic!("vector {file}: {e}"));
            assert_eq!(
                sha256(&bytes),
                hash,
                "vector {file} differs from its approved hash"
            );
        }
    });
}

/// The bytes of one vector file, by path under `tests/vectors/learn/`, after the directory check.
pub fn vector(rel: &str) -> Vec<u8> {
    verify();
    assert!(
        APPROVED.iter().any(|(f, _)| *f == rel),
        "{rel} is not an approved vector"
    );
    std::fs::read(root().join(rel)).unwrap_or_else(|e| panic!("vector {rel}: {e}"))
}

/// A reply from a head vector and a body vector, the body's `"@id"` filled with the request's own id.
pub fn render(head: &[u8], body: &[u8], id: &Value) -> Vec<u8> {
    let text = |b: &[u8]| String::from_utf8(b.to_vec()).expect("vectors are UTF-8");
    let origin = Value::String(ORIGIN_KEY.to_owned()).to_string();
    let body = text(body)
        .replace("\"@id\"", &id.to_string())
        .replace("\"@origin\"", &origin);
    let head = text(head).replace("@len", &body.len().to_string());
    let mut out = head.into_bytes();
    out.extend_from_slice(body.as_bytes());
    out
}

/// Builds the bytes of a reply from the request's JSON body.
pub type Build = Box<dyn FnOnce(&Value) -> Vec<u8> + Send>;

/// What the fake does with one connection.
pub enum Step {
    /// Reads the whole request, writes these bytes, closes.
    Raw(Vec<u8>),
    /// Reads the whole request and answers with the bytes built from its JSON body (its `id` is in there).
    Answer(Build),
    /// Reads the whole request, writes these bytes, then holds the connection until the client drops it.
    Hold(Vec<u8>),
    /// Reads the whole request, writes one byte per gap, then holds the connection until the client drops it.
    Drip(Vec<u8>, Duration),
    /// Reads the whole request and closes with nothing (the client reads EOF at once).
    Close,
    /// Reads the whole request, writes the head, then `chunk` again and again until the client lets go.
    Flood(Vec<u8>, Vec<u8>),
    /// The dial fails with this message (a connector error the Gateway must never repeat).
    Refuse(String),
    /// The dial never completes: the request ends only at its deadline or abort.
    DialNever,
}

/// A reply of a head vector and a body vector (`head/..`, `rpc/..` or `sse/..`), under the request's own id.
pub fn reply(head: &str, body: &str) -> Step {
    let (head, body) = (vector(head), vector(body));
    Step::Answer(Box::new(move |req| render(&head, &body, &req["id"])))
}

/// The same under a foreign id.
pub fn reply_with_id(head: &str, body: &str, id: Value) -> Step {
    let (head, body) = (vector(head), vector(body));
    Step::Answer(Box::new(move |_| render(&head, &body, &id)))
}

/// A reply that is its head alone (the `status-*` vectors carry `Content-Length: 0`).
pub fn bare(head: &str) -> Step {
    Step::Raw(vector(head))
}

/// A status line and headers, ending the head. Built here for the framings no vector holds (padding, chunking).
pub fn head_of(status: &str, headers: &[&str]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\n");
    for h in headers {
        out.push_str(h);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    out.into_bytes()
}

/// `body` as chunked transfer coding in chunks of at most `size` bytes, ending with the last chunk.
pub fn chunked(body: &[u8], size: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for piece in body.chunks(size) {
        out.extend_from_slice(format!("{:x}\r\n", piece.len()).as_bytes());
        out.extend_from_slice(piece);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"0\r\n\r\n");
    out
}

/// One connection as the fake saw it.
#[derive(Clone, Debug, Default)]
pub struct Conn {
    /// Every byte received from the client, complete request or not (an absence assertion uses this).
    pub received: Vec<u8>,
    /// The complete request (head and body), once it arrived whole.
    pub request: Option<Vec<u8>>,
    /// Bytes a `Flood` step had written into the stream (accepted by it, so read or buffered).
    pub written: usize,
    /// The client side was seen closed (EOF on read or a failed write).
    pub client_dropped: bool,
}

/// The server side of the seam: what every dial and request looked like.
#[derive(Clone)]
pub struct Fake {
    conns: Arc<Mutex<Vec<Conn>>>,
    dials: Arc<AtomicUsize>,
    /// Connections and dials before [`Fake::mark`], which every reader leaves out.
    marked: Arc<Mutex<(usize, usize)>>,
}

impl Fake {
    /// From now on every reader shows only what happens after this call (a Host session's collection step at serve
    /// start is behind it).
    #[allow(dead_code)] // used by the Host rows of some test crates only
    pub fn mark(&self) {
        *self.marked.lock().unwrap() = (
            self.conns.lock().unwrap().len(),
            self.dials.load(Ordering::SeqCst),
        );
    }

    /// Dials made so far, refused and never-completed ones included.
    pub fn dials(&self) -> usize {
        self.dials.load(Ordering::SeqCst) - self.marked.lock().unwrap().1
    }

    /// Connections that were opened (a refused dial opens none), in dial order.
    pub fn connections(&self) -> Vec<Conn> {
        let from = self.marked.lock().unwrap().0;
        self.conns.lock().unwrap()[from..].to_vec()
    }

    /// Every complete request, in the order the connections were opened.
    pub fn requests(&self) -> Vec<Vec<u8>> {
        self.connections()
            .into_iter()
            .filter_map(|c| c.request)
            .collect()
    }

    /// Connections whose client side was seen closed.
    pub fn dropped(&self) -> usize {
        self.connections()
            .iter()
            .filter(|c| c.client_dropped)
            .count()
    }

    /// The `Mcp-Method` of each request, in order.
    pub fn methods(&self) -> Vec<String> {
        self.requests()
            .iter()
            .map(|r| header(r, "Mcp-Method").unwrap_or_default())
            .collect()
    }
}

/// The value of header `name` in a request's head, if it is there (case-sensitive name, as sent).
pub fn header(request: &[u8], name: &str) -> Option<String> {
    let end = request.windows(4).position(|w| w == b"\r\n\r\n")?;
    String::from_utf8_lossy(&request[..end])
        .split("\r\n")
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(": ").map(str::to_owned))
}

/// The body of a complete request.
pub fn body(request: &[u8]) -> &[u8] {
    let at = request
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map_or(0, |i| i + 4);
    &request[at..]
}

/// The URL of the registered Learn entry (p4-server-registry S10); its request bytes equal the `request/` vectors.
pub const LEARN_URL: &str = "https://learn.microsoft.com/api/mcp";

/// Every registered HTTP entry dialed through `connector` in place of its own dial (`Launch::Remote`).
pub fn launch(connector: Connector) -> Launch {
    Launch::Remote(Box::new(move |_: &str| connector.clone()))
}

/// The connector the Gateway is given (`Launch::Remote`) and the fake behind it. Each connection is an in-memory
/// duplex of 64 KiB.
pub fn fake(steps: Vec<Step>) -> (Connector, Fake) {
    fake_with(steps, 64 * 1024)
}

/// Like [`fake`] with `capacity` bytes per direction: with 1 every read sees one byte.
pub fn fake_with(steps: Vec<Step>, capacity: usize) -> (Connector, Fake) {
    let steps = Arc::new(Mutex::new(std::collections::VecDeque::from(steps)));
    let fake = Fake {
        conns: Arc::default(),
        dials: Arc::default(),
        marked: Arc::default(),
    };
    let (conns, dials) = (fake.conns.clone(), fake.dials.clone());
    let connector = Connector::new(move || {
        dials.fetch_add(1, Ordering::SeqCst);
        let step = steps.lock().unwrap().pop_front();
        let conns = conns.clone();
        async move { open(step, conns, capacity).await }
    });
    (connector, fake)
}

async fn open(
    step: Option<Step>,
    conns: Arc<Mutex<Vec<Conn>>>,
    capacity: usize,
) -> io::Result<Box<dyn Stream>> {
    match step {
        None => Err(io::ErrorKind::ConnectionRefused.into()),
        Some(Step::Refuse(why)) => Err(io::Error::new(io::ErrorKind::ConnectionRefused, why)),
        Some(Step::DialNever) => pending().await,
        Some(played) => {
            let (client, io) = duplex(capacity);
            let at = {
                let mut all = conns.lock().unwrap();
                all.push(Conn::default());
                all.len() - 1
            };
            tokio::spawn(serve(io, played, conns, at));
            Ok(Box::new(client))
        }
    }
}

/// The whole request (head, then `Content-Length` bytes), or None when the client went away first.
async fn read_request(
    io: &mut DuplexStream,
    conns: &Arc<Mutex<Vec<Conn>>>,
    at: usize,
) -> Option<Vec<u8>> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            let length = header(&raw, "Content-Length")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            break i + 4 + length;
        }
        match io.read(&mut chunk).await {
            Ok(n) if n > 0 => {
                raw.extend_from_slice(&chunk[..n]);
                conns.lock().unwrap()[at]
                    .received
                    .extend_from_slice(&chunk[..n]);
            }
            _ => return None,
        }
    };
    while raw.len() < end {
        match io.read(&mut chunk).await {
            Ok(n) if n > 0 => {
                raw.extend_from_slice(&chunk[..n]);
                conns.lock().unwrap()[at]
                    .received
                    .extend_from_slice(&chunk[..n]);
            }
            _ => return None,
        }
    }
    Some(raw)
}

async fn serve(mut io: DuplexStream, step: Step, conns: Arc<Mutex<Vec<Conn>>>, at: usize) {
    let dropped = |conns: &Arc<Mutex<Vec<Conn>>>| conns.lock().unwrap()[at].client_dropped = true;
    let Some(request) = read_request(&mut io, &conns, at).await else {
        dropped(&conns);
        return;
    };
    conns.lock().unwrap()[at].request = Some(request.clone());
    let body: Value = serde_json::from_slice(body(&request)).unwrap_or(Value::Null);
    let mut written = Ok(());
    let mut hold = true;
    match step {
        Step::Raw(bytes) => {
            written = io.write_all(&bytes).await;
            let _ = io.shutdown().await;
        }
        Step::Answer(build) => {
            written = io.write_all(&build(&body)).await;
            let _ = io.shutdown().await;
        }
        Step::Hold(bytes) => written = io.write_all(&bytes).await,
        Step::Drip(bytes, gap) => {
            for b in bytes {
                written = io.write_all(&[b]).await;
                if written.is_err() {
                    break;
                }
                sleep(gap).await;
            }
        }
        Step::Flood(head, chunk) => {
            written = io.write_all(&head).await;
            while written.is_ok() {
                written = io.write_all(&chunk).await;
                if written.is_ok() {
                    conns.lock().unwrap()[at].written += chunk.len();
                }
            }
        }
        Step::Close => {
            let _ = io.shutdown().await;
        }
        Step::Refuse(_) | Step::DialNever => hold = false,
    }
    if written.is_err() {
        dropped(&conns);
        return;
    }
    // Wait for the client to let go of the connection (end of input), the observable end of a read.
    if hold {
        // Bytes after the request on the same connection are part of what was received.
        let mut sink = [0u8; 256];
        while let Ok(n) = io.read(&mut sink).await {
            if n == 0 {
                break;
            }
            conns.lock().unwrap()[at]
                .received
                .extend_from_slice(&sink[..n]);
        }
        dropped(&conns);
    }
}
