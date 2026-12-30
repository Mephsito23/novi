//! A broken inline inventory probe is not a failing project test. Match a
//! replacement to the resources it actually probes, never just the interpreter.
use super::{Entry, Kind, Session, events};
use ast_grep_core::AstGrep;
use ast_grep_language::SupportLang;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

type Targets = BTreeSet<String>;

#[derive(Default)]
pub(super) struct Probes {
    active: Option<String>,
    // Only retained in memory for the immediate independent review.
    ambiguous: BTreeMap<String, Value>,
    successes: Vec<(String, Value)>,
    pending: BTreeMap<String, Targets>,
    replacements: BTreeMap<String, String>,
}

impl Probes {
    pub fn start(&mut self, cmd: &str) {
        self.active = Some(cmd.to_owned());
    }

    pub fn finish(&mut self, id: &str, event: &Value) {
        // A later failure of the same operation invalidates any earlier repair.
        self.pending.remove(id);
        self.replacements.remove(id);
        self.ambiguous.remove(id);
        let Some(command) = self.active.take() else {
            return;
        };
        if event["executed"] != true || event["timed_out"] == true {
            return;
        }
        if event["status"] == "failed"
            && event["exit_code"] == 1
            && script_error(event["result"].as_str().unwrap_or_default())
        {
            self.failed(
                id.to_owned(),
                command,
                event["result"].as_str().unwrap_or_default(),
            );
        } else if event["status"] == "succeeded" && event["exit_code"] == 0 {
            if !self.ambiguous.is_empty()
                && command.len() <= 4096
                && !command.contains("[redacted]")
            {
                let result = event["result"].as_str().unwrap_or_default();
                if self.successes.len() == 8 {
                    self.successes.remove(0);
                }
                let output = crate::bash::truncate_middle(result.to_owned(), 2048, None);
                self.successes
                    .push((id.to_owned(), json!({"command":command,"output":output})));
            }
            let Some(resources) = targets(&command) else {
                return;
            };
            for (failed, required) in &self.pending {
                if required.is_subset(&resources) {
                    self.replacements.insert(failed.clone(), id.to_owned());
                }
            }
        }
    }

    fn failed(&mut self, id: String, command: String, output: &str) {
        if let Some(resources) = targets(&command) {
            self.pending.insert(id, resources);
        } else if command.len() <= 4096
            && !command.contains("[redacted]")
            && command.lines().any(|line| {
                let mut words = line.split_whitespace();
                match (words.next(), words.next()) {
                    (Some("node"), Some("-e" | "--eval" | "-p" | "--print"))
                    | (Some("python" | "python3"), Some("-c")) => true,
                    (Some("node" | "python" | "python3"), Some(flag)) => {
                        flag == "-" || flag.starts_with("<<")
                    }
                    _ => false,
                }
            })
        {
            self.successes.clear();
            let error = crate::bash::truncate_middle(output.to_owned(), 2048, None);
            self.ambiguous
                .insert(id, json!({"command":command, "error":error}));
        }
    }

    pub fn failed_context(&self, key: Option<&str>) -> Option<Value> {
        if self.ambiguous.is_empty() {
            return None;
        }
        let mut value = json!(self.ambiguous.values().take(4).collect::<Vec<_>>());
        crate::trace::sanitize(&mut value, key);
        Some(value)
    }

    pub fn resolved(&mut self) -> BTreeMap<String, String> {
        std::mem::take(&mut self.replacements)
    }

    pub fn dispute(self, unresolved: &BTreeMap<String, String>) -> Option<Dispute> {
        if !(1..=4).contains(&unresolved.len()) || self.successes.is_empty() {
            return None;
        }
        let failures = unresolved
            .keys()
            .map(|id| self.ambiguous.get(id).cloned())
            .collect::<Option<Vec<_>>>()?;
        Some(Dispute {
            failures,
            successes: self.successes,
        })
    }

