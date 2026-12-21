//! S3 `codemode-gateway setup`: the installed layout and the OS are checked, and the default settings file is created
//! when there is none. No network, no Host setting, no `PATH` edit and no child but the one bounded core check.

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::doctor::{self, OsCheck, SynthCheck};
use crate::root::{install_dir_from_current_exe, state_root};
use crate::settings::Configuration;
use crate::start::Refusal;

/// The default content: equal to a missing file's effective profile (a test compares them).
pub const DEFAULT_SETTINGS: &str = "{\"version\":3,\"mode\":\"G\",\"record\":true}\n";

/// The fixed sentences a person reads (S5).
const OS_SENTENCE: &str = "Windows 11 24H2 or later on x64 is required";
const HINT_SENTENCE: &str = "install the latest Windows cumulative update, then run setup again";

/// Exit code, an optional final stderr line and the shutdown's end: the shape `main` finishes with.
pub type Finish = (i32, Option<String>, Option<Instant>);

/// `setup` for the running executable's own install directory.
pub fn run() -> Result<Finish, Refusal> {
    let install = install_dir_from_current_exe()?;
    let root = state_root(&install)?;
    setup(&install, &root, doctor::CORE_DOCTOR_TIMEOUT)
}

/// The steps of S3 in order, stopping at the first failure. `timeout` bounds the one core child.
pub fn setup(install: &Path, root: &Path, timeout: Duration) -> Result<Finish, Refusal> {
    // 2. The leaves of the core and the worker: a missing part is never an OS refusal.
    for (name, check) in [
        ("codemode.exe", doctor::check_core(install)),
        ("codemode-worker.exe", doctor::check_worker(install)),
    ] {
        match check {
            SynthCheck::Present => {}
            SynthCheck::Missing => return Ok(failed(&format!("{name} is missing"))),
            SynthCheck::Link => return Ok(failed(&format!("{name} is not a regular file"))),
        }
    }
    // 3. The OS check by one bounded child; nothing is written on a refusal.
    let os = doctor::core_doctor(install, timeout);
    if let Some(reason) = os.refusal() {
        return Ok((3, Some(refusal_line(reason, &os)), None));
    }
    // 4. An existing file is read by the loader and never modified; with none, the default is created.
    Configuration::select(root, None, None)?;
    let written = match settings_step(write_default(root)) {
        Ok(created) => created,
        Err(finish) => return Ok(finish),
    };
    // 5. The one stdout line.
    // Built by hand: the member order is part of the line (serde_json would sort the keys).
    println!(
        r#"{{"setup":"ok","settings":"{}","version":"{}"}}"#,
        if written { "written" } else { "kept" },
        env!("CARGO_PKG_VERSION")
    );
    Ok((0, None, None))
}

/// The result of the create-new step: a failed write or an uncreatable root is exit 1 with the fixed line, and the
/// success line is not printed (the caller returns first).
fn settings_step(created: io::Result<bool>) -> Result<bool, Finish> {
    created.map_err(|_| failed("cannot write the default settings file"))
}

fn failed(what: &str) -> Finish {
    (
        1,
        Some(format!("codemode-gateway: setup failed: {what}")),
        None,
    )
}

fn refusal_line(reason: &str, os: &OsCheck) -> String {
    let mut line = format!("codemode-gateway: setup refused: {reason}");
    if os.precheck.is_some() {
        line.push_str(&format!("\n{OS_SENTENCE}"));
    }
    if os.hint.is_some() {
        line.push_str(&format!("\n{HINT_SENTENCE}"));
    }
    line
}

/// Creates the default settings file with create-new: true when this run created it, false when a file was there.
/// A failed write removes the file this run created.
fn write_default(root: &Path) -> io::Result<bool> {
    create_new(&root.join("settings.json"), |file| {
        file.write_all(DEFAULT_SETTINGS.as_bytes())?;
        file.sync_all()
    })
    .or_else(|error| {
        // The root itself may be missing: create it and try once more.
        if error.kind() == io::ErrorKind::NotFound {
            fs::create_dir_all(root)?;
            create_new(&root.join("settings.json"), |file| {
                file.write_all(DEFAULT_SETTINGS.as_bytes())?;
                file.sync_all()
            })
        } else {
            Err(error)
        }
    })
}

fn create_new(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<bool> {
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(e),
    };
    let result = write(&mut file);
    drop(file);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result.map(|()| true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(case: &str) -> std::path::PathBuf {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/gateway/test-roots")
            .join(format!("setup-unit-{case}"));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    /// A failing write leaves no partial file, and a present file is never touched.
    #[test]
    fn failed_write_removes_its_own_file_and_never_overwrites() {
        let dir = root("create-new");
        let path = dir.join("settings.json");
        let err = create_new(&path, |file| {
            file.write_all(b"{\"vers")?;
            Err(io::Error::other("injected"))
        });
        assert!(err.is_err());
        assert!(!path.exists());
        assert!(create_new(&path, |f| f.write_all(b"x")).unwrap());
        assert!(!create_new(&path, |f| f.write_all(b"y")).unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"x");
        let _ = fs::remove_dir_all(&dir);
    }

    /// An uncreatable root and an injected write failure are exit 1 with the fixed line and no file; an existing file is
    /// not touched. The uncreatable root is a real one: its parent is a regular file, not a read-only attribute.
    #[test]
    fn an_unwritable_root_is_exit_one() {
        let dir = root("unwritable");
        let blocker = dir.join("blocker");
        fs::write(&blocker, b"a file, not a directory").unwrap();
        let under_file = blocker.join("state");
        let finish = settings_step(write_default(&under_file)).unwrap_err();
        assert_eq!(
            finish,
            (
                1,
                Some(
                    "codemode-gateway: setup failed: cannot write the default settings file"
                        .to_owned()
                ),
                None
            )
        );
        assert!(!under_file.exists());
        assert_eq!(fs::read(&blocker).unwrap(), b"a file, not a directory");
        // An injected failure of every kind is the same exit.
        for kind in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::NotFound,
            io::ErrorKind::Other,
        ] {
            assert_eq!(settings_step(Err(io::Error::from(kind))).unwrap_err().0, 1);
        }
        assert_eq!(settings_step(Ok(true)), Ok(true));
        assert_eq!(settings_step(Ok(false)), Ok(false));
        // A file already there is kept byte for byte.
        fs::write(dir.join("settings.json"), b"{\"version\":3}").unwrap();
        assert!(!write_default(&dir).unwrap());
        assert_eq!(
            fs::read(dir.join("settings.json")).unwrap(),
            b"{\"version\":3}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_equals_a_missing_file() {
        let dir = root("default");
        let missing = Configuration::select(&dir, None, None).unwrap();
        fs::write(dir.join("settings.json"), DEFAULT_SETTINGS).unwrap();
        let written = Configuration::select(&dir, None, None).unwrap();
        assert_eq!(missing.profile(), written.profile());
        assert_eq!(
            missing.registry(|_| None).servers().len(),
            written.registry(|_| None).servers().len()
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
