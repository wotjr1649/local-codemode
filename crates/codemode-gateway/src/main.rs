//! The `codemode-gateway` executable: `serve` (R3, R6) and `doctor` (R10).

use std::ffi::OsString;
use std::io::Write;
use std::sync::Arc;

use codemode_gateway::broker::Registration;
use codemode_gateway::codex::setup::{self as codex_setup, Places};
use codemode_gateway::doctor::{self, Inputs};
use codemode_gateway::downstream::{Environment, Launch, REVISIONS};
use codemode_gateway::guard::{SessionEnd, first_line};
use codemode_gateway::job::{self, SelfJob};
use codemode_gateway::record::{self, JobResult, Record};
use codemode_gateway::root::{hold_version_dir, install_dir_from_current_exe, pointer, state_root};
use codemode_gateway::run::CoreLaunch;
use codemode_gateway::server;
use codemode_gateway::settings::{self, Configuration, Host};
use codemode_gateway::setup;
use codemode_gateway::start::{
    self, CodexCommand, Command, HINT_VAR, HINT_WARNING, HintResult, Refusal, StartError,
};

fn main() {
    let args: Option<Vec<String>> = std::env::args_os()
        .skip(1)
        .map(|a| a.into_string().ok())
        .collect();
    let code = match args
        .ok_or(StartError::Usage)
        .and_then(|a| start::parse_args(&a))
    {
        Ok(a) => match a.command {
            Command::Serve => serve(a.host),
            Command::Doctor => doctor(a.host),
            Command::Setup => setup::run(),
            Command::Claude => claude(),
            Command::Codex(command) => codex(command),
            Command::Version => {
                println!("{}", env!("CARGO_PKG_VERSION"));
                Ok((0, None, None))
            }
        },
        Err(e) => Err(e.into()),
    };
    let (code, line, deadline) = code.unwrap_or_else(|r: Refusal| (2, Some(r.line()), None));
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

/// Exit code, an optional final stderr line and the shutdown's absolute end (when it had one).
type Finish = setup::Finish;

/// The repository-key source of a start (S2), read once and the same for every Host: a valid `CLAUDE_PROJECT_DIR`,
/// else a valid working directory.
fn key_source() -> Option<OsString> {
    settings::key_source(
        |name| std::env::var_os(name),
        || std::env::current_dir().ok().map(OsString::from),
    )
}

fn serve(host: Option<Host>) -> Result<Finish, Refusal> {
    let install = install_dir_from_current_exe()?;
    // install-layout S4: held until the process exits (the handle is closed by the OS then), so no sweep or uninstall
    // can rename the version directory this Gateway and its core and Worker run from.
    std::mem::forget(hold_version_dir(&install)?);
    let root = state_root(&install)?;
    if let Some(current) = pointer(&install)
        && current != env!("CARGO_PKG_VERSION")
    {
        // S6: one fixed line; serving goes on and nothing else follows from the pointer.
        eprintln!(
            "{}",
            start::version_notice(env!("CARGO_PKG_VERSION"), &current)
        );
    }
    let source = key_source();
    // An invalid settings file refuses here, before any stdio is read.
    let settings = Configuration::select(&root, host, source.as_deref())?;
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return Ok((1, None, None));
    };
    // S2: without `--host` the Host is taken once from the first client identity and frozen with its mode; the first
    // line is read again by the guard.
    let stdin = tokio::io::stdin();
    let (host, input) = if host.is_some() {
        (
            host,
            tokio::io::AsyncReadExt::chain(
                std::io::Cursor::new(Vec::new()),
                tokio::io::AsyncReadExt::take(stdin, u64::MAX),
            ),
        )
    } else {
        let (line, input) = runtime.block_on(first_line(stdin));
        let name = line.as_deref().and_then(start::client_name_of);
        (start::host_of_client(name.as_deref()), input)
    };
    let name = start::label(host);
    let profile = settings.profile_for(host);
    let hint = start::check_hint(profile.mode, std::env::var(HINT_VAR).ok().as_deref());
    if hint == HintResult::Contradiction {
        // The contradiction is a warning, not a refusal (I8).
        eprintln!("{HINT_WARNING}");
    }
    let publish = profile.record.then(|| {
        let mut writer = record::Writer::new(&root, std::process::id());
        server::reporting(
            Box::new(move |rec: &Record| writer.publish(rec).is_ok()),
            std::io::stderr(),
        )
    });
    // The registry snapshot (S2, S4): every reference is read once here, before any stdio is read.
    let registration = Registration::from(settings.registry(|name| std::env::var_os(name)));
    // Each registered server starts from its entry, with what the Gateway's own environment gives it (S5).
    let launch = Launch::Registry(Environment::read(settings::repository_key(
        source.as_deref(),
    )));
    let done = runtime.block_on(server::run_until(
        registration,
        name,
        profile,
        hint,
        Arc::new(SelfJob),
        launch,
        CoreLaunch::Exe(install),
        publish,
        input,
        tokio::io::stdout(),
        console(),
    ));
    // The runtime is never dropped: dropping it would wait for the blocked stdin reader.
    std::mem::forget(runtime);
    Ok((
        if done.end == SessionEnd::Eof { 0 } else { 1 },
        done.line.map(str::to_owned),
        Some(done.deadline.into_std()),
    ))
}

