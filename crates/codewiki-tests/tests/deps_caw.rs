//! Probe tests of the facade `codewiki::deps::caw` (the Python package `caw`, coding-agent-wrapper 0.1.10).
//!
//! One test per probe recorded on the Python package `caw`. Each test runs the probe's cases against the facade, prints
//! them as the probe prints them (`_fakecli.show`: `== <title>` and the value as JSON, keys sorted, indent 1;
//! or on one line in wire order) after the probe's `clean()` (uuids, ports, random ids, temp paths), and
//! compares the text with the probe's recorded stdout, section by section.
//!
//! The probes never start the real CLIs: `_fakecli.sandbox()` puts two fake programs named `claude` and
//! `codex` first on PATH. Here the fakes are two `/bin/sh` scripts that run THIS test program again with the
//! test `fakecli` selected; that test, started that way, is the fake (it records argv, stdin, cwd, the MCP
//! config it is given and whether the servers answer, then prints the planned lines and exits with the
//! planned code). Started by the test runner, `fakecli` checks the fake itself.
//!
//! No network: the only sockets are the facade's tool servers and the probes' MCP client, on 127.0.0.1.
//! The environment and the current folder are the test's own (`py::env::isolate`), HOME / CAW_HOME /
//! CODEX_HOME are folders of the sandbox, the clock and the sleep of the limit waits are fixed through the
//! facade's seams (`Agent::with_clock`, `Agent::with_sleep`), as the probes fixed `datetime` and `time.sleep`.
//!
//! What the facade cannot show is taken out of both sides, and only that (each place says why):
//! probe 06 `state is the kit` (no `get_state` in the facade), probe 08 the sections "caw as installed" and
//! the "replaced" flags of "what importing caw_backend changed" (the facade has CodeWiki's two patches built
//! in, and patches nothing at run time: their argv are compared in the "with CodeWiki's patches"
//! twins).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codewiki::deps::caw::{
    self, Agent, AgentOptions, CawError, FixedClock, ParamKind, ParamSpec, SleepFn, ToolArgs,
    ToolCall, ToolContext, ToolDef, ToolGroup, ToolKit, ToolServerHandle, Trajectory, WallTime,
};
use codewiki::py::exceptions::PyException;
use codewiki::py::json::{dumps, loads, DumpOptions};
use serde_json::{json, Map, Value};

// =====================================================================================================
// _fakecli.py: show, clean, caught, traj_summary

/// What one probe printed, section by section.
#[derive(Default)]
struct Out {
    text: String,
}

impl Out {
    /// `fake.show(title, value)`: keys sorted, indent 1, non-ASCII kept.
    fn show(&mut self, title: &str, value: &Value) {
        let text = dumps(value, &DumpOptions::indent(1).sorted().unicode());
        self.text
            .push_str(&format!("== {title}\n{}\n", clean(&text)));
    }

    /// `fake.show(title, value, wire_order=True)`: one line, keys as they are.
    fn show_wire(&mut self, title: &str, value: &Value) {
        let text = dumps(value, &DumpOptions::default().unicode());
        self.text
            .push_str(&format!("== {title}\n{}\n", clean(&text)));
    }
}

/// The sections of a probe's output: (title, text under it).
fn sections(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.split_inclusive('\n') {
        if let Some(title) = line.strip_prefix("== ") {
            out.push((title.trim_end_matches('\n').to_string(), String::new()));
        } else if let Some(last) = out.last_mut() {
            last.1.push_str(line);
        } else {
            out.push((String::new(), line.to_string()));
        }
    }
    out
}

