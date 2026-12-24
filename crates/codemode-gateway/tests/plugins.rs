//! S2 plugin files: the marketplace file, the plugin manifest, the one MCP entry, the one hook and the shape of
//! `release.json`. Read with serde_json only; nothing is downloaded. The entry is also run against a test root (never
//! the real `LOCALAPPDATA`) with a stand-in: an executable of this test build, or a copy of the system's `findstr.exe`
//! where standard input and output are checked.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use codemode_gateway::guard::{HOST_LINE_DEADLINE, WRITE_DEADLINE};
use codemode_gateway::run::BACKSTOP;
use serde_json::{Value, json};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn plugin() -> PathBuf {
    repo().join("plugins/local-codemode")
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The exact `args` string of install-layout S2: it reads `bin\current`, runs only `codemode-gateway.exe` of the version
/// directory that names (its directory first on `PATH`) and exits 9009 when the pointer or the file is missing. While
/// there is no pointer at all it first looks for one 25 times, so that the first session of an installing plugin
/// connects.
const ENTRY: &str = r"set NoDefaultCurrentDirectoryInExePath=1& (for /l %i in (1,1,25) do @if not exist !LOCALAPPDATA!\local-codemode\bin\current !SystemRoot!\System32\ping.exe -n 2 127.0.0.1 >nul)& set CM_V=& set /p CM_V=<!LOCALAPPDATA!\local-codemode\bin\current& if not defined CM_V (exit /b 9009) else if exist !LOCALAPPDATA!\local-codemode\bin\!CM_V!\codemode-gateway.exe (set PATH=!LOCALAPPDATA!\local-codemode\bin\!CM_V!;!PATH!& set CM_V=& codemode-gateway.exe serve) else (exit /b 9009)";

fn files_of(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_of(&path, out);
        } else {
            out.push(path);
        }
    }
}

#[test]
fn marketplace_lists_the_one_plugin() {
    let market = read(&repo().join(".claude-plugin/marketplace.json"));
    assert_eq!(market["name"], "local-codemode");
    assert!(market["owner"]["name"].is_string());
    let [one] = market["plugins"].as_array().unwrap().as_slice() else {
        panic!("one plugin")
    };
    assert_eq!(one["name"], "local-codemode");
    assert_eq!(one["source"], "./plugins/local-codemode");
    let source = repo().join(one["source"].as_str().unwrap());
    assert!(source.join(".claude-plugin/plugin.json").is_file());
}

#[test]
fn manifest_and_layout() {
    let manifest = read(&plugin().join(".claude-plugin/plugin.json"));
    assert_eq!(manifest["name"], "local-codemode");
    // One number: the plugin version is the workspace version, which the release tag and `release.json` repeat.
    assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));
    assert!(manifest["description"].is_string());
    assert!(manifest.get("userConfig").is_none());
    // Codex reads its own manifest, so it never parses `.mcp.json`; a root manifest would change how it reads the
    // plugin.
    assert!(!plugin().join("plugin.json").exists());
    let codex = read(&plugin().join(".codex-plugin/plugin.json"));
    // Nothing else: a `hooks` key would keep Codex from reading the default `hooks/hooks.json`.
    let mut keys: Vec<&str> = codex
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["description", "mcpServers", "name", "version"]);
    for key in ["name", "version", "description"] {
        assert_eq!(codex[key], manifest[key], "{key}");
    }
    assert!(plugin().join("hooks/ensure.ps1").is_file());
    // No second server, skill or instruction file.
    let mut files = Vec::new();
    files_of(&plugin(), &mut files);
    let mut names: Vec<String> = files
        .iter()
        .map(|f| {
            f.strip_prefix(plugin())
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    names.sort();
    assert!(
        names.iter().all(|n| [
            ".claude-plugin/plugin.json",
            ".codex-plugin/plugin.json",
            ".mcp.json",
            "hooks/hooks.json",
            "hooks/ensure.ps1",
            "release.json"
        ]
        .contains(&n.as_str())),
        "{names:?}"
    );
}

#[test]
fn the_one_mcp_entry() {
    let mcp = read(&plugin().join(".mcp.json"));
    let servers = mcp["mcpServers"].as_object().unwrap();
    assert_eq!(servers.len(), 1);
    let entry = servers["codemode"].as_object().unwrap();
    // Claude Code expands this to the System32 `cmd.exe`, so a project's `PATH` cannot replace it; without
    // `SystemRoot` the `<` leaves a path that cannot exist.
    assert_eq!(entry["command"], r"${SystemRoot:-<}\System32\cmd.exe");
    assert_eq!(entry["args"], json!(["/d", "/v:on", "/c", ENTRY]));
    // Beside the command, only the two Hosts' tool time limits, above the longest run: no environment or working
    // directory.
    let mut keys: Vec<&str> = entry.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["args", "command", "timeout", "tool_timeout_sec"]);
    assert_eq!(entry["timeout"], json!(3_720_000));
    assert_eq!(entry["tool_timeout_sec"], json!(3720));
    // Above the longest answer from the Gateway's own constants, so that neither can move alone.
    let longest = HOST_LINE_DEADLINE + BACKSTOP + WRITE_DEADLINE;
    assert_eq!(longest, Duration::from_secs(3687), "long-parallel-runs S6");
    assert!(Duration::from_millis(entry["timeout"].as_u64().unwrap()) > longest);
    assert!(Duration::from_secs(entry["tool_timeout_sec"].as_u64().unwrap()) > longest);
    let text = fs::read_to_string(plugin().join(".mcp.json")).unwrap();
    assert_eq!(text.matches("${").count(), 1, "only the command");
    // Codex expands nothing: a `${` in a file it reads is a relative path below the session directory, which a
    // repository can fill. Its entry is the same but for the bare command and the key that keeps Codex from deferring
    // the tool (short-tool-text S2).
    let codex = fs::read_to_string(plugin().join(".codex-plugin/plugin.json")).unwrap();
    assert!(!codex.contains("${"), "no variable reference");
    let mut same = mcp["mcpServers"].clone();
    same["codemode"]["command"] = json!("cmd.exe");
    same["codemode"]["omit_tools_from"] = json!(["deferred"]);
    let codex_manifest: Value = serde_json::from_str(&codex).unwrap();
    assert_eq!(codex_manifest["mcpServers"], same);
    for key in ["env", "env_vars", "cwd", "startup_timeout_sec"] {
        for text in [&text, &codex] {
            assert!(!text.contains(&format!("\"{key}\"")), "{key}");
        }
    }
}

