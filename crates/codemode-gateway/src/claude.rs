//! `claude`: the scripts of one Claude Code session, asked for and answered in lines of JSON on stdin and stdout. The other
//! end is the body of the plugin's one tool, which makes each call as the app's own. This process has no tool.
//!
//! In: `{run,source,tools:[[name,description]]}` starts a script, `{run,call,value|error}` answers a call, `{run,look:true}`
//! asks for its output so far, `{run,stop:true}` ends it. Out: `{run,call,tool,input}`, `{run,drop}` for a call the script no
//! longer waits for, `{run,note}`, `{run,out:[items]}` after a look or when the script gives way, and last
//! `{run,done:[items],error?,stopped?}` with the output not sent before.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::exec::{self, Backlog, Cell, Engine, Item, Outcome, Said, Waiting};

/// The longest line: what the app can send at once.
const MAX_LINE: u64 = 4 * 1024 * 1024;
/// Scripts at the same time; more than have a place in the Workers would only wait.
const MAX_RUNS: usize = 256;
/// The name of the one look at each script.
const LOOK: &str = "app";
const LOOK_FOR: Duration = Duration::from_secs(3600);
/// How long the Workers may take to end by themselves after the app is gone.
const CLOSE: Duration = Duration::from_secs(15);

#[derive(Deserialize)]
struct Line {
    run: u64,
    source: Option<String>,
    #[serde(default)]
    tools: Vec<(String, String)>,
    call: Option<u64>,
    value: Option<Value>,
    error: Option<String>,
    #[serde(default)]
    look: bool,
    #[serde(default)]
    stop: bool,
}

/// A script and the word to end it.
type Held = (Cell, Arc<Notify>);
type Cells = Arc<Mutex<HashMap<u64, Held>>>;

fn lock(cells: &Cells) -> MutexGuard<'_, HashMap<u64, Held>> {
    cells.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The lines on their way to the app.
#[derive(Clone)]
struct Out {
    lines: mpsc::UnboundedSender<Waiting<(Value, String)>>,
    backlog: Arc<Backlog>,
    /// More waits than may, or nothing can be written any more.
    full: Arc<Notify>,
}

impl Out {
    fn send(&self, line: Value) {
        let text = format!("{line}\n");
        // The call of the line beside its text, for the look at whether it is still wanted.
        let call = json!({"run": line["run"], "call": line["call"]});
        let size = text.len() + 512;
        match self.backlog.admit((call, text), size) {
            Some(line) => drop(self.lines.send(line)),
            None => self.full.notify_one(),
        }
    }
}

/// Serves until the input ends or a line is not of this form.
pub async fn serve(
    engine: Arc<Engine>,
    input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin + Send + 'static,
) {
    let scripts = engine.session();
    let cells = Cells::default();
    let (lines, mut said) = mpsc::unbounded_channel();
    let full = Arc::new(Notify::new());
    let say = Out {
        lines,
        backlog: scripts.unread().clone(),
        full: full.clone(),
    };
    let writer = tokio::spawn({
        let (cells, full) = (cells.clone(), full.clone());
        async move {
            while let Some(line) = said.recv().await {
                let line: Waiting<(Value, String)> = line;
                let (call, text) = &line.item;
                // A call whose script ended while the line waited is not made any more.
                let run = call["run"].as_u64().unwrap_or_default();
                if !call["call"].is_null()
                    && lock(&cells)
                        .get(&run)
                        .is_none_or(|(cell, _)| cell.is_over())
                {
                    continue;
                }
                let written = output.write_all(text.as_bytes()).await;
                if written.is_err() || output.flush().await.is_err() {
                    // Nobody hears this process any more.
                    return full.notify_one();
                }
            }
        }
    });
    let held = |run: u64| lock(&cells).get(&run).cloned();
    let mut runs = JoinSet::new();
    let mut input = BufReader::new(input);
    let mut text = Vec::new();
    loop {
        text.clear();
        let mut line = (&mut input).take(MAX_LINE);
        let read = tokio::select! {
            read = line.read_until(b'\n', &mut text) => read,
            () = full.notified() => break,
        };
        if read.is_err() || text.last() != Some(&b'\n') {
            break;
        }
        let Ok(line) = serde_json::from_slice::<Line>(&text) else {
            break;
        };
        while runs.try_join_next().is_some() {}
        let run = line.run;
        if let Some(source) = line.source {
            let names: Vec<String> = line.tools.iter().map(|(name, _)| name.clone()).collect();
            let tools = line.tools.iter();
            let tools = exec::named(tools.map(|(name, about)| (&**name, &**about)));
            // Held until the script is in: its first call looks for it here.
            let mut all = lock(&cells);
            if all.contains_key(&run) {
                break;
            }
            let started = if all.len() < MAX_RUNS {
                scripts.start(&source, &tools, voice(run, names, say.clone()))
            } else {
                Err("Busy: too many scripts run at the same time. Nothing was started.".into())
            };
            match started {
                // The plugin tells a script that did not start from one that failed.
                Err(why) => {
                    say.send(json!({"run": run, "done": [], "error": why, "begun": false}));
                }
                Ok(cell) => {
                    let stop = Arc::new(Notify::new());
                    all.insert(run, (cell.clone(), stop.clone()));
                    drop(all);
                    let (say, cells) = (say.clone(), cells.clone());
                    runs.spawn(async move {
                        follow(run, &cell, &stop, &say).await;
                        lock(&cells).remove(&run);
                    });
                }
            }
        } else if let Some((cell, stop)) = held(run) {
            if let Some(call) = line.call {
                let value = line.value.unwrap_or_default();
                cell.answer(call, line.error.map_or_else(|| Ok(value.to_string()), Err));
            }
            if line.look {
                cell.yield_now(LOOK.into());
            }
            if line.stop {
                stop.notify_one();
            }
        }
    }
    scripts.close(Instant::now() + CLOSE).await;
    runs.shutdown().await;
    drop(say);
    writer.abort();
}