/// Compares the printed text with the recorded one; `skip(title, expected, actual)` gives the two texts
/// to compare for a section (the projection of the few sections the facade cannot show).
fn compare(probe: &str, recorded: &str, out: &Out, project: &dyn Fn(&str, &str) -> String) {
    let expected = sections(recorded);
    let actual = sections(&out.text);
    let mut failures = Vec::new();
    let titles_e: Vec<&String> = expected.iter().map(|(t, _)| t).collect();
    let titles_a: Vec<&String> = actual.iter().map(|(t, _)| t).collect();
    if titles_e != titles_a {
        failures.push(format!(
            "the sections differ:\n  expected: {titles_e:?}\n  actual:   {titles_a:?}"
        ));
    }
    for (title, text) in &expected {
        let Some((_, got)) = actual.iter().find(|(t, _)| t == title) else {
            continue;
        };
        let (want, got) = (project(title, text), project(title, got));
        if want != got {
            failures.push(format!(
                "section {title:?}\n--- expected\n{want}--- actual\n{got}"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{probe}: {} difference(s) from the recorded output:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

fn no_projection(_: &str, text: &str) -> String {
    text.to_string()
}

/// `_SERVER` of the probe has a look-ahead (no letter or digit after the 6 hex digits): done by hand.
fn replace_server_ids(text: &str) -> String {
    let re = regex::Regex::new(r"(codewiki_tools|probe_kit|general)_[0-9a-f]{6}").expect("regex");
    let mut out = String::new();
    let mut last = 0;
    for caps in re.captures_iter(text) {
        let m = caps.get(0).expect("match");
        let next = text[m.end()..].chars().next();
        if next.is_some_and(|c| c.is_ascii_alphanumeric()) {
            continue;
        }
        out.push_str(&text[last..m.start()]);
        out.push_str(&format!("{}_<hex6>", &caps[1]));
        last = m.end();
    }
    out.push_str(&text[last..]);
    out
}

/// `fake.clean`: what differs between two runs.
fn clean(text: &str) -> String {
    let uuid = regex::Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
        .expect("regex");
    let url =
        regex::Regex::new(r"http://127\.0\.0\.1:\d+/mcp/([A-Za-z0-9_]+?)_[0-9a-f]{6}/[0-9a-f]{6}")
            .expect("regex");
    let mcp_file = regex::Regex::new(r#"[^\s"']*caw_mcp_[A-Za-z0-9_]{8}\.json"#).expect("regex");
    let tmp = regex::Regex::new(r#"[^\s"']*caw-probe-[A-Za-z0-9_]{8}"#).expect("regex");
    let text = uuid.replace_all(text, "<uuid>");
    let text = url.replace_all(&text, "http://127.0.0.1:<port>/mcp/${1}_<hex6>/<hex6>");
    let text = replace_server_ids(&text);
    let text = mcp_file.replace_all(&text, "<tmp>/caw_mcp_<rand8>.json");
    tmp.replace_all(&text, "<sandbox>").into_owned()
}

/// `fake.caught`: the error's class and text.
fn raised(e: &CawError) -> Value {
    json!({"raised": e.class_name(), "message": e.to_string()})
}

/// `fake.traj_summary`: what CodeWiki reads of a Trajectory, and its turns as caw stores them.
fn traj_summary(traj: &Trajectory) -> Value {
    let d = traj.to_dict();
    json!({
        "result": traj.result(),
        "model": traj.model,
        "agent": traj.agent,
        "num_turns": traj.num_turns(),
        "total_tool_calls": traj.total_tool_calls(),
        "total_usage": traj.total_usage().to_dict(),
        "usage_limited": traj.usage_limited,
        "system_prompt": traj.system_prompt,
        "mcp_servers": d["mcp_servers"],
        "turns": d["turns"],
        "metadata": d["metadata"],
    })
}

/// `fake.caught(lambda: fake.traj_summary(agent.completion(..)))`.
fn caught_summary(result: Result<Trajectory, CawError>) -> Value {
    match result {
        Ok(traj) => traj_summary(&traj),
        Err(e) => raised(&e),
    }
}

/// `{k: summary[k] for k in keys} | {"turn_inputs": .., "turn_results": ..}` (probes 03, 05).
fn short_summary(summary: Value, keys: &[&str]) -> Value {
    let Value::Object(full) = summary else {
        return summary;
    };
    if !full.contains_key("turns") {
        return Value::Object(full);
    }
    let mut out = Map::new();
    for k in keys {
        out.insert(k.to_string(), full[*k].clone());
    }
    let turns = full["turns"].as_array().cloned().unwrap_or_default();
    let inputs: Vec<Value> = turns.iter().map(|t| t["input"].clone()).collect();
    let results: Vec<Value> = turns
        .iter()
        .map(|t| {
            let blocks = t["output"].as_array().cloned().unwrap_or_default();
            Value::Array(
                blocks
                    .iter()
                    .filter(|b| b["type"] == json!("text"))
                    .map(|b| b.get("text").cloned().unwrap_or(Value::Null))
                    .collect(),
            )
        })
        .collect();
    out.insert("turn_inputs".to_string(), Value::Array(inputs));
    out.insert("turn_results".to_string(), Value::Array(results));
    Value::Object(out)
}

/// Python's number for a sleep: an int when whole.
fn seconds(d: &Duration) -> Value {
    if d.subsec_nanos() == 0 {
        json!(d.as_secs())
    } else {
        json!(d.as_secs_f64())
    }
}

// =====================================================================================================
// The fake CLIs and the sandbox (`_fakecli.sandbox`, `plan`, `calls`)

const FAKE_SCRIPT: &str = "#!/bin/sh\nexec '@EXE@' --exact --nocapture --test-threads=1 -q fakecli -- \"$0\" \"$@\" 3>&1 1>/dev/null\n";

/// A fresh folder with the fakes, an empty HOME, CAW_HOME and CODEX_HOME, the display off, the current folder
/// `work`: the probes' `sandbox()`. The environment and the folder are the test thread's own.
struct Sandbox {
    root: PathBuf,
    _dir: tempfile::TempDir,
    _env: codewiki::py::env::EnvGuard,
}

impl Sandbox {
    fn new() -> Sandbox {
        let dir = tempfile::Builder::new()
            .prefix("caw-probe-")
            .rand_bytes(8)
            .tempdir()
            .expect("a temp folder");
        let root = std::fs::canonicalize(dir.path()).expect("the temp folder");
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).expect("bin");
        let exe = std::env::current_exe().expect("this test program");
        let script = FAKE_SCRIPT.replace("@EXE@", &exe.to_string_lossy());
        for name in ["claude", "codex"] {
            let path = bin.join(name);
            std::fs::write(&path, &script).expect("a fake CLI");
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        for name in ["home", "caw_home", "codex_home", "work", "tmp"] {
            std::fs::create_dir_all(root.join(name)).expect("a folder");
        }
        let env = codewiki::py::env::isolate();
        let p = |name: &str| root.join(name).to_string_lossy().into_owned();
        let set = codewiki::py::env::set;
        set("PATH", &format!("{}:/usr/bin:/bin", p("bin")));
        set("HOME", &p("home"));
        set("CAW_HOME", &p("caw_home"));
        set("CODEX_HOME", &p("codex_home"));
        set("FAKE_CLI_LOG", &p("calls.json"));
        set("FAKE_CLI_PLAN", &p("plan.json"));
        set("CAW_DEFAULTS_URL", "off");
        set("CAW_LOG", "off");
        // The temp files of the run (claude's MCP config) stay in the sandbox.
        set("TMPDIR", &p("tmp"));
        for name in [
            "CAW_MODEL",
            "CAW_EFFORT",
            "CAW_AUTOWAIT",
            "CAW_PROVIDER",
            "COLUMNS",
            "LINES",
        ] {
            codewiki::py::env::remove(name);
        }
        codewiki::py::env::chdir(&root.join("work")).expect("chdir work");
        let sandbox = Sandbox {
            root,
            _dir: dir,
            _env: env,
        };
        sandbox.plan(&json!({}));
        sandbox
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// `fake.plan({"claude": [{"stdout": [..], "stderr": "", "exit": 0}, ..]})`; forgets the calls.
    fn plan(&self, by_cli: &Value) {
        std::fs::write(self.path("plan.json"), by_cli.to_string()).expect("plan");
        let _ = std::fs::remove_file(self.path("calls.json"));
    }

    /// `fake.calls()`: the calls of the fakes since the last plan.
    fn calls(&self) -> Vec<Value> {
        match std::fs::read_to_string(self.path("calls.json")) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(Value::Array(items)) => items,
                _ => Vec::new(),
            },
            Err(_) => Vec::new(),
        }
    }
}

/// host and port of `http://host:port/...`.
fn host_port(url: &str) -> Option<(String, u16)> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split('/').next()?;
    let (host, port) = authority.rsplit_once(':')?;
    Some((host.to_string(), port.parse().ok()?))
}

/// `socket.create_connection((host, port), timeout)`.
fn answers(url: &str, timeout: Duration) -> bool {
    let Some((host, port)) = host_port(url) else {
        return false;
    };
    let Ok(addrs) = (host.as_str(), port).to_socket_addrs() else {
        return false;
    };
    let addrs: Vec<SocketAddr> = addrs.collect();
    addrs
        .iter()
        .any(|a| TcpStream::connect_timeout(a, timeout).is_ok())
}

/// The fake CLI, when this program is started by a fake script (the probes' `_FAKE`).
fn run_as_fake_cli() -> ! {
    let args: Vec<String> = std::env::args().collect();
    let start = args
        .iter()
        .position(|a| a == "--")
        .map_or(args.len(), |i| i + 1);
    let mut argv: Vec<String> = args[start..].to_vec();
    let name = argv
        .first()
        .and_then(|a| Path::new(a).file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(first) = argv.first_mut() {
        first.clone_from(&name);
    }
    let log = std::env::var("FAKE_CLI_LOG").expect("FAKE_CLI_LOG");
    let mut calls: Vec<Value> = std::fs::read_to_string(&log)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    let mine = calls.iter().filter(|c| c["argv"][0] == json!(name)).count();
    let mut stdin = String::new();
    let _ = std::io::stdin().read_to_string(&mut stdin);
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut call = Map::new();
    call.insert("argv".to_string(), json!(argv));
    call.insert("stdin".to_string(), json!(stdin));
    call.insert("cwd".to_string(), json!(cwd));
    let mut urls: Vec<String> = argv
        .iter()
        .filter(|a| a.starts_with("mcp_servers.") && a.contains(".url="))
        .map(|a| {
            a.split_once('=')
                .map_or("", |(_, v)| v)
                .trim_matches('"')
                .to_string()
        })
        .collect();
    if let Some(i) = argv.iter().position(|a| a == "--mcp-config") {
        let text = std::fs::read_to_string(&argv[i + 1]).unwrap_or_default();
        call.insert("mcp_config_file_text".to_string(), json!(text));
        if let Ok(Value::Object(config)) = serde_json::from_str::<Value>(&text) {
            if let Some(Value::Object(servers)) = config.get("mcpServers") {
                for server in servers.values() {
                    urls.push(
                        server
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    );
                }
            }
        }
    }
    if !urls.is_empty() {
        let listening: Vec<bool> = urls
            .iter()
            .map(|u| answers(u, Duration::from_secs(5)))
            .collect();
        call.insert("mcp_servers_listening".to_string(), json!(listening));
    }
    calls.push(Value::Object(call));
    std::fs::write(&log, Value::Array(calls).to_string()).expect("the call log");
    let plan_path = std::env::var("FAKE_CLI_PLAN").expect("FAKE_CLI_PLAN");
    let plan: Value = serde_json::from_str(&std::fs::read_to_string(plan_path).expect("plan"))
        .expect("plan JSON");
    let steps = plan
        .get(&name)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let step = if steps.is_empty() {
        json!({})
    } else {
        steps[mine.min(steps.len() - 1)].clone()
    };
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/fd/3")
        .expect("the real stdout (fd 3)");
    for line in step
        .get("stdout")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let text = match &line {
            Value::String(s) => s.clone(),
            other => dumps(other, &DumpOptions::default()),
        };
        out.write_all(format!("{text}\n").as_bytes())
            .expect("stdout");
    }
    out.flush().expect("stdout");
    drop(out);
    let stderr = step
        .get("stderr")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let _ = std::io::stderr().write_all(stderr.as_bytes());
    let code = step.get("exit").and_then(Value::as_i64).unwrap_or(0);
    std::process::exit(code as i32)
}

/// The probes start servers on free ports and check that a stopped server's port no longer
/// answers: `cargo test` runs the tests of this file as threads of one process, where another test
/// could take that port at once, so they take turns.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `_fakecli.py`. Started by a fake script: the fake CLI. Started by the test runner: a check of the fake
/// (the probe itself prints only "helper of the caw probes: fake claude / codex CLIs (not a probe)").
#[test]
fn fakecli() {
    let _serial = serial();
    if std::env::var_os("FAKE_CLI_LOG").is_some() {
        run_as_fake_cli();
    }
    let sandbox = Sandbox::new();
    sandbox.plan(
        &json!({"claude": [{"stdout": [{"a": 1, "b": "é"}, "plain"], "stderr": "err", "exit": 3}]}),
    );
    let mut command = std::process::Command::new(sandbox.path("bin").join("claude"));
    command
        .args(["-p", "x y"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    codewiki::py::env::apply_to(&mut command);
    let mut child = command.spawn().expect("the fake runs");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"the prompt")
        .expect("stdin");
    let output = child.wait_with_output().expect("the fake ends");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "{\"a\": 1, \"b\": \"\\u00e9\"}\nplain\n"
    );
    assert_eq!(String::from_utf8_lossy(&output.stderr), "err");
    assert_eq!(output.status.code(), Some(3));
    let work = sandbox.path("work").to_string_lossy().into_owned();
    assert_eq!(
        sandbox.calls(),
        vec![json!({"argv": ["claude", "-p", "x y"], "stdin": "the prompt", "cwd": work})]
    );
}

// =====================================================================================================
// Shared pieces of the probes

/// 2026-03-10 14:20:30 UTC, the clock of probes 03 and 05 (local time is the same wall clock).
fn fixed_clock() -> Arc<FixedClock> {
    Arc::new(FixedClock {
        utc: (1_773_152_430, 0),
        local: WallTime {
            year: 2026,
            month: 3,
            day: 10,
            hour: 14,
            minute: 20,
            second: 30,
            microsecond: 0,
        },
    })
}

/// `Agent(provider=.., model=.., tools=.., system_prompt=.., tool_servers=..)`.
fn agent(
    provider: &str,
    model: Option<&str>,
    tools: Option<ToolGroup>,
    system_prompt: Option<&str>,
    kits: Vec<ToolKit>,
) -> Result<Agent, CawError> {
    Agent::new(AgentOptions {
        provider: provider.to_string(),
        model: model.map(str::to_string),
        system_prompt: system_prompt.map(str::to_string),
        tools,
        tool_servers: kits,
    })
}

/// An agent whose limit waits are recorded, not slept, on the fixed clock.
fn recorded_sleeps(a: Agent) -> (Agent, Arc<Mutex<Vec<Duration>>>) {
    let sleeps = Arc::new(Mutex::new(Vec::new()));
    let keep = sleeps.clone();
    let sleep: SleepFn = Arc::new(move |d| keep.lock().unwrap().push(d));
    (a.with_clock(fixed_clock()).with_sleep(sleep), sleeps)
}

const READER: ToolGroup = ToolGroup::READER;
const AGENT_GROUP: ToolGroup = ToolGroup::READER.union(ToolGroup::PARALLEL);
const EXEC_GROUP: ToolGroup = AGENT_GROUP.union(ToolGroup::EXEC);

// =====================================================================================================
// 01_tool_groups.py

const RECORDED_01: &str = r##"== flag values
{
 "EXEC": 4,
 "INTERACTION": 32,
 "PARALLEL": 16,
 "READER": 1,
 "WEB": 8,
 "WRITER": 2
}
== ALL / NO_INTERACTION
{
 "ALL": 63,
 "NO_INTERACTION": 31
}
== union values
{
 "ALL": 63,
 "READER": 1,
 "READER|PARALLEL": 17,
 "READER|PARALLEL|EXEC": 21,
 "default (ALL - INTERACTION)": 31
}
== union is idempotent
true
== claude_code restrictions for READER
{
 "kwargs": {
  "disallowed_tools": [
   "Write",
   "Edit",
   "NotebookEdit",
   "Bash",
   "WebFetch",
   "WebSearch",
   "Task",
   "TaskOutput",
   "TaskStop",
   "AskUserQuestion"
  ]
 },
 "log": []
}
== claude_code restrictions for READER|PARALLEL
{
 "kwargs": {
  "disallowed_tools": [
   "Write",
   "Edit",
   "NotebookEdit",
   "Bash",
   "WebFetch",
   "WebSearch",
   "AskUserQuestion"
  ]
 },
 "log": []
}
== claude_code restrictions for READER|PARALLEL|EXEC
{
 "kwargs": {
  "disallowed_tools": [
   "Write",
   "Edit",
   "NotebookEdit",
   "WebFetch",
   "WebSearch",
   "AskUserQuestion"
  ]
 },
 "log": []
}
== claude_code restrictions for default (ALL - INTERACTION)
{
 "kwargs": {
  "disallowed_tools": [
   "AskUserQuestion"
  ]
 },
 "log": []
}
== claude_code restrictions for ALL
{
 "kwargs": {},
 "log": []
}
== claude_code restrictions for an empty group
{
 "message": "ToolGroup must not be empty — at least one group is required.",
 "raised": "ValueError"
}
== codex restrictions for READER
{
 "kwargs": {
  "sandbox": "read-only"
 },
 "log": [
  "WARNING caw.providers.codex: Codex provider cannot enforce per-tool restrictions for PARALLEL, WEB, INTERACTION; these distinctions are lost in sandbox-level mapping."
 ]
}
== codex restrictions for READER|PARALLEL
{
 "kwargs": {
  "sandbox": "read-only"
 },
 "log": [
  "WARNING caw.providers.codex: Codex provider cannot enforce per-tool restrictions for WEB, INTERACTION; these distinctions are lost in sandbox-level mapping."
 ]
}
== codex restrictions for READER|PARALLEL|EXEC
{
 "kwargs": {
  "sandbox": "danger-full-access"
 },
 "log": [
  "WARNING caw.providers.codex: Codex provider cannot enforce per-tool restrictions for WEB, INTERACTION; these distinctions are lost in sandbox-level mapping."
 ]
}
== codex restrictions for default (ALL - INTERACTION)
{
 "kwargs": {
  "sandbox": "danger-full-access"
 },
 "log": [
  "WARNING caw.providers.codex: Codex provider cannot enforce per-tool restrictions for INTERACTION; these distinctions are lost in sandbox-level mapping."
 ]
}
== codex restrictions for ALL
{
 "kwargs": {},
 "log": []
}
== codex restrictions for an empty group
{
 "message": "ToolGroup must not be empty — at least one group is required.",
 "raised": "ValueError"
}
"##;

#[test]
fn p01_tool_groups() {
    let _serial = serial();
    let _process = caw::fresh_process_state();
    let _sandbox = Sandbox::new();
    let capture = codewiki::py::logging::capture();
    capture.set_level(10, "caw");
    let mut out = Out::default();
    let flags = [
        ("READER", ToolGroup::READER),
        ("WRITER", ToolGroup::WRITER),
        ("EXEC", ToolGroup::EXEC),
        ("WEB", ToolGroup::WEB),
        ("PARALLEL", ToolGroup::PARALLEL),
        ("INTERACTION", ToolGroup::INTERACTION),
    ];
    let mut m = Map::new();
    for (name, g) in flags {
        m.insert(name.to_string(), json!(g.bits()));
    }
    out.show("flag values", &Value::Object(m));
    out.show(
        "ALL / NO_INTERACTION",
        &json!({"ALL": ToolGroup::ALL.bits(), "NO_INTERACTION": ToolGroup::NO_INTERACTION.bits()}),
    );
    let groups = [
        ("READER", ToolGroup::READER),
        ("READER|PARALLEL", ToolGroup::READER | ToolGroup::PARALLEL),
        (
            "READER|PARALLEL|EXEC",
            ToolGroup::READER | ToolGroup::PARALLEL | ToolGroup::EXEC,
        ),
        (
            "default (ALL - INTERACTION)",
            ToolGroup::ALL - ToolGroup::INTERACTION,
        ),
        ("ALL", ToolGroup::ALL),
    ];
    let mut m = Map::new();
    for (name, g) in groups {
        m.insert(name.to_string(), json!(g.bits()));
    }
    out.show("union values", &Value::Object(m));
    out.show(
        "union is idempotent",
        &json!((AGENT_GROUP | ToolGroup::READER) == AGENT_GROUP),
    );

    let log_lines = |capture: &codewiki::py::logging::Capture| -> Value {
        json!(capture
            .records()
            .iter()
            .map(|r| format!("{} {}: {}", r.levelname, r.name, r.message))
            .collect::<Vec<_>>())
    };
    for provider in ["claude_code", "codex"] {
        let restrictions = |g: ToolGroup| -> Result<Value, CawError> {
            if provider == "claude_code" {
                let tools = caw::claude_code::resolve_tool_restrictions(g)?;
                Ok(if tools.is_empty() {
                    json!({})
                } else {
                    json!({"disallowed_tools": tools})
                })
            } else {
                let sandbox = caw::codex::resolve_tool_restrictions(g)?;
                Ok(match sandbox {
                    Some(s) => json!({"sandbox": s}),
                    None => json!({}),
                })
            }
        };
        for (label, g) in groups {
            capture.clear();
            let kwargs = restrictions(g).unwrap_or_else(|e| raised(&e));
            out.show(
                &format!("{provider} restrictions for {label}"),
                &json!({"kwargs": kwargs, "log": log_lines(&capture)}),
            );
        }
        out.show(
            &format!("{provider} restrictions for an empty group"),
            &restrictions(ToolGroup::empty()).unwrap_or_else(|e| raised(&e)),
        );
    }
    compare("01_tool_groups", RECORDED_01, &out, &no_projection);
}

// =====================================================================================================
// 02_claude_completion.py

const RECORDED_02: &str = r##"== complete: model + system prompt
{
 "calls": [
  {
   "argv": [
    "claude",
    "-p",
    "--verbose",
    "--output-format",
    "stream-json",
    "--dangerously-skip-permissions",
    "--disallowedTools",
    "Write,Edit,NotebookEdit,Bash,WebFetch,WebSearch,Task,TaskOutput,TaskStop,AskUserQuestion",
    "--model",
    "claude-sonnet-4-6",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "You are a clustering assistant."
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components.\nSecond line."
  }
 ],
 "trajectory": {
  "agent": "claude_code",
  "mcp_servers": [],
  "metadata": {},
  "model": "claude-sonnet-4-6",
  "num_turns": 1,
  "result": "<GROUPED_COMPONENTS>{}</GROUPED_COMPONENTS>",
  "system_prompt": "You are a clustering assistant.",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 30,
   "cache_write_tokens": 40,
   "cost_usd": 0.0123,
   "input_tokens": 10,
   "output_tokens": 20
  },
  "turns": [
   {
    "duration_ms": 1234,
    "input": "Group these components.\nSecond line.",
    "output": [
     {
      "text": "<GROUPED_COMPONENTS>{}</GROUPED_COMPONENTS>",
      "type": "text"
     }
    ],
    "usage": {
     "cache_read_tokens": 30,
     "cache_write_tokens": 40,
     "cost_usd": 0.0123,
     "input_tokens": 10,
     "output_tokens": 20
    }
   }
  ],
  "usage_limited": false
 }
}
== complete: no model, no system prompt
{
 "calls": [
  {
   "argv": [
    "claude",
    "-p",
    "--verbose",
    "--output-format",
    "stream-json",
    "--dangerously-skip-permissions",
    "--disallowedTools",
    "Write,Edit,NotebookEdit,Bash,WebFetch,WebSearch,Task,TaskOutput,TaskStop,AskUserQuestion",
    "--session-id",
    "<uuid>"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components.\nSecond line."
  }
 ],
 "trajectory": {
  "agent": "claude_code",
  "mcp_servers": [],
  "metadata": {},
  "model": "claude-sonnet-4-6",
  "num_turns": 1,
  "result": "answer",
  "system_prompt": "",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 30,
   "cache_write_tokens": 40,
   "cost_usd": 0.0123,
   "input_tokens": 10,
   "output_tokens": 20
  },
  "turns": [
   {
    "duration_ms": 1234,
    "input": "Group these components.\nSecond line.",
    "output": [
     {
      "text": "answer",
      "type": "text"
     }
    ],
    "usage": {
     "cache_read_tokens": 30,
     "cache_write_tokens": 40,
     "cost_usd": 0.0123,
     "input_tokens": 10,
     "output_tokens": 20
    }
   }
  ],
  "usage_limited": false
 }
}
== complete: CAW_MODEL and CAW_EFFORT set, no model given
{
 "calls": [
  {
   "argv": [
    "claude",
    "-p",
    "--verbose",
    "--output-format",
    "stream-json",
    "--dangerously-skip-permissions",
    "--disallowedTools",
    "Write,Edit,NotebookEdit,Bash,WebFetch,WebSearch,Task,TaskOutput,TaskStop,AskUserQuestion",
    "--model",
    "opus",
    "--effort",
    "high",
    "--session-id",
    "<uuid>"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components.\nSecond line."
  }
 ],
 "trajectory": {
  "agent": "claude_code",
  "mcp_servers": [],
  "metadata": {},
  "model": "opus",
  "num_turns": 1,
  "result": "a",
  "system_prompt": "",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 30,
   "cache_write_tokens": 40,
   "cost_usd": 0.0123,
   "input_tokens": 10,
   "output_tokens": 20
  },
  "turns": [
   {
    "duration_ms": 1234,
    "input": "Group these components.\nSecond line.",
    "output": [
     {
      "text": "a",
      "type": "text"
     }
    ],
    "usage": {
     "cache_read_tokens": 30,
     "cache_write_tokens": 40,
     "cost_usd": 0.0123,
     "input_tokens": 10,
     "output_tokens": 20
    }
   }
  ],
  "usage_limited": false
 }
}
== complete: CAW_MODEL set, model given
{
 "calls": [
  {
   "argv": [
    "claude",
    "-p",
    "--verbose",
    "--output-format",
    "stream-json",
    "--dangerously-skip-permissions",
    "--disallowedTools",
    "Write,Edit,NotebookEdit,Bash,WebFetch,WebSearch,Task,TaskOutput,TaskStop,AskUserQuestion",
    "--model",
    "sonnet",
    "--effort",
    "high",
    "--session-id",
    "<uuid>"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components.\nSecond line."
  }
 ],
 "trajectory": {
  "agent": "claude_code",
  "mcp_servers": [],
  "metadata": {},
  "model": "sonnet",
  "num_turns": 1,
  "result": "a",
  "system_prompt": "",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 30,
   "cache_write_tokens": 40,
   "cost_usd": 0.0123,
   "input_tokens": 10,
   "output_tokens": 20
  },
  "turns": [
   {
    "duration_ms": 1234,
    "input": "Group these components.\nSecond line.",
    "output": [
     {
      "text": "a",
      "type": "text"
     }
    ],
    "usage": {
     "cache_read_tokens": 30,
     "cache_write_tokens": 40,
     "cost_usd": 0.0123,
     "input_tokens": 10,
     "output_tokens": 20
    }
   }
  ],
  "usage_limited": false
 }
}
== events: thinking, text, tool calls and their results
{
 "calls": [
  {
   "argv": [
    "claude",
    "-p",
    "--verbose",
    "--output-format",
    "stream-json",
    "--dangerously-skip-permissions",
    "--disallowedTools",
    "Write,Edit,NotebookEdit,Bash,WebFetch,WebSearch,Task,TaskOutput,TaskStop,AskUserQuestion",
    "--model",
    "claude-sonnet-4-6",
    "--session-id",
    "<uuid>"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components.\nSecond line."
  }
 ],
 "trajectory": {
  "agent": "claude_code",
  "mcp_servers": [],
  "metadata": {},
  "model": "claude-sonnet-4-6",
  "num_turns": 1,
  "result": "Final answer.",
  "system_prompt": "",
  "total_tool_calls": 3,
  "total_usage": {
   "cache_read_tokens": 30,
   "cache_write_tokens": 40,
   "cost_usd": 0.0123,
   "input_tokens": 10,
   "output_tokens": 20
  },
  "turns": [
   {
    "duration_ms": 1234,
    "input": "Group these components.\nSecond line.",
    "output": [
     {
      "text": "Let me read.",
      "type": "thinking"
     },
     {
      "text": "Reading files.",
      "type": "text"
     },
     {
      "arguments": {
       "file_path": "a.py",
       "limit": 5
      },
      "id": "toolu_1",
      "name": "Read",
      "output": "1\tprint('a')",
      "type": "tool_use"
     },
     {
      "arguments": {
       "component_ids": [
        "a.py::A"
       ]
      },
      "id": "toolu_2",
      "name": "mcp__codewiki_tools__read_code_components",
      "output": "# Component a.py::A:\nclass A: pass\n\n",
      "type": "tool_use"
     },
     {
      "arguments": {},
      "id": "toolu_3",
      "is_error": true,
      "name": "Grep",
      "output": "part one\npart two",
      "type": "tool_use"
     },
     {
      "text": "First answer.",
      "type": "text"
     },
     {
      "text": "Final answer.",
      "type": "text"
     }
    ],
    "usage": {
     "cache_read_tokens": 30,
     "cache_write_tokens": 40,
     "cost_usd": 0.0123,
     "input_tokens": 10,
     "output_tokens": 20
    }
   }
  ],
  "usage_limited": false
 }
}
== events: tool call only, no text, no result event
{
 "calls": [
  {
   "argv": [
    "claude",
    "-p",
    "--verbose",
    "--output-format",
    "stream-json",
    "--dangerously-skip-permissions",
    "--disallowedTools",
    "Write,Edit,NotebookEdit,Bash,WebFetch,WebSearch,Task,TaskOutput,TaskStop,AskUserQuestion",
    "--session-id",
    "<uuid>"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components.\nSecond line."
  }
 ],
 "trajectory": {
  "agent": "claude_code",
  "mcp_servers": [],
  "metadata": {},
  "model": "",
  "num_turns": 1,
  "result": "",
  "system_prompt": "",
  "total_tool_calls": 1,
  "total_usage": {
   "cache_read_tokens": 0,
   "cache_write_tokens": 0,
   "cost_usd": 0.0,
   "input_tokens": 0,
   "output_tokens": 0
  },
  "turns": [
   {
    "duration_ms": 0,
    "input": "Group these components.\nSecond line.",
    "output": [
     {
      "arguments": {},
      "id": "t1",
      "name": "Read",
      "output": "",
      "type": "tool_use"
     }
    ],
    "usage": {
     "cache_read_tokens": 0,
     "cache_write_tokens": 0,
     "cost_usd": 0.0,
     "input_tokens": 0,
     "output_tokens": 0
    }
   }
  ],
  "usage_limited": false
 }
}
== events: nothing printed, exit 0
{
 "calls": [
  {
   "argv": [
    "claude",
    "-p",
    "--verbose",
    "--output-format",
    "stream-json",
    "--dangerously-skip-permissions",
    "--disallowedTools",
    "Write,Edit,NotebookEdit,Bash,WebFetch,WebSearch,Task,TaskOutput,TaskStop,AskUserQuestion",
    "--session-id",
    "<uuid>"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components.\nSecond line."
  }
 ],
 "trajectory": {
  "agent": "claude_code",
  "mcp_servers": [],
  "metadata": {},
  "model": "",
  "num_turns": 1,
  "result": "",
  "system_prompt": "",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 0,
   "cache_write_tokens": 0,
   "cost_usd": 0.0,
   "input_tokens": 0,
   "output_tokens": 0
  },
  "turns": [
   {
    "duration_ms": 0,
    "input": "Group these components.\nSecond line.",
    "output": [],
    "usage": {
     "cache_read_tokens": 0,
     "cache_write_tokens": 0,
     "cost_usd": 0.0,
     "input_tokens": 0,
     "output_tokens": 0
    }
   }
  ],
  "usage_limited": false
 }
}
== nonzero exit, no stdout
{
 "calls": 1,
 "result": {
  "message": "claude CLI exited with code 1: Invalid API key\n",
  "raised": "RuntimeError"
 }
}
== nonzero exit, some stdout
{
 "agent": "claude_code",
 "mcp_servers": [],
 "metadata": {},
 "model": "",
 "num_turns": 1,
 "result": "",
 "system_prompt": "",
 "total_tool_calls": 0,
 "total_usage": {
  "cache_read_tokens": 0,
  "cache_write_tokens": 0,
  "cost_usd": 0.0,
  "input_tokens": 0,
  "output_tokens": 0
 },
 "turns": [
  {
   "duration_ms": 0,
   "input": "hi",
   "output": [],
   "usage": {
    "cache_read_tokens": 0,
    "cache_write_tokens": 0,
    "cost_usd": 0.0,
    "input_tokens": 0,
    "output_tokens": 0
   }
  }
 ],
 "usage_limited": false
}
== unknown provider
{
 "message": "Unknown provider 'claude-code'. Available: ['claude_code', 'claude', 'cc', 'claudep', 'codex', 'opencode']",
 "raised": "ValueError"
}
"##;

fn claude_init() -> Value {
    json!({"type": "system", "subtype": "init", "model": "claude-sonnet-4-6", "session_id": "ignored"})
}

fn claude_result_02() -> Value {
    json!({
        "type": "result", "subtype": "success", "is_error": false, "duration_ms": 1234, "total_cost_usd": 0.0123,
        "usage": {"input_tokens": 10, "output_tokens": 20, "cache_read_input_tokens": 30, "cache_creation_input_tokens": 40},
    })
}

fn assistant(blocks: Vec<Value>) -> Value {
    json!({"type": "assistant", "message": {"content": blocks}})
}

fn text_block(t: &str) -> Value {
    json!({"type": "text", "text": t})
}

fn tool_result(tool_id: &str, content: Value, is_error: Option<bool>) -> Value {
    let mut block = json!({"type": "tool_result", "tool_use_id": tool_id, "content": content});
    if let Some(e) = is_error {
        block["is_error"] = json!(e);
    }
    json!({"type": "user", "message": {"content": [block]}})
}

#[test]
fn p02_claude_completion() {
    let _serial = serial();
    let _process = caw::fresh_process_state();
    let sandbox = Sandbox::new();
    let mut out = Out::default();
    let prompt = "Group these components.\nSecond line.";
    let run = |out: &mut Out,
               title: &str,
               stdout: Vec<Value>,
               model: Option<&str>,
               tools: ToolGroup,
               system: Option<&str>| {
        sandbox.plan(&json!({"claude": [{"stdout": stdout}]}));
        let traj = agent("claude_code", model, Some(tools), system, vec![])
            .and_then(|a| a.completion(prompt));
        out.show(
            title,
            &json!({"calls": sandbox.calls(), "trajectory": caught_summary(traj)}),
        );
    };

    run(
        &mut out,
        "complete: model + system prompt",
        vec![
            claude_init(),
            assistant(vec![text_block(
                "<GROUPED_COMPONENTS>{}</GROUPED_COMPONENTS>",
            )]),
            claude_result_02(),
        ],
        Some("claude-sonnet-4-6"),
        READER,
        Some("You are a clustering assistant."),
    );
    run(
        &mut out,
        "complete: no model, no system prompt",
        vec![
            claude_init(),
            assistant(vec![text_block("answer")]),
            claude_result_02(),
        ],
        None,
        READER,
        None,
    );
    codewiki::py::env::set("CAW_MODEL", "opus");
    codewiki::py::env::set("CAW_EFFORT", "high");
    run(
        &mut out,
        "complete: CAW_MODEL and CAW_EFFORT set, no model given",
        vec![assistant(vec![text_block("a")]), claude_result_02()],
        None,
        READER,
        None,
    );
    run(
        &mut out,
        "complete: CAW_MODEL set, model given",
        vec![assistant(vec![text_block("a")]), claude_result_02()],
        Some("sonnet"),
        READER,
        None,
    );
    codewiki::py::env::remove("CAW_MODEL");
    codewiki::py::env::remove("CAW_EFFORT");

    run(
        &mut out,
        "events: thinking, text, tool calls and their results",
        vec![
            json!("not json at all"),
            json!(""),
            claude_init(),
            assistant(vec![
                json!({"type": "thinking", "thinking": "Let me read."}),
                text_block("Reading files."),
                json!({"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"file_path": "a.py", "limit": 5}}),
            ]),
            tool_result("toolu_1", json!("1\tprint('a')"), None),
            assistant(vec![
                json!({"type": "tool_use", "id": "toolu_2", "name": "mcp__codewiki_tools__read_code_components", "input": {"component_ids": ["a.py::A"]}}),
            ]),
            tool_result(
                "toolu_2",
                json!([{"type": "text", "text": "{\"result\": \"# Component a.py::A:\\nclass A: pass\\n\\n\"}"}]),
                None,
            ),
            assistant(vec![
                json!({"type": "tool_use", "id": "toolu_3", "name": "Grep", "input": {}}),
            ]),
            tool_result(
                "toolu_3",
                json!([{"type": "text", "text": "part one"}, {"type": "image"}, {"type": "text", "text": "part two"}]),
                Some(true),
            ),
            tool_result("toolu_unknown", json!("dropped: no such tool call"), None),
            json!({"type": "user", "message": {"content": "a plain string is skipped"}}),
            assistant(vec![
                text_block(""),
                json!({"type": "thinking", "thinking": ""}),
            ]),
            assistant(vec![text_block("First answer.")]),
            assistant(vec![text_block("Final answer.")]),
            claude_result_02(),
        ],
        Some("claude-sonnet-4-6"),
        READER,
        None,
    );

    run(
        &mut out,
        "events: tool call only, no text, no result event",
        vec![assistant(vec![
            json!({"type": "tool_use", "id": "t1", "name": "Read", "input": {}}),
        ])],
        None,
        READER,
        None,
    );
    run(
        &mut out,
        "events: nothing printed, exit 0",
        vec![],
        None,
        READER,
        None,
    );

    sandbox.plan(&json!({"claude": [{"stdout": [], "stderr": "Invalid API key\n", "exit": 1}]}));
    let result = match agent("claude_code", None, Some(READER), None, vec![])
        .and_then(|a| a.completion("hi"))
    {
        Ok(traj) => traj_summary(&traj),
        Err(e) => raised(&e),
    };
    out.show(
        "nonzero exit, no stdout",
        &json!({"result": result, "calls": sandbox.calls().len()}),
    );
    sandbox
        .plan(&json!({"claude": [{"stdout": ["plain text error"], "stderr": "boom", "exit": 3}]}));
    out.show(
        "nonzero exit, some stdout",
        &caught_summary(
            agent("claude_code", None, Some(READER), None, vec![]).and_then(|a| a.completion("hi")),
        ),
    );
    out.show(
        "unknown provider",
        &caught_summary(
            agent("claude-code", None, Some(READER), None, vec![]).and_then(|a| a.completion("hi")),
        ),
    );
    compare("02_claude_completion", RECORDED_02, &out, &no_projection);
}

// =====================================================================================================
// 03_claude_failures_and_limits.py

const RECORDED_03: &str = r##"== failed turn (is_error) then success
{
 "calls (argv after --dangerously-skip-permissions)": [
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "SYS"
   ],
   "stdin": "do the work"
  },
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--resume",
    "<uuid>"
   ],
   "stdin": "do the work"
  }
 ],
 "sleeps_seconds": [],
 "trajectory": {
  "num_turns": 2,
  "result": "done",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 0,
   "cache_write_tokens": 0,
   "cost_usd": 0.02,
   "input_tokens": 2,
   "output_tokens": 4
  },
  "turn_inputs": [
   "do the work",
   "do the work"
  ],
  "turn_results": [
   [
    "API Error: 500 upstream"
   ],
   [
    "done"
   ]
  ],
  "usage_limited": false
 }
}
== failed turn by text only (Request timed out), 3 times
{
 "calls (argv after --dangerously-skip-permissions)": [
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "SYS"
   ],
   "stdin": "do the work"
  },
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--resume",
    "<uuid>"
   ],
   "stdin": "do the work"
  },
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--resume",
    "<uuid>"
   ],
   "stdin": "do the work"
  }
 ],
 "sleeps_seconds": [],
 "trajectory": {
  "message": "claude reported a failed turn 3 times with no work done (Request timed out., session <uuid>); the turn did not run",
  "raised": "RuntimeError"
 }
}
== failed turn by subtype only, no output, 3 times
{
 "calls (argv after --dangerously-skip-permissions)": [
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "SYS"
   ],
   "stdin": "do the work"
  },
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--resume",
    "<uuid>"
   ],
   "stdin": "do the work"
  },
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--resume",
    "<uuid>"
   ],
   "stdin": "do the work"
  }
 ],
 "sleeps_seconds": [],
 "trajectory": {
  "message": "claude reported a failed turn 3 times with no work done (error_max_turns, session <uuid>); the turn did not run",
  "raised": "RuntimeError"
 }
}
== failed turn by is_error only, success subtype, 3 times
{
 "calls (argv after --dangerously-skip-permissions)": [
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "SYS"
   ],
   "stdin": "do the work"
  },
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--resume",
    "<uuid>"
   ],
   "stdin": "do the work"
  },
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--resume",
    "<uuid>"
   ],
   "stdin": "do the work"
  }
 ],
 "sleeps_seconds": [],
 "trajectory": {
  "message": "claude reported a failed turn 3 times with no work done (is_error, session <uuid>); the turn did not run",
  "raised": "RuntimeError"
 }
}
== failed turn after a tool call: kept, not sent again
{
 "calls (argv after --dangerously-skip-permissions)": [
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "SYS"
   ],
   "stdin": "do the work"
  }
 ],
 "sleeps_seconds": [],
 "trajectory": {
  "num_turns": 1,
  "result": "API Error: 529",
  "total_tool_calls": 1,
  "total_usage": {
   "cache_read_tokens": 0,
   "cache_write_tokens": 0,
   "cost_usd": 0.01,
   "input_tokens": 1,
   "output_tokens": 2
  },
  "turn_inputs": [
   "do the work"
  ],
  "turn_results": [
   [
    "API Error: 529"
   ]
  ],
  "usage_limited": false
 }
}
== a text that only mentions a timeout is an answer
{
 "calls (argv after --dangerously-skip-permissions)": [
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "SYS"
   ],
   "stdin": "do the work"
  }
 ],
 "sleeps_seconds": [],
 "trajectory": {
  "num_turns": 1,
  "result": "The build failed because the request timed out upstream.",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 0,
   "cache_write_tokens": 0,
   "cost_usd": 0.01,
   "input_tokens": 1,
   "output_tokens": 2
  },
  "turn_inputs": [
   "do the work"
  ],
  "turn_results": [
   [
    "The build failed because the request timed out upstream."
   ]
  ],
  "usage_limited": false
 }
}
== usage limit, then the work goes on
{
 "calls (argv after --dangerously-skip-permissions)": [
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "SYS"
   ],
   "stdin": "do the work"
  },
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--resume",
    "<uuid>"
   ],
   "stdin": "Usage limit reached earlier, now you may continue the work."
  }
 ],
 "sleeps_seconds": [
  2640
 ],
 "trajectory": {
  "num_turns": 2,
  "result": "all done",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 0,
   "cache_write_tokens": 0,
   "cost_usd": 0.01,
   "input_tokens": 1,
   "output_tokens": 2
  },
  "turn_inputs": [
   "do the work",
   "Usage limit reached earlier, now you may continue the work."
  ],
  "turn_results": [
   [
    "You've hit your limit · resets 3pm (UTC)"
   ],
   [
    "all done"
   ]
  ],
  "usage_limited": false
 }
}
== usage limit twice
{
 "calls (argv after --dangerously-skip-permissions)": [
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "SYS"
   ],
   "stdin": "do the work"
  },
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--resume",
    "<uuid>"
   ],
   "stdin": "Usage limit reached earlier, now you may continue the work."
  },
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--resume",
    "<uuid>"
   ],
   "stdin": "Usage limit reached earlier, now you may continue the work."
  }
 ],
 "sleeps_seconds": [
  2640,
  48540
 ],
 "trajectory": {
  "num_turns": 3,
  "result": "finished",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 0,
   "cache_write_tokens": 0,
   "cost_usd": 0.03,
   "input_tokens": 3,
   "output_tokens": 6
  },
  "turn_inputs": [
   "do the work",
   "Usage limit reached earlier, now you may continue the work.",
   "Usage limit reached earlier, now you may continue the work."
  ],
  "turn_results": [
   [
    "You've hit your limit · resets 3pm (UTC)"
   ],
   [
    "Claude usage limit reached; resets 11:45pm (America/New_York)"
   ],
   [
    "finished"
   ]
  ],
  "usage_limited": false
 }
}
== usage limit with CAW_AUTOWAIT=0: no wait, the limit text is the result
{
 "calls (argv after --dangerously-skip-permissions)": [
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "SYS"
   ],
   "stdin": "do the work"
  }
 ],
 "sleeps_seconds": [],
 "trajectory": {
  "num_turns": 1,
  "result": "You've hit your limit · resets 3pm (UTC)",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 0,
   "cache_write_tokens": 0,
   "cost_usd": 0.01,
   "input_tokens": 1,
   "output_tokens": 2
  },
  "turn_inputs": [
   "do the work"
  ],
  "turn_results": [
   [
    "You've hit your limit · resets 3pm (UTC)"
   ]
  ],
  "usage_limited": true
 }
}
== usage limit with CAW_AUTOWAIT=OFF
{
 "calls (argv after --dangerously-skip-permissions)": [
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "SYS"
   ],
   "stdin": "do the work"
  }
 ],
 "sleeps_seconds": [],
 "trajectory": {
  "num_turns": 1,
  "result": "You've hit your limit · resets 3pm (UTC)",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 0,
   "cache_write_tokens": 0,
   "cost_usd": 0.01,
   "input_tokens": 1,
   "output_tokens": 2
  },
  "turn_inputs": [
   "do the work"
  ],
  "turn_results": [
   [
    "You've hit your limit · resets 3pm (UTC)"
   ]
  ],
  "usage_limited": true
 }
}
== usage limit with CAW_AUTOWAIT=1
{
 "calls (argv after --dangerously-skip-permissions)": [
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "SYS"
   ],
   "stdin": "do the work"
  },
  {
   "argv": [
    "--disallowedTools",
    "--model",
    "sonnet",
    "--resume",
    "<uuid>"
   ],
   "stdin": "Usage limit reached earlier, now you may continue the work."
  }
 ],
 "sleeps_seconds": [
  2640
 ],
 "trajectory": {
  "num_turns": 2,
  "result": "ok",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 0,
   "cache_write_tokens": 0,
   "cost_usd": 0.02,
   "input_tokens": 2,
   "output_tokens": 4
  },
  "turn_inputs": [
   "do the work",
   "Usage limit reached earlier, now you may continue the work."
  ],
  "turn_results": [
   [
    "You've hit your limit · resets 3pm (UTC)"
   ],
   [
    "ok"
   ]
  ],
  "usage_limited": false
 }
}
== claude: minutes to wait by message
[
 [
  "You've hit your limit · resets 3pm (UTC)",
  44
 ],
 [
  "You've hit your limit · resets 2:20pm (UTC)",
  1444
 ],
 [
  "You've hit your limit · resets 2:21pm (UTC)",
  5
 ],
 [
  "You've hit your limit · resets 12am (UTC)",
  584
 ],
 [
  "You've hit your limit · resets 12pm (UTC)",
  1304
 ],
 [
  "5-hour limit reached ∙ resets 3:30pm (America/Los_Angeles)",
  494
 ],
 [
  "Limit reached - RESETS 9AM (Asia/Tokyo)",
  584
 ],
 [
  "limit reached, resets 3pm (Not/AZone)",
  60
 ],
 [
  "limit reached, resets soon",
  60
 ],
 [
  "You're out of extra usage · resets 4pm (UTC)",
  104
 ],
 [
  "You are out of usage; resets 4:05 pm ( Europe/Paris )",
  49
 ],
 [
  "The limit was raised.",
  null
 ],
 [
  "resets 3pm (UTC)",
  null
 ],
 [
  "all good",
  null
 ],
 [
  "",
  null
 ]
]
"##;

