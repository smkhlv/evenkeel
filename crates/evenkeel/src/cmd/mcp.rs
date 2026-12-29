//! `evenkeel mcp`: the Model Context Protocol over stdin and stdout, a JSON-RPC message a line, for
//! agents that would rather ask than read a command's output. Each tool is a command that only reads
//! (`status`, `estimate`, `runs`, `free`), run in this process with its text as the answer; no tool
//! starts, stops or changes anything.

use std::cell::RefCell;
use std::ffi::OsString;
use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::Path;
use std::rc::Rc;

use evenkeel_core::config;
use serde_json::{Value, json};

use super::hook::command_of;
use crate::exit::{ExitStatus, Io};

/// The protocol's versions whose messages these are, the latest first.
const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// The longest message read.
const MAX_LINE: u64 = 4 << 20;

/// What the agent is told of the server before any tool.
const INSTRUCTIONS: &str = "evenkeel is the queue for heavy commands (builds, test runs, checks) on \
this computer, which several agents share. Start such a command in your shell as `evenkeel run -- \
COMMAND`: it waits for its turn, runs, and exits with the command's own status. In Claude Code \
evenkeel's plugin does that by itself for the usual build and test commands: write those as they are. \
Run them in the background if your shell has a time limit, and do not start one again while it waits. These tools only \
answer questions: `status` what runs and who waits, `estimate` how long a command takes and when it \
would start, `runs` how the latest ones went and why some were slow, `free` what holds memory.";

const PARSE: i64 = -32700;
const INVALID: i64 = -32600;
const NO_METHOD: i64 = -32601;
const PARAMS: i64 = -32602;

/// Answers until stdin ends or stdout's reader is gone.
pub fn run(io: &mut Io) -> ExitStatus {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        let _ = io
            .err("evenkeel: mcp talks to an agent over stdin and stdout; `evenkeel setup` adds it");
    }
    serve(stdin.lock(), io)
}

fn serve(mut input: impl BufRead, io: &mut Io) -> ExitStatus {
    let mut line = Vec::new();
    loop {
        line.clear();
        match input.by_ref().take(MAX_LINE).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return ExitStatus::Ok,
            Ok(_) => {}
        }
        if line.trim_ascii().is_empty() {
            continue;
        }
        if let Some(answer) = answer(&line)
            && let Err(status) = io.out(&answer.to_string())
        {
            return status;
        }
    }
}

/// The answer to one line; none to a notification, nor to an answer of the client's.
fn answer(line: &[u8]) -> Option<Value> {
    match serde_json::from_slice(line) {
        Ok(Value::Array(batch)) if !batch.is_empty() => {
            let each: Vec<Value> = batch.iter().filter_map(one).collect();
            (!each.is_empty()).then_some(Value::Array(each))
        }
        Ok(message) => one(&message),
        Err(e) => Some(refused(&Value::Null, PARSE, &e.to_string())),
    }
}

