//! The `--legacy-only` synth launch, for the targets that run a legacy synth (results.rs, generations.rs).

use std::process::Stdio;

use codemode_gateway::downstream::{Launch, Pipes, SYNTH_EXE};
use tokio::process::Command;

use super::synth::Synth;

impl Synth {
    /// synth started with --legacy-only, which only tests use.
    pub fn legacy_launch(&self) -> Launch {
        let exe = self.dir.join(SYNTH_EXE);
        let children = self.children.clone();
        Launch::Pipes(Box::new(move |_: &str| {
            let mut child = Command::new(&exe)
                .arg("--legacy-only")
                .current_dir(exe.parent().unwrap())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()?;
            let (Some(out), Some(input)) = (child.stdout.take(), child.stdin.take()) else {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            };
            children.lock().unwrap().push(child);
            Ok::<Pipes, std::io::Error>((Box::new(out), Box::new(input)))
        }))
    }
}