fn text_event(t: &str) -> Value {
    json!({"type": "assistant", "message": {"content": [{"type": "text", "text": t}]}})
}

fn result_event(subtype: &str, is_error: bool, cost: f64, tokens: (i64, i64)) -> Value {
    json!({"type": "result", "subtype": subtype, "is_error": is_error, "duration_ms": 100, "total_cost_usd": cost,
           "usage": {"input_tokens": tokens.0, "output_tokens": tokens.1}})
}

fn ok_result() -> Value {
    result_event("success", false, 0.01, (1, 2))
}

#[test]
fn p03_claude_failures_and_limits() {
    let _serial = serial();
    let _process = caw::fresh_process_state();
    let sandbox = Sandbox::new();
    let mut out = Out::default();
    let run = |out: &mut Out, title: &str, steps: Value| {
        sandbox.plan(&json!({"claude": steps}));
        let (traj, sleeps) = match agent(
            "claude_code",
            Some("sonnet"),
            Some(READER),
            Some("SYS"),
            vec![],
        ) {
            Ok(a) => {
                let (a, sleeps) = recorded_sleeps(a);
                let traj = a.completion("do the work");
                let recorded = sleeps.lock().unwrap().clone();
                (traj, recorded)
            }
            Err(e) => (Err(e), Vec::new()),
        };
        let summary = short_summary(
            caught_summary(traj),
            &[
                "result",
                "num_turns",
                "total_tool_calls",
                "total_usage",
                "usage_limited",
            ],
        );
        let seen: Vec<Value> = sandbox
            .calls()
            .iter()
            .map(|c| {
                let argv: Vec<Value> = c["argv"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .skip(6)
                    .filter(|a| !a.as_str().unwrap_or("").starts_with("Write,"))
                    .collect();
                json!({"argv": argv, "stdin": c["stdin"]})
            })
            .collect();
        out.show(
            title,
            &json!({
                "trajectory": summary,
                "calls (argv after --dangerously-skip-permissions)": seen,
                "sleeps_seconds": sleeps.iter().map(seconds).collect::<Vec<_>>(),
            }),
        );
    };

    run(
        &mut out,
        "failed turn (is_error) then success",
        json!([
        {"stdout": [text_event("API Error: 500 upstream"), result_event("error_during_execution", true, 0.01, (1, 2))]},
        {"stdout": [text_event("done"), ok_result()]}]),
    );
    run(
        &mut out,
        "failed turn by text only (Request timed out), 3 times",
        json!([{"stdout": [text_event("Request timed out."), ok_result()]}]),
    );
    run(
        &mut out,
        "failed turn by subtype only, no output, 3 times",
        json!([{"stdout": [result_event("error_max_turns", false, 0.01, (1, 2))]}]),
    );
    run(
        &mut out,
        "failed turn by is_error only, success subtype, 3 times",
        json!([{"stdout": [result_event("success", true, 0.01, (1, 2))]}]),
    );
    run(
        &mut out,
        "failed turn after a tool call: kept, not sent again",
        json!([{"stdout": [
        {"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t1", "name": "Read", "input": {}}]}},
        text_event("API Error: 529"), result_event("error_during_execution", true, 0.01, (1, 2))]}]),
    );
    run(
        &mut out,
        "a text that only mentions a timeout is an answer",
        json!([{"stdout": [text_event("The build failed because the request timed out upstream."), ok_result()]}]),
    );

    let limit = "You've hit your limit · resets 3pm (UTC)";
    run(
        &mut out,
        "usage limit, then the work goes on",
        json!([
        {"stdout": [text_event(limit), result_event("success", true, 0.0, (0, 0))]},
        {"stdout": [text_event("all done"), ok_result()]}]),
    );
    run(
        &mut out,
        "usage limit twice",
        json!([
        {"stdout": [text_event(limit), ok_result()]},
        {"stdout": [text_event("Claude usage limit reached; resets 11:45pm (America/New_York)"), ok_result()]},
        {"stdout": [text_event("finished"), ok_result()]}]),
    );

    codewiki::py::env::set("CAW_AUTOWAIT", "0");
    run(
        &mut out,
        "usage limit with CAW_AUTOWAIT=0: no wait, the limit text is the result",
        json!([{"stdout": [text_event(limit), ok_result()]}]),
    );
    codewiki::py::env::set("CAW_AUTOWAIT", "OFF");
    run(
        &mut out,
        "usage limit with CAW_AUTOWAIT=OFF",
        json!([{"stdout": [text_event(limit), ok_result()]}]),
    );
    codewiki::py::env::set("CAW_AUTOWAIT", "1");
    run(
        &mut out,
        "usage limit with CAW_AUTOWAIT=1",
        json!([{"stdout": [text_event(limit), ok_result()]}, {"stdout": [text_event("ok"), ok_result()]}]),
    );
    codewiki::py::env::remove("CAW_AUTOWAIT");

    let messages = [
        "You've hit your limit · resets 3pm (UTC)",
        "You've hit your limit · resets 2:20pm (UTC)",
        "You've hit your limit · resets 2:21pm (UTC)",
        "You've hit your limit · resets 12am (UTC)",
        "You've hit your limit · resets 12pm (UTC)",
        "5-hour limit reached ∙ resets 3:30pm (America/Los_Angeles)",
        "Limit reached - RESETS 9AM (Asia/Tokyo)",
        "limit reached, resets 3pm (Not/AZone)",
        "limit reached, resets soon",
        "You're out of extra usage · resets 4pm (UTC)",
        "You are out of usage; resets 4:05 pm ( Europe/Paris )",
        "The limit was raised.",
        "resets 3pm (UTC)",
        "all good",
        "",
    ];
    let clock = fixed_clock();
    let rows: Vec<Value> = messages
        .iter()
        .map(|m| {
            let minutes = caw::claude_code::detect_usage_limit(m, clock.as_ref())
                .map_or_else(|e| raised(&e), |n| json!(n));
            json!([m, minutes])
        })
        .collect();
    out.show("claude: minutes to wait by message", &Value::Array(rows));
    compare(
        "03_claude_failures_and_limits",
        RECORDED_03,
        &out,
        &no_projection,
    );
}