#[test]
fn the_one_session_start_hook() {
    let hooks = read(&plugin().join("hooks/hooks.json"));
    let events = hooks["hooks"].as_object().unwrap();
    assert_eq!(events.keys().collect::<Vec<_>>(), ["SessionStart"]);
    let [group] = events["SessionStart"].as_array().unwrap().as_slice() else {
        panic!("one group")
    };
    let [hook] = group["hooks"].as_array().unwrap().as_slice() else {
        panic!("one hook")
    };
    assert_eq!(hook["type"], "command");
    assert_eq!(hook["async"], true);
    let command = hook["command"].as_str().unwrap();
    // Windows PowerShell, no profile, the script quoted so a plugin directory with spaces works.
    assert!(
        command.starts_with("powershell.exe -NoProfile "),
        "{command}"
    );
    assert!(command.ends_with("\\hooks\\ensure.ps1\""), "{command}");
}

/// S2 `release.json`: the version and exactly the three executables, each with a fixed-form URL and a SHA-256.
fn check_release(release: &Value) -> Result<(), String> {
    let top = release.as_object().ok_or("object")?;
    let version = top
        .get("version")
        .and_then(Value::as_str)
        .ok_or("version")?;
    let parts: Vec<&str> = version.split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err("version form".into());
    }
    let assets = top
        .get("assets")
        .and_then(Value::as_object)
        .ok_or("assets")?;
    if top.len() != 2 {
        return Err("extra member".into());
    }
    let mut names: Vec<&str> = assets.keys().map(String::as_str).collect();
    names.sort_unstable();
    if names
        != [
            "codemode-gateway.exe",
            "codemode-worker.exe",
            "codemode.exe",
        ]
    {
        return Err("asset names".into());
    }
    for (name, asset) in assets {
        let asset = asset.as_object().ok_or("asset object")?;
        let sha = asset
            .get("sha256")
            .and_then(Value::as_str)
            .ok_or("sha256")?;
        if sha.len() != 64 || !sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err("sha256 form".into());
        }
        let url = asset.get("url").and_then(Value::as_str).ok_or("url")?;
        let want = format!("/releases/download/v{version}/{name}");
        if asset.len() != 2 || !url.starts_with("https://github.com/") || !url.ends_with(&want) {
            return Err("url form".into());
        }
    }
    Ok(())
}

