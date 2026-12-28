//! `codex setup`, `codex start` and `codex remove`: the files of the background server. The user's own Codex settings are
//! read for the two keys below and never written.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write as _};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::os;
use super::server::{CREATE_NO_WINDOW, End, TOO_OLD, is_supported};
use super::toml::{self, Setting};
use crate::doctor::output;
use crate::root::{Folder, known_folder};

const ENTRY: &str = "local-codemode-codex.cmd";
/// The settings keys the user sets.
const KEYS: [&str; 2] = ["model_catalog_json", "daemon_auto_start"];
/// How long the server may take to come up and to end. Three questions to codex.exe of 30 s and the check of 20 s fit in.
const PATIENCE: Duration = Duration::from_secs(120);

/// ERROR_SHARING_VIOLATION
const HELD: i32 = 32;
const NOT_OURS: &str = "the Startup folder has a local-codemode-codex.cmd that setup did not write or that was \
    changed; move it away first. Nothing was changed";

/// What signing in runs. It names no version, so an update of local-codemode needs no new entry.
const ENTRY_TEXT: &str = "@echo off\r\n\
rem local-codemode: starts the background server that runs Codex scripts in an isolated Worker.\r\n\
rem Remove it with: codemode-gateway.exe codex remove\r\n\
setlocal\r\n\
set CM_V=\r\n\
set /p CM_V=<\"%LOCALAPPDATA%\\local-codemode\\bin\\current\"\r\n\
if defined CM_V \"%LOCALAPPDATA%\\local-codemode\\bin\\%CM_V%\\codemode-gateway.exe\" codex start\r\n";

/// Where everything is. Tests use their own directories.
pub struct Places {
    /// Ours: `<state root>\codex`.
    pub state: PathBuf,
    /// Codex's: `CODEX_HOME`.
    pub home: PathBuf,
    /// The user's Startup folder.
    pub startup: PathBuf,
}

impl Places {
    pub fn of(root: &Path) -> Option<Self> {
        let home = std::env::var_os("CODEX_HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from)
            .or_else(|| Some(known_folder(Folder::Profile)?.join(".codex")))?;
        Some(Self {
            state: root.join("codex"),
            home,
            startup: known_folder(Folder::Startup)?,
        })
    }

    pub fn socket(&self) -> PathBuf {
        self.home
            .join("app-server-control")
            .join("app-server-control.sock")
    }

    /// Whether no server listens where a plain `codex` looks for one.
    pub fn is_free(&self) -> Result<(), &'static str> {
        match os::answers(&self.socket()) {
            Some(false) => Ok(()),
            Some(true) => Err(
                "another Codex server holds the default socket; stop it first ('codex app-server daemon stop')",
            ),
            None => Err(
                "the default socket of Codex cannot be checked; the path of its folder may be too long",
            ),
        }
    }

    /// The model list of the background server alone: code mode on.
    pub fn scripts(&self) -> PathBuf {
        self.state.join("models-scripts.json")
    }

    /// The model list for the user's settings: code mode off.
    fn direct(&self) -> PathBuf {
        self.state.join("models-direct.json")
    }

    fn entry(&self) -> PathBuf {
        self.startup.join(ENTRY)
    }

    fn running(&self) -> PathBuf {
        self.state.join("running")
    }

    fn stop(&self) -> PathBuf {
        self.state.join("stop")
    }

    /// The Codex home of the check, there only while it runs.
    pub fn check(&self) -> PathBuf {
        self.state.join("check")
    }

    /// The versions of the last check that passed.
    fn checked(&self) -> PathBuf {
        self.state.join("checked")
    }

    /// Whether this Codex version passed the check of this version of local-codemode.
    pub fn has_passed(&self, codex: &str) -> bool {
        fs::read(self.checked()).is_ok_and(|text| text == versions(codex).as_bytes())
    }

    /// Without the file the next start checks again.
    pub fn passed(&self, codex: &str) {
        let _ = fs::write(self.checked(), versions(codex));
    }

