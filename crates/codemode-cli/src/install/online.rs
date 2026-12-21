//! The release edge of the product (S3 Network, Provenance, Children): `curl.exe` requests followed by hand,
//! `gh attestation verify`, the staged doctor and setup. Every child runs inside the guard (see [`guard`]) and through
//! [`run_bounded`]: its own kill-on-close Job, a deadline, a 2 s reap window, bounded output and no window.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use codemode_sandbox::windows::{Bounds, Cause, Ran, redact_io, run_bounded, system_dir};

use super::guard::{self, Guard};
use super::manifest::{MAX_FILE_BYTES, REPOSITORY, Source, asset_url};
use super::net::{self, CURL_SECONDS, CURL_TOO_LARGE, MAX_REDIRECTS, REDIRECTS};
use super::{Child, ERROR, Machine, REFUSED, Release, Stop, Target, VERIFY};

const SIGNER: &str = "wotjr1649/local-codemode/.github/workflows/release.yml";
const OUT_CAP: usize = 64 << 10;
const ERR_CAP: usize = 8 << 10;

/// Starts one bounded child; tests replace it.
pub trait Spawn {
    fn run(&mut self, image: &Path, args: &[&str], bounds: &Bounds) -> io::Result<Ran>;
}

pub struct Real;

impl Spawn for Real {
    fn run(&mut self, image: &Path, args: &[&str], bounds: &Bounds) -> io::Result<Ran> {
        run_bounded(image, args, bounds)
    }
}

/// The deadline of each child and the reap window after termination.
#[derive(Clone, Copy, Debug)]
pub struct Times {
    pub curl: Duration,
    pub gh: Duration,
    pub doctor: Duration,
    pub setup: Duration,
    pub reap: Duration,
}

pub const TIMES: Times = Times {
    // curl ends itself at --max-time; the margin covers its start and exit.
    curl: Duration::from_secs(CURL_SECONDS + 30),
    gh: Duration::from_secs(180),
    doctor: Duration::from_secs(30),
    setup: Duration::from_secs(60),
    reap: Duration::from_secs(2),
};

pub struct Online<S> {
    la: PathBuf,
    owner: String,
    curl: Option<PathBuf>,
    gh: Option<PathBuf>,
    times: Times,
    spawn: S,
}

impl Online<Real> {
    /// `curl.exe` of `GetSystemDirectoryW`, `gh.exe` of the path, this run's owner token.
    pub fn new(la: &Path) -> Self {
        let curl = system_dir().ok().map(|dir| dir.join("curl.exe"));
        Online::with(la, curl, find_gh(std::env::var_os("PATH")), TIMES, Real)
    }
}

impl<S: Spawn> Online<S> {
    pub fn with(
        la: &Path,
        curl: Option<PathBuf>,
        gh: Option<PathBuf>,
        times: Times,
        spawn: S,
    ) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        Self {
            la: la.to_owned(),
            owner: format!("{}-{nanos}", std::process::id()),
            curl,
            gh,
            times,
            spawn,
        }
    }

    /// One child inside the guard. A child not confirmed gone leaves the guard and stops the run; any other outcome,
    /// including a child that could not start, removes the guard first.
    fn child(
        &mut self,
        image: &Path,
        args: &[&str],
        deadline: Duration,
        out: Option<usize>,
    ) -> Result<io::Result<Ran>, Stop> {
        let guard = Guard::create(&self.la, &self.owner)?;
        let bounds = Bounds {
            out,
            err: ERR_CAP,
            deadline,
            reap: self.times.reap,
        };
        let ran = self.spawn.run(image, args, &bounds);
        if matches!(ran, Ok(Ran::NotReaped)) {
            return Err(guard::not_reaped());
        }
        guard.remove()?;
        Ok(ran)
    }

    /// GET with redirects followed by hand: the first URL in one of its two forms, every later hop checked before its
    /// request, at most [`MAX_REDIRECTS`] of them.
    fn get(&mut self, url: &str, label: &str) -> Result<Vec<u8>, Stop> {
        let failed = || Stop::new(ERROR, "download_failed", label);
        let oversize = || Stop::new(VERIFY, "oversize", "a download exceeds the size cap");
        if !net::first_url_ok(url) {
            return Err(Stop::new(
                VERIFY,
                "url_refused",
                "not an allowed release URL",
            ));
        }
        let curl = self.curl.clone().filter(|c| c.is_file()).ok_or_else(|| {
            Stop::new(
                REFUSED,
                "curl_missing",
                r"%SystemRoot%\System32\curl.exe was not found",
            )
        })?;
        let mut current = url.to_owned();
        for hop in 0..=MAX_REDIRECTS {
            if hop > 0 && !net::redirect_ok(&current) {
                return Err(Stop::new(
                    VERIFY,
                    "redirect_refused",
                    "a redirect target is not an allowed asset host",
                ));
            }
            let args = net::curl_args(&current);
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let cap = Some(MAX_FILE_BYTES as usize);
            match self.child(&curl, &args, self.times.curl, cap)? {
                Ok(Ran::Exited { code: 0, out, err }) => match net::reply(&err) {
                    Some((200, _)) => return Ok(out),
                    Some((status, location)) if REDIRECTS.contains(&status) => {
                        current = location.to_owned();
                    }
                    _ => return Err(failed()),
                },
                Ok(Ran::Exited {
                    code: CURL_TOO_LARGE,
                    ..
                })
                | Ok(Ran::Stopped(Cause::Overflow)) => return Err(oversize()),
                _ => return Err(failed()),
            }
        }
        Err(Stop::new(VERIFY, "redirect_refused", "too many redirects"))
    }

    /// A doctor or setup child as the core reads it: a child that did not exit is exit -1 with no output.
    fn tool(&mut self, image: &Path, args: &[&str], deadline: Duration) -> Result<Child, Stop> {
        Ok(match self.child(image, args, deadline, Some(OUT_CAP))? {
            Ok(Ran::Exited { code, out, err }) => Child {
                exit: code as i32,
                out,
                err,
            },
            _ => Child {
                exit: -1,
                ..Child::default()
            },
        })
    }
}

