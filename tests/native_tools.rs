mod common;
use common::{call, complete, run, text, transcript_path};
use serde_json::{Value, json};
use std::{fs, path::Path};
use tempfile::tempdir;

fn tool(id: &str, name: &str, args: Value) -> Value {
    json!({"type":"function_call","name":name,"call_id":id,"arguments":args.to_string()})
}
async fn batch(dir: &Path, calls: Vec<Value>) -> Vec<String> {
    let (out, req) = run(
        dir,
        &["test"],
        vec![complete(calls), complete(vec![text("done")])],
    )
    .await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(req.len(), 2);
    req[1]["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["output"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn bash_composes_project_tools_without_granting_edit_access() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join("src")).unwrap();
    let source = "fn first() {\n    x.unwrap();\n}\n";
    fs::write(dir.join("src/a file.rs"), source).unwrap();
    fs::write(dir.join(".env"), "hidden").unwrap();
    let script = r#"set -eo pipefail
cd src
nglob '*.rs' src | while IFS= read -r f; do nsymbols -- "$f"; done
nsearch --mode files --literal 'x.unwrap' src | while IFS= read -r f; do nread --offset 2 --limit 1 -- "$f"; done
nast_search rust '$X.unwrap()' src | grep 'unwrap' && echo success"#;
    let results = batch(
        dir,
        vec![
            call("a", script),
            tool(
                "b",
                "edit",
                json!({"path":"src/a file.rs","old":"first","new":"lost"}),
            ),
            call("c", "nread .env"),
            call(
                "d",
                "nglob '*.missing' | while read -r f; do echo bogus; done",
            ),
            call(
                "e",
                "nglob '*.rs' --limit 1 | while read -r f; do echo path:$f; done",
            ),
        ],
    )
    .await;
    assert!(results[0].contains("fn first  1-3"), "{results:?}");
    assert_eq!(results[0].matches("2 |     x.unwrap()").count(), 2);
    assert!(results[0].contains("success\n[exit 0"));
    assert!(results[1].contains("not read yet"));
    assert_eq!(
        fs::read_to_string(dir.join("src/a file.rs")).unwrap(),
        source
    );
    assert!(results[2].contains("exit 1") && !results[2].contains("hidden"));
    assert!(!results[3].contains("bogus"));
    assert_eq!(results[4].matches("path:").count(), 1);

    let usage = fs::read_to_string(transcript_path(dir).with_file_name("usage.jsonl")).unwrap();
    let calls: Vec<Value> = usage
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| row["tool"].is_string())
        .collect();
    assert_eq!(calls.len(), 5);
    let commands = calls[0]["commands"].as_array().unwrap();
    for name in ["nglob", "nsymbols", "nsearch", "nread", "nast_search"] {
        assert!(commands.contains(&json!(name)), "{commands:?}");
    }
    assert!(!commands.contains(&json!("_novi_tool")));
}

#[test]
fn local_tool_command_does_not_expose_stateful_requests() {
    for name in ["edit", "write", "view_image", "bash"] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_novi"))
            .args(["tool", name, "--help"])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{name}");
    }
}

