use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_carve-mcp-rs"))
}

#[test]
fn reports_help_and_version() {
    for argument in ["--help", "-h"] {
        let help = binary().arg(argument).output().expect("run help");
        assert!(help.status.success());
        assert!(String::from_utf8_lossy(&help.stdout).contains("serves MCP"));
    }

    for argument in ["--version", "-V"] {
        let version = binary().arg(argument).output().expect("run version");
        assert!(version.status.success());
        assert_eq!(
            String::from_utf8_lossy(&version.stdout).trim(),
            format!("carve-mcp-rs {}", env!("CARGO_PKG_VERSION"))
        );
    }
}

#[test]
fn rejects_unknown_or_extra_arguments() {
    for arguments in [
        ["--unknown"].as_slice(),
        ["--version", "--unknown"].as_slice(),
    ] {
        let output = binary().args(arguments).output().expect("run invalid args");
        assert_eq!(output.status.code(), Some(2));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("Unknown arguments"));
        assert!(arguments.iter().all(|argument| stderr.contains(argument)));
    }

    let output = binary()
        .args(["--tool-profile", "unknown"])
        .output()
        .expect("run invalid profile");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Tool profile must be one of"));
    assert!(stderr.contains("review, convert, structure, workspace, all"));

    let output = binary()
        .args(["--tool-profile", "--allow-write"])
        .output()
        .expect("run missing profile");
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--tool-profile requires a profile name")
    );
}

/// Runs the requests in one stdio session and returns their results.
fn session(requests: &[(&str, Value)]) -> Vec<Value> {
    let mut child = binary()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start server");
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut send = |message: Value| writeln!(input, "{message}").unwrap();
    send(
        json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "test", "version": "1"}}}),
    );
    output.next().unwrap().unwrap();
    send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let results = requests
        .iter()
        .map(|(method, params)| {
            send(json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
            serde_json::from_str(&output.next().unwrap().unwrap()).unwrap()
        })
        .collect();
    drop(input);
    child.wait().unwrap();
    results
}

#[test]
fn resources_are_markdown_and_resolve_an_encoded_rule_name() {
    let read = |uri: &str| ("resources/read", json!({"uri": uri}));
    let answers = session(&[
        read("carve://lint-rules/a11y/image-alt"),
        read("carve://lint-rules/a11y%2Fimage-alt"),
        read("carve://lint-rules/no%2Fsuch"),
    ]);
    let content = &answers[0]["result"]["contents"][0];
    assert_eq!(content["mimeType"], "text/markdown");
    assert_eq!(
        answers[1]["result"]["contents"][0]["text"], content["text"],
        "{}",
        answers[1]
    );
    assert!(answers[2]["error"].is_object());
}

#[test]
fn completion_says_how_many_values_it_left_out() {
    let answers = session(&[(
        "completion/complete",
        json!({"ref": {"type": "ref/resource", "uri": "carve://rules/{ruleId}"},
            "argument": {"name": "ruleId", "value": ""}}),
    )]);
    let completion = &answers[0]["result"]["completion"];
    assert_eq!(completion["values"].as_array().unwrap().len(), 100);
    assert_eq!(completion["hasMore"], true);
    assert!(completion["total"].as_u64().unwrap() > 100);
}

#[test]
fn a_workspace_tool_refuses_an_unknown_property() {
    let answers = session(&[(
        "tools/call",
        json!({"name": "carve_lint_summary", "arguments": {"source": "x", "unused": true}}),
    )]);
    let refused = answers[0]["error"].is_object() || answers[0]["result"]["isError"] == true;
    assert!(refused, "{}", answers[0]);
}