impl<S: Spawn> Release for Online<S> {
    fn sums(&mut self, version: Option<&str>) -> Result<(String, Vec<u8>), Stop> {
        let version = match version {
            Some(v) => v.to_owned(),
            None => net::latest_version(&self.get(net::API_URL, "latest release")?)?,
        };
        let sums = self.get(&asset_url(&version, "SHA256SUMS"), "SHA256SUMS")?;
        Ok((version, sums))
    }

    fn fetch(&mut self, target: &Target, dir: &Path) -> Result<(), Stop> {
        for asset in &target.assets {
            let dest = dir.join(asset.name);
            match &asset.source {
                Source::Url(url) => {
                    let bytes = self.get(url, asset.name)?;
                    write_new(&dest, &bytes)?;
                }
                Source::Path(path) => copy_local(path, &dest)?,
            }
        }
        Ok(())
    }

    fn provenance(&mut self, files: &[PathBuf], m: &mut impl Machine) -> Result<(), Stop> {
        let Some(gh) = self.gh.clone() else {
            m.say("provenance NOT verified: gh (GitHub CLI) was not found; only the SHA256SUMS hashes were checked.");
            m.say(&format!("To verify, install gh and run for each downloaded file: gh attestation verify <file> --repo {REPOSITORY} --signer-workflow {SIGNER}"));
            return Ok(());
        };
        for file in files {
            let name = file.file_name().map(|n| n.to_string_lossy().into_owned());
            let verified = match file.to_str() {
                Some(path) => {
                    let args = gh_args(path);
                    matches!(
                        self.child(&gh, &args, self.times.gh, None)?,
                        Ok(Ran::Exited { code: 0, .. })
                    )
                }
                None => false,
            };
            if !verified {
                m.warn(r#"codemode: provenance verification failed. If gh is not logged in or is too old, run "gh auth login" or update gh; to continue on the hashes alone, use --no-provenance."#);
                return Err(Stop::new(
                    VERIFY,
                    "provenance_failed",
                    name.unwrap_or_default(),
                ));
            }
        }
        Ok(())
    }

    fn staged_doctor(&mut self, core: &Path) -> Result<Child, Stop> {
        let deadline = self.times.doctor;
        self.tool(core, &["doctor", "--json"], deadline)
    }

    fn setup(&mut self, gateway: &Path) -> Result<Child, Stop> {
        let deadline = self.times.setup;
        self.tool(gateway, &["setup"], deadline)
    }
}

pub fn gh_args(file: &str) -> [&str; 7] {
    [
        "attestation",
        "verify",
        file,
        "--repo",
        REPOSITORY,
        "--signer-workflow",
        SIGNER,
    ]
}

/// The first `gh.exe` in an absolute directory of the path; relative entries are skipped.
pub fn find_gh(path: Option<OsString>) -> Option<PathBuf> {
    std::env::split_paths(&path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("gh.exe"))
        .find(|exe| exe.is_file())
}

fn write_new(dest: &Path, bytes: &[u8]) -> Result<(), Stop> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|e| Stop::new(ERROR, "staging_failed", redact_io(&e)))
}

/// The local-path form of `--release-json`: a regular file within the cap.
fn copy_local(source: &Path, dest: &Path) -> Result<(), Stop> {
    let meta = fs::metadata(source)
        .ok()
        .filter(|m| m.is_file())
        .ok_or_else(|| Stop::new(VERIFY, "release_json_invalid", "a path entry is not a file"))?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(Stop::new(VERIFY, "oversize", "a file exceeds the size cap"));
    }
    fs::copy(source, dest)
        .map(drop)
        .map_err(|e| Stop::new(ERROR, "staging_failed", redact_io(&e)))
}