/// The scripts of one Claude Code session, until its plugin closes stdin.
fn claude() -> Result<Finish, Refusal> {
    let install = install_dir_from_current_exe()?;
    // As for `serve`: held until the process exits.
    std::mem::forget(hold_version_dir(&install)?);
    let job = Arc::new(SelfJob);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    // Contained first, so that no Worker can outlive this process.
    let (Ok(()), Ok(runtime)) = (job::JobProvider::contain_self(&*job), runtime) else {
        return Ok((1, Some("codemode-gateway: cannot start".into()), None));
    };
    let engine = codemode_gateway::exec::Engine::new(CoreLaunch::Exe(install), job);
    runtime.block_on(codemode_gateway::claude::serve(
        engine,
        tokio::io::stdin(),
        tokio::io::stdout(),
    ));
    // As in `serve`: a drop would wait for the blocked stdin reader.
    std::mem::forget(runtime);
    Ok((0, None, None))
}

/// The background server for Codex: its setup, its start at sign-in, the server itself and its removal.
fn codex(command: CodexCommand) -> Result<Finish, Refusal> {
    let install = install_dir_from_current_exe()?;
    let failed = |why: &str| Ok((1, Some(format!("codemode-gateway: {why}")), None));
    let Some(places) = Places::of(&state_root(&install)?) else {
        return failed("cannot find the folders of this user");
    };
    let program = codex_setup::find(std::env::var_os("PATH").as_deref());
    let gateway = install.join("codemode-gateway.exe");
    match command {
        CodexCommand::Setup { add } => {
            // The sign-in entry finds the Gateway through the pointer file, which only an installed one has.
            if pointer(&install).as_deref() != Some(env!("CARGO_PKG_VERSION")) {
                return failed("run this from the installed version of local-codemode");
            }
            match codex_setup::preview(&places, program.as_deref()) {
                Ok(text) => println!("{text}"),
                Err(why) => return failed(why),
            }
            let Some(program) = program.filter(|_| add) else {
                println!(
                    "Nothing was changed. 'codemode-gateway codex setup --add' adds the files and starts the server."
                );
                return Ok((0, None, None));
            };
            if let Err(why) = codex_setup::add(&places, &program) {
                return failed(why);
            }
            println!(
                "The files were added. Codex uses them once the lines above are in your settings."
            );
            match codex_setup::start(&places, &gateway) {
                Ok(text) => println!("{text}"),
                Err(why) => return failed(&why),
            }
        }
        CodexCommand::Start => match codex_setup::start(&places, &gateway) {
            Ok(text) => println!("{text}"),
            Err(why) => return failed(&why),
        },
        CodexCommand::Remove => match codex_setup::remove(&places) {
            Ok(text) => println!("{text}"),
            Err(why) => return failed(&why),
        },
        CodexCommand::Serve => {
            // As for `serve`: held until the process exits.
            std::mem::forget(hold_version_dir(&install)?);
            let first = "run 'codemode-gateway codex setup' first";
            let (Some(program), true) = (program, places.scripts().is_file()) else {
                return failed(first);
            };
            let Ok(held) = places.hold() else {
                return failed("the background server runs already");
            };
            // Removal may have taken the list just before.
            if !places.scripts().is_file() {
                return failed(first);
            }
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return failed("cannot start");
            };
            let end = runtime.block_on(codemode_gateway::codex::server::serve(
                install,
                &places,
                &program,
                async {
                    tokio::select! {
                        () = places.asked_to_stop() => {}
                        () = console() => {}
                    }
                },
            ));
            drop(held);
            let (code, line) = codex_setup::line(end);
            return Ok((code, line, None));
        }
    }
    Ok((0, None, None))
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

fn doctor(host: Option<Host>) -> Result<Finish, Refusal> {
    let name = start::label(host);
    let install = install_dir_from_current_exe();
    let root = install.as_deref().map_err(|e| *e).and_then(state_root);
    let settings = root
        .as_deref()
        .map_err(|e| Refusal::from(*e))
        .and_then(|root| Configuration::select(root, host, key_source().as_deref()));
    let profile = settings.as_ref().ok().map(Configuration::profile);
    let hint_value = std::env::var(HINT_VAR).ok();
    // References are read only to count the unresolved ones (S12); nothing is connected or started.
    let registry = settings
        .as_ref()
        .ok()
        .map(|c| c.registry(|name| std::env::var_os(name)));
    let core = install
        .as_deref()
        .map_or(doctor::SynthCheck::Missing, doctor::check_core);
    let worker = install
        .as_deref()
        .map_or(doctor::SynthCheck::Missing, doctor::check_worker);
    let os = install
        .as_deref()
        .map_or(doctor::OsCheck::UNAVAILABLE, |install| {
            doctor::core_doctor(install, doctor::CORE_DOCTOR_TIMEOUT)
        });
    let expected = install.as_deref().ok().and_then(pointer);
    let revisions: Vec<&str> = REVISIONS.iter().map(|r| r.as_str()).collect();
    let inputs = Inputs {
        root: root.as_deref().map_err(|e| *e),
        settings: settings.as_ref().map(|_| ()).map_err(Clone::clone),
        host,
        profile: profile.map(|p| (name, p)),
        hint: profile.map(|p| start::check_hint(p.mode, hint_value.as_deref())),
        job_probe: match job::probe() {
            Ok(()) => JobResult::Ok,
            Err(_) => JobResult::Failed,
        },
        registry: registry.as_ref(),
        core,
        worker,
        expected_version: expected.as_deref(),
        os,
        supported_revisions: &revisions,
    };
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", doctor::build(&inputs));
    Ok((0, None, None))
}