#[tokio::test]
async fn searches_share_filters_and_ast_ignores_comments() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(
        dir.join("src/a.rs"),
        "// x.unwrap()\nfn f() {\n    x.unwrap();\n    y.unwrap();\n}\n",
    )
    .unwrap();
    fs::write(dir.join(".gitignore"), "src/skip.rs\n").unwrap();
    fs::write(dir.join("src/skip.rs"), "let a = skip.unwrap();").unwrap();
    fs::write(dir.join("src/a.js"), "console.log(\n  3, 4\n);").unwrap();
    let results = batch(
        dir,
        vec![
            tool("a", "glob", json!({"pattern":"**/*.rs"})),
            tool(
                "b",
                "search",
                json!({"pattern":r"[xy]\.unwrap", "context":1,"glob":"*.rs"}),
            ),
            tool(
                "c",
                "search",
                json!({"pattern":".unwrap(","literal":true,"mode":"count"}),
            ),
            tool(
                "d",
                "ast_search",
                json!({"language":"rust","pattern":"$X.unwrap()"}),
            ),
            tool(
                "e",
                "ast_search",
                json!({"language":"javascript","pattern":"console.log($$$ARGS)"}),
            ),
            tool("f", "search", json!({"pattern":"absent"})),
            tool("g", "search", json!({"pattern":"["})),
            tool(
                "h",
                "search",
                json!({"pattern":"unwrap","mode":"files","path":"src"}),
            ),
        ],
    )
    .await;
    assert!(results[0].starts_with("src/a.rs\n"));
    assert!(
        results[1].contains("5 | }") && results[1].matches("fn f()").count() == 1,
        "{results:?}"
    );
    assert!(results[2].contains("a.rs: 3"));
    assert!(
        results[3].contains("3 |     x.unwrap()") && !results[3].contains("//"),
        "{results:?}"
    );
    assert!(results[4].contains("2 |   3, 4"));
    assert!(results[5].contains("No matches") && results[5].contains("exit 0"));
    assert!(results[6].contains("exit 1"));
    assert!(!results.join("").contains("skip.rs"), "{results:?}");
}

#[test]
fn count_limit_bounds_files_not_their_line_counts() {
    let home = tempdir().unwrap();
    for file in ["a.txt", "b.txt", "c.txt"] {
        fs::write(home.path().join(file), "hit hit\nother\nhit\nhit").unwrap();
    }
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", home.path())
        .current_dir(home.path())
        .args(["tool", "search", "hit", "--mode", "count", "--limit", "2"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "a.txt: 3\nb.txt: 3\n"
    );
    assert_eq!(out.stderr, b"[result limit reached]\n");
}

#[tokio::test]
async fn ordered_read_edit_and_write_guard_user_changes() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let file = dir.join("code.txt");
    fs::write(&file, "one\r\ntwo\r\nthree\r\n").unwrap();
    let results=batch(dir,vec![
        tool("a","write",json!({"path":"code.txt","content":"lost"})),
        tool("b","read",json!({"files":["code.txt","absent"],"offset":2,"limit":1})),
        tool("c","edit",json!({"path":"code.txt","edits":[{"old":"one","new":"first"},{"old":"two\nthree","new":"last\nlast"}]})),
        tool("d","edit",json!({"path":"code.txt","edits":[{"old":"first","new":"changed"},{"old":"last","new":"ambiguous"}]})),
        tool("e","write",json!({"path":"new.txt","content":"$HOME `pwd`"})),
        call("f","printf user >> code.txt"),
        tool("g","edit",json!({"path":"code.txt","old":"first","new":"lost"})),
        tool("h","write",json!({"path":"code.txt","content":"lost","overwrite":true})),
    ]).await;
    assert!(results[0].contains("already exists"));
    assert!(results[1].contains("2 | two") && !results[1].contains("three"));
    assert!(results[2].contains("+first"), "{results:?}");
    assert!(results[3].contains("multiple matches"));
    assert!(results[6].contains("changed") && results[7].contains("changed"));
    assert_eq!(
        fs::read_to_string(file).unwrap(),
        "first\r\nlast\r\nlast\r\nuser"
    );
    assert_eq!(
        fs::read_to_string(dir.join("new.txt")).unwrap(),
        "$HOME `pwd`"
    );
}

