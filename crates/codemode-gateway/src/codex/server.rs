//! `codex serve`: the installed Codex App Server as a child of this process, with this process as its script host.
//! A plain `codex` joins that App Server on its default socket.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::task::JoinSet;

use super::host::Host;
use super::os;
use super::setup::Places;
use crate::exec::Engine;
use crate::job::{JobProvider, SelfJob};
use crate::run::CoreLaunch;

/// The first Codex version whose connection protocol was tested. A later one has to pass the check first.
const OLDEST: [u32; 3] = [0, 180, 0];
pub const TOO_OLD: &str =
    "scripts of Codex need codex 0.180.0 or later; nothing was started or changed";

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Connections of the App Server at the same time; it shares one among its sessions.
const MAX_CONNECTIONS: usize = 16;

/// Why the server ended, or did not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// `codex remove` or the console asked for it.
    Asked,
    /// The App Server ended by itself.
    Child,
    Refused(&'static str),
}

/// Whether `version` is not older than the oldest one. A pre-release comes before its release.
pub fn is_supported(version: &str) -> bool {
    let version = version.split('+').next().unwrap_or_default();
    let (numbers, is_release) = match version.split_once('-') {
        Some((numbers, _)) => (numbers, false),
        None => (version, true),
    };
    let numbers: Option<Vec<u32>> = numbers.split('.').map(|part| part.parse().ok()).collect();
    numbers.is_some_and(|numbers| {
        numbers.len() == 3 && (numbers.as_slice(), is_release) >= (&OLDEST[..], true)
    })
}

/// Runs the server until its end. The caller holds the `running` file.
pub async fn serve(
    install: PathBuf,
    places: &Places,
    codex: &Path,
    stop: impl Future<Output = ()>,
) -> End {
    // First of all, so that no child can outlive this process.
    if SelfJob.contain_self().is_err() {
        return End::Refused("cannot keep child processes in a Job");
    }
    let version = match super::setup::supported(codex) {
        Ok(version) => version,
        Err(why) => return End::Refused(why),
    };
    if let Err(why) = places.is_free() {
        return End::Refused(why);
    }
    tokio::pin!(stop);
    if !places.has_passed(&version) {
        // The lists of another version may lack its models.
        if let Err(why) = super::setup::renew(places, codex) {
            return End::Refused(why);
        }
        match super::check::check(install.clone(), codex, places, &mut stop).await {
            // An update may have come during the check.
            Ok(true) if super::setup::supported(codex).as_ref() == Ok(&version) => {
                places.passed(&version);
            }
            Ok(true) => {
                return End::Refused(
                    "codex changed during the check; run 'codemode-gateway codex start' again",
                );
            }
            Ok(false) => return End::Asked,
            Err(why) => return End::Refused(why),
        }
    }
    let Ok((listener, address)) = os::listen() else {
        return End::Refused("cannot open a loopback port");
    };
    let Some(mut command) = command(codex, "unix://", address.port(), &places.scripts()) else {
        return End::Refused("the path of the model list cannot be used");
    };
    let Ok(child) = command.spawn() else {
        return End::Refused("cannot start the Codex App Server");
    };
    if !child.raw_handle().is_some_and(|child| SelfJob.holds(child)) {
        return End::Refused("the Codex App Server is not in the Job");
    }
    let engine = Engine::new(CoreLaunch::Exe(install), Arc::new(SelfJob));
    attend(listener, address, child, Host::new(engine), stop).await
}