// =====================================================================================================
// 04_codex_completion.py

const RECORDED_04: &str = r##"== complete: model + system prompt
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--sandbox",
    "read-only",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.3-codex",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "You are a clustering assistant.\n\nGroup these components."
  }
 ],
 "trajectory": {
  "agent": "codex",
  "mcp_servers": [],
  "metadata": {
   "thread_id": "<uuid>"
  },
  "model": "gpt-5.3-codex",
  "num_turns": 1,
  "result": "the answer",
  "system_prompt": "You are a clustering assistant.",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 400,
   "cache_write_tokens": 0,
   "cost_usd": 0.00392,
   "input_tokens": 600,
   "output_tokens": 200
  },
  "turns": [
   {
    "duration_ms": 0,
    "input": "Group these components.",
    "output": [
     {
      "text": "the answer",
      "type": "text"
     }
    ],
    "usage": {
     "cache_read_tokens": 400,
     "cache_write_tokens": 0,
     "cost_usd": 0.00392,
     "input_tokens": 600,
     "output_tokens": 200
    }
   }
  ],
  "usage_limited": false
 }
}
== agent run: no model, model from config.toml
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components."
  }
 ],
 "trajectory": {
  "agent": "codex",
  "mcp_servers": [],
  "metadata": {
   "thread_id": "<uuid>"
  },
  "model": "gpt-5.4",
  "num_turns": 1,
  "result": "done",
  "system_prompt": "",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 400,
   "cache_write_tokens": 0,
   "cost_usd": 0.0046,
   "input_tokens": 600,
   "output_tokens": 200
  },
  "turns": [
   {
    "duration_ms": 0,
    "input": "Group these components.",
    "output": [
     {
      "text": "done",
      "type": "text"
     }
    ],
    "usage": {
     "cache_read_tokens": 400,
     "cache_write_tokens": 0,
     "cost_usd": 0.0046,
     "input_tokens": 600,
     "output_tokens": 200
    }
   }
  ],
  "usage_limited": false
 }
}
== agent run: no model, no config.toml (no price)
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components."
  }
 ],
 "trajectory": {
  "agent": "codex",
  "mcp_servers": [],
  "metadata": {
   "thread_id": "<uuid>"
  },
  "model": "",
  "num_turns": 1,
  "result": "done",
  "system_prompt": "",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 400,
   "cache_write_tokens": 0,
   "cost_usd": 0.0,
   "input_tokens": 600,
   "output_tokens": 200
  },
  "turns": [
   {
    "duration_ms": 0,
    "input": "Group these components.",
    "output": [
     {
      "text": "done",
      "type": "text"
     }
    ],
    "usage": {
     "cache_read_tokens": 400,
     "cache_write_tokens": 0,
     "cost_usd": 0.0,
     "input_tokens": 600,
     "output_tokens": 200
    }
   }
  ],
  "usage_limited": false
 }
}
== complete: CAW_EFFORT=high
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--sandbox",
    "read-only",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-c",
    "model_reasoning_effort=\"high\"",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components."
  }
 ],
 "trajectory": {
  "agent": "codex",
  "mcp_servers": [],
  "metadata": {
   "thread_id": "<uuid>"
  },
  "model": "gpt-5.5",
  "num_turns": 1,
  "result": "a",
  "system_prompt": "",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 400,
   "cache_write_tokens": 0,
   "cost_usd": 0.0092,
   "input_tokens": 600,
   "output_tokens": 200
  },
  "turns": [
   {
    "duration_ms": 0,
    "input": "Group these components.",
    "output": [
     {
      "text": "a",
      "type": "text"
     }
    ],
    "usage": {
     "cache_read_tokens": 400,
     "cache_write_tokens": 0,
     "cost_usd": 0.0092,
     "input_tokens": 600,
     "output_tokens": 200
    }
   }
  ],
  "usage_limited": false
 }
}
== events: command, MCP tool call, file change, reasoning, messages
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.3-codex",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components."
  }
 ],
 "trajectory": {
  "agent": "codex",
  "mcp_servers": [],
  "metadata": {
   "thread_id": "<uuid>"
  },
  "model": "gpt-5.3-codex",
  "num_turns": 1,
  "result": "Final message.",
  "system_prompt": "",
  "total_tool_calls": 7,
  "total_usage": {
   "cache_read_tokens": 400,
   "cache_write_tokens": 0,
   "cost_usd": 0.00392,
   "input_tokens": 600,
   "output_tokens": 200
  },
  "turns": [
   {
    "duration_ms": 0,
    "input": "Group these components.",
    "output": [
     {
      "arguments": {
       "command": "bash -lc ls"
      },
      "id": "item_0",
      "name": "command_execution",
      "output": "a.py\n",
      "type": "tool_use"
     },
     {
      "arguments": {
       "command": "false"
      },
      "id": "item_1",
      "is_error": true,
      "name": "command_execution",
      "output": "",
      "type": "tool_use"
     },
     {
      "text": "**Planning**",
      "type": "thinking"
     },
     {
      "arguments": {
       "command": "view",
       "path": "x.md",
       "working_dir": "docs"
      },
      "id": "item_3",
      "name": "codewiki_tools_<hex6>.str_replace_editor",
      "output": "line one\nbare string",
      "type": "tool_use"
     },
     {
      "arguments": {
       "input": "not a dict"
      },
      "id": "item_4",
      "is_error": true,
      "name": "lonely",
      "output": "user cancelled MCP tool call",
      "type": "tool_use"
     },
     {
      "arguments": {},
      "id": "item_5",
      "is_error": true,
      "name": "s.t",
      "output": "",
      "type": "tool_use"
     },
     {
      "arguments": {},
      "id": "item_6",
      "is_error": true,
      "name": "s.t2",
      "output": "plain error",
      "type": "tool_use"
     },
     {
      "arguments": {
       "action": "add",
       "file": "docs/x.md"
      },
      "id": "item_7",
      "name": "file_change",
      "output": "+hello",
      "type": "tool_use"
     },
     {
      "text": "First message.",
      "type": "text"
     },
     {
      "text": "Final message.",
      "type": "text"
     }
    ],
    "usage": {
     "cache_read_tokens": 400,
     "cache_write_tokens": 0,
     "cost_usd": 0.00392,
     "input_tokens": 600,
     "output_tokens": 200
    }
   }
  ],
  "usage_limited": false
 }
}
== turn.failed
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components."
  }
 ],
 "trajectory": {
  "message": "Codex turn failed: stream error: unexpected status 400",
  "raised": "RuntimeError"
 }
}
== error event with a plain message
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components."
  }
 ],
 "trajectory": {
  "message": "Codex turn failed: Input exceeds the maximum length",
  "raised": "RuntimeError"
 }
}
== error event with nothing in it
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components."
  }
 ],
 "trajectory": {
  "message": "Codex turn failed: Unknown error",
  "raised": "RuntimeError"
 }
}
== transient reconnect notices do not end the turn
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components."
  }
 ],
 "trajectory": {
  "agent": "codex",
  "mcp_servers": [],
  "metadata": {
   "thread_id": "<uuid>"
  },
  "model": "gpt-5.5",
  "num_turns": 1,
  "result": "recovered",
  "system_prompt": "",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 400,
   "cache_write_tokens": 0,
   "cost_usd": 0.0092,
   "input_tokens": 600,
   "output_tokens": 200
  },
  "turns": [
   {
    "duration_ms": 0,
    "input": "Group these components.",
    "output": [
     {
      "text": "recovered",
      "type": "text"
     }
    ],
    "usage": {
     "cache_read_tokens": 400,
     "cache_write_tokens": 0,
     "cost_usd": 0.0092,
     "input_tokens": 600,
     "output_tokens": 200
    }
   }
  ],
  "usage_limited": false
 }
}
== a reconnect notice in turn.failed does end it
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components."
  }
 ],
 "trajectory": {
  "message": "Codex turn failed: Reconnecting... 5/5",
  "raised": "RuntimeError"
 }
}
== nonzero exit, no message: stderr and plain stdout lines in the error
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components."
  }
 ],
 "trajectory": {
  "message": "codex CLI exited with code 1: fatal: boom; Error: turn/start failed: too long",
  "raised": "RuntimeError"
 }
}
== nonzero exit after a message: not an error
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components."
  }
 ],
 "trajectory": {
  "agent": "codex",
  "mcp_servers": [],
  "metadata": {
   "thread_id": "<uuid>"
  },
  "model": "gpt-5.5",
  "num_turns": 1,
  "result": "partial answer",
  "system_prompt": "",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 0,
   "cache_write_tokens": 0,
   "cost_usd": 0.0,
   "input_tokens": 0,
   "output_tokens": 0
  },
  "turns": [
   {
    "duration_ms": 0,
    "input": "Group these components.",
    "output": [
     {
      "text": "partial answer",
      "type": "text"
     }
    ],
    "usage": {
     "cache_read_tokens": 0,
     "cache_write_tokens": 0,
     "cost_usd": 0.0,
     "input_tokens": 0,
     "output_tokens": 0
    }
   }
  ],
  "usage_limited": false
 }
}
== exit 0, nothing printed
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "stdin": "Group these components."
  }
 ],
 "trajectory": {
  "agent": "codex",
  "mcp_servers": [],
  "metadata": {},
  "model": "gpt-5.5",
  "num_turns": 1,
  "result": "",
  "system_prompt": "",
  "total_tool_calls": 0,
  "total_usage": {
   "cache_read_tokens": 0,
   "cache_write_tokens": 0,
   "cost_usd": 0.0,
   "input_tokens": 0,
   "output_tokens": 0
  },
  "turns": [
   {
    "duration_ms": 0,
    "input": "Group these components.",
    "output": [],
    "usage": {
     "cache_read_tokens": 0,
     "cache_write_tokens": 0,
     "cost_usd": 0.0,
     "input_tokens": 0,
     "output_tokens": 0
    }
   }
  ],
  "usage_limited": false
 }
}
== cost by model (600 uncached in, 400 cached in, 200 out)
{
 "gpt-5.3-codex": {
  "cache_read_tokens": 400,
  "cache_write_tokens": 0,
  "cost_usd": 0.00392,
  "input_tokens": 600,
  "output_tokens": 200
 },
 "gpt-5.4-mini": {
  "cache_read_tokens": 400,
  "cache_write_tokens": 0,
  "cost_usd": 0.00138,
  "input_tokens": 600,
  "output_tokens": 200
 },
 "gpt-5.5": {
  "cache_read_tokens": 400,
  "cache_write_tokens": 0,
  "cost_usd": 0.0092,
  "input_tokens": 600,
  "output_tokens": 200
 },
 "gpt-5.5-pro": {
  "cache_read_tokens": 400,
  "cache_write_tokens": 0,
  "cost_usd": 0.054,
  "input_tokens": 600,
  "output_tokens": 200
 },
 "no-such-model": {
  "cache_read_tokens": 400,
  "cache_write_tokens": 0,
  "cost_usd": 0.0,
  "input_tokens": 600,
  "output_tokens": 200
 }
}
== cost with $CAW_HOME/config.json overrides
{
 "gpt-5.3-codex": {
  "cache_read_tokens": 400,
  "cache_write_tokens": 0,
  "cost_usd": 0.00392,
  "input_tokens": 600,
  "output_tokens": 200
 },
 "gpt-5.5": {
  "cache_read_tokens": 400,
  "cache_write_tokens": 0,
  "cost_usd": 0.02,
  "input_tokens": 600,
  "output_tokens": 200
 },
 "no-such-model": {
  "cache_read_tokens": 400,
  "cache_write_tokens": 0,
  "cost_usd": 0.001,
  "input_tokens": 600,
  "output_tokens": 200
 }
}
== cost with a malformed config.json
{
 "gpt-5.5": {
  "cache_read_tokens": 400,
  "cache_write_tokens": 0,
  "cost_usd": 0.0092,
  "input_tokens": 600,
  "output_tokens": 200
 }
}
"##;

fn thread_04() -> Value {
    json!({"type": "thread.started", "thread_id": "0199a213-81c0-7800-8aa1-bbab2a035a53"})
}

fn done_04() -> Value {
    json!({"type": "turn.completed", "usage": {"input_tokens": 1000, "cached_input_tokens": 400, "output_tokens": 200}})
}

fn agent_message(id: &str, text: &str) -> Value {
    json!({"type": "item.completed", "item": {"id": id, "type": "agent_message", "text": text}})
}

#[test]
fn p04_codex_completion() {
    let _serial = serial();
    let _process = caw::fresh_process_state();
    let sandbox = Sandbox::new();
    let mut out = Out::default();
    let message = |t: &str| agent_message("item_9", t);
    let run = |out: &mut Out,
               title: &str,
               stdout: Vec<Value>,
               exit: i32,
               stderr: &str,
               model: Option<&str>,
               tools: ToolGroup,
               system: Option<&str>| {
        sandbox.plan(&json!({"codex": [{"stdout": stdout, "exit": exit, "stderr": stderr}]}));
        let traj = agent("codex", model, Some(tools), system, vec![])
            .and_then(|a| a.completion("Group these components."));
        out.show(
            title,
            &json!({"calls": sandbox.calls(), "trajectory": caught_summary(traj)}),
        );
    };

    run(
        &mut out,
        "complete: model + system prompt",
        vec![thread_04(), message("the answer"), done_04()],
        0,
        "",
        Some("gpt-5.3-codex"),
        READER,
        Some("You are a clustering assistant."),
    );
    let config_toml = sandbox.path("codex_home").join("config.toml");
    std::fs::write(&config_toml, "# comment\nmodel_provider = \"openai\"\n  model = \"gpt-5.4\"\n\n[profiles.x]\nmodel = \"other\"\n").expect("config.toml");
    run(
        &mut out,
        "agent run: no model, model from config.toml",
        vec![thread_04(), message("done"), done_04()],
        0,
        "",
        None,
        EXEC_GROUP,
        None,
    );
    std::fs::remove_file(&config_toml).expect("config.toml");
    run(
        &mut out,
        "agent run: no model, no config.toml (no price)",
        vec![thread_04(), message("done"), done_04()],
        0,
        "",
        None,
        EXEC_GROUP,
        None,
    );

    codewiki::py::env::set("CAW_EFFORT", "high");
    run(
        &mut out,
        "complete: CAW_EFFORT=high",
        vec![thread_04(), message("a"), done_04()],
        0,
        "",
        Some("gpt-5.5"),
        READER,
        None,
    );
    codewiki::py::env::remove("CAW_EFFORT");

    run(
        &mut out,
        "events: command, MCP tool call, file change, reasoning, messages",
        vec![
            json!("Reading prompt from stdin..."),
            thread_04(),
            json!({"type": "turn.started"}),
            json!({"type": "item.started", "item": {"id": "item_0", "type": "command_execution", "command": "bash -lc ls"}}),
            json!({"type": "item.updated", "item": {"id": "item_0", "type": "command_execution", "output": "partial"}}),
            json!({"type": "item.completed", "item": {"id": "item_0", "type": "command_execution", "output": "a.py\n", "exit_code": 0}}),
            json!({"type": "item.started", "item": {"id": "item_1", "type": "command_execution", "command": "false"}}),
            json!({"type": "item.completed", "item": {"id": "item_1", "type": "command_execution", "output": "", "exit_code": 1}}),
            json!({"type": "item.completed", "item": {"id": "item_2", "type": "reasoning", "text": "**Planning**"}}),
            json!({"type": "item.started", "item": {"id": "item_3", "type": "mcp_tool_call", "server": "codewiki_tools_ab12cd", "tool": "str_replace_editor", "arguments": {"working_dir": "docs", "command": "view", "path": "x.md"}}}),
            json!({"type": "item.completed", "item": {"id": "item_3", "type": "mcp_tool_call", "status": "completed", "result": {"content": [{"type": "text", "text": "line one"}, "bare string", {"type": "image"}], "structured_content": {"result": "line one"}}, "error": null}}),
            json!({"type": "item.started", "item": {"id": "item_4", "type": "mcp_tool_call", "server": "", "tool": "lonely", "arguments": "not a dict"}}),
            json!({"type": "item.completed", "item": {"id": "item_4", "type": "mcp_tool_call", "status": "failed", "result": null, "error": {"message": "user cancelled MCP tool call"}}}),
            json!({"type": "item.started", "item": {"id": "item_5", "type": "mcp_tool_call", "server": "s", "tool": "t", "arguments": {}}}),
            json!({"type": "item.completed", "item": {"id": "item_5", "type": "mcp_tool_call", "status": "failed", "result": null, "error": null}}),
            json!({"type": "item.started", "item": {"id": "item_6", "type": "mcp_tool_call", "server": "s", "tool": "t2", "arguments": {}}}),
            json!({"type": "item.completed", "item": {"id": "item_6", "type": "mcp_tool_call", "status": "failed", "result": {"content": [{"type": "text", "text": "kept"}]}, "error": "plain error"}}),
            json!({"type": "item.started", "item": {"id": "item_7", "type": "file_change", "file": "docs/x.md", "action": "add"}}),
            json!({"type": "item.completed", "item": {"id": "item_7", "type": "file_change", "patch": "+hello"}}),
            json!({"type": "item.completed", "item": {"id": "item_8", "type": "command_execution", "output": "never started: dropped"}}),
            json!({"type": "item.updated", "item": {"id": "item_9", "type": "agent_message", "text": "not final: dropped"}}),
            message("First message."),
            message(""),
            message("Final message."),
            done_04(),
        ],
        0,
        "",
        Some("gpt-5.3-codex"),
        EXEC_GROUP,
        None,
    );

    let m55 = Some("gpt-5.5");
    run(
        &mut out,
        "turn.failed",
        vec![
            thread_04(),
            json!({"type": "turn.failed", "error": {"message": "stream error: unexpected status 400"}}),
        ],
        0,
        "",
        m55,
        EXEC_GROUP,
        None,
    );
    run(
        &mut out,
        "error event with a plain message",
        vec![
            thread_04(),
            json!({"type": "error", "message": "Input exceeds the maximum length"}),
        ],
        0,
        "",
        m55,
        EXEC_GROUP,
        None,
    );
    run(
        &mut out,
        "error event with nothing in it",
        vec![json!({"type": "error"})],
        0,
        "",
        m55,
        EXEC_GROUP,
        None,
    );
    run(
        &mut out,
        "transient reconnect notices do not end the turn",
        vec![
            thread_04(),
            json!({"type": "error", "message": "Reconnecting... 2/5 (stream disconnected before completion)"}),
            message("recovered"),
            done_04(),
        ],
        0,
        "",
        m55,
        EXEC_GROUP,
        None,
    );
    run(
        &mut out,
        "a reconnect notice in turn.failed does end it",
        vec![
            thread_04(),
            json!({"type": "turn.failed", "error": {"message": "Reconnecting... 5/5"}}),
        ],
        0,
        "",
        m55,
        EXEC_GROUP,
        None,
    );
    run(
        &mut out,
        "nonzero exit, no message: stderr and plain stdout lines in the error",
        vec![
            thread_04(),
            json!("Error: turn/start failed: too long"),
            json!("  {\"type\": \"x\"}"),
        ],
        1,
        "  fatal: boom \n",
        m55,
        EXEC_GROUP,
        None,
    );
    run(
        &mut out,
        "nonzero exit after a message: not an error",
        vec![thread_04(), message("partial answer")],
        2,
        "late",
        m55,
        EXEC_GROUP,
        None,
    );
    run(
        &mut out,
        "exit 0, nothing printed",
        vec![],
        0,
        "",
        m55,
        EXEC_GROUP,
        None,
    );

    let cost = |model: &str| -> Value {
        sandbox.plan(&json!({"codex": [{"stdout": [thread_04(), message("x"), done_04()]}]}));
        match agent("codex", Some(model), Some(EXEC_GROUP), None, vec![])
            .and_then(|a| a.completion("p"))
        {
            Ok(traj) => traj.total_usage().to_dict(),
            Err(e) => raised(&e),
        }
    };
    let costs = |models: &[&str]| -> Value {
        let mut m = Map::new();
        for model in models {
            m.insert(model.to_string(), cost(model));
        }
        Value::Object(m)
    };
    out.show(
        "cost by model (600 uncached in, 400 cached in, 200 out)",
        &costs(&[
            "gpt-5.3-codex",
            "gpt-5.5",
            "gpt-5.4-mini",
            "gpt-5.5-pro",
            "no-such-model",
        ]),
    );
    let config_json = sandbox.path("caw_home").join("config.json");
    let overrides = json!({"pricing": {"codex": {"gpt-5.5": {"output": 100}, "no-such-model": {"input": 1, "cached_input": "bad", "output": 2}}}});
    std::fs::write(&config_json, dumps(&overrides, &DumpOptions::default())).expect("config.json");
    out.show(
        "cost with $CAW_HOME/config.json overrides",
        &costs(&["gpt-5.5", "no-such-model", "gpt-5.3-codex"]),
    );
    std::fs::write(&config_json, "{not json").expect("config.json");
    out.show("cost with a malformed config.json", &costs(&["gpt-5.5"]));
    compare("04_codex_completion", RECORDED_04, &out, &no_projection);
}