    /// The server's hold on its place: one per user, for as long as the file is open.
    pub fn hold(&self) -> io::Result<File> {
        let held = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(self.running())?;
        // An old request was for an old server.
        let _ = fs::remove_file(self.stop());
        Ok(held)
    }

    fn is_held(&self) -> bool {
        let open = OpenOptions::new()
            .write(true)
            .share_mode(0)
            .open(self.running());
        open.is_err_and(|error| error.raw_os_error() == Some(HELD))
    }

    /// Resolves when `codex remove` asks the server to end.
    pub async fn asked_to_stop(&self) {
        while !self.stop().exists() {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

fn versions(codex: &str) -> String {
    format!(
        "codex {codex}, local-codemode {}\n",
        env!("CARGO_PKG_VERSION")
    )
}

/// The `codex.exe` that a terminal would start. A `codex` of another kind before it hides it.
pub fn find(path: Option<&OsStr>) -> Option<PathBuf> {
    for dir in std::env::split_paths(path?).filter(|dir| dir.is_absolute()) {
        let exe = dir.join("codex.exe");
        if exe.is_file() {
            return Some(exe);
        }
        if ["codex.cmd", "codex.bat", "codex.com"]
            .iter()
            .any(|name| dir.join(name).is_file())
        {
            return None;
        }
    }
    None
}

fn ask(codex: &Path, args: &[&str], cap: usize) -> Option<Vec<u8>> {
    let mut command = Command::new(codex);
    command.args(args).creation_flags(CREATE_NO_WINDOW);
    let (is_done, said) = output(command, cap, Duration::from_secs(30))?;
    is_done.then_some(said)
}

fn version(codex: &Path) -> Option<String> {
    let said = String::from_utf8(ask(codex, &["--version"], 1024)?).ok()?;
    Some(said.trim().strip_prefix("codex-cli ")?.to_owned())
}

/// The version of `codex` when it is not too old.
pub fn supported(codex: &Path) -> Result<String, &'static str> {
    let version = version(codex).ok_or("cannot read the version of codex; try again")?;
    is_supported(&version).then_some(version).ok_or(TOO_OLD)
}

/// The two model lists, from the one that is built into Codex: every model without code mode, and every model with it.
fn lists(built_in: &[u8]) -> Option<[Vec<u8>; 2]> {
    let list = |mode: &str| {
        let mut list: Value = serde_json::from_slice(built_in).ok()?;
        let models = list.get_mut("models")?.as_array_mut()?;
        if models.is_empty() {
            return None;
        }
        for model in models {
            model
                .as_object_mut()?
                .insert("tool_mode".into(), mode.into());
        }
        serde_json::to_vec(&list).ok()
    };
    Some([list("direct")?, list("code_mode_only")?])
}

/// The two settings where the user has them, a profile's own included, and no other. None when that cannot be told.
fn named(home: &Path) -> Option<Vec<Setting>> {
    let text = match fs::read(home.join("config.toml")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Some(Vec::new()),
        read => String::from_utf8(read.ok()?).ok()?,
    };
    let mut all = toml::settings(text.trim_start_matches('\u{feff}'))?;
    all.retain(|setting| {
        let path: Vec<&str> = setting.path.iter().map(String::as_str).collect();
        let path = match path[..] {
            ["profiles", _, ref rest @ ..] => rest,
            ref path => path,
        };
        path == [KEYS[0]] || path == ["features", KEYS[1]]
    });
    Some(all)
}

fn show(text: &mut String, settings: &[Setting]) {
    for Setting {
        line, path, value, ..
    } in settings
    {
        let _ = writeln!(text, "  {line}: {} = {value}", path.join("."));
    }
}

/// Whether the place of the sign-in entry is free or holds ours, unchanged. A later text joins this one here.
fn may_replace(entry: &Path) -> bool {
    match fs::read(entry) {
        Ok(text) => text == ENTRY_TEXT.as_bytes(),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

/// Everything setup adds and everything it asks of the user.
fn plan(places: &Places, codex: &Path, version: &str) -> Option<String> {
    let mut text = format!(
        "Codex {version}: {}\n\nAdded by setup, or replaced when setup ran before:\n",
        codex.display()
    );
    for (path, what) in [
        (
            places.entry(),
            "starts the background server when you sign in",
        ),
        (
            places.direct(),
            "model list for your settings: built-in code mode off",
        ),
        (
            places.scripts(),
            "model list for the background server alone",
        ),
        (places.running(), "held by the server while it runs"),
        (
            places.checked(),
            "the Codex version whose test script ran here",
        ),
    ] {
        writeln!(text, "  {}\n      {what}", path.display()).ok()?;
    }
    if places.is_held() {
        text.push_str("  The background server that runs now is ended and started again. Close every codex first.\n");
    }
    let settings = places.home.join("config.toml");
    let list = serde_json::to_string(places.direct().to_str()?).ok()?;
    writeln!(
        text,
        "\nFor you to put into {}:\n  {} = {list}\n      at the top, before the first [table]\n  [features]\n  {} = false\n      in the [features] table, or with it when there is none",
        settings.display(),
        KEYS[0],
        KEYS[1],
    )
    .ok()?;
    match named(&places.home) {
        None => text.push_str(
            "\nThe file cannot be read as TOML, so look in it for both names yourself first.\n",
        ),
        Some(there) if there.is_empty() => {
            text.push_str("\nThey replace nothing that is there now.\n");
        }
        Some(there) => {
            text.push_str(
                "\nThere now, by line. Replace these, and keep a note to put them back:\n",
            );
            show(&mut text, &there);
        }
    }
    Some(text)
}

/// What setup would add, for the user to see before anything is changed.
pub fn preview(places: &Places, codex: Option<&Path>) -> Result<String, &'static str> {
    let codex = codex.ok_or("no codex.exe is the first codex on PATH")?;
    let version = supported(codex)?;
    if !places.is_held() {
        places.is_free()?;
    }
    if !may_replace(&places.entry()) {
        return Err(NOT_OURS);
    }
    plan(places, codex, &version).ok_or("a path cannot be written as text")
}

/// Adds the files of an accepted [`preview`]. The caller starts the server then.
pub fn add(places: &Places, codex: &Path) -> Result<(), &'static str> {
    // What the user has to replace could not be shown.
    named(&places.home)
        .ok_or("Codex's config.toml cannot be read as TOML; mend it first. Nothing was changed")?;
    let [direct, scripts] = own(codex)?;
    put(places, &direct, &scripts)
}

fn own(codex: &Path) -> Result<[Vec<u8>; 2], &'static str> {
    let built_in = ask(codex, &["debug", "models", "--bundled"], 32 * 1024 * 1024);
    built_in
        .and_then(|list| lists(&list))
        .ok_or("cannot read the model list of Codex; nothing was changed")
}

/// Puts the lists of another Codex version in the place of the old ones. The caller holds the `running` file.
pub fn renew(places: &Places, codex: &Path) -> Result<(), &'static str> {
    let [direct, scripts] = own(codex)?;
    replace(places, &direct, &scripts)
        .map_err(|_| "cannot replace the model lists; run 'codemode-gateway codex setup --add'")
}

