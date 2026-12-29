//! `evenkeel mcp` as an agent meets it: the handshake, then each tool's answer over the pipes, with
//! other clients' runs going on.

#[path = "support/run.rs"]
mod support;

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};
use support::Scratch;

/// The server on a scratch state directory.
struct Server {
    child: Child,
    to: Option<ChildStdin>,
    from: BufReader<ChildStdout>,
    asked: u32,
}

impl Server {
    fn start(s: &Scratch) -> Server {
        let mut child = s
            .command()
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let to = child.stdin.take();
        let from = BufReader::new(child.stdout.take().unwrap());
        Server {
            child,
            to,
            from,
            asked: 0,
        }
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.asked += 1;
        let ask = json!({ "jsonrpc": "2.0", "id": self.asked, "method": method, "params": params });
        writeln!(self.to.as_ref().unwrap(), "{ask}").unwrap();
        let mut line = String::new();
        self.from.read_line(&mut line).unwrap();
        let answer: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(answer["id"], self.asked);
        answer["result"].clone()
    }

    /// What the tool `name` says to `arguments`.
    fn tool(&mut self, name: &str, arguments: Value) -> String {
        let params = json!({ "name": name, "arguments": arguments });
        let got = self.ask("tools/call", params);
        assert_eq!(got["isError"], false, "{got}");
        got["content"][0]["text"].as_str().unwrap().to_owned()
    }
}

/// An agent that waits is told who holds the slots and when one comes free, in the folder it names;
/// the server ends with its stdin. Mutations: answer for the server's own folder; stay after stdin's
/// end, and the wait hangs.
#[test]
fn an_agent_asks_while_others_run() {
    let s = Scratch::new("mcp");
    drop(s.store());
    std::fs::write(s.state().join("config.toml"), "[queue]\nrule = \"slots\"\n").unwrap();
    let run = |minute: i64, ran_s: u32| {
        let time_ns = 1_790_000_000_000_000_000 + minute * 60_000_000_000;
        format!(
            r#"{{"time_ns":{time_ns},"label":"make@there","waited_s":1,"ran_s":{ran_s},"mem_peak_kib":1048576,"exit":0,"fail_open":"","words":[7],"cpu_s":30}}"#
        )
    };
    let log = [run(0, 60), run(2, 60), run(4, 60), run(6, 600)].join("\n") + "\n";
    std::fs::create_dir_all(s.state().join("log")).unwrap();
    std::fs::write(s.state().join("log/runs.jsonl"), log).unwrap();
    let there = s.0.join("there");
    let git = Command::new("git")
        .args(["init", "-q"])
        .arg(&there)
        .status();
    assert!(git.unwrap().success());
    let one = s.publish_hold_of(b"gate", 600);
    let two = s.publish_hold_of(b"tests", 0);

    let mut server = Server::start(&s);
    let hello = server.ask("initialize", json!({ "protocolVersion": "2025-06-18" }));
    assert_eq!(hello["protocolVersion"], "2025-06-18");
    let status = server.tool("status", json!({}));
    assert!(status.contains("slots: 2 of 2 slots are taken"), "{status}");
    let ask = json!({ "command": "cd x && make -j8 2>&1 | tail", "directory": there });
    let estimate = server.tool("estimate", ask);
    let lines: Vec<&str> = estimate.lines().map(str::trim_end).collect();
    assert_eq!(
        lines[0], "label     make@there, 4 runs recorded",
        "{estimate}"
    );
    // Three runs took a minute and one ten.
    let ran = "run time  usually 1m00s; 9 of 10 runs take no longer than 10 min";
    assert_eq!(lines[1], ran);
    assert_eq!(lines[2], "memory    1 GiB, which 9 of 10 runs stay under");
    let start = "start     in about 10 min: 2 of 2 slots are taken; holders: gate pid ";
    assert!(lines[4].starts_with(start), "{estimate}");
    let runs = server.tool("runs", json!({ "label": "make@there", "last": 1 }));
    assert!(
        runs.contains("slow: it took 10m00s, usually 1m00s"),
        "{runs}"
    );
    assert!(server.tool("free", json!({})).contains('\n'));

    drop(server.to.take());
    assert!(server.child.wait().unwrap().success());
    drop((one, two));
}