// =====================================================================================================
// 05_codex_limits.py

const RECORDED_05: &str = r##"== usage limit (turn.failed, exit 1), then the work goes on: bypass sandbox
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-"
   ],
   "stdin": "SYS\n\ndo the work"
  },
  {
   "argv": [
    "codex",
    "exec",
    "resume",
    "thread-abc",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-"
   ],
   "stdin": "Usage limit reached earlier, now you may continue the work."
  }
 ],
 "sleeps_seconds": [
  5460
 ],
 "trajectory": {
  "metadata": {
   "thread_id": "thread-abc"
  },
  "num_turns": 2,
  "result": "all done",
  "total_usage": {
   "cache_read_tokens": 0,
   "cache_write_tokens": 0,
   "cost_usd": 0.0008,
   "input_tokens": 100,
   "output_tokens": 10
  },
  "turn_inputs": [
   "do the work",
   "Usage limit reached earlier, now you may continue the work."
  ],
  "turn_results": [
   [
    "You've hit your usage limit. Upgrade to Pro or try again at 3:47 PM."
   ],
   [
    "all done"
   ]
  ],
  "usage_limited": false
 }
}
== usage limit, then the work goes on: read-only sandbox
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--sandbox",
    "read-only",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-"
   ],
   "stdin": "SYS\n\ndo the work"
  },
  {
   "argv": [
    "codex",
    "exec",
    "resume",
    "thread-abc",
    "-c",
    "sandbox_mode=\"read-only\"",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-"
   ],
   "stdin": "Usage limit reached earlier, now you may continue the work."
  }
 ],
 "sleeps_seconds": [
  5460
 ],
 "trajectory": {
  "metadata": {
   "thread_id": "thread-abc"
  },
  "num_turns": 2,
  "result": "all done",
  "total_usage": {
   "cache_read_tokens": 0,
   "cache_write_tokens": 0,
   "cost_usd": 0.0008,
   "input_tokens": 100,
   "output_tokens": 10
  },
  "turn_inputs": [
   "do the work",
   "Usage limit reached earlier, now you may continue the work."
  ],
  "turn_results": [
   [
    "You've hit your usage limit. Upgrade to Pro or try again at 3:47 PM."
   ],
   [
    "all done"
   ]
  ],
  "usage_limited": false
 }
}
== usage limit as an error event with a string
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-"
   ],
   "stdin": "SYS\n\ndo the work"
  },
  {
   "argv": [
    "codex",
    "exec",
    "resume",
    "thread-abc",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-"
   ],
   "stdin": "Usage limit reached earlier, now you may continue the work."
  }
 ],
 "sleeps_seconds": [
  3600
 ],
 "trajectory": {
  "metadata": {
   "thread_id": "thread-abc"
  },
  "num_turns": 2,
  "result": "ok",
  "total_usage": {
   "cache_read_tokens": 0,
   "cache_write_tokens": 0,
   "cost_usd": 0.0008,
   "input_tokens": 100,
   "output_tokens": 10
  },
  "turn_inputs": [
   "do the work",
   "Usage limit reached earlier, now you may continue the work."
  ],
  "turn_results": [
   [
    "Usage limit reached"
   ],
   [
    "ok"
   ]
  ],
  "usage_limited": false
 }
}
== usage limit before any thread id
{
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-"
   ],
   "stdin": "SYS\n\ndo the work"
  },
  {
   "argv": [
    "codex",
    "exec",
    "resume",
    "",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "gpt-5.5",
    "-"
   ],
   "stdin": "Usage limit reached earlier, now you may continue the work."
  }
 ],
 "sleeps_seconds": [
  5460
 ],
 "trajectory": {
  "metadata": {
   "thread_id": "thread-abc"
  },
  "num_turns": 2,
  "result": "ok",
  "total_usage": {
   "cache_read_tokens": 0,
   "cache_write_tokens": 0,
   "cost_usd": 0.0008,
   "input_tokens": 100,
   "output_tokens": 10
  },
  "turn_inputs": [
   "do the work",
   "Usage limit reached earlier, now you may continue the work."
  ],
  "turn_results": [
   [
    "You've hit your usage limit. Upgrade to Pro or try again at 3:47 PM."
   ],
   [
    "ok"
   ]
  ],
  "usage_limited": false
 }
}
== codex: minutes to wait by message
[
 [
  "You've hit your usage limit. Upgrade to Pro or try again at 3:47 PM.",
  91
 ],
 [
  "usage limit; try again at 2:20 PM",
  1444
 ],
 [
  "usage limit; try again at 2:21 pm",
  5
 ],
 [
  "usage limit; try again at 12:00 AM",
  584
 ],
 [
  "usage limit; try again at 12:30 PM",
  1334
 ],
 [
  "USAGE LIMIT reached, Try Again At  9:05AM",
  1129
 ],
 [
  "You've hit your usage limit. Try again later.",
  60
 ],
 [
  "usage limit; try again at 3 PM",
  60
 ],
 [
  "rate limit exceeded, try again at 3:47 PM",
  null
 ],
 [
  "",
  null
 ]
]
"##;

#[test]
fn p05_codex_limits() {
    let _serial = serial();
    let _process = caw::fresh_process_state();
    let sandbox = Sandbox::new();
    let mut out = Out::default();
    let thread = json!({"type": "thread.started", "thread_id": "thread-abc"});
    let done = json!({"type": "turn.completed", "usage": {"input_tokens": 100, "cached_input_tokens": 0, "output_tokens": 10}});
    let limit = "You've hit your usage limit. Upgrade to Pro or try again at 3:47 PM.";
    let message = |t: &str| agent_message("m", t);
    let run = |out: &mut Out, title: &str, steps: Value, tools: ToolGroup| {
        sandbox.plan(&json!({"codex": steps}));
        let (traj, sleeps) = match agent("codex", Some("gpt-5.5"), Some(tools), Some("SYS"), vec![])
        {
            Ok(a) => {
                let (a, sleeps) = recorded_sleeps(a);
                let traj = a.completion("do the work");
                let recorded = sleeps.lock().unwrap().clone();
                (traj, recorded)
            }
            Err(e) => (Err(e), Vec::new()),
        };
        let summary = short_summary(
            caught_summary(traj),
            &[
                "result",
                "num_turns",
                "total_usage",
                "usage_limited",
                "metadata",
            ],
        );
        let calls: Vec<Value> = sandbox
            .calls()
            .iter()
            .map(|c| json!({"argv": c["argv"], "stdin": c["stdin"]}))
            .collect();
        out.show(title, &json!({"trajectory": summary, "calls": calls, "sleeps_seconds": sleeps.iter().map(seconds).collect::<Vec<_>>()}));
    };
    let limit_turn = json!({"stdout": [thread.clone(), {"type": "turn.failed", "error": {"message": limit}}], "exit": 1});
    run(
        &mut out,
        "usage limit (turn.failed, exit 1), then the work goes on: bypass sandbox",
        json!([limit_turn.clone(), {"stdout": [message("all done"), done.clone()]}]),
        EXEC_GROUP,
    );
    run(
        &mut out,
        "usage limit, then the work goes on: read-only sandbox",
        json!([limit_turn.clone(), {"stdout": [message("all done"), done.clone()]}]),
        READER,
    );
    run(
        &mut out,
        "usage limit as an error event with a string",
        json!([{"stdout": [thread.clone(), {"type": "error", "message": "Usage limit reached"}]}, {"stdout": [message("ok"), done.clone()]}]),
        EXEC_GROUP,
    );
    run(
        &mut out,
        "usage limit before any thread id",
        json!([{"stdout": [{"type": "error", "message": limit}]}, {"stdout": [thread.clone(), message("ok"), done.clone()]}]),
        EXEC_GROUP,
    );

    let messages = [
        limit,
        "usage limit; try again at 2:20 PM",
        "usage limit; try again at 2:21 pm",
        "usage limit; try again at 12:00 AM",
        "usage limit; try again at 12:30 PM",
        "USAGE LIMIT reached, Try Again At  9:05AM",
        "You've hit your usage limit. Try again later.",
        "usage limit; try again at 3 PM",
        "rate limit exceeded, try again at 3:47 PM",
        "",
    ];
    let clock = fixed_clock();
    let rows: Vec<Value> = messages
        .iter()
        .map(|m| {
            let minutes = caw::codex::detect_codex_usage_limit(m, clock.as_ref())
                .map_or_else(|e| raised(&e), |n| json!(n));
            json!([m, minutes])
        })
        .collect();
    out.show("codex: minutes to wait by message", &Value::Array(rows));
    compare("05_codex_limits", RECORDED_05, &out, &no_projection);
}

// =====================================================================================================
// A small MCP client over streamable HTTP (the probes use the Python `mcp` client), std only

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The JSON-RPC messages of the body: the events of an SSE stream, or the one JSON body.
    fn messages(&self) -> Vec<Value> {
        let text = String::from_utf8_lossy(&self.body).replace("\r\n", "\n");
        if self
            .header("content-type")
            .is_some_and(|c| c.starts_with("text/event-stream"))
        {
            let mut out = Vec::new();
            for event in text.split("\n\n") {
                let data: Vec<&str> = event
                    .lines()
                    .filter_map(|l| l.strip_prefix("data:"))
                    .map(|d| d.strip_prefix(' ').unwrap_or(d))
                    .collect();
                if let Ok(v) = serde_json::from_str::<Value>(&data.join("\n")) {
                    out.push(v);
                }
            }
            out
        } else {
            serde_json::from_str::<Value>(&text)
                .map(|v| vec![v])
                .unwrap_or_default()
        }
    }
}

fn dechunk(mut body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(end) = body.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_text = String::from_utf8_lossy(&body[..end]).into_owned();
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .unwrap_or(0);
        body = &body[end + 2..];
        if size == 0 || body.len() < size {
            out.extend_from_slice(&body[..size.min(body.len())]);
            break;
        }
        out.extend_from_slice(&body[..size]);
        body = &body[size..];
        if body.starts_with(b"\r\n") {
            body = &body[2..];
        }
    }
    out
}

struct McpClient {
    port: u16,
    path: String,
    session: Option<String>,
    next_id: i64,
}

impl McpClient {
    fn new(url: &str) -> McpClient {
        let (_, port) = host_port(url).expect("a server URL");
        let path = format!("/{}", url.splitn(4, '/').nth(3).unwrap_or(""));
        McpClient {
            port,
            path,
            session: None,
            next_id: 0,
        }
    }

    fn post(&self, body: &Value) -> HttpResponse {
        let mut stream =
            TcpStream::connect(("127.0.0.1", self.port)).expect("connect to the tool server");
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .expect("timeout");
        let text = body.to_string();
        let mut request = format!(
            "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nmcp-protocol-version: 2025-11-25\r\nConnection: close\r\nContent-Length: {}\r\n",
            self.path,
            self.port,
            text.len()
        );
        if let Some(id) = &self.session {
            request.push_str(&format!("mcp-session-id: {id}\r\n"));
        }
        request.push_str("\r\n");
        request.push_str(&text);
        stream.write_all(request.as_bytes()).expect("send");
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw);
        let end = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap_or(raw.len());
        let head = String::from_utf8_lossy(&raw[..end]).into_owned();
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .and_then(|l| l.split(' ').nth(1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let headers: Vec<(String, String)> = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect();
        let body = raw.get(end + 4..).unwrap_or(&[]).to_vec();
        let chunked = headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.contains("chunked"));
        HttpResponse {
            status,
            body: if chunked { dechunk(&body) } else { body },
            headers,
        }
    }

    /// A request; the messages of its answer (notifications first, the response last).
    fn request(&mut self, method: &str, params: Value) -> (Value, Vec<Value>) {
        let id = self.next_id;
        self.next_id += 1;
        let response =
            self.post(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        if let Some(session) = response.header("mcp-session-id") {
            self.session = Some(session.to_string());
        }
        let messages = response.messages();
        let answer = messages.iter().find(|m| m.get("id") == Some(&json!(id))).cloned().unwrap_or_else(|| {
            json!({"error": {"message": format!("no answer (HTTP {}): {}", response.status, String::from_utf8_lossy(&response.body))}})
        });
        let notes = messages
            .into_iter()
            .filter(|m| m.get("id").is_none())
            .collect();
        (answer, notes)
    }

    /// `session.initialize()`: the initialize result.
    fn initialize(&mut self) -> Value {
        let (answer, _) = self.request(
            "initialize",
            json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "mcp", "version": "0.1.0"}}),
        );
        let _ = self.post(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        answer.get("result").cloned().unwrap_or(answer)
    }

    fn list_tools(&mut self) -> Vec<Value> {
        let (answer, _) = self.request("tools/list", json!({}));
        answer["result"]["tools"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    /// `session.call_tool(name, arguments[, progress_callback])`: Ok(result) or Err(McpError's message);
    /// with `progress`, the progress notifications of the call too.
    fn call_tool(
        &mut self,
        name: &str,
        arguments: Value,
        progress: bool,
    ) -> (Result<Value, String>, Vec<Value>) {
        let mut params = json!({"name": name, "arguments": arguments});
        if progress {
            params["_meta"] = json!({"progressToken": self.next_id});
        }
        let (answer, notes) = self.request("tools/call", params);
        let result = match answer.get("result") {
            Some(r) => Ok(r.clone()),
            None => Err(answer["error"]["message"]
                .as_str()
                .unwrap_or("")
                .to_string()),
        };
        (result, notes)
    }
}

/// `model_dump(mode="json", exclude_none=True, by_alias=True)` of a model: its keys in the model's field
/// order, the null ones left out.
fn model_dump(raw: &Value, fields: &[&str]) -> Value {
    let mut out = Map::new();
    for f in fields {
        if let Some(v) = raw.get(*f) {
            if !v.is_null() {
                out.insert(f.to_string(), v.clone());
            }
        }
    }
    Value::Object(out)
}

/// `CallToolResult` as the Python client dumps it.
fn dump_call_result(raw: &Value) -> Value {
    let mut d = model_dump(raw, &["_meta", "content", "structuredContent", "isError"]);
    if let Some(Value::Array(items)) = d.get("content").cloned() {
        let items: Vec<Value> = items
            .iter()
            .map(|c| model_dump(c, &["type", "text", "annotations", "_meta"]))
            .collect();
        d["content"] = Value::Array(items);
    }
    if d.get("isError").is_none() {
        d["isError"] = json!(false);
    }
    d
}

// =====================================================================================================
// 06_toolkit_server.py

const RECORDED_06: &str = r##"== CawToolKit.as_server(): the handle
{
 "display_name": "CodeWiki Tools",
 "host": "127.0.0.1",
 "server_id": "codewiki_tools_<hex6>",
 "state is the kit": true,
 "url": "http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>"
}
== two handles of one kit have different ids
true
== before start_sync the port answers (bound, not served)
true
== start_sync twice
{
 "message": "Server already running (sync)",
 "raised": "RuntimeError"
}
== initialize result
{
 "capabilities": {
  "experimental": {},
  "prompts": {
   "listChanged": false
  },
  "resources": {
   "listChanged": false,
   "subscribe": false
  },
  "tools": {
   "listChanged": false
  }
 },
 "protocolVersion": "2025-11-25",
 "serverInfo": {
  "name": "CodeWiki Tools",
  "version": "1.30.0"
 }
}
== tool names in the order listed
[
 "generate_sub_module_documentation",
 "read_code_components",
 "str_replace_editor"
]
== tool generate_sub_module_documentation as sent (key order kept)
{"name": "generate_sub_module_documentation", "description": "Delegate documentation generation of sub-modules to sub-agents. Each sub-module is documented separately.\nsub_module_specs: a dictionary mapping sub-module names to their core component IDs. Example: {'authentication': ['auth_handler.py::AuthHandler'], 'database': ['db_client.py::DBClient']}\nSub-module names must be unique across the whole wiki. A name already used by another module is prefixed with the current module name; a name that is already documented (plain or prefixed) is SKIPPED, not regenerated. The result reports the files actually saved and every skipped request. Children below the configured minimum code-token size are merged into a nearby sibling. Partitions with fewer than two viable children are rejected; document the module directly instead.", "inputSchema": {"properties": {"sub_module_specs": {"additionalProperties": {"items": {"type": "string"}, "type": "array"}, "title": "Sub Module Specs", "type": "object"}}, "required": ["sub_module_specs"], "title": "generate_sub_module_documentationArguments", "type": "object"}, "outputSchema": {"properties": {"result": {"title": "Result", "type": "string"}}, "required": ["result"], "title": "generate_sub_module_documentationOutput", "type": "object"}}
== tool read_code_components as sent (key order kept)
{"name": "read_code_components", "description": "Read the source code of the given component ids. component_ids is a list of strings like ['sweagent/types.py::AgentRunResult', 'auth/middleware.py::verify_token'] where the part before '::' is the file path and the part after is the component name.", "inputSchema": {"properties": {"component_ids": {"items": {"type": "string"}, "title": "Component Ids", "type": "array"}}, "required": ["component_ids"], "title": "read_code_componentsArguments", "type": "object"}, "outputSchema": {"properties": {"result": {"title": "Result", "type": "string"}}, "required": ["result"], "title": "read_code_componentsOutput", "type": "object"}}
== tool str_replace_editor as sent (key order kept)
{"name": "str_replace_editor", "description": "Custom editing tool for viewing, creating and editing files.\n* If `path` is a file, `view` displays the result of applying `cat -n`. If `path` is a directory, `view` lists non-hidden files and directories (plus `.github`) up to 2 levels deep.\n* The `create` command cannot be used if the specified `path` already exists as a file.\n* If a `command` generates a long output, it will be truncated and marked with `<response clipped>`.\n* The `undo_edit` command will revert the last edit made to the file at `path`.\n* Only `view` command is allowed when `working_dir` is `repo`.", "inputSchema": {"properties": {"working_dir": {"title": "Working Dir", "type": "string"}, "command": {"title": "Command", "type": "string"}, "path": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "title": "Path"}, "file": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "title": "File"}, "file_text": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "title": "File Text"}, "view_range": {"anyOf": [{"items": {"type": "integer"}, "type": "array"}, {"type": "string"}, {"type": "null"}], "default": null, "title": "View Range"}, "old_str": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "title": "Old Str"}, "new_str": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "title": "New Str"}, "insert_line": {"anyOf": [{"type": "integer"}, {"type": "string"}, {"type": "null"}], "default": null, "title": "Insert Line"}}, "required": ["working_dir", "command"], "title": "str_replace_editorArguments", "type": "object"}, "outputSchema": {"properties": {"result": {"title": "Result", "type": "string"}}, "required": ["result"], "title": "str_replace_editorOutput", "type": "object"}}
== read_code_components over HTTP
{
 "content": [
  {
   "text": "# Component a.py::A:\nclass A:\n    pass\n\n\n# Component b.py::B not found",
   "type": "text"
  }
 ],
 "isError": false,
 "structuredContent": {
  "result": "# Component a.py::A:\nclass A:\n    pass\n\n\n# Component b.py::B not found"
 }
}
== after stop_sync the port answers
false
== stop_sync twice
null
"##;