/// The App Server, with this process's port as its script host and code mode on for every model. The user's own settings
/// stay as they are: both lines go to this child alone.
pub fn command(codex: &Path, listen: &str, port: u16, models: &Path) -> Option<Command> {
    // A JSON string is also a TOML string.
    let models = serde_json::to_string(models.to_str()?).ok()?;
    let mut command = Command::new(codex);
    command
        .args(["app-server", "--listen", listen, "--code-mode-host"])
        .arg(format!("http://127.0.0.1:{port}"))
        .args(["-c", "features.code_mode_host=true", "-c"])
        .arg(format!("model_catalog_json={models}"))
        .env("NO_PROXY", no_proxy(std::env::var("NO_PROXY").ok()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .kill_on_drop(true);
    Some(command)
}

/// The connection to this process never goes through a proxy.
fn no_proxy(set: Option<String>) -> String {
    match set.filter(|set| !set.trim().is_empty()) {
        Some(set) => format!("{set},127.0.0.1"),
        None => "127.0.0.1".into(),
    }
}

/// Serves the connections of `child`, and of no other process, until it ends or `stop` does.
pub async fn attend(
    listener: TcpListener,
    address: SocketAddr,
    mut child: Child,
    host: Arc<Host>,
    stop: impl Future<Output = ()>,
) -> End {
    let id = child.id();
    let mut connections = JoinSet::new();
    tokio::pin!(stop);
    let end = loop {
        tokio::select! {
            biased;
            _ = child.wait() => break End::Child,
            () = &mut stop => break End::Asked,
            accepted = listener.accept() => match accepted {
                // The child runs after the lookup, so the process that was found under its ID is the child.
                Ok((io, from)) => if id.is_some()
                    && connections.len() < MAX_CONNECTIONS
                    && os::owner(from, address) == id
                    && matches!(child.try_wait(), Ok(None))
                {
                    connections.spawn(host.clone().serve(io));
                },
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            },
            Some(_) = connections.join_next() => {}
        }
    };
    drop(listener);
    let _ = child.start_kill();
    connections.shutdown().await;
    host.close().await;
    let _ = child.wait().await;
    end
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::testing::engine;
    use h2::client;
    use std::io::Cursor;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpStream;

    const URL: &str = "CODEMODE_TEST_APP_SERVER";

    async fn opens_a_session(address: SocketAddr) -> bool {
        let io = TcpStream::connect(address).await.unwrap();
        let Ok((mut send, connection)) = client::Builder::new()
            .handshake::<_, Cursor<Vec<u8>>>(io)
            .await
        else {
            return false;
        };
        tokio::spawn(connection);
        let uri = format!("http://{address}/codex.code_mode.v1.CodeModeHost/OpenSession");
        let request = http::Request::post(uri)
            .header("content-type", "application/grpc")
            .body(())
            .unwrap();
        let Ok((response, mut body)) = send.send_request(request, false) else {
            return false;
        };
        body.send_data(Cursor::new(vec![0; 5]), true).unwrap();
        let Ok(response) = response.await else {
            return false;
        };
        response
            .into_body()
            .data()
            .await
            .is_some_and(|data| data.is_ok())
    }

    /// Not a test by itself: the App Server of the test below, which runs this executable again.
    #[tokio::test]
    async fn an_app_server_for_the_next_test() {
        let Some(address) = std::env::var(URL).ok().and_then(|url| url.parse().ok()) else {
            return;
        };
        assert!(opens_a_session(address).await);
        println!("opened");
        tokio::time::sleep(Duration::from_secs(60)).await;
    }

    #[tokio::test]
    async fn only_the_childs_connection_is_read_and_everything_ends_with_it() {
        for asked in [false, true] {
            let (engine, _peers) = engine();
            let host = Host::new(engine);
            let (listener, address) = os::listen().unwrap();
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "--nocapture",
                    "codex::server::tests::an_app_server_for_the_next_test",
                ])
                .env(URL, address.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let mut said = child.stdout.take().unwrap();
            let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
            let pid = child.id().unwrap();
            let served = tokio::spawn(attend(listener, address, child, host, async {
                let _ = stopped.await;
            }));
            let mut text = String::new();
            while !text.contains("opened") {
                let mut chunk = [0; 256];
                let got = said.read(&mut chunk).await.unwrap();
                assert_ne!(got, 0, "{text}");
                text.push_str(&String::from_utf8_lossy(&chunk[..got]));
            }
            // This process is not the child.
            assert!(!opens_a_session(address).await);
            if asked {
                stop.send(()).unwrap();
                assert_eq!(served.await.unwrap(), End::Asked);
            } else {
                let kill = std::process::Command::new("taskkill")
                    .args(["/F", "/PID", &pid.to_string()])
                    .stdout(Stdio::null())
                    .status();
                assert!(kill.unwrap().success());
                assert_eq!(served.await.unwrap(), End::Child);
                drop(stop);
            }
            assert!(
                TcpStream::connect(address).await.is_err(),
                "the port stayed open"
            );
        }
    }

    #[test]
    fn a_version_from_the_oldest_on_is_supported() {
        for version in [
            "0.180.0",
            "0.180.1",
            "0.181.0-alpha.33",
            "0.1000.0",
            "1.0.0",
        ] {
            assert!(is_supported(version), "{version}");
        }
        for version in [
            "0.179.9",
            "0.180.0-alpha.5.1",
            "0.18.0",
            "0.180",
            "",
            "x.y.z",
            "1.0.0.0",
        ] {
            assert!(!is_supported(version), "{version}");
        }
    }

    #[test]
    fn the_app_server_gets_its_host_and_its_list() {
        let models = Path::new(r"C:\a b\m.json");
        let command = command(Path::new("codex.exe"), "unix://", 5, models).unwrap();
        let args: Vec<_> = command
            .as_std()
            .get_args()
            .map(|a| a.to_str().unwrap())
            .collect();
        assert_eq!(
            args,
            [
                "app-server",
                "--listen",
                "unix://",
                "--code-mode-host",
                "http://127.0.0.1:5",
                "-c",
                "features.code_mode_host=true",
                "-c",
                r#"model_catalog_json="C:\\a b\\m.json""#,
            ]
        );
        assert_eq!(no_proxy(None), "127.0.0.1");
        assert_eq!(no_proxy(Some("a.b".into())), "a.b,127.0.0.1");
    }
}
