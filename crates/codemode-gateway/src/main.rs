//! The `codemode-gateway` executable: `serve` (R3, R6) and `doctor` (R10).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use codemode_gateway::doctor::{self, Inputs};
use codemode_gateway::downstream::{Launch, REVISIONS, SYNTH_EXE};
use codemode_gateway::guard::SessionEnd;
use codemode_gateway::job::{self, SelfJob};
use codemode_gateway::record::{self, JobResult, Record};
use codemode_gateway::root::root_from_current_exe;
use codemode_gateway::run::CoreLaunch;
use codemode_gateway::server;
use codemode_gateway::settings::Configuration;
use codemode_gateway::start::{self, Command, HINT_VAR, StartError};

fn main() {
    let args: Option<Vec<String>> = std::env::args_os()
        .skip(1)
        .map(|a| a.into_string().ok())
        .collect();
    let code = match args
        .ok_or(StartError::Usage)
        .and_then(|a| start::parse_args(&a))
    {
        Ok(a) if a.command == Command::Serve => serve(&a.profile),
        Ok(a) => doctor(&a.profile),
        Err(e) => Err(e),
    };
    let (code, line, deadline) = code.unwrap_or_else(|e| (2, Some(e.message()), None));
    // A Host that stops reading can leave a blocking stdout write holding the stdout lock, so the last line and the
    // flushes run on their own thread and are waited for only a bounded time: at most `FLUSH_WAIT`, and never past
    // the one absolute deadline the whole shutdown shares. The remaining time is taken at the receive itself.
    let _ = server::flush_within(deadline, move || {
        if let Some(line) = line {
            eprintln!("{line}");
        }
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
    });
    // Process exit, so neither the blocked stdin reader nor a blocked stdout write is waited for (R6).
    std::process::exit(code)
}

/// The directory of the running executable under the canonical root (layout already checked by R2).
fn exe_dir(root: &Path) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let profile_dir = exe.parent()?.file_name()?;
    Some(
        root.join("target")
            .join("gateway")
            .join("x86_64-pc-windows-msvc")
            .join(profile_dir),
    )
}

/// Exit code, an optional final stderr line and the shutdown's absolute end (when it had one).
type Finish = (i32, Option<&'static str>, Option<std::time::Instant>);

fn serve(name: &str) -> Result<Finish, StartError> {
    let root = root_from_current_exe()?;
    let dir = exe_dir(&root).ok_or(StartError::RootLayout)?;
    let settings = Configuration::load(&root)?;
    let profile = *settings.profile(name)?;
    let hint = start::enforce_hint(profile.mode, std::env::var(HINT_VAR).ok().as_deref())?;
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return Ok((1, None, None));
    };
    let publish = profile.record.then(|| {
        let mut writer = record::Writer::new(&root, std::process::id());
        server::reporting(
            Box::new(move |rec: &Record| writer.publish(rec).is_ok()),
            std::io::stderr(),
        )
    });
    let registration = settings.registration(name)?;
    let launch = if registration.learn() {
        Launch::Learn
    } else {
        Launch::Exe(dir)
    };
    let done = runtime.block_on(server::run_until(
        registration,
        name,
        profile,
        hint,
        Arc::new(SelfJob),
        launch,
        CoreLaunch::Exe(root.clone()),
        publish,
        tokio::io::stdin(),
        tokio::io::stdout(),
        console(),
    ));
    // The runtime is never dropped: dropping it would wait for the blocked stdin reader.
    std::mem::forget(runtime);
    Ok((
        if done.end == SessionEnd::Eof { 0 } else { 1 },
        done.line,
        Some(done.deadline.into_std()),
    ))
}

/// The cooperative console events (m2-run-code R8): Ctrl-C or Ctrl-Break. Without the handlers the default handling
/// stays, which ends the process: the Gateway-death path.
async fn console() {
    use tokio::signal::windows::{ctrl_break, ctrl_c};
    let (Ok(mut c), Ok(mut b)) = (ctrl_c(), ctrl_break()) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = c.recv() => {}
        _ = b.recv() => {}
    }
}

fn doctor(name: &str) -> Result<Finish, StartError> {
    let root = root_from_current_exe();
    let settings = root
        .as_deref()
        .map_err(|e| *e)
        .and_then(Configuration::load);
    let profile = settings
        .as_ref()
        .ok()
        .and_then(|s| s.profile(name).ok().copied());
    let hint_value = std::env::var(HINT_VAR).ok();
    let synth = root
        .as_deref()
        .ok()
        .and_then(exe_dir)
        .map_or(doctor::SynthCheck::Missing, |d| {
            doctor::check_synth(&d.join(SYNTH_EXE))
        });
    let core = root
        .as_deref()
        .map_or(doctor::SynthCheck::Missing, doctor::check_core);
    let revisions: Vec<&str> = REVISIONS.iter().map(|r| r.as_str()).collect();
    let inputs = Inputs {
        root: root.as_deref().map_err(|e| *e),
        settings: settings.as_ref().map(|_| ()).map_err(|e| *e),
        profile: profile.map(|p| (name, p)),
        hint: profile.map(|p| start::check_hint(p.mode, hint_value.as_deref())),
        job_probe: match job::probe() {
            Ok(()) => JobResult::Ok,
            Err(_) => JobResult::Failed,
        },
        synth,
        core,
        supported_revisions: &revisions,
    };
    let exact = settings.as_ref().is_ok_and(|s| s.v2());
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", doctor::build_for(&inputs, exact));
    Ok((0, None, None))
}