#[tokio::test]
async fn blocked_paths_and_invalid_calls_cannot_write_or_disclose() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::write(dir.join(".env"), "hidden").unwrap();
    fs::write(dir.join("test.txt"), "PASSWORD=hidden\nunit-secret\n").unwrap();
    let mut calls = vec![
        tool("a", "read", json!({"path":".env"})),
        tool("b", "write", json!({"path":"../escape","content":"oops"})),
        tool(
            "c",
            "write",
            json!({"path":"bad","content":"oops","command":"true"}),
        ),
        tool("d", "read", json!({"path":"test.txt"})),
        tool("e", "glob", json!({"pattern":"*","path":dir})),
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir, dir.join("link")).unwrap();
        calls.push(tool(
            "f",
            "write",
            json!({"path":"link/bad","content":"oops"}),
        ));
    }
    let results = batch(dir, calls).await;
    for (i, result) in results.iter().enumerate() {
        assert!(
            result.contains(if i == 3 { "exit 0" } else { "exit 1" })
                || result.contains("invalid arguments"),
            "{result}"
        );
    }
    assert!(!dir.join("bad").exists());
    assert!(!results.join("").contains("hidden") && !results.join("").contains("unit-secret"));
}

#[tokio::test]
async fn hooks_and_noninteractive_policy_cover_native_calls() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let write = tool("a", "write", json!({"path":"bad","content":"example"}));
    let (out, _) = run(
        dir,
        &["-p", "--ask", "test"],
        vec![complete(vec![write.clone()])],
    )
    .await;
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("--ask"));
    fs::write(
        dir.join(".novi/config.json"),
        r#"{"hooks":{"pre_bash":"cat > hook; exit 1"}}"#,
    )
    .unwrap();
    let results = batch(dir, vec![write]).await;
    assert!(results[0].contains("pre_bash rejected"));
    assert!(
        fs::read_to_string(dir.join("hook"))
            .unwrap()
            .contains("example")
    );
    assert!(!dir.join("bad").exists());
}