fn refused(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn one(message: &Value) -> Option<Value> {
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        let theirs = message.get("result").or(message.get("error")).is_some();
        return (!theirs).then(|| refused(&Value::Null, INVALID, "no method"));
    };
    let id = message.get("id")?;
    let params = message.get("params").unwrap_or(&Value::Null);
    let result = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            let version = VERSIONS.into_iter().find(|v| asked == Some(v));
            json!({
                "protocolVersion": version.unwrap_or(VERSIONS[0]),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "evenkeel", "version": env!("CARGO_PKG_VERSION") },
                "instructions": INSTRUCTIONS,
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => match call(params) {
            Ok(result) => result,
            Err(why) => return Some(refused(id, PARAMS, &why)),
        },
        _ => return Some(refused(id, NO_METHOD, &format!("no method {method}"))),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn tools() -> Value {
    let tool = |name: &str, title: &str, description: &str, properties: Value, required: Value| {
        json!({
            "name": name,
            "description": description,
            "inputSchema": {
                "type": "object", "properties": properties, "required": required,
                "additionalProperties": false,
            },
            "annotations": { "title": title, "readOnlyHint": true, "openWorldHint": false },
        })
    };
    json!([
        tool(
            "status",
            "What runs and who waits",
            "What evenkeel runs on this computer now, which commands wait and for what, how many \
             slots are free and how much memory. Ask when a command of yours waits, or before \
             starting several heavy ones.",
            json!({}),
            json!([]),
        ),
        tool(
            "estimate",
            "How long a command takes",
            "How long a build or test command takes and how much memory it reaches, going by its \
             past runs, whether it needs a slot, and when it would start if you ran it now. It runs \
             nothing.",
            json!({
                "command": {
                    "type": "string",
                    "description": "The command line as you would give it to your shell, such as \
                                    ./gradlew check",
                },
                "directory": {
                    "type": "string",
                    "description": "The folder it would run in, an absolute path. Left out: the one \
                                    this server was started in",
                },
            }),
            json!(["command"]),
        ),
        tool(
            "runs",
            "How the latest runs went",
            "The latest runs of heavy commands, the newest first: how long each ran and waited, its \
             exit status and memory, and for a slow one why it was slow. Ask when a build or test \
             run took far longer than usual, before you look for the cause in the code.",
            json!({
                "label": {
                    "type": "string",
                    "description": "Only the runs of this label, as this tool or status shows it",
                },
                "last": {
                    "type": "integer", "minimum": 1, "maximum": 100,
                    "description": "How many; 10 when left out",
                },
            }),
            json!([]),
        ),
        tool(
            "free",
            "What holds memory",
            "What holds memory on this computer and could give it back: build daemons nobody works \
             with, booted simulators, the largest programs, and how to stop each. Ask when memory is \
             short. It stops nothing; ask the user before you stop something you did not start.",
            json!({}),
            json!([]),
        ),
    ])
}

/// What the tool that `params` name answers, or why there is none to call.
fn call(params: &Value) -> Result<Value, String> {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let none = json!({});
    let given = params.get("arguments").unwrap_or(&none);
    let text = |key: &str| match given.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!("{key} is not a string")),
    };
    let mut args: Vec<OsString> = vec![name.into()];
    let mut directory = None;
    match name {
        "status" | "free" => {}
        "estimate" => {
            let line = text("command")?.ok_or("estimate needs a command")?;
            let paths = config::paths().ok();
            let words = command_of(line, paths.as_ref()).ok_or("the command is empty")?;
            args.push("--".into());
            args.extend(words.into_iter().map(OsString::from));
            directory = text("directory")?;
        }
        "runs" => {
            if let Some(label) = text("label")? {
                args.extend(["--label".into(), label.into()]);
            }
            if let Some(last) = given.get("last").filter(|l| !l.is_null()) {
                let last = last.as_u64().ok_or("last is not a whole number")?;
                args.extend(["--last".into(), last.to_string().into()]);
            }
        }
        _ => return Err(format!("no tool {name}")),
    }
    let (text, failed) = within(directory.map(Path::new), || invoked(args));
    Ok(json!({ "content": [{ "type": "text", "text": text }], "isError": failed }))
}

/// `then` in the folder `dir`, and back: this process does one thing at a time.
fn within(dir: Option<&Path>, then: impl FnOnce() -> (String, bool)) -> (String, bool) {
    let Some(dir) = dir else {
        return then();
    };
    let back = std::env::current_dir();
    if let Err(e) = std::env::set_current_dir(dir) {
        return (format!("cannot go to the directory: {e}"), true);
    }
    let answer = then();
    if let Ok(back) = back {
        let _ = std::env::set_current_dir(back);
    }
    answer
}