#[test]
fn release_json_shape_on_a_fixture() {
    let version = env!("CARGO_PKG_VERSION");
    let asset = |name: &str| {
        json!({"url": format!("https://github.com/owner/repo/releases/download/v{version}/{name}"),
               "sha256": "0".repeat(64)})
    };
    let good = json!({"version": version, "assets": {
        "codemode-gateway.exe": asset("codemode-gateway.exe"), "codemode.exe": asset("codemode.exe"),
        "codemode-worker.exe": asset("codemode-worker.exe")}});
    assert_eq!(check_release(&good), Ok(()));
    // The plugin version equals the release version (one number).
    assert_eq!(
        good["version"],
        read(&plugin().join(".claude-plugin/plugin.json"))["version"]
    );
    type Edit = fn(&mut Value);
    let cases: [(&str, Edit); 8] = [
        ("extra member", |v: &mut Value| v["note"] = json!(1)),
        ("asset names", |v: &mut Value| {
            v["assets"]["SHA256SUMS"] = v["assets"]["codemode.exe"].clone();
        }),
        ("asset names", |v: &mut Value| {
            v["assets"]["install.ps1"] = v["assets"]["codemode.exe"].clone();
        }),
        ("asset names", |v: &mut Value| {
            v["assets"].as_object_mut().unwrap().remove("codemode.exe");
        }),
        ("sha256 form", |v: &mut Value| {
            v["assets"]["codemode.exe"]["sha256"] = json!("ABC")
        }),
        ("url form", |v: &mut Value| {
            v["assets"]["codemode.exe"]["url"] = json!("http://github.com/x")
        }),
        ("url form", |v: &mut Value| {
            v["assets"]["codemode.exe"]["path"] = json!("C:/x")
        }),
        ("version form", |v: &mut Value| v["version"] = json!("1.0")),
    ];
    for (what, edit) in cases {
        let mut bad = good.clone();
        edit(&mut bad);
        assert_eq!(check_release(&bad), Err(what.to_owned()), "{what}");
    }
    // The real file, once it exists, has the same shape.
    let real = plugin().join("release.json");
    if real.exists() {
        assert_eq!(check_release(&read(&real)), Ok(()));
    }
}

/// A test root whose `LOCALAPPDATA` has a space, removed on drop. Nothing here touches the real install or state.
struct EntryRoot {
    root: PathBuf,
    local: PathBuf,
}