/// The descriptions CodeWiki's CawToolKit gives its three tools (caw_toolkit.py), as probe 06 lists them.
const GENERATE_DESCRIPTION: &str = "Delegate documentation generation of sub-modules to sub-agents. Each sub-module is documented separately.\nsub_module_specs: a dictionary mapping sub-module names to their core component IDs. Example: {'authentication': ['auth_handler.py::AuthHandler'], 'database': ['db_client.py::DBClient']}\nSub-module names must be unique across the whole wiki. A name already used by another module is prefixed with the current module name; a name that is already documented (plain or prefixed) is SKIPPED, not regenerated. The result reports the files actually saved and every skipped request. Children below the configured minimum code-token size are merged into a nearby sibling. Partitions with fewer than two viable children are rejected; document the module directly instead.";
const READ_DESCRIPTION: &str = "Read the source code of the given component ids. component_ids is a list of strings like ['sweagent/types.py::AgentRunResult', 'auth/middleware.py::verify_token'] where the part before '::' is the file path and the part after is the component name.";
const EDITOR_DESCRIPTION: &str = "Custom editing tool for viewing, creating and editing files.\n* If `path` is a file, `view` displays the result of applying `cat -n`. If `path` is a directory, `view` lists non-hidden files and directories (plus `.github`) up to 2 levels deep.\n* The `create` command cannot be used if the specified `path` already exists as a file.\n* If a `command` generates a long output, it will be truncated and marked with `<response clipped>`.\n* The `undo_edit` command will revert the last edit made to the file at `path`.\n* Only `view` command is allowed when `working_dir` is `repo`.";

/// CodeWiki's kit as the facade gets it (`class CawToolKit(ToolKit, server_name="codewiki_tools",
/// display_name="CodeWiki Tools")`), with the probe's one component `a.py::A`. `read_code_components`
/// answers per id `# Component <id>:\n<source stripped>\n\n` or `# Component <id> not found`, joined by "\n".
fn codewiki_kit() -> ToolKit {
    let nothing: ToolCall = Arc::new(|_, _| Ok(String::new()));
    let read: ToolCall = Arc::new(|args: ToolArgs, _| {
        let ids: Vec<String> = args
            .get("component_ids")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let parts: Vec<String> = ids
            .iter()
            .map(|id| {
                if id == "a.py::A" {
                    format!(
                        "# Component {id}:\n{}\n\n",
                        "\n\nclass A:\n    pass\n\n".trim()
                    )
                } else {
                    format!("# Component {id} not found")
                }
            })
            .collect();
        Ok(parts.join("\n"))
    });
    ToolKit::new(
        "codewiki_tools",
        "CodeWiki Tools",
        vec![
            ToolDef::new(
                "generate_sub_module_documentation",
                GENERATE_DESCRIPTION,
                vec![ParamSpec::new("sub_module_specs", ParamKind::StrListMap)],
                nothing.clone(),
            ),
            ToolDef::new(
                "read_code_components",
                READ_DESCRIPTION,
                vec![ParamSpec::new("component_ids", ParamKind::StrList)],
                read,
            ),
            ToolDef::new(
                "str_replace_editor",
                EDITOR_DESCRIPTION,
                vec![
                    ParamSpec::new("working_dir", ParamKind::Str),
                    ParamSpec::new("command", ParamKind::Str),
                    ParamSpec::new("path", ParamKind::OptStr),
                    ParamSpec::new("file", ParamKind::OptStr),
                    ParamSpec::new("file_text", ParamKind::OptStr),
                    ParamSpec::new("view_range", ParamKind::OptIntListOrStr),
                    ParamSpec::new("old_str", ParamKind::OptStr),
                    ParamSpec::new("new_str", ParamKind::OptStr),
                    ParamSpec::new("insert_line", ParamKind::OptIntOrStr),
                ],
                nothing,
            ),
        ],
    )
}

/// Probe 06's first section without `state is the kit` (`handle.get_state() is kit`: the facade's handle
/// holds no Python object to compare).
fn project_06(title: &str, text: &str) -> String {
    if title == "CawToolKit.as_server(): the handle" {
        text.lines()
            .filter(|l| !l.contains("\"state is the kit\""))
            .map(|l| format!("{l}\n"))
            .collect()
    } else {
        text.to_string()
    }
}

#[test]
fn p06_toolkit_server() {
    let _serial = serial();
    let _process = caw::fresh_process_state();
    let _sandbox = Sandbox::new();
    let mut out = Out::default();
    let kit = codewiki_kit();
    let handle: ToolServerHandle = kit.as_server().expect("as_server");
    out.show("CawToolKit.as_server(): the handle", &json!({
        "server_id": handle.server_id(), "url": handle.url(), "host": handle.host(), "display_name": handle.display_name(),
    }));
    let other = kit.as_server().expect("as_server");
    out.show(
        "two handles of one kit have different ids",
        &json!(other.server_id() != handle.server_id()),
    );
    let url = handle.url();
    out.show(
        "before start_sync the port answers (bound, not served)",
        &json!(answers(&url, Duration::from_secs(2))),
    );
    handle.start_sync().expect("start_sync");
    out.show(
        "start_sync twice",
        &handle
            .start_sync()
            .map_or_else(|e| raised(&e), |()| Value::Null),
    );
    let mut client = McpClient::new(&url);
    let init = client.initialize();
    let tools = client.list_tools();
    let (found, _) = client.call_tool(
        "read_code_components",
        json!({"component_ids": ["a.py::A", "b.py::B"]}),
        false,
    );
    out.show(
        "initialize result",
        &model_dump(
            &init,
            &[
                "protocolVersion",
                "capabilities",
                "serverInfo",
                "instructions",
                "_meta",
            ],
        ),
    );
    out.show(
        "tool names in the order listed",
        &json!(tools.iter().map(|t| t["name"].clone()).collect::<Vec<_>>()),
    );
    for t in &tools {
        let name = t["name"].as_str().unwrap_or("").to_string();
        let dumped = model_dump(
            t,
            &[
                "name",
                "title",
                "description",
                "inputSchema",
                "outputSchema",
                "icons",
                "annotations",
                "_meta",
            ],
        );
        out.show_wire(&format!("tool {name} as sent (key order kept)"), &dumped);
    }
    out.show(
        "read_code_components over HTTP",
        &found.map_or_else(
            |m| json!({"raised": "McpError", "message": m}),
            |r| dump_call_result(&r),
        ),
    );
    handle.stop_sync();
    out.show(
        "after stop_sync the port answers",
        &json!(answers(&url, Duration::from_secs(2))),
    );
    handle.stop_sync();
    out.show("stop_sync twice", &Value::Null);
    compare("06_toolkit_server", RECORDED_06, &out, &project_06);
}

// =====================================================================================================
// 07_toolkit_arguments.py

const RECORDED_07: &str = r##"== tools (name, description, required, properties)
[["boom", "Always fails.", [], []], ["editor", "Same parameters as str_replace_editor.", ["working_dir", "command"], ["working_dir", "command", "path", "file", "file_text", "view_range", "old_str", "new_str", "insert_line"]], ["ids", "Same parameter as read_code_components.", ["component_ids"], ["component_ids"]], ["renamed", "A sync method with a name of its own.", ["text"], ["text"]], ["specs", "Same parameters as generate_sub_module_documentation.", ["sub_module_specs"], ["sub_module_specs"]], ["undescribed", "The docstring is the description.", [], []]]
== editor: required only
{"isError": false, "text": ["('docs', 'create', {})"], "structuredContent is {result: text}": true}
== editor: all given
{"isError": false, "text": ["('docs', 'create', {'path': 'a.md', 'file': 'b.md', 'file_text': '# T\\n', 'view_range': [1, 50], 'old_str': 'a', 'new_str': 'b', 'insert_line': 3})"], "structuredContent is {result: text}": true}
== editor: explicit nulls
{"isError": false, "text": ["('docs', 'create', {})"], "structuredContent is {result: text}": true}
== editor: missing working_dir
{"isError": true, "text": ["Error executing tool editor: 1 validation error for editorArguments\nworking_dir\n  Field required [type=missing, input_value={'command': 'view'}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.12/v/missing"], "structuredContent is {result: text}": null}
== editor: no arguments
{"isError": true, "text": ["Error executing tool editor: 2 validation errors for editorArguments\nworking_dir\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.12/v/missing\ncommand\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.12/v/missing"], "structuredContent is {result: text}": null}
== editor: a number for working_dir
{"isError": true, "text": ["Error executing tool editor: 1 validation error for editorArguments\nworking_dir\n  Input should be a valid string [type=string_type, input_value=5, input_type=int]\n    For further information visit https://errors.pydantic.dev/2.12/v/string_type"], "structuredContent is {result: text}": null}
== editor: an unknown argument is dropped
{"isError": false, "text": ["('docs', 'create', {})"], "structuredContent is {result: text}": true}
== editor: file_text is a JSON object in text
{"isError": true, "text": ["Error executing tool editor: 1 validation error for editorArguments\nfile_text\n  Input should be a valid string [type=string_type, input_value={'a': 1}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.12/v/string_type"], "structuredContent is {result: text}": null}
== editor: file_text is a JSON list in text
{"isError": true, "text": ["Error executing tool editor: 1 validation error for editorArguments\nfile_text\n  Input should be a valid string [type=string_type, input_value=[1, 2], input_type=list]\n    For further information visit https://errors.pydantic.dev/2.12/v/string_type"], "structuredContent is {result: text}": null}
== editor: file_text is the text null
{"isError": false, "text": ["('docs', 'create', {})"], "structuredContent is {result: text}": true}
== editor: file_text is the text true
{"isError": false, "text": ["('docs', 'create', {'file_text': 'true'})"], "structuredContent is {result: text}": true}
== editor: file_text is the text 123
{"isError": false, "text": ["('docs', 'create', {'file_text': '123'})"], "structuredContent is {result: text}": true}
== editor: file_text is a quoted JSON string
{"isError": false, "text": ["('docs', 'create', {'file_text': '\"quoted\"'})"], "structuredContent is {result: text}": true}
== editor: path is the text null
{"isError": false, "text": ["('docs', 'create', {})"], "structuredContent is {result: text}": true}
== editor: command is a JSON list in text (plain str: kept)
{"isError": false, "text": ["('docs', '[1]', {})"], "structuredContent is {result: text}": true}
== editor: view_range as JSON text
{"isError": false, "text": ["('docs', 'create', {'view_range': [1, 50]})"], "structuredContent is {result: text}": true}
== editor: view_range as other text
{"isError": false, "text": ["('docs', 'create', {'view_range': '1-50'})"], "structuredContent is {result: text}": true}
== editor: view_range with digit strings
{"isError": false, "text": ["('docs', 'create', {'view_range': [1, 50]})"], "structuredContent is {result: text}": true}
== editor: view_range with a fraction
{"isError": true, "text": ["Error executing tool editor: 2 validation errors for editorArguments\nview_range.list[int].1\n  Input should be a valid integer, got a number with a fractional part [type=int_from_float, input_value=2.5, input_type=float]\n    For further information visit https://errors.pydantic.dev/2.12/v/int_from_float\nview_range.str\n  Input should be a valid string [type=string_type, input_value=[1, 2.5], input_type=list]\n    For further information visit https://errors.pydantic.dev/2.12/v/string_type"], "structuredContent is {result: text}": null}
== editor: view_range as a number
{"isError": true, "text": ["Error executing tool editor: 2 validation errors for editorArguments\nview_range.list[int]\n  Input should be a valid list [type=list_type, input_value=7, input_type=int]\n    For further information visit https://errors.pydantic.dev/2.12/v/list_type\nview_range.str\n  Input should be a valid string [type=string_type, input_value=7, input_type=int]\n    For further information visit https://errors.pydantic.dev/2.12/v/string_type"], "structuredContent is {result: text}": null}
== editor: insert_line as a digit string
{"isError": false, "text": ["('docs', 'create', {'insert_line': '5'})"], "structuredContent is {result: text}": true}
== editor: insert_line as text
{"isError": false, "text": ["('docs', 'create', {'insert_line': 'five'})"], "structuredContent is {result: text}": true}
== editor: insert_line as 5.0
{"isError": false, "text": ["('docs', 'create', {'insert_line': 5})"], "structuredContent is {result: text}": true}
== editor: insert_line as 5.5
{"isError": true, "text": ["Error executing tool editor: 2 validation errors for editorArguments\ninsert_line.int\n  Input should be a valid integer, got a number with a fractional part [type=int_from_float, input_value=5.5, input_type=float]\n    For further information visit https://errors.pydantic.dev/2.12/v/int_from_float\ninsert_line.str\n  Input should be a valid string [type=string_type, input_value=5.5, input_type=float]\n    For further information visit https://errors.pydantic.dev/2.12/v/string_type"], "structuredContent is {result: text}": null}
== editor: insert_line as true
{"isError": false, "text": ["('docs', 'create', {'insert_line': 1})"], "structuredContent is {result: text}": true}
== editor: insert_line as a list
{"isError": true, "text": ["Error executing tool editor: 2 validation errors for editorArguments\ninsert_line.int\n  Input should be a valid integer [type=int_type, input_value=[5], input_type=list]\n    For further information visit https://errors.pydantic.dev/2.12/v/int_type\ninsert_line.str\n  Input should be a valid string [type=string_type, input_value=[5], input_type=list]\n    For further information visit https://errors.pydantic.dev/2.12/v/string_type"], "structuredContent is {result: text}": null}
== ids: a list
{"isError": false, "text": ["['a.py::A', 'b.py::B']"], "structuredContent is {result: text}": true}
== ids: a JSON list in text
{"isError": false, "text": ["['a.py::A']"], "structuredContent is {result: text}": true}
== ids: a bare string
{"isError": true, "text": ["Error executing tool ids: 1 validation error for idsArguments\ncomponent_ids\n  Input should be a valid list [type=list_type, input_value='a.py::A', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.12/v/list_type"], "structuredContent is {result: text}": null}
== ids: numbers in the list
{"isError": true, "text": ["Error executing tool ids: 1 validation error for idsArguments\ncomponent_ids.1\n  Input should be a valid string [type=string_type, input_value=1, input_type=int]\n    For further information visit https://errors.pydantic.dev/2.12/v/string_type"], "structuredContent is {result: text}": null}
== ids: missing
{"isError": true, "text": ["Error executing tool ids: 1 validation error for idsArguments\ncomponent_ids\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.12/v/missing"], "structuredContent is {result: text}": null}
== specs: a dict
{"isError": false, "text": ["{'b': ['x.py::X'], 'a': []}"], "structuredContent is {result: text}": true}
== specs: a JSON object in text
{"isError": false, "text": ["{'a': ['x.py::X']}"], "structuredContent is {result: text}": true}
== specs: a string where a list is asked
{"isError": true, "text": ["Error executing tool specs: 1 validation error for specsArguments\nsub_module_specs.a\n  Input should be a valid list [type=list_type, input_value='x.py::X', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.12/v/list_type"], "structuredContent is {result: text}": null}
== specs: a list
{"isError": true, "text": ["Error executing tool specs: 1 validation error for specsArguments\nsub_module_specs\n  Input should be a valid dictionary [type=dict_type, input_value=['a'], input_type=list]\n    For further information visit https://errors.pydantic.dev/2.12/v/dict_type"], "structuredContent is {result: text}": null}
== boom: the tool raises
{"isError": true, "text": ["Error executing tool boom: bad thing"], "structuredContent is {result: text}": null}
== renamed: a sync method
{"isError": false, "text": ["ABC"], "structuredContent is {result: text}": true}
== plain: the method's own name is no tool
{"isError": true, "text": ["Unknown tool: plain"], "structuredContent is {result: text}": null}
== undescribed: an empty string result
{"isError": false, "text": [""], "structuredContent is {result: text}": true}
== specs: with a progress token
{"text": ["{}"], "progress notifications": [[1.0, null, "sub-module generation in progress"], [2.0, null, "sub-module generation in progress"], [3.0, null, "sub-module generation in progress"]]}
== calls that reached the kit
22
"##;

/// Python's repr of a checked argument value.
fn repr(v: &Value) -> String {
    codewiki::py::fmt::repr_value(v)
}