/// The caller holds the `running` file, so no other setup or server writes these files.
fn replace(places: &Places, direct: &[u8], scripts: &[u8]) -> io::Result<()> {
    // The mark is of the version whose lists these were.
    match fs::remove_file(places.checked()) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    [(places.direct(), direct), (places.scripts(), scripts)]
        .iter()
        .try_for_each(|(path, list)| {
            fs::write(new(path), list)?;
            fs::rename(new(path), path)
        })
}

fn put(places: &Places, direct: &[u8], scripts: &[u8]) -> Result<(), &'static str> {
    fs::create_dir_all(&places.state).map_err(|_| "cannot open the folder of setup")?;
    if !may_replace(&places.entry()) {
        return Err(NOT_OURS);
    }
    // A server that runs has the old list, and no removal comes between.
    let _held = end(places)?;
    enter(&places.entry())?;
    replace(places, direct, scripts).map_err(|_| "cannot replace the model lists; run this again")
}

/// Puts the sign-in entry where there is none. What is there is never written: ours has this text already.
fn enter(entry: &Path) -> Result<(), &'static str> {
    let Ok(mut file) = OpenOptions::new().write(true).create_new(true).open(entry) else {
        return may_replace(entry).then_some(()).ok_or(NOT_OURS);
    };
    file.write_all(ENTRY_TEXT.as_bytes()).map_err(|_| {
        drop(file);
        let _ = fs::remove_file(entry);
        "cannot write the sign-in entry; 'codemode-gateway codex remove' cleans up"
    })
}