impl EntryRoot {
    fn new(case: &str) -> Self {
        // One directory per test: the tests of this file run in parallel in one process.
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("entry {} {case}", std::process::id()));
        let local = root.join("local app data");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(local.join(r"local-codemode\bin")).unwrap();
        Self { root, local }
    }

    fn bin(&self) -> PathBuf {
        self.local.join(r"local-codemode\bin")
    }

    /// The stand-in Gateway of a version directory: the synthetic server, which refuses the argument `serve` with exit 2
    /// and its own stderr line, so the exit code shows that this file and no other ran.
    fn install_stand_in(&self, version: &str) {
        let synth = Path::new(env!("CARGO_BIN_EXE_codemode-gateway"))
            .parent()
            .unwrap()
            .join("codemode-synth-server.exe");
        assert!(synth.is_file(), "build the locked Gateway workspace first");
        fs::create_dir_all(self.bin().join(version)).unwrap();
        fs::copy(synth, self.bin().join(version).join("codemode-gateway.exe")).unwrap();
    }

    /// A stand-in that shows what reaches the started program: `findstr.exe` takes the entry's argument `serve` as its
    /// pattern and writes every line of its standard input that holds it, unchanged, to its standard output.
    fn install_echo(&self, version: &str) {
        let findstr =
            Path::new(&std::env::var_os("SystemRoot").unwrap()).join(r"System32\findstr.exe");
        fs::create_dir_all(self.bin().join(version)).unwrap();
        fs::copy(
            findstr,
            self.bin().join(version).join("codemode-gateway.exe"),
        )
        .unwrap();
    }

    fn point_at(&self, text: &str) {
        fs::write(self.bin().join("current"), text).unwrap();
    }

    /// Runs the entry and returns the exit code and stderr.
    fn run(&self) -> (Option<i32>, String) {
        let out = self.run_with(b"");
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// Runs the entry as the Host does (`cmd.exe /d /v:on /c ENTRY`) from a directory that holds a decoy
    /// `codemode-gateway.exe`, with `input` written to its standard input at once.
    fn run_with(&self, input: &[u8]) -> Output {
        let cwd = self.root.join("cwd");
        fs::create_dir_all(&cwd).unwrap();
        fs::copy(
            env!("CARGO_BIN_EXE_codemode-gateway"),
            cwd.join("codemode-gateway.exe"),
        )
        .unwrap();
        let mut child = Command::new("cmd.exe")
            .args(["/d", "/v:on", "/c", ENTRY])
            .env("LOCALAPPDATA", &self.local)
            .current_dir(&cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        // An entry that starts nothing never reads, so a failed write is not the finding.
        let writer = thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
        let out = child.wait_with_output().unwrap();
        writer.join().unwrap();
        out
    }
}

impl Drop for EntryRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn the_entry_runs_the_pointed_version_under_a_spaced_localappdata() {
    let root = EntryRoot::new("pointed");
    root.install_stand_in("0.3.0");
    root.install_stand_in("0.3.1");
    root.point_at("0.3.0");
    let (code, stderr) = root.run();
    // The stand-in ran (exit 2 and its own line): not the decoy of the working directory, which would exit 0.
    assert_eq!(code, Some(2), "{stderr}");
    assert!(stderr.contains("codemode-synth-server"), "{stderr}");
    // The pointer, not the directory listing, chooses the version.
    root.point_at("0.3.1");
    assert_eq!(root.run().0, Some(2));
}

#[test]
fn the_entry_exits_9009_without_a_usable_pointer() {
    let root = EntryRoot::new("no-pointer");
    root.install_stand_in("0.3.0");
    // An empty pointer, a pointer naming no directory, and a directory without the Gateway.
    root.point_at("");
    assert_eq!(root.run().0, Some(9009));
    root.point_at("0.9.9");
    assert_eq!(root.run().0, Some(9009));
    fs::create_dir_all(root.bin().join("0.4.0")).unwrap();
    root.point_at("0.4.0");
    assert_eq!(root.run().0, Some(9009));
    // The flat layout of v0.2.0 never runs, and a pointer holding a file name finds no directory.
    fs::copy(
        root.bin().join("0.3.0").join("codemode-gateway.exe"),
        root.bin().join("codemode-gateway.exe"),
    )
    .unwrap();
    root.point_at("");
    assert_eq!(root.run().0, Some(9009));
    root.point_at("codemode-gateway.exe");
    assert_eq!(root.run().0, Some(9009));
}

/// More than a pipe buffer of lines, as the Host's first messages arrive.
fn messages() -> Vec<u8> {
    (0..600)
        .flat_map(|n| format!("{{\"id\":{n},\"method\":\"serve\"}}\n").into_bytes())
        .collect()
}

#[test]
fn the_entry_starts_at_once_and_passes_standard_input_and_output_through() {
    let root = EntryRoot::new("streams");
    root.install_echo("0.3.0");
    root.point_at("0.3.0");
    let begun = Instant::now();
    let out = root.run_with(&messages());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(out.stdout, messages());
    // The full wait takes about 26 s.
    assert!(
        begun.elapsed() < Duration::from_secs(10),
        "{:?}",
        begun.elapsed()
    );
}

#[test]
fn the_entry_waits_for_a_first_install_to_finish() {
    let root = EntryRoot::new("installing");
    root.install_echo("0.3.0");
    let bin = root.bin();
    // As the installer does: the pointer appears whole.
    let installer = thread::spawn(move || {
        thread::sleep(Duration::from_secs(2));
        fs::write(bin.join("current.new"), "0.3.0").unwrap();
        fs::rename(bin.join("current.new"), bin.join("current")).unwrap();
    });
    let out = root.run_with(&messages());
    installer.join().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(out.stdout, messages());
}

#[test]
fn the_entry_gives_up_with_9009_when_no_pointer_ever_appears() {
    let root = EntryRoot::new("never");
    // Even with a version directory.
    root.install_stand_in("0.3.0");
    let begun = Instant::now();
    let out = root.run_with(&messages());
    assert_eq!(out.status.code(), Some(9009), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(
        begun.elapsed() >= Duration::from_secs(20),
        "{:?}",
        begun.elapsed()
    );
}

/// No plugin file holds a drive path or a user name.
#[test]
fn no_drive_path_or_user_name() {
    let mut files = Vec::new();
    files_of(&plugin(), &mut files);
    files.push(repo().join(".claude-plugin/marketplace.json"));
    let user = std::env::var("USERNAME").ok().filter(|u| u.len() >= 3);
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        let bytes = text.as_bytes();
        // A drive letter stands alone: the "s:/" inside "https://" is not one.
        let padded = [b" ", bytes].concat();
        let drive = padded.windows(4).any(|w| {
            !w[0].is_ascii_alphanumeric()
                && w[1].is_ascii_alphabetic()
                && w[2] == b':'
                && (w[3] == b'\\' || w[3] == b'/')
        });
        assert!(!drive, "a drive path in {}", file.display());
        assert!(!text.contains("\\Users\\"), "{}", file.display());
        if let Some(user) = &user {
            assert!(
                !text.to_lowercase().contains(&user.to_lowercase()),
                "the user name in {}",
                file.display()
            );
        }
    }
}