/// The probe's ProbeKit: each method answers the repr of what it got; `calls` counts the calls that reached
/// editor, ids and specs.
fn probe_kit(calls: Arc<AtomicUsize>) -> ToolKit {
    let c = calls.clone();
    let editor: ToolCall = Arc::new(move |args: ToolArgs, _| {
        c.fetch_add(1, Ordering::SeqCst);
        let mut given = Map::new();
        for k in [
            "path",
            "file",
            "file_text",
            "view_range",
            "old_str",
            "new_str",
            "insert_line",
        ] {
            if let Some(v) = args.get(k) {
                given.insert(k.to_string(), v.clone());
            }
        }
        Ok(format!(
            "({}, {}, {})",
            codewiki::py::fmt::repr_str(args.get_str("working_dir").unwrap_or("")),
            codewiki::py::fmt::repr_str(args.get_str("command").unwrap_or("")),
            repr(&Value::Object(given))
        ))
    });
    let c = calls.clone();
    let ids: ToolCall = Arc::new(move |args: ToolArgs, _| {
        c.fetch_add(1, Ordering::SeqCst);
        Ok(repr(args.get("component_ids").unwrap_or(&Value::Null)))
    });
    let c = calls;
    let specs: ToolCall = Arc::new(move |args: ToolArgs, ctx: ToolContext| {
        c.fetch_add(1, Ordering::SeqCst);
        for i in 1..4 {
            ctx.report_progress(
                f64::from(i),
                None,
                Some("sub-module generation in progress"),
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(repr(args.get("sub_module_specs").unwrap_or(&Value::Null)))
    });
    let boom: ToolCall = Arc::new(|_, _| Err("bad thing".to_string()));
    let renamed: ToolCall =
        Arc::new(|args: ToolArgs, _| Ok(args.get_str("text").unwrap_or("").to_uppercase()));
    let undescribed: ToolCall = Arc::new(|_, _| Ok(String::new()));
    ToolKit::new(
        "probe_kit",
        "Probe Kit",
        vec![
            ToolDef::new(
                "editor",
                "Same parameters as str_replace_editor.",
                vec![
                    ParamSpec::new("working_dir", ParamKind::Str),
                    ParamSpec::new("command", ParamKind::Str),
                    ParamSpec::new("path", ParamKind::OptStr),
                    ParamSpec::new("file", ParamKind::OptStr),
                    ParamSpec::new("file_text", ParamKind::OptStr),
                    ParamSpec::new("view_range", ParamKind::OptIntListOrStr),
                    ParamSpec::new("old_str", ParamKind::OptStr),
                    ParamSpec::new("new_str", ParamKind::OptStr),
                    ParamSpec::new("insert_line", ParamKind::OptIntOrStr),
                ],
                editor,
            ),
            ToolDef::new(
                "ids",
                "Same parameter as read_code_components.",
                vec![ParamSpec::new("component_ids", ParamKind::StrList)],
                ids,
            ),
            ToolDef::new(
                "specs",
                "Same parameters as generate_sub_module_documentation.",
                vec![ParamSpec::new("sub_module_specs", ParamKind::StrListMap)],
                specs,
            ),
            ToolDef::new("boom", "Always fails.", vec![], boom),
            ToolDef::new(
                "renamed",
                "A sync method with a name of its own.",
                vec![ParamSpec::new("text", ParamKind::Str)],
                renamed,
            ),
            ToolDef::new(
                "undescribed",
                "The docstring is the description.",
                vec![],
                undescribed,
            ),
        ],
    )
}

#[test]
fn p07_toolkit_arguments() {
    let _serial = serial();
    let _process = caw::fresh_process_state();
    let _sandbox = Sandbox::new();
    let mut out = Out::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let handle = probe_kit(calls.clone()).as_server().expect("as_server");
    handle.start_sync().expect("start_sync");
    let e = |extra: Value| -> Value {
        let mut m = json!({"working_dir": "docs", "command": "create"});
        if let Value::Object(x) = extra {
            for (k, v) in x {
                m[k] = v;
            }
        }
        m
    };
    let cases: Vec<(&str, &str, Value)> = vec![
        ("editor: required only", "editor", e(json!({}))),
        (
            "editor: all given",
            "editor",
            e(
                json!({"path": "a.md", "file": "b.md", "file_text": "# T\n", "view_range": [1, 50], "old_str": "a", "new_str": "b", "insert_line": 3}),
            ),
        ),
        (
            "editor: explicit nulls",
            "editor",
            e(json!({"path": null, "view_range": null, "insert_line": null})),
        ),
        (
            "editor: missing working_dir",
            "editor",
            json!({"command": "view"}),
        ),
        ("editor: no arguments", "editor", json!({})),
        (
            "editor: a number for working_dir",
            "editor",
            json!({"working_dir": 5, "command": "view"}),
        ),
        (
            "editor: an unknown argument is dropped",
            "editor",
            e(json!({"extra": 1})),
        ),
        (
            "editor: file_text is a JSON object in text",
            "editor",
            e(json!({"file_text": "{\"a\": 1}"})),
        ),
        (
            "editor: file_text is a JSON list in text",
            "editor",
            e(json!({"file_text": "[1, 2]"})),
        ),
        (
            "editor: file_text is the text null",
            "editor",
            e(json!({"file_text": "null"})),
        ),
        (
            "editor: file_text is the text true",
            "editor",
            e(json!({"file_text": "true"})),
        ),
        (
            "editor: file_text is the text 123",
            "editor",
            e(json!({"file_text": "123"})),
        ),
        (
            "editor: file_text is a quoted JSON string",
            "editor",
            e(json!({"file_text": "\"quoted\""})),
        ),
        (
            "editor: path is the text null",
            "editor",
            e(json!({"path": "null"})),
        ),
        (
            "editor: command is a JSON list in text (plain str: kept)",
            "editor",
            json!({"working_dir": "docs", "command": "[1]"}),
        ),
        (
            "editor: view_range as JSON text",
            "editor",
            e(json!({"view_range": "[1, 50]"})),
        ),
        (
            "editor: view_range as other text",
            "editor",
            e(json!({"view_range": "1-50"})),
        ),
        (
            "editor: view_range with digit strings",
            "editor",
            e(json!({"view_range": [1, "50"]})),
        ),
        (
            "editor: view_range with a fraction",
            "editor",
            e(json!({"view_range": [1, 2.5]})),
        ),
        (
            "editor: view_range as a number",
            "editor",
            e(json!({"view_range": 7})),
        ),
        (
            "editor: insert_line as a digit string",
            "editor",
            e(json!({"insert_line": "5"})),
        ),
        (
            "editor: insert_line as text",
            "editor",
            e(json!({"insert_line": "five"})),
        ),
        (
            "editor: insert_line as 5.0",
            "editor",
            e(json!({"insert_line": 5.0})),
        ),
        (
            "editor: insert_line as 5.5",
            "editor",
            e(json!({"insert_line": 5.5})),
        ),
        (
            "editor: insert_line as true",
            "editor",
            e(json!({"insert_line": true})),
        ),
        (
            "editor: insert_line as a list",
            "editor",
            e(json!({"insert_line": [5]})),
        ),
        (
            "ids: a list",
            "ids",
            json!({"component_ids": ["a.py::A", "b.py::B"]}),
        ),
        (
            "ids: a JSON list in text",
            "ids",
            json!({"component_ids": "[\"a.py::A\"]"}),
        ),
        (
            "ids: a bare string",
            "ids",
            json!({"component_ids": "a.py::A"}),
        ),
        (
            "ids: numbers in the list",
            "ids",
            json!({"component_ids": ["a", 1]}),
        ),
        ("ids: missing", "ids", json!({})),
        (
            "specs: a dict",
            "specs",
            json!({"sub_module_specs": {"b": ["x.py::X"], "a": []}}),
        ),
        (
            "specs: a JSON object in text",
            "specs",
            json!({"sub_module_specs": "{\"a\": [\"x.py::X\"]}"}),
        ),
        (
            "specs: a string where a list is asked",
            "specs",
            json!({"sub_module_specs": {"a": "x.py::X"}}),
        ),
        ("specs: a list", "specs", json!({"sub_module_specs": ["a"]})),
        ("boom: the tool raises", "boom", json!({})),
        ("renamed: a sync method", "renamed", json!({"text": "abc"})),
        (
            "plain: the method's own name is no tool",
            "plain",
            json!({"text": "abc"}),
        ),
        (
            "undescribed: an empty string result",
            "undescribed",
            json!({}),
        ),
    ];
    let mut client = McpClient::new(&handle.url());
    client.initialize();
    let listed = client.list_tools();
    let rows: Vec<Value> = listed
        .iter()
        .map(|t| {
            let schema = &t["inputSchema"];
            let props: Vec<Value> = schema["properties"]
                .as_object()
                .map(|p| p.keys().map(|k| json!(k)).collect())
                .unwrap_or_default();
            json!([
                t["name"],
                t["description"],
                schema.get("required").cloned().unwrap_or(json!([])),
                props
            ])
        })
        .collect();
    out.show_wire(
        "tools (name, description, required, properties)",
        &Value::Array(rows),
    );
    for (label, name, args) in cases {
        let (result, _) = client.call_tool(name, args, false);
        let shown = match result {
            Ok(r) => {
                let text: Vec<Value> = r["content"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .map(|c| c["text"].clone())
                    .collect();
                let same = match r.get("structuredContent") {
                    Some(s) if !s.is_null() => {
                        json!(*s == json!({"result": text.first().cloned().unwrap_or(Value::Null)}))
                    }
                    _ => Value::Null,
                };
                let mut m = Map::new();
                m.insert(
                    "isError".to_string(),
                    r.get("isError").cloned().unwrap_or(json!(false)),
                );
                m.insert("text".to_string(), Value::Array(text));
                m.insert("structuredContent is {result: text}".to_string(), same);
                Value::Object(m)
            }
            Err(message) => json!({"raised": "McpError", "message": message}),
        };
        out.show_wire(label, &shown);
    }
    let (result, notes) = client.call_tool("specs", json!({"sub_module_specs": {}}), true);
    let text: Vec<Value> = result
        .map(|r| {
            r["content"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|c| c["text"].clone())
                .collect()
        })
        .unwrap_or_default();
    let seen: Vec<Value> = notes
        .iter()
        .filter(|n| n["method"] == json!("notifications/progress"))
        .map(|n| {
            let p = &n["params"];
            json!([
                p["progress"].as_f64(),
                p.get("total").and_then(Value::as_f64),
                p.get("message").cloned().unwrap_or(Value::Null)
            ])
        })
        .collect();
    let mut m = Map::new();
    m.insert("text".to_string(), Value::Array(text));
    m.insert("progress notifications".to_string(), Value::Array(seen));
    out.show_wire("specs: with a progress token", &Value::Object(m));
    out.show(
        "calls that reached the kit",
        &json!(calls.load(Ordering::SeqCst)),
    );
    handle.stop_sync();
    compare("07_toolkit_arguments", RECORDED_07, &out, &no_projection);
}

// =====================================================================================================
// 08_agent_with_toolkit.py

const RECORDED_08: &str = r##"== claude_code, kit server, caw as installed
{
 "after": {
  "mcp config file is left": false,
  "servers answer after the run": [
   false
  ]
 },
 "calls": [
  {
   "argv": [
    "claude",
    "-p",
    "--verbose",
    "--output-format",
    "stream-json",
    "--dangerously-skip-permissions",
    "--disallowedTools",
    "Write,Edit,NotebookEdit,Bash,WebFetch,WebSearch,AskUserQuestion",
    "--model",
    "m",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "SYS",
    "--mcp-config",
    "<tmp>/caw_mcp_<rand8>.json"
   ],
   "cwd": "<sandbox>/work",
   "mcp_config_file_text": "{\"mcpServers\": {\"codewiki_tools_<hex6>\": {\"type\": \"http\", \"url\": \"http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>\"}}}",
   "mcp_servers_listening": [
    true
   ],
   "stdin": "Document the module."
  }
 ],
 "no CLI call before completion()": true,
 "trajectory": {
  "mcp_servers": [
   {
    "args": [],
    "command": "",
    "env": {},
    "name": "codewiki_tools_<hex6>",
    "url": "http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>"
   }
  ],
  "result": "written"
 }
}
== codex, kit server, caw as installed
{
 "after": {
  "servers answer after the run": [
   false
  ]
 },
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "m",
    "-c",
    "mcp_servers.codewiki_tools_<hex6>.url=\"http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>\"",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "mcp_servers_listening": [
    true
   ],
   "stdin": "SYS\n\nDocument the module."
  }
 ],
 "no CLI call before completion()": true,
 "trajectory": {
  "mcp_servers": [
   {
    "args": [],
    "command": "",
    "env": {},
    "name": "codewiki_tools_<hex6>",
    "url": "http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>"
   }
  ],
  "result": "written"
 }
}
== claude_code, two kit servers
{
 "after": {
  "mcp config file is left": false,
  "servers answer after the run": [
   false,
   false
  ]
 },
 "calls": [
  {
   "argv": [
    "claude",
    "-p",
    "--verbose",
    "--output-format",
    "stream-json",
    "--dangerously-skip-permissions",
    "--disallowedTools",
    "Write,Edit,NotebookEdit,Bash,WebFetch,WebSearch,AskUserQuestion",
    "--model",
    "m",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "SYS",
    "--mcp-config",
    "<tmp>/caw_mcp_<rand8>.json"
   ],
   "cwd": "<sandbox>/work",
   "mcp_config_file_text": "{\"mcpServers\": {\"codewiki_tools_<hex6>\": {\"type\": \"http\", \"url\": \"http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>\"}, \"codewiki_tools_<hex6>\": {\"type\": \"http\", \"url\": \"http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>\"}}}",
   "mcp_servers_listening": [
    true,
    true
   ],
   "stdin": "Document the module."
  }
 ],
 "no CLI call before completion()": true,
 "trajectory": {
  "mcp_servers": [
   {
    "args": [],
    "command": "",
    "env": {},
    "name": "codewiki_tools_<hex6>",
    "url": "http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>"
   },
   {
    "args": [],
    "command": "",
    "env": {},
    "name": "codewiki_tools_<hex6>",
    "url": "http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>"
   }
  ],
  "result": "written"
 }
}
== codex, two kit servers
{
 "after": {
  "servers answer after the run": [
   false,
   false
  ]
 },
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "m",
    "-c",
    "mcp_servers.codewiki_tools_<hex6>.url=\"http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>\"",
    "-c",
    "mcp_servers.codewiki_tools_<hex6>.url=\"http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>\"",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "mcp_servers_listening": [
    true,
    true
   ],
   "stdin": "SYS\n\nDocument the module."
  }
 ],
 "no CLI call before completion()": true,
 "trajectory": {
  "mcp_servers": [
   {
    "args": [],
    "command": "",
    "env": {},
    "name": "codewiki_tools_<hex6>",
    "url": "http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>"
   },
   {
    "args": [],
    "command": "",
    "env": {},
    "name": "codewiki_tools_<hex6>",
    "url": "http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>"
   }
  ],
  "result": "written"
 }
}
== claude_code, the CLI fails
{
 "after": {
  "mcp config file is left": true,
  "servers answer after the failed run": [
   true
  ]
 },
 "calls": [
  {
   "argv": [
    "claude",
    "-p",
    "--verbose",
    "--output-format",
    "stream-json",
    "--dangerously-skip-permissions",
    "--disallowedTools",
    "Write,Edit,NotebookEdit,Bash,WebFetch,WebSearch,AskUserQuestion",
    "--model",
    "m",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "SYS",
    "--mcp-config",
    "<tmp>/caw_mcp_<rand8>.json"
   ],
   "cwd": "<sandbox>/work",
   "mcp_config_file_text": "{\"mcpServers\": {\"codewiki_tools_<hex6>\": {\"type\": \"http\", \"url\": \"http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>\"}}}",
   "mcp_servers_listening": [
    true
   ],
   "stdin": "Document the module."
  }
 ],
 "no CLI call before completion()": true,
 "trajectory": {
  "message": "claude CLI exited with code 1: boom",
  "raised": "RuntimeError"
 }
}
== what importing caw_backend changed
{
 "CodexSession._mcp_config_args replaced": true,
 "claude_code.subprocess replaced": true,
 "codex subprocess untouched": true,
 "proxy still gives PIPE": true,
 "tool group for claude_code": 17,
 "tool group for codex": 21
}
== claude_code, kit server, with CodeWiki's patches
{
 "after": {
  "mcp config file is left": false,
  "servers answer after the run": [
   false
  ]
 },
 "calls": [
  {
   "argv": [
    "claude",
    "-p",
    "--verbose",
    "--output-format",
    "stream-json",
    "--dangerously-skip-permissions",
    "--disallowedTools",
    "Write,Edit,NotebookEdit,Bash,WebFetch,WebSearch,AskUserQuestion",
    "--model",
    "m",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "SYS",
    "--mcp-config",
    "<tmp>/caw_mcp_<rand8>.json",
    "--allowedTools",
    "mcp__codewiki_tools_<hex6>"
   ],
   "cwd": "<sandbox>/work",
   "mcp_config_file_text": "{\"mcpServers\": {\"codewiki_tools_<hex6>\": {\"type\": \"http\", \"url\": \"http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>\"}}}",
   "mcp_servers_listening": [
    true
   ],
   "stdin": "Document the module."
  }
 ],
 "no CLI call before completion()": true,
 "trajectory": {
  "mcp_servers": [
   {
    "args": [],
    "command": "",
    "env": {},
    "name": "codewiki_tools_<hex6>",
    "url": "http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>"
   }
  ],
  "result": "written"
 }
}
== codex, kit server, with CodeWiki's patches
{
 "after": {
  "servers answer after the run": [
   false
  ]
 },
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "m",
    "-c",
    "mcp_servers.codewiki_tools_<hex6>.url=\"http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>\"",
    "-c",
    "mcp_servers.codewiki_tools_<hex6>.tool_timeout_sec=86400",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "mcp_servers_listening": [
    true
   ],
   "stdin": "SYS\n\nDocument the module."
  }
 ],
 "no CLI call before completion()": true,
 "trajectory": {
  "mcp_servers": [
   {
    "args": [],
    "command": "",
    "env": {},
    "name": "codewiki_tools_<hex6>",
    "url": "http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>"
   }
  ],
  "result": "written"
 }
}
== claude_code, two kit servers, with CodeWiki's patches
{
 "after": {
  "mcp config file is left": false,
  "servers answer after the run": [
   false,
   false
  ]
 },
 "calls": [
  {
   "argv": [
    "claude",
    "-p",
    "--verbose",
    "--output-format",
    "stream-json",
    "--dangerously-skip-permissions",
    "--disallowedTools",
    "Write,Edit,NotebookEdit,Bash,WebFetch,WebSearch,AskUserQuestion",
    "--model",
    "m",
    "--session-id",
    "<uuid>",
    "--system-prompt",
    "SYS",
    "--mcp-config",
    "<tmp>/caw_mcp_<rand8>.json",
    "--allowedTools",
    "mcp__codewiki_tools_<hex6>,mcp__codewiki_tools_<hex6>"
   ],
   "cwd": "<sandbox>/work",
   "mcp_config_file_text": "{\"mcpServers\": {\"codewiki_tools_<hex6>\": {\"type\": \"http\", \"url\": \"http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>\"}, \"codewiki_tools_<hex6>\": {\"type\": \"http\", \"url\": \"http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>\"}}}",
   "mcp_servers_listening": [
    true,
    true
   ],
   "stdin": "Document the module."
  }
 ],
 "no CLI call before completion()": true,
 "trajectory": {
  "mcp_servers": [
   {
    "args": [],
    "command": "",
    "env": {},
    "name": "codewiki_tools_<hex6>",
    "url": "http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>"
   },
   {
    "args": [],
    "command": "",
    "env": {},
    "name": "codewiki_tools_<hex6>",
    "url": "http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>"
   }
  ],
  "result": "written"
 }
}
== codex, two kit servers, with CodeWiki's patches
{
 "after": {
  "servers answer after the run": [
   false,
   false
  ]
 },
 "calls": [
  {
   "argv": [
    "codex",
    "exec",
    "--dangerously-bypass-approvals-and-sandbox",
    "--skip-git-repo-check",
    "--json",
    "-m",
    "m",
    "-c",
    "mcp_servers.codewiki_tools_<hex6>.url=\"http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>\"",
    "-c",
    "mcp_servers.codewiki_tools_<hex6>.url=\"http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>\"",
    "-c",
    "mcp_servers.codewiki_tools_<hex6>.tool_timeout_sec=86400",
    "-c",
    "mcp_servers.codewiki_tools_<hex6>.tool_timeout_sec=86400",
    "-"
   ],
   "cwd": "<sandbox>/work",
   "mcp_servers_listening": [
    true,
    true
   ],
   "stdin": "SYS\n\nDocument the module."
  }
 ],
 "no CLI call before completion()": true,
 "trajectory": {
  "mcp_servers": [
   {
    "args": [],
    "command": "",
    "env": {},
    "name": "codewiki_tools_<hex6>",
    "url": "http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>"
   },
   {
    "args": [],
    "command": "",
    "env": {},
    "name": "codewiki_tools_<hex6>",
    "url": "http://127.0.0.1:<port>/mcp/codewiki_tools_<hex6>/<hex6>"
   }
  ],
  "result": "written"
 }
}
== no tool server, with CodeWiki's patches
[
 [
  "claude",
  "-p",
  "--verbose",
  "--output-format",
  "stream-json",
  "--dangerously-skip-permissions",
  "--disallowedTools",
  "Write,Edit,NotebookEdit,Bash,WebFetch,WebSearch,Task,TaskOutput,TaskStop,AskUserQuestion",
  "--model",
  "m",
  "--session-id",
  "<uuid>"
 ],
 [
  "codex",
  "exec",
  "--sandbox",
  "read-only",
  "--skip-git-repo-check",
  "--json",
  "-m",
  "m",
  "-"
 ]
]
"##;