    // Checkpoints (including old ones) store only digests. Recover the failed
    // probe from its own journal, not from a model summary. Never replay it or
    // import a past success. A missing/busy journal leaves the failure intact.
    pub fn inherit(history: &[Entry], task_id: usize, key: Option<&str>) -> Self {
        let mut probes = Self::default();
        let mut attempts = history
            .iter()
            .rev()
            .take_while(|e| {
                e.task_id != Some(task_id) || e.outcome.as_deref() != Some("reverified")
            })
            .filter(|e| e.phase == "worker" && e.task_id == Some(task_id))
            .take_while(|e| {
                e.task_kind == Some(Kind::Verify) && e.outcome.as_deref() != Some("done")
            });
        let Some(last) = attempts.next() else {
            return probes;
        };
        let mut wanted: BTreeSet<_> = last
            .evidence
            .unresolved
            .iter()
            .filter_map(|(id, detail)| {
                (detail.starts_with("bash ") && detail.ends_with(": failed exit 1"))
                    .then_some(id.as_str())
            })
            .collect();
        for entry in std::iter::once(last).chain(attempts) {
            if !entry.evidence.changed.is_empty() {
                break;
            }
            wanted.retain(|id| {
                entry.evidence.unresolved.get(*id) == last.evidence.unresolved.get(*id)
            });
            if wanted.is_empty() {
                break;
            }
            if entry.evidence.failed == 0 {
                continue;
            }
            let Ok(session) = Session::open(&entry.session) else {
                break;
            };
            if session.info.id != entry.session
                || !std::env::current_dir().is_ok_and(|cwd| session.info.cwd.as_ref() == Some(&cwd))
            {
                break;
            }
            let mut calls = BTreeMap::new();
            let mut found = BTreeMap::new();
            let result = session.visit_history(|item| {
                let Some(call) = item["call_id"].as_str() else {
                    return;
                };
                if item["type"] == "function_call" && item["name"] == "bash" {
                    let args = events::tool_args(item, "bash", key);
                    let Some(cmd) = args["command"].as_str() else {
                        return;
                    };
                    let id = format!("{:x}", Sha256::digest(cmd));
                    if wanted.contains(id.as_str()) {
                        calls.insert(call.to_owned(), (id, cmd.to_owned()));
                    }
                } else if item["type"] == "function_call_output"
                    && let Some((id, command)) = calls.remove(call)
                {
                    let output = item["output"].as_str().unwrap_or_default();
                    let failed = output
                        .lines()
                        .last()
                        .is_some_and(|s| s.starts_with("[exit 1,"));
                    found.insert(
                        id,
                        (failed && script_error(output)).then(|| (command, output.to_owned())),
                    );
                }
            });
            if result.is_err() || !calls.is_empty() {
                break;
            }
            for (id, failure) in found {
                wanted.remove(id.as_str());
                if let Some((command, output)) = failure {
                    probes.failed(id, command, &output);
                }
            }
        }
        probes
    }
}

pub(super) struct Dispute {
    failures: Vec<Value>,
    successes: Vec<(String, Value)>,
}

impl Dispute {
    pub fn context(&self, key: Option<&str>) -> Value {
        let successes = self
            .successes
            .iter()
            .enumerate()
            .map(|(i, (_, call))| json!({"index":i+1,"call":call}))
            .collect::<Vec<_>>();
        let mut value = json!({"failed_exit_1":self.failures,"later_exit_0":successes});
        crate::trace::sanitize(&mut value, key);
        value
    }

    pub fn cite(&self, indices: &[usize]) -> Option<Vec<String>> {
        if indices.is_empty() || indices.len() > self.successes.len() {
            return None;
        }
        indices
            .iter()
            .enumerate()
            .map(|(i, index)| {
                if indices[..i].contains(index) {
                    return None;
                }
                self.successes
                    .get(index.checked_sub(1)?)
                    .map(|(digest, _)| digest.clone())
            })
            .collect()
    }
}

fn script_error(output: &str) -> bool {
    !output.contains("AssertionError")
        && output.lines().any(|line| {
            [
                "TypeError:",
                "ReferenceError:",
                "AttributeError:",
                "NameError:",
                "SyntaxError:",
            ]
            .iter()
            .any(|error| line.starts_with(error))
        })
}