/// A reader sees the old file or the new one, never a part.
fn new(list: &Path) -> PathBuf {
    list.with_extension("new")
}

/// Starts `codex serve` without a window and waits until Codex can join it.
pub fn start(places: &Places, gateway: &Path) -> Result<&'static str, String> {
    let deadline = Instant::now() + PATIENCE;
    // One that is still coming up may yet end.
    while places.is_held() {
        if os::answers(&places.socket()) == Some(true) {
            return Ok("The background server runs already.");
        }
        if Instant::now() >= deadline {
            return Err("a background server is there but Codex cannot join it; run 'codemode-gateway codex setup --add'".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let mut server = Command::new(gateway)
        .args(["codex", "serve"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|_| "cannot start the background server")?;
    while Instant::now() < deadline {
        if !matches!(server.try_wait(), Ok(None)) {
            let mut why = String::new();
            if let Some(said) = server.stderr.take() {
                let _ = said.take(1024).read_to_string(&mut why);
            }
            return Err(format!(
                "the background server did not start: {}",
                why.trim()
            ));
        }
        if places.is_held() && os::answers(&places.socket()) == Some(true) {
            return Ok("The background server runs.");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    // It holds its place and would keep it; the next sign-in starts afresh.
    let _ = server.kill();
    let _ = server.wait();
    Err("the background server did not come up in time and was stopped".into())
}

/// Ends a server that runs and takes its place, so none starts while its files change.
fn end(places: &Places) -> Result<File, &'static str> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match places.hold() {
            Ok(held) => return Ok(held),
            Err(error) if error.raw_os_error() != Some(HELD) => {
                return Err("cannot open the files of the background server");
            }
            Err(_) if Instant::now() >= deadline => {
                return Err("the background server did not stop, so its files stay as they are");
            }
            Err(_) => fs::write(places.stop(), b"")
                .map_err(|_| "cannot ask the background server to stop")?,
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Ends the server and deletes every file of setup. The user's list stays while the settings still name it, because
/// Codex does not open with a list that is missing.
pub fn remove(places: &Places) -> Result<String, String> {
    fs::create_dir_all(&places.state).map_err(|_| "cannot open the folder of setup")?;
    let held = end(places)?;
    let gone = |path: PathBuf| match fs::remove_file(&path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(format!("cannot delete {}", path.display()))
        }
        _ => Ok(()),
    };
    let entry = if may_replace(&places.entry()) {
        gone(places.entry())?;
        String::new()
    } else {
        format!(
            "\n{} stays: setup did not write it, or it was changed.",
            places.entry().display()
        )
    };
    let ours = places.direct();
    for path in [
        new(&places.scripts()),
        new(&ours),
        places.scripts(),
        places.checked(),
    ] {
        gone(path)?;
    }
    // Left only when a check was cut off.
    match fs::remove_dir_all(places.check()) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            return Err(format!("cannot delete {}", places.check().display()));
        }
        _ => {}
    }
    let name = ours.file_name().and_then(OsStr::to_str).unwrap_or_default();
    let there = named(&places.home);
    let is_ours = |text: &String| {
        text.to_lowercase().contains(name)
            || match fs::canonicalize(places.home.join(text)) {
                Ok(path) => fs::canonicalize(&ours).map_or(true, |ours| ours == path),
                // A place that cannot be looked at may be ours.
                Err(error) => error.kind() != io::ErrorKind::NotFound,
            }
    };
    let is_named = |all: &Vec<Setting>| {
        let mut lists = all
            .iter()
            .filter(|s| s.path.last().is_some_and(|key| key == KEYS[0]));
        lists.any(|setting| setting.text.as_ref().is_none_or(is_ours))
    };
    let stays = ours.exists() && there.as_ref().is_none_or(is_named);
    if !stays {
        gone(ours.clone())?;
    }
    // Without its list no server starts any more.
    drop(held);
    gone(places.running())?;
    if stays {
        let settings = places.home.join("config.toml");
        let mut text = format!(
            "The background server is removed.{entry}\n{} stays, because Codex does not open when its settings name a list that is missing.\n",
            ours.display(),
        );
        if let Some(there) = there {
            let _ = writeln!(
                text,
                "Take these out of {}, or put your old ones back, then run this again:",
                settings.display()
            );
            show(&mut text, &there);
        } else {
            let _ = writeln!(
                text,
                "{} cannot be read as TOML, so whether it names the list is not known. Mend it, then run this again.",
                settings.display()
            );
        }
        return Err(text);
    }
    let _ = fs::remove_dir(&places.state);
    Ok(format!("Everything setup added is removed.{entry}"))
}

/// The last line of a server that ended.
pub fn line(end: End) -> (i32, Option<String>) {
    match end {
        End::Asked => (0, None),
        End::Child => (
            1,
            Some("codemode-gateway: the Codex App Server ended".into()),
        ),
        End::Refused(why) => (2, Some(format!("codemode-gateway: {why}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places(case: &str) -> Places {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/gateway/test-roots")
            .join(format!("codex-setup-{case}"));
        let _ = fs::remove_dir_all(&root);
        places_in(&root)
    }

    fn places_in(root: &Path) -> Places {
        let places = Places {
            state: root.join("state"),
            home: root.join("home"),
            startup: root.join("startup"),
        };
        for dir in [&places.state, &places.home, &places.startup] {
            fs::create_dir_all(dir).unwrap();
        }
        places
    }

    #[test]
    fn every_model_gets_the_mode_of_its_list() {
        let built_in =
            br#"{"models":[{"slug":"a","tool_mode":"code_mode_only","n":1.5},{"slug":"b"}]}"#;
        let [direct, scripts] = lists(built_in).unwrap();
        let modes = |list: &[u8]| {
            let list: Value = serde_json::from_slice(list).unwrap();
            assert_eq!(list["models"][0]["n"], 1.5, "the rest is kept");
            [0, 1].map(|at| list["models"][at]["tool_mode"].as_str().unwrap().to_owned())
        };
        assert_eq!(modes(&direct), ["direct", "direct"]);
        assert_eq!(modes(&scripts), ["code_mode_only", "code_mode_only"]);
        for bad in [&b"{}"[..], b"{\"models\":[]}", b"{\"models\":[1]}", b"text"] {
            assert!(lists(bad).is_none());
        }
    }

    #[test]
    fn the_plan_names_every_file_and_each_line_it_replaces() {
        let places = places("plan");
        let settings = "model = 'x'\nmodel_catalog_json = 'old.json' # private\n# daemon_auto_start\n[features]\n  daemon_auto_start = true\n[mcp_servers.a.env]\nKEY = 'private daemon_auto_start'\n[profiles.p]\nmodel_catalog_json = 'p.json'\n";
        fs::write(places.home.join("config.toml"), settings).unwrap();
        let text = plan(&places, Path::new("codex.exe"), "0.180.0").unwrap();
        for path in [
            places.entry(),
            places.direct(),
            places.scripts(),
            places.running(),
            places.checked(),
        ] {
            assert!(text.contains(path.to_str().unwrap()), "{}", path.display());
        }
        assert!(text.contains(
            "  2: model_catalog_json = 'old.json'\n  5: features.daemon_auto_start = true\n  9: profiles.p.model_catalog_json = 'p.json'\n"
        ));
        assert!(!text.contains("private"));
        assert!(!places.entry().exists(), "a plan writes nothing");
        fs::write(places.home.join("config.toml"), "a = 'private").unwrap();
        let text = plan(&places, Path::new("codex.exe"), "0.180.0").unwrap();
        assert!(text.contains("cannot be read as TOML") && !text.contains("private"));
    }

    #[test]
    fn remove_keeps_a_list_that_the_settings_still_name() {
        let places = places("remove");
        for path in [places.direct(), places.scripts()] {
            fs::write(path, b"x").unwrap();
        }
        fs::write(places.entry(), ENTRY_TEXT).unwrap();
        let other = places.startup.join("other.cmd");
        fs::write(&other, b"x").unwrap();
        let settings = places.home.join("config.toml");
        fs::write(
            &settings,
            "model_catalog_json = \"C:\\\\s\\\\models-direct.json\"\n",
        )
        .unwrap();
        let why = remove(&places).unwrap_err();
        assert!(why.contains("  1: model_catalog_json"));
        assert!(places.direct().exists() && !places.entry().exists() && !places.scripts().exists());
        // However the path is written.
        for same in [
            r#"model_catalog_json = "C:\\s\\models-direct\u002Ejson""#.to_owned(),
            format!(
                "'model_catalog_json' = '{}\\..\\state\\MODELS-direct.json'",
                places.state.display()
            ),
            "model_catalog_json = 1".to_owned(),
            // A place that cannot be looked at.
            r#"model_catalog_json = "a\u0000b""#.to_owned(),
        ] {
            fs::write(&settings, same).unwrap();
            assert!(remove(&places).unwrap_err().contains("stays"));
            assert!(places.direct().exists());
        }
        // Settings that cannot be read may name it too.
        for unknown in [&b"a = 'x"[..], b"\xFF"] {
            fs::write(&settings, unknown).unwrap();
            assert!(remove(&places).unwrap_err().contains("not known"));
            assert!(places.direct().exists());
            assert!(add(&places, Path::new("never-run.exe")).is_err());
        }
        // A file of the entry's name that setup did not write is neither replaced nor deleted.
        fs::write(places.entry(), b"@echo mine\r\n").unwrap();
        assert!(!may_replace(&places.entry()));
        fs::write(&settings, "model_catalog_json = 'old.json'\n").unwrap();
        assert!(remove(&places).unwrap().contains("stays"));
        assert_eq!(fs::read(places.entry()).unwrap(), b"@echo mine\r\n");
        fs::remove_file(places.entry()).unwrap();
        assert!(!places.state.exists() && other.exists());
        remove(&places).unwrap();
    }

    #[test]
    fn setup_writes_no_entry_over_another_and_keeps_servers_out_while_it_changes_files() {
        let places = places("put");
        let read = |path: PathBuf| fs::read(path).unwrap();
        // First time and again.
        for list in [b"1", b"2"] {
            places.passed("0.180.0");
            put(&places, list, list).unwrap();
            assert!(!places.has_passed("0.180.0"));
            assert_eq!(read(places.entry()), ENTRY_TEXT.as_bytes());
            assert!([places.direct(), places.scripts()].map(read) == [list, list]);
        }
        // An entry that was changed: it, the lists and a running server stay.
        fs::write(places.entry(), format!("{ENTRY_TEXT}rem mine\r\n")).unwrap();
        let server = places.hold().unwrap();
        assert_eq!(put(&places, b"3", b"3"), Err(NOT_OURS));
        assert!(read(places.entry()).ends_with(b"rem mine\r\n"));
        assert_eq!(read(places.direct()), b"2");
        assert!(!places.stop().exists());
        drop(server);
        let held = end(&places).unwrap();
        assert!(places.hold().is_err());
        drop(held);
        fs::remove_file(places.entry()).unwrap();
        remove(&places).unwrap();
        assert!(!places.state.exists());
    }

    #[test]
    fn another_codex_version_has_to_pass_again() {
        let places = places("passed");
        assert!(!places.has_passed("0.180.0"));
        places.passed("0.180.0");
        assert!(places.has_passed("0.180.0") && !places.has_passed("0.181.0"));
        // The lists of a version that does not pass then are not those of the one that did.
        replace(&places, b"1", b"1").unwrap();
        assert!(!places.has_passed("0.180.0"));
        assert_eq!(fs::read(places.scripts()).unwrap(), b"1");
        fs::create_dir(places.check()).unwrap();
        remove(&places).unwrap();
        assert!(!places.state.exists());
    }

    #[test]
    fn what_a_failed_command_says_is_not_used() {
        let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
        let ask = |line| ask(&cmd, &["/d", "/c", line], 64);
        assert_eq!(ask("echo ok"), Some(b"ok\r\n".to_vec()));
        assert_eq!(ask("echo ok& exit 1"), None);
    }

    #[test]
    fn one_server_holds_the_place_and_ends_when_asked() {
        let places = places("hold");
        assert!(!places.is_held());
        let held = places.hold().unwrap();
        assert!(places.is_held() && places.hold().is_err());
        // Another start waits for it, and tries by itself when it ended.
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(500));
                drop(held);
            });
            let started = start(&places, Path::new("never-run.exe"));
            assert_eq!(started, Err("cannot start the background server".into()));
            assert!(!places.is_held());
        });
        let held = places.hold().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build();
                runtime.unwrap().block_on(places.asked_to_stop());
                drop(held);
            });
            remove(&places).unwrap();
        });
        assert!(!places.state.exists());
    }

    /// Run with the first `codex` of `PATH` and an empty `CODEX_HOME`, once for each new version.
    #[test]
    #[ignore = "starts the original codex.exe; owner instruction only"]
    fn the_original_codex_passes_setup_and_removal() {
        // Short: Windows takes a socket path of at most 107 bytes.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2);
        let root = root.unwrap().join("target").join("cx");
        fs::create_dir(&root).expect("move target/cx of an earlier run away first");
        let places = places_in(&root);
        let codex = find(std::env::var_os("PATH").as_deref()).unwrap();
        let text = preview(&places, Some(&codex)).unwrap();
        assert!(!places.state.exists() || fs::read_dir(&places.state).unwrap().next().is_none());
        assert!(!places.entry().exists(), "a preview writes nothing");
        println!("{text}");
        add(&places, &codex).unwrap();
        assert!(places.entry().exists());
        // Kept beside for a run of the app.
        for list in [places.direct(), places.scripts()] {
            assert!(fs::metadata(&list).unwrap().len() > 10_000);
            fs::copy(&list, places.home.join(list.file_name().unwrap())).unwrap();
        }
        println!("{}", remove(&places).unwrap());
        assert!(!places.entry().exists() && !places.state.exists());
    }

    #[test]
    fn codex_is_the_first_one_on_the_path_and_no_script() {
        let places = places("find");
        let (exe, script) = (&places.home, &places.startup);
        fs::write(exe.join("codex.exe"), b"").unwrap();
        fs::write(script.join("codex.cmd"), b"").unwrap();
        let path = |dirs: &[&PathBuf]| std::env::join_paths(dirs).unwrap();
        let found = |dirs: &[&PathBuf]| find(Some(&path(dirs)));
        assert_eq!(
            found(&[&places.state, exe, script]),
            Some(exe.join("codex.exe"))
        );
        assert_eq!(found(&[script, exe]), None);
        assert_eq!(found(&[&places.state]), None);
        assert!(preview(&places, None).is_err());
        assert!(places.is_free().unwrap_err().contains("too long"));
        assert!(may_replace(&places.startup.join("none.cmd")));
    }
}