/// Passes on what a script says, with the names the app knows its tools by.
fn voice(run: u64, names: Vec<String>, say: Out) -> exec::Say {
    Arc::new(move |said| {
        let line = match said {
            Said::Call { call, tool, input } => {
                let input = input.and_then(|input| serde_json::from_str(&input).ok());
                json!({"run": run, "call": call, "tool": names[tool], "input": input.unwrap_or(Value::Null)})
            }
            Said::Dropped { call } => json!({"run": run, "drop": call}),
            Said::Notify(text) => json!({"run": run, "note": text}),
            Said::Closed { .. } => return,
        };
        say.send(line);
    })
}

/// Sends the output of a script each time it is handed out, and its end. A stop takes the place of the look, so the output
/// that is left comes with the end.
async fn follow(run: u64, cell: &Cell, stop: &Notify, say: &Out) {
    loop {
        let shown = tokio::select! {
            shown = cell.look(LOOK.into(), LOOK_FOR) => shown,
            () = stop.notified() => cell.terminate().await,
        };
        let none = Vec::new();
        let (items, end) = match &shown.outcome {
            Outcome::Yielded(items) => (items, None),
            Outcome::Terminated(items) => (items, Some(json!({"stopped": true}))),
            Outcome::Completed(items, error) => (items, Some(json!({"error": error}))),
            Outcome::Missing | Outcome::Watched => (&none, Some(json!({"stopped": true}))),
        };
        let items: Vec<Value> = items
            .iter()
            .map(|item| match item {
                Item::Text(text) => json!({"text": text}),
                Item::Image { url, .. } => json!({"image": url}),
                Item::Audio(url) => json!({"audio": url}),
            })
            .collect();
        let is_over = end.is_some();
        let mut line = end.unwrap_or(json!({}));
        line["run"] = run.into();
        line[if is_over { "done" } else { "out" }] = items.into();
        // The line is counted in place of what it was made from.
        drop(shown.arrived());
        say.send(line);
        if is_over {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::testing::engine;
    use tokio::io::{DuplexStream, Lines, ReadHalf, WriteHalf, split};

    struct App {
        output: Lines<BufReader<ReadHalf<DuplexStream>>>,
        input: WriteHalf<DuplexStream>,
    }

    impl App {
        async fn say(&mut self, line: Value) {
            self.input
                .write_all(format!("{line}\n").as_bytes())
                .await
                .unwrap();
        }

        async fn hear(&mut self) -> Value {
            serde_json::from_str(&self.output.next_line().await.unwrap().unwrap()).unwrap()
        }
    }

    fn app(engine: Arc<Engine>) -> (App, tokio::task::JoinHandle<()>) {
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        let (input, output) = split(theirs);
        let served = tokio::spawn(serve(engine, input, output));
        let (output, input) = split(ours);
        let output = BufReader::new(output).lines();
        (App { output, input }, served)
    }

    fn start(run: u64) -> Value {
        json!({"run": run, "source": "text(1)", "tools": [["mcp__a-b__c", "one"], ["Bash", "two"]]})
    }

    #[tokio::test]
    async fn a_script_calls_the_apps_tools_by_their_own_names() {
        let (engine, mut peers) = engine();
        let (mut app, served) = app(engine);
        app.say(start(7)).await;
        let mut core = peers.recv().await.unwrap();
        let run = core.open().await;
        assert!(
            run["code"]
                .as_str()
                .unwrap()
                .contains(r#"["mcp__a_b__c","Bash"]"#)
        );
        core.call(0, 0, json!({"t": 0, "a": "{\"x\":1}"})).await;
        core.call(0, 1, json!({"t": 1, "a": "{}"})).await;
        assert_eq!(
            app.hear().await,
            json!({"run": 7, "call": 1, "tool": "mcp__a-b__c", "input": {"x": 1}})
        );
        assert_eq!(app.hear().await["call"], 2);
        // An answer for a script that is not there changes nothing.
        app.say(json!({"run": 8, "call": 1, "value": 0})).await;
        app.say(json!({"run": 7, "call": 2, "error": "refused"}))
            .await;
        assert_eq!(core.answer().await, (1, json!({"e": "refused"})));
        app.say(json!({"run": 7, "call": 1, "value": {"text": "y"}}))
            .await;
        assert_eq!(core.answer().await, (0, json!({"v": {"text": "y"}})));
        core.call(0, 2, json!({"d": 1, "o": [{"t": "out"}], "e": "Error: x"}))
            .await;
        assert_eq!(
            app.hear().await,
            json!({"run": 7, "done": [{"text": "out"}], "error": "Error: x"})
        );
        drop(app);
        served.await.unwrap();
    }

    #[tokio::test]
    async fn a_script_that_does_not_start_says_so() {
        let (engine, _peers) = engine();
        let (mut app, served) = app(engine);
        app.say(json!({"run": 1, "source": " ".repeat(1 << 16), "tools": []}))
            .await;
        let end = app.hear().await;
        assert_eq!((&end["begun"], &end["done"]), (&json!(false), &json!([])));
        assert!(end["error"].as_str().unwrap().contains("too long"), "{end}");
        drop(app);
        served.await.unwrap();
    }

    #[tokio::test]
    async fn a_stopped_script_drops_its_calls_and_a_lost_app_ends_the_rest() {
        let (engine, mut peers) = engine();
        let (mut app, served) = app(engine);
        app.say(start(1)).await;
        let mut core = peers.recv().await.unwrap();
        core.open().await;
        core.call(0, 0, json!({"t": 1, "o": [{"t": "so far"}]}))
            .await;
        assert_eq!(app.hear().await["input"], Value::Null);
        app.say(json!({"run": 1, "stop": true})).await;
        assert_eq!(app.hear().await, json!({"run": 1, "drop": 1}));
        assert_eq!(
            app.hear().await,
            json!({"run": 1, "done": [{"text": "so far"}], "stopped": true})
        );
        assert_eq!(core.read().await["type"], "cancel");
        app.say(start(2)).await;
        // The same Worker takes it: it had room beside the first.
        core.run().await;
        core.result(0).await;
        drop(app);
        assert_eq!(core.read().await["type"], "stop");
        drop(core);
        served.await.unwrap();
    }

    #[tokio::test]
    async fn a_look_gives_the_output_so_far_and_the_end_only_the_rest() {
        let (engine, mut peers) = engine();
        let (mut app, served) = app(engine);
        app.say(start(3)).await;
        let mut core = peers.recv().await.unwrap();
        core.open().await;
        // Nothing yet: it is answered all the same.
        app.say(json!({"run": 3, "look": true})).await;
        assert_eq!(app.hear().await, json!({"run": 3, "out": []}));
        core.call(0, 0, json!({"t": 1, "o": [{"t": "one"}]})).await;
        assert_eq!(app.hear().await["call"], 1);
        app.say(json!({"run": 3, "look": true})).await;
        let out = json!({"run": 3, "out": [{"text": "one"}]});
        assert_eq!(app.hear().await, out);
        core.call(0, 1, json!({"d": 1, "o": [{"t": "two"}]})).await;
        // The call that is still open is dropped first.
        assert_eq!(app.hear().await, json!({"run": 3, "drop": 1}));
        let end = json!({"run": 3, "done": [{"text": "two"}], "error": null});
        assert_eq!(app.hear().await, end);
        // A look at a script that has ended changes nothing.
        app.say(json!({"run": 3, "look": true})).await;
        drop(app);
        served.await.unwrap();
    }

    #[tokio::test]
    async fn a_line_of_another_form_ends_the_service() {
        let (engine, mut peers) = engine();
        let (mut app, served) = app(engine);
        app.input.write_all(b"{\"run\":\"x\"}\n").await.unwrap();
        served.await.unwrap();
        assert!(peers.try_recv().is_err());
    }
}