#[tokio::test]
async fn image_follows_all_results_and_is_not_sent_to_event_stream() {
    let home = tempdir().unwrap();
    let dir = home.path();
    image::RgbImage::new(2, 3)
        .save(dir.join("test.png"))
        .unwrap();
    let (out, req) = run(
        dir,
        &["-p", "test", "--json"],
        vec![
            complete(vec![
                tool("a", "view_image", json!({"path":"test.png"})),
                tool("b", "write", json!({"path":"saved","content":"new body"})),
            ]),
            complete(vec![text("done")]),
        ],
    )
    .await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let items = &req[1]["input"];
    assert_eq!(items[3]["call_id"], "a");
    assert_eq!(items[4]["call_id"], "b");
    assert!(
        items[5]["content"][1]["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    assert!(items[5].get("source").is_none());
    let events = String::from_utf8(out.stdout).unwrap();
    assert!(
        events.contains("test.png") && !events.contains("base64") && !events.contains("new body")
    );
    let history = fs::read_to_string(transcript_path(dir).with_file_name("history.jsonl")).unwrap();
    assert!(history.contains("snapshot") && !history.contains("base64"));
}

#[tokio::test]
async fn every_advertised_parser_matches_its_file_type() {
    let home = tempdir().unwrap();
    let examples = [
        ("rust", "rs", "fn main() {}"),
        ("javascript", "js", "let value = 1;"),
        ("typescript", "ts", "let value: number = 1;"),
        ("tsx", "tsx", "const node = <p>hello</p>;"),
        ("python", "py", "print(1)"),
        ("go", "go", "package main"),
        ("java", "java", "class Sample {}"),
        ("c", "c", "int value = 1;"),
        ("cpp", "cpp", "int main() { return 0; }"),
        ("csharp", "cs", "class Sample {}"),
        ("lua", "lua", "print(1)"),
        ("css", "css", "p { color: red; }"),
        ("html", "html", "<p>hello</p>"),
        ("json", "json", r#"{"test":1}"#),
        ("bash", "sh", "echo hello"),
        ("swift", "swift", "print(42)"),
        ("gdscript", "gd", "func run():\n    pass"),
    ];
    let mut calls = vec![];
    for (lang, ext, source) in examples {
        fs::write(home.path().join(format!("sample.{ext}")), source).unwrap();
        calls.push(tool(
            lang,
            "ast_search",
            json!({"language":lang,"pattern":source}),
        ));
    }
    let results = batch(home.path(), calls).await;
    assert_eq!(results.len(), examples.len());
    for ((lang, ext, _), out) in examples.into_iter().zip(results) {
        assert!(out.starts_with(&format!("sample.{ext}\n")), "{lang} {out}");
    }
}

#[tokio::test]
async fn symbols_preserve_ranges_and_nesting_without_authorizing_edits() {
    let home = tempdir().unwrap();
    let path = home.path().join("agent.rs");
    let source = "// fn ignored() {}\nstruct Agent;\nimpl Agent {\n    async fn run() {\n        let body = 123;\n    }\n}\nimpl Drop for Agent { fn drop(&mut self) {} }\nfn finish() {}\n";
    fs::write(&path, source).unwrap();
    let results = batch(
        home.path(),
        vec![
            tool("a", "symbols", json!({"path":"agent.rs"})),
            tool(
                "b",
                "symbols",
                json!({"path":"agent.rs","offset":3,"limit":1}),
            ),
            tool(
                "c",
                "edit",
                json!({"path":"agent.rs","old":"finish","new":"gone"}),
            ),
            tool("d", "symbols", json!({"path":"agent.rs","limit":0})),
            tool("e", "symbols", json!({"path":"../agent.rs"})),
            tool("f", "symbols", json!({"path":".env","language":"rust"})),
        ],
    )
    .await;
    assert_eq!(
        results[0].split("[exit").next().unwrap(),
        "agent.rs · 9 lines\nstruct Agent  2-2\nimpl Agent  3-7\n  async fn run  4-6\nimpl Drop for Agent  8-8\n  fn drop  8-8\nfn finish  9-9\n"
    );
    assert!(
        results[1].contains("\n  async fn run  4-6\n[more at offset 4]")
            && !results[1].contains("struct Agent")
    );
    assert!(results[2].contains("not read yet"));
    assert_eq!(fs::read_to_string(path).unwrap(), source);
    for output in &results[3..] {
        assert!(output.contains("[exit 1"), "{output}");
    }
}

#[tokio::test]
async fn symbols_use_the_selected_grammar_for_each_language() {
    let home = tempdir().unwrap();
    let examples = [
        ("rust", "trait Example { fn run(); }", "trait Example"),
        ("javascript", "export const run = (x) => x;", "fn run"),
        (
            "typescript",
            "interface Example { run(): number; }",
            "method run",
        ),
        ("tsx", "const Example = () => <p>text</p>;", "fn Example"),
        (
            "python",
            "class Example:\n    def run(self):\n        pass",
            "  fn run  2-3",
        ),
        ("go", "package main\nfunc run() {}", "fn run"),
        ("java", "class Example { void run() {} }", "  method run"),
        ("c", "char *run(void) { return 0; }", "fn run"),
        ("cpp", "int Example::run() { return 0; }", "fn Example::run"),
        ("csharp", "class Example { void Run() {} }", "  method Run"),
        ("lua", "function run() end", "fn run"),
        ("css", ".example { color: red; }", "rule .example"),
        ("html", "<main><p>hello</p></main>", "  tag p"),
        (
            "json",
            r#"{"test":{"example":"hidden"}}"#,
            "  key \"example\"",
        ),
        ("bash", "run() { echo hidden; }", "fn run"),
        ("swift", "struct Box { func run() {} }", "  fn run"),
        (
            "gdscript",
            "class_name Player\nfunc jump():\n    pass",
            "fn jump",
        ),
    ];
    let mut calls = vec![];
    for (lang, source, _) in examples {
        fs::write(home.path().join(lang), source).unwrap();
        calls.push(tool(lang, "symbols", json!({"path":lang,"language":lang})));
    }
    calls.push(tool("unknown", "symbols", json!({"path":"rust"})));
    calls.push(tool(
        "empty",
        "symbols",
        json!({"path":"rust","language":"rust","offset":100}),
    ));
    let results = batch(home.path(), calls).await;
    for ((lang, _, expected), output) in examples.into_iter().zip(&results) {
        assert!(
            output.contains(expected) && !output.contains("hidden"),
            "{lang}: {output}"
        );
    }
    assert!(results[examples.len()].contains("specify language"));
    assert!(results[examples.len() + 1].contains("No symbols"));
}

#[tokio::test]
async fn swift_and_gdscript_search_metavariables_and_outline_members() {
    let home = tempdir().unwrap();
    fs::write(home.path().join("Runner.swift"),"struct Runner {\n    func run() {\n        print(42)\n    }\n}\nextension Runner { func stop() {} }\n").unwrap();
    fs::write(home.path().join("player.gd"),"class_name Player\nextends Node2D\nsignal hit(amount: int)\nvar speed = 4\nfunc _ready():\n    var local_value = 3\n    print(speed)\n    $Sprite2D.hide()\n    $Timer.hide()\n    $HUD/Score.hide()\n    $HUD.hide()\n").unwrap();
    let results = batch(
        home.path(),
        vec![
            tool("a", "symbols", json!({"path":"Runner.swift"})),
            tool("b", "symbols", json!({"path":"player.gd"})),
            tool(
                "c",
                "ast_search",
                json!({"language":"swift","pattern":"print($X)"}),
            ),
            tool(
                "d",
                "ast_search",
                json!({"language":"gdscript","pattern":"print($X)"}),
            ),
            tool(
                "e",
                "ast_search",
                json!({"language":"gdscript","pattern":"$Sprite2D.hide()"}),
            ),
            tool(
                "f",
                "ast_search",
                json!({"language":"gdscript","pattern":"$HUD/Score.hide()"}),
            ),
            tool(
                "g",
                "ast_search",
                json!({"language":"gdscript","pattern":"print($$$ARGS)"}),
            ),
            tool(
                "h",
                "ast_search",
                json!({"language":"gdscript","pattern":"$Timer"}),
            ),
            tool(
                "i",
                "ast_search",
                json!({"language":"gdscript","pattern":r"\$HUD.hide()"}),
            ),
            tool(
                "j",
                "ast_search",
                json!({"language":"gdscript","pattern":"print($_)"}),
            ),
            tool(
                "k",
                "ast_search",
                json!({"language":"gdscript","pattern":"print(_MAX)"}),
            ),
        ],
    )
    .await;
    assert!(
        results[0].contains("struct Runner  1-5\n  fn run  2-4")
            && results[0].contains("extension Runner"),
        "{results:?}"
    );
    assert!(
        results[1].contains("class_name Player")
            && results[1].contains("signal hit")
            && results[1].contains("var speed")
            && results[1].contains("fn _ready")
            && !results[1].contains("local_value"),
        "{results:?}"
    );
    assert!(
        results[2].contains("print(42)") && !results[2].contains(".gd"),
        "{results:?}"
    );
    assert!(results[10].contains("No matches"));
    for i in [3, 6, 9] {
        assert!(
            results[i].contains("print(speed)") && !results[i].contains(".swift"),
            "{results:?}"
        );
    }
    assert!(
        results[4].contains("$Sprite2D.hide()") && !results[4].contains("$Timer"),
        "{results:?}"
    );
    assert!(
        results[5].contains("$HUD/Score.hide()") && !results[5].contains("$Timer"),
        "{results:?}"
    );
    assert!(
        results[7].contains("$Timer.hide()") && !results[7].contains("$Sprite2D"),
        "{results:?}"
    );
    assert!(
        results[8].contains("$HUD.hide()") && !results[8].contains("$Timer"),
        "{results:?}"
    );
}