// Only standalone, literal inline programs. No test runner, script file,
// pipeline, redirection, command substitution or status-masking suffix.
fn targets(command: &str) -> Option<Targets> {
    let command = command.trim();
    let (program, args) = command.split_once(char::is_whitespace)?;
    let (language, flags): (_, &[&str]) = match program {
        "node" => (SupportLang::JavaScript, &["-e", "--eval", "-p", "--print"]),
        "python" | "python3" => (SupportLang::Python, &["-c"]),
        _ => return None,
    };
    let args = args.trim_start();
    let script = if let Some(here) = args.strip_prefix("<<") {
        let (marker, body) = here.split_once('\n')?;
        let marker = marker.trim().strip_prefix('\'')?.strip_suffix('\'')?;
        if marker.is_empty()
            || !marker
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return None;
        }
        let (body, end) = body.rsplit_once('\n')?;
        if end != marker || body.lines().any(|line| line == marker) {
            return None;
        }
        body
    } else {
        let (flag, code) = args.split_once(char::is_whitespace)?;
        if !flags.contains(&flag) {
            return None;
        }
        let code = code.trim_start();
        match code.chars().next()? {
            '\'' => code
                .strip_prefix('\'')?
                .strip_suffix('\'')
                .filter(|s| !s.contains('\''))?,
            '"' => code
                .strip_prefix('"')?
                .strip_suffix('"')
                .filter(|s| !s.contains(['"', '$', '`', '\\']))?,
            _ => return None,
        }
    };
    if script.contains("[redacted]") {
        return None;
    }
    let tree = AstGrep::try_new(script, language).ok()?;
    let mut resources = Targets::new();
    let mut package = None;
    let mut manifests = Targets::new();
    let mut checks_exec = false;
    let mut looks_up_binary = false;
    for node in tree.root().dfs() {
        if !matches!(node.kind().as_ref(), "call_expression" | "call") {
            continue;
        }
        let function = node.field("function")?;
        let name = function.text();
        let method = name.rsplit('.').next()?;
        let args = node.field("arguments")?;
        looks_up_binary |= matches!(method, "executablePath" | "findExecutable");
        checks_exec |=
            method == "accessSync" && args.children().any(|n| n.text().ends_with(".X_OK"));
        let Some(arg) = args.children().find(|n| n.is_named()) else {
            continue;
        };
        // A manifest-driven loop can use computed paths. Require the same
        // package-relative manifest AND an executable permission check.
        if method == "readFileSync"
            && arg.kind() == "call_expression"
            && arg.field("function")?.text().ends_with(".join")
            && let Some(file) = arg
                .field("arguments")?
                .children()
                .filter(|n| n.is_named())
                .last()
            && file.kind() == "string"
        {
            manifests.insert(file.text().trim_matches(['\'', '"']).to_owned());
        }
        if arg.kind() != "string" {
            continue;
        }
        let text = arg.text();
        let value = text.trim_matches(['\'', '"']);
        if value.is_empty() {
            continue;
        }
        if matches!(
            method,
            "writeFileSync" | "appendFileSync" | "unlinkSync" | "renameSync" | "remove" | "unlink"
        ) {
            return None;
        }
        if name == "require.resolve"
            && let Some(pkg) = value.strip_suffix("/package.json")
        {
            if package
                .replace(pkg.to_owned())
                .is_some_and(|old| old != pkg)
            {
                return None;
            }
        } else if name == "require" && value.ends_with(".json") {
            manifests.insert(
                value
                    .trim_start_matches("./")
                    .trim_start_matches("node_modules/")
                    .to_owned(),
            );
        } else if method == "open" && args.children().filter(|n| n.is_named()).count() > 1 {
            return None; // An explicit mode might be a write.
        } else if matches!(method, "open" | "readFileSync") {
            resources.insert(format!("read:{value}"));
        } else if matches!(
            method,
            "stat" | "statSync" | "accessSync" | "readdirSync" | "findExecutable" | "which"
        ) {
            resources.insert(format!("resource:{value}"));
        }
    }
    if checks_exec && looks_up_binary {
        for file in manifests {
            let path = match &package {
                Some(pkg) if !file.contains('/') => format!("{pkg}/{file}"),
                _ if file.contains('/') => file,
                _ => continue,
            };
            resources.insert(format!("executables:{path}"));
        }
    }
    (!resources.is_empty()).then_some(resources)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn probe_recheck_covers_all_targets_even_across_languages() {
        let mut probes = Probes::default();
        probes.start(r#"python3 -c "print(open('one.json').read(), open('two.json').bad())""#);
        probes.finish("bad", &json!({"executed":true,"status":"failed","exit_code":1,"result":"AttributeError: missing method"}));
        let success = json!({"executed":true,"status":"succeeded","exit_code":0});
        probes.start(r#"node -e 'fs.readFileSync("one.json")'"#);
        probes.finish("partial", &success);
        assert!(probes.replacements.is_empty());
        probes.start(r#"node -e 'fs.readFileSync("one.json");fs.readFileSync("two.json")'"#);
        probes.finish("both", &success);
        assert_eq!(probes.resolved()["bad"], "both");
    }

    #[test]
    fn probe_recheck_excludes_runners_writes_and_compound_shell() {
        for cmd in [
            "node --test spec.js",
            "python3 -m pytest",
            r#"python3 -c 'open("manifest", "w")'"#,
            r#"node -e 'fs.statSync("binary")' || true"#,
            r#"node -e 'fs.statSync("[redacted]")'"#,
            r#"node -e "fs.statSync('$file')""#,
            "node <<'JS'\nfs.statSync('binary')\nJS\ntrue\nJS",
        ] {
            assert!(targets(cmd).is_none(), "{cmd}");
        }
    }
}