fn kit_08() -> ToolKit {
    let read: ToolCall = Arc::new(|_, _| Ok(String::new()));
    ToolKit::new(
        "codewiki_tools",
        "CodeWiki Tools",
        vec![ToolDef::new(
            "read_code_components",
            "Read.",
            vec![ParamSpec::new("component_ids", ParamKind::StrList)],
            read,
        )],
    )
}

/// The sections of probe 08 run on caw WITHOUT CodeWiki's patches. The facade has the two patches built in
/// and patches nothing at run time: the argv of these runs are compared in the "with CodeWiki's patches" twins;
/// here everything but the argv is compared. In "what importing caw_backend changed" only the two tool
/// groups are something the facade has (the four "replaced" flags are about Python's module objects).
const AS_INSTALLED_08: [&str; 5] = [
    "claude_code, kit server, caw as installed",
    "codex, kit server, caw as installed",
    "claude_code, two kit servers",
    "codex, two kit servers",
    "claude_code, the CLI fails",
];

fn project_08(title: &str, text: &str) -> String {
    if title == "what importing caw_backend changed" {
        let Ok(Value::Object(m)) = loads(text.trim_end()) else {
            return text.to_string();
        };
        let kept: Map<String, Value> = m
            .into_iter()
            .filter(|(k, _)| k.starts_with("tool group"))
            .collect();
        return dumps(
            &Value::Object(kept),
            &DumpOptions::indent(1).sorted().unicode(),
        ) + "\n";
    }
    if AS_INSTALLED_08.contains(&title) {
        let Ok(mut v) = loads(text.trim_end()) else {
            return text.to_string();
        };
        if let Some(Value::Array(calls)) = v.get_mut("calls") {
            for c in calls.iter_mut() {
                if let Value::Object(c) = c {
                    c.remove("argv");
                }
            }
        }
        return dumps(&v, &DumpOptions::indent(1).sorted().unicode()) + "\n";
    }
    text.to_string()
}

#[test]
fn p08_agent_with_toolkit() {
    let _serial = serial();
    let _process = caw::fresh_process_state();
    let sandbox = Sandbox::new();
    let mut out = Out::default();
    let claude_out = json!([{"type": "assistant", "message": {"content": [{"type": "text", "text": "written"}]}},
        {"type": "result", "subtype": "success", "is_error": false, "usage": {}}]);
    let codex_out = json!([{"type": "thread.started", "thread_id": "t-1"},
        {"type": "item.completed", "item": {"id": "m", "type": "agent_message", "text": "written"}},
        {"type": "turn.completed", "usage": {}}]);
    let run = |out: &mut Out,
               title: &str,
               provider: &str,
               tools: ToolGroup,
               kits: usize,
               fail: bool| {
        let stdout = if fail {
            json!([])
        } else if provider == "claude_code" {
            claude_out.clone()
        } else {
            codex_out.clone()
        };
        let cli = if provider == "claude_code" {
            "claude"
        } else {
            "codex"
        };
        let mut plan = Map::new();
        plan.insert(cli.to_string(), json!([{"stdout": stdout, "exit": if fail { 1 } else { 0 }, "stderr": if fail { "boom" } else { "" }}]));
        sandbox.plan(&Value::Object(plan));
        let made = agent(
            provider,
            Some("m"),
            Some(tools),
            Some("SYS"),
            (0..kits).map(|_| kit_08()).collect(),
        );
        let before = sandbox.calls();
        let mut traj = caught_summary(made.and_then(|a| a.completion("Document the module.")));
        let calls = sandbox.calls();
        let mut after = Map::new();
        for call in &calls {
            let argv: Vec<String> = call["argv"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|a| a.as_str().unwrap_or("").to_string())
                .collect();
            if let Some(i) = argv.iter().position(|a| a == "--mcp-config") {
                let file = PathBuf::from(&argv[i + 1]);
                after.insert("mcp config file is left".to_string(), json!(file.exists()));
                if file.exists() {
                    std::fs::remove_file(&file).expect("the probe leaves nothing behind");
                }
            }
            if traj.get("raised").is_some() {
                if let Some(text) = call.get("mcp_config_file_text").and_then(Value::as_str) {
                    let config: Value = serde_json::from_str(text).unwrap_or(Value::Null);
                    let urls: Vec<String> = config["mcpServers"]
                        .as_object()
                        .map(|s| {
                            s.values()
                                .map(|v| v["url"].as_str().unwrap_or("").to_string())
                                .collect()
                        })
                        .unwrap_or_default();
                    after.insert(
                        "servers answer after the failed run".to_string(),
                        json!(urls
                            .iter()
                            .map(|u| answers(u, Duration::from_secs(2)))
                            .collect::<Vec<_>>()),
                    );
                }
            }
        }
        if let Some(Value::Array(servers)) = traj.get("mcp_servers").cloned() {
            after.insert(
                "servers answer after the run".to_string(),
                json!(servers
                    .iter()
                    .map(|s| answers(s["url"].as_str().unwrap_or(""), Duration::from_secs(2)))
                    .collect::<Vec<_>>()),
            );
            traj = json!({"result": traj["result"], "mcp_servers": traj["mcp_servers"]});
        }
        out.show(title, &json!({"no CLI call before completion()": before.is_empty(), "calls": calls, "trajectory": traj, "after": after}));
    };

    run(
        &mut out,
        "claude_code, kit server, caw as installed",
        "claude_code",
        AGENT_GROUP,
        1,
        false,
    );
    run(
        &mut out,
        "codex, kit server, caw as installed",
        "codex",
        EXEC_GROUP,
        1,
        false,
    );
    run(
        &mut out,
        "claude_code, two kit servers",
        "claude_code",
        AGENT_GROUP,
        2,
        false,
    );
    run(
        &mut out,
        "codex, two kit servers",
        "codex",
        EXEC_GROUP,
        2,
        false,
    );
    run(
        &mut out,
        "claude_code, the CLI fails",
        "claude_code",
        AGENT_GROUP,
        1,
        true,
    );
    // `_agent_tool_group_for_provider`: READER | PARALLEL, and `| EXEC` for codex.
    out.show(
        "what importing caw_backend changed",
        &json!({
            "tool group for claude_code": AGENT_GROUP.bits(),
            "tool group for codex": (AGENT_GROUP | ToolGroup::EXEC).bits(),
        }),
    );
    run(
        &mut out,
        "claude_code, kit server, with CodeWiki's patches",
        "claude_code",
        AGENT_GROUP,
        1,
        false,
    );
    run(
        &mut out,
        "codex, kit server, with CodeWiki's patches",
        "codex",
        AGENT_GROUP | ToolGroup::EXEC,
        1,
        false,
    );
    run(
        &mut out,
        "claude_code, two kit servers, with CodeWiki's patches",
        "claude_code",
        AGENT_GROUP,
        2,
        false,
    );
    run(
        &mut out,
        "codex, two kit servers, with CodeWiki's patches",
        "codex",
        EXEC_GROUP,
        2,
        false,
    );

    sandbox.plan(&json!({"claude": [{"stdout": claude_out}], "codex": [{"stdout": codex_out}]}));
    for provider in ["claude_code", "codex"] {
        if let Err(e) =
            agent(provider, Some("m"), Some(READER), None, vec![]).and_then(|a| a.completion("p"))
        {
            panic!("{provider}: {e}");
        }
    }
    out.show(
        "no tool server, with CodeWiki's patches",
        &json!(sandbox
            .calls()
            .iter()
            .map(|c| c["argv"].clone())
            .collect::<Vec<_>>()),
    );
    compare("08_agent_with_toolkit", RECORDED_08, &out, &project_08);
}

// =====================================================================================================
// 09_display.py

const RECORDED_09: &str = r##"== claude_code, CAW_LOG unset (short)
{
 "exit": 0,
 "stderr_tail": [],
 "stdout_lines": [
  "[Metadata] agent=claude_code  model=claude-sonnet-4-6  ",
  "session=<uuid>",
  "[User] Explain the module. Be brief.",
  "[Thinking] I should read the file first, then answ…",
  "[Assistant] Reading.",
  "[Tool] Read {\"file_path\":\"src/a_rather_long_directo…",
  "[Result] Read",
  "line 1",
  "line 2",
  "line 3",
  "… (2 more lines)",
  "[Tool] Grep {}",
  "[Result] Grep",
  "[Assistant] This is a long answer that goes on well…",
  "[Metadata] duration=4321ms  tokens=12in/34out  cost=$0.0123",
  ""
 ]
}
== claude_code, CAW_LOG unset, no model given (model line from the init event)
{
 "exit": 0,
 "stderr_tail": [],
 "stdout_lines": [
  "[Metadata] agent=claude_code  session=<uuid>",
  "[User] Explain the module. Be brief.",
  "[Metadata] model=claude-sonnet-4-6",
  "[Thinking] I should read the file first, then answ…",
  "[Assistant] Reading.",
  "[Tool] Read {\"file_path\":\"src/a_rather_long_directo…",
  "[Result] Read",
  "line 1",
  "line 2",
  "line 3",
  "… (2 more lines)",
  "[Tool] Grep {}",
  "[Result] Grep",
  "[Assistant] This is a long answer that goes on well…",
  "[Metadata] duration=4321ms  tokens=12in/34out  cost=$0.0123",
  ""
 ]
}
== claude_code, CAW_LOG=full
{
 "exit": 0,
 "stderr_tail": [],
 "stdout_lines": [
  "[Metadata] agent=claude_code  model=claude-sonnet-4-6  ",
  "session=<uuid>",
  "[User] Explain the module.",
  "Be brief.",
  "[Thinking] I should read the file first, then answer [carefully].",
  "[Assistant] Reading.",
  "[Tool] Read {",
  "  \"file_path\": \"src/a_rather_long_directory_name/module.py\",",
  "  \"limit\": 20",
  "}",
  "[Result] Read",
  "line 1",
  "line 2",
  "line 3",
  "line 4",
  "line 5",
  "[Tool] Grep {}",
  "[Result] Grep",
  "[Assistant] This is a long answer that goes on well past forty characters, to ",
  "the end of the line.",
  "Second line.",
  "[Metadata] duration=4321ms  tokens=12in/34out  cost=$0.0123",
  ""
 ]
}
== claude_code, CAW_LOG=result
{
 "exit": 0,
 "stderr_tail": [],
 "stdout_lines": [
  "[Metadata] agent=claude_code  model=claude-sonnet-4-6  ",
  "session=<uuid>",
  "╭──────────────────────────────────────────────────────────────────────────────╮",
  "│ This is a long answer that goes on well past forty characters, to the end of │",
  "│ the line.                                                                    │",
  "│ Second line.                                                                 │",
  "╰──────────────────────────────────────────────────────────────────────────────╯",
  ""
 ]
}
== claude_code, CAW_LOG=off
{
 "exit": 0,
 "stderr_tail": [],
 "stdout_lines": [
  ""
 ]
}
== claude_code, CAW_LOG=bogus
{
 "exit": 1,
 "stderr_tail": [
  "ValueError: 'bogus' is not a valid DisplayMode"
 ],
 "stdout_lines": [
  ""
 ]
}
== codex, CAW_LOG unset (short)
{
 "exit": 0,
 "stderr_tail": [],
 "stdout_lines": [
  "[Metadata] agent=codex  model=gpt-5.5  ",
  "session=<uuid>",
  "[User] Explain the module. Be brief.",
  "[Tool] command_execution {\"command\":\"ls\"}",
  "[Result] command_execution",
  "a.py",
  "[Assistant] Done.",
  "[Metadata] duration=0ms  tokens=100in/10out  cost=$0.0008",
  ""
 ]
}
== codex, CAW_LOG unset, a model with no price
{
 "exit": 0,
 "stderr_tail": [],
 "stdout_lines": [
  "[Metadata] agent=codex  model=no-such-model  ",
  "session=<uuid>",
  "[User] Explain the module. Be brief.",
  "[Tool] command_execution {\"command\":\"ls\"}",
  "[Result] command_execution",
  "a.py",
  "[Assistant] Done.",
  "[Metadata] duration=0ms  tokens=100in/10out",
  ""
 ]
}
"##;

#[test]
fn p09_display() {
    let _serial = serial();
    let sandbox = Sandbox::new();
    let mut out = Out::default();
    let long = "This is a long answer that goes on well past forty characters, to the end of the line.\nSecond line.";
    let claude = json!([
        {"type": "system", "subtype": "init", "model": "claude-sonnet-4-6"},
        {"type": "assistant", "message": {"content": [{"type": "thinking", "thinking": "I should read the file first, then answer [carefully]."}, {"type": "text", "text": "Reading."}, {"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "src/a_rather_long_directory_name/module.py", "limit": 20}}]}},
        {"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "line 1\nline 2\nline 3\nline 4\nline 5"}]}},
        {"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t2", "name": "Grep", "input": {}}]}},
        {"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t2", "content": "", "is_error": true}]}},
        {"type": "assistant", "message": {"content": [{"type": "text", "text": long}]}},
        {"type": "result", "subtype": "success", "is_error": false, "duration_ms": 4321, "total_cost_usd": 0.01234, "usage": {"input_tokens": 12, "output_tokens": 34}},
    ]);
    let codex = json!([
        {"type": "thread.started", "thread_id": "t-1"},
        {"type": "item.started", "item": {"id": "i0", "type": "command_execution", "command": "ls"}},
        {"type": "item.completed", "item": {"id": "i0", "type": "command_execution", "output": "a.py\n", "exit_code": 0}},
        {"type": "item.completed", "item": {"id": "i1", "type": "agent_message", "text": "Done."}},
        {"type": "turn.completed", "usage": {"input_tokens": 100, "cached_input_tokens": 0, "output_tokens": 10}},
    ]);
    // Each scenario of the probe is a new Python process with stdout piped: a fresh caw state, the display
    // on a stream that is no terminal, 80 columns (COLUMNS is set to 80 so that the width does not depend on
    // the terminal `cargo test` runs in).
    let run = |out: &mut Out,
               title: &str,
               provider: &str,
               model: &str,
               mode: Option<&str>,
               stdout: &Value| {
        sandbox.plan(&json!({"claude": [{"stdout": stdout}], "codex": [{"stdout": stdout}]}));
        let _process = caw::fresh_process_state();
        let _env = codewiki::py::env::isolate();
        codewiki::py::env::remove("CAW_LOG");
        if let Some(m) = mode {
            codewiki::py::env::set("CAW_LOG", m);
        }
        codewiki::py::env::set("COLUMNS", "80");
        let capture = codewiki::deps::click::testing::Capture::start(
            codewiki::deps::click::testing::CaptureOptions::default(),
        );
        let model = if model.is_empty() { None } else { Some(model) };
        let result = agent(provider, model, Some(READER), Some("SYS"), vec![])
            .and_then(|a| a.completion("Explain the module.\nBe brief."));
        let printed = capture.stdout();
        drop(capture);
        let (exit, tail) = match &result {
            Ok(_) => (0, json!([])),
            Err(e) => (1, json!([format!("{}: {}", e.class_name(), e)])),
        };
        out.show(title, &json!({"exit": exit, "stdout_lines": printed.split('\n').collect::<Vec<_>>(), "stderr_tail": tail}));
    };
    run(
        &mut out,
        "claude_code, CAW_LOG unset (short)",
        "claude_code",
        "claude-sonnet-4-6",
        None,
        &claude,
    );
    run(
        &mut out,
        "claude_code, CAW_LOG unset, no model given (model line from the init event)",
        "claude_code",
        "",
        None,
        &claude,
    );
    run(
        &mut out,
        "claude_code, CAW_LOG=full",
        "claude_code",
        "claude-sonnet-4-6",
        Some("full"),
        &claude,
    );
    run(
        &mut out,
        "claude_code, CAW_LOG=result",
        "claude_code",
        "claude-sonnet-4-6",
        Some("result"),
        &claude,
    );
    run(
        &mut out,
        "claude_code, CAW_LOG=off",
        "claude_code",
        "claude-sonnet-4-6",
        Some("off"),
        &claude,
    );
    run(
        &mut out,
        "claude_code, CAW_LOG=bogus",
        "claude_code",
        "claude-sonnet-4-6",
        Some("bogus"),
        &claude,
    );
    run(
        &mut out,
        "codex, CAW_LOG unset (short)",
        "codex",
        "gpt-5.5",
        None,
        &codex,
    );
    run(
        &mut out,
        "codex, CAW_LOG unset, a model with no price",
        "codex",
        "no-such-model",
        None,
        &codex,
    );
    compare("09_display", RECORDED_09, &out, &no_projection);
}