/// What the command `args` prints, and whether it failed. A queue that is broken is an answer: its
/// status says so.
fn invoked(args: Vec<OsString>) -> (String, bool) {
    let printed = Printed::default();
    let mut io = Io::new(Box::new(printed.clone()), Box::new(printed.clone()));
    let status = crate::invoke(args.into_iter(), &mut io);
    let text = String::from_utf8_lossy(&printed.0.borrow())
        .trim_end()
        .to_owned();
    (
        text,
        !matches!(status, ExitStatus::Ok | ExitStatus::Degraded),
    )
}

/// A command's output, both streams in the order written.
#[derive(Clone, Default)]
struct Printed(Rc<RefCell<Vec<u8>>>);

impl Write for Printed {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit::tests::captured;

    /// The answers to the lines `input`, each parsed.
    fn said(input: &str) -> Vec<Value> {
        let (mut io, out, _) = captured();
        assert_eq!(serve(input.as_bytes(), &mut io).code(), 0);
        let lines = out.text();
        let parse = |l: &str| serde_json::from_str(l).unwrap();
        lines.lines().map(parse).collect()
    }

    /// The handshake keeps a version both know, else offers the latest here; what is no request
    /// gets no answer, and what is no message one that says so. Mutations: answer a notification;
    /// give a client an unknown version back.
    #[test]
    fn the_protocol() {
        let hello = |version: &str| {
            let ask = format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"{version}"}}}}"#
            );
            said(&ask).remove(0)["result"].clone()
        };
        assert_eq!(hello("2025-03-26")["protocolVersion"], "2025-03-26");
        assert_eq!(hello("2099-01-01")["protocolVersion"], VERSIONS[0]);
        assert_eq!(hello("2025-06-18")["serverInfo"]["name"], "evenkeel");
        let got = said(
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n\n\
             {\"jsonrpc\":\"2.0\",\"id\":\"a\",\"method\":\"ping\"}\n\
             {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{}}\n\
             {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"resources/list\"}\n\
             {\"jsonrpc\":\"2.0\",\"id\":3}\n\
             not json\n\
             [{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"ping\"},{\"jsonrpc\":\"2.0\",\"method\":\"x\"}]",
        );
        let brief = |v: &Value| (v["id"].clone(), v["error"]["code"].clone());
        assert_eq!(
            got[..4].iter().map(brief).collect::<Vec<_>>(),
            [
                (json!("a"), Value::Null),
                (json!(2), json!(NO_METHOD)),
                (Value::Null, json!(INVALID)),
                (Value::Null, json!(PARSE)),
            ]
        );
        assert_eq!(got[4], json!([{"jsonrpc": "2.0", "id": 4, "result": {}}]));
        assert_eq!(got.len(), 5);
    }

    /// Every tool only reads, takes what its command takes, and a wrong call is refused with why.
    /// Mutation: pass an unknown tool's name on as a command, and `run` would start one.
    #[test]
    fn the_tools() {
        let list = said(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#).remove(0);
        let tools = list["result"]["tools"].as_array().unwrap().clone();
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(names, ["status", "estimate", "runs", "free"]);
        assert!(
            tools
                .iter()
                .all(|t| t["annotations"]["readOnlyHint"] == true)
        );
        let refused = |params: Value| call(&params).unwrap_err();
        assert_eq!(refused(json!({ "name": "run" })), "no tool run");
        assert_eq!(
            refused(json!({ "name": "estimate" })),
            "estimate needs a command"
        );
        let wrong = json!({ "name": "runs", "arguments": { "label": 3 } });
        assert_eq!(refused(wrong), "label is not a string");
        // A value the command itself refuses is the tool's failure, in the command's words.
        let zero = json!({ "name": "runs", "arguments": { "last": 0 } });
        let got = call(&zero).unwrap();
        assert_eq!(got["isError"], true);
        let text = got["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with("evenkeel: --last 0: want"), "{text}");
        let nowhere = json!({
            "name": "estimate",
            "arguments": { "command": "make", "directory": "/nonexistent" },
        });
        assert_eq!(call(&nowhere).unwrap()["isError"], true);
    }
}
