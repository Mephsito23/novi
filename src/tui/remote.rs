//! Completion is entirely local. Only an explicit command submission can start SSH.
use super::Editor;
use std::{collections::BTreeMap, io::Read};

const ACTIONS: &[(&str, &str)] = &[
    ("ssh", "Connect to [user@]host or an SSH alias"),
    ("status", "Show the current workspace"),
    ("cd", "Change the remote working directory"),
    ("exec", "Run a private command on the remote host"),
    ("disconnect", "Return to local tools"),
    ("reconnect", "Restore the last SSH workspace"),
    ("reload", "Alias for reconnect"),
];
const OPTIONS: &[(&str, &str)] = &[
    ("-p", "PORT · SSH port"),
    ("-i", "KEY · absolute path or ~/..."),
    ("-J", "JUMP · SSH jump host"),
];

// Read only literal Host names. Never run ssh -G (Match exec), expand Include,
// or display connection details from the configuration.
fn aliases() -> Option<Vec<String>> {
    let path = crate::platform::home().ok()?.join(".ssh/config");
    let file = crate::platform::private_file().read(true).open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut config = String::new();
    file.take(1_048_576).read_to_string(&mut config).ok()?;
    let mut names = BTreeMap::new();
    for line in config.lines() {
        let Some((key, values)) = line.trim().split_once([' ', '\t', '=']) else {
            continue;
        };
        if !key.eq_ignore_ascii_case("host") {
            continue;
        }
        for alias in shlex::split(values.trim_start_matches([' ', '\t', '='])).unwrap_or_default() {
            if !alias.is_empty()
                && !alias.starts_with('-')
                && alias
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            {
                names.entry(alias.to_ascii_lowercase()).or_insert(alias);
            }
        }
    }
    Some(names.into_values().collect())
}

impl Editor {
    pub(super) fn remote_argument(&self) -> Option<(&str, &str)> {
        let before = self.draft.text[..self.draft.pos].strip_prefix("/remote")?;
        if !before.starts_with(char::is_whitespace) {
            return None;
        }
        let (_, word) = self.token();
        Some((before.strip_suffix(word)?.trim_start(), word))
    }

    pub(super) fn remote_choices(&self) -> Option<Vec<(String, String)>> {
        let (args, word) = self.remote_argument()?;
        if args.is_empty() {
            let prefix = word.to_ascii_lowercase();
            return Some(
                ACTIONS
                    .iter()
                    .filter(|(name, _)| name.starts_with(&prefix))
                    .filter(|(name, _)| *name != word || matches!(*name, "ssh" | "cd" | "exec"))
                    .map(|&(name, desc)| (name.into(), desc.into()))
                    .collect(),
            );
        }
        // Paths and shell arguments belong to the command, never to skill or @ completion.
        let Some(rest) = args
            .strip_prefix("ssh")
            .filter(|s| s.starts_with(char::is_whitespace))
        else {
            return Some(vec![]);
        };
        Some(self.ssh_choices(rest, word))
    }

    fn ssh_choices(&self, rest: &str, word: &str) -> Vec<(String, String)> {
        let Some(words) = shlex::split(rest) else {
            return vec![];
        };
        let mut host = false;
        let mut pending = None;
        for arg in &words {
            if pending.take().is_some() {
                continue;
            }
            if matches!(arg.as_str(), "-p" | "-i" | "-J") {
                pending = Some(arg.as_str());
            } else if !arg.starts_with('-') {
                host = true;
            }
        }
        if word.starts_with('-') && pending.is_none() {
            return OPTIONS
                .iter()
                .filter(|(flag, _)| flag.starts_with(word) && !words.iter().any(|w| w == flag))
                .map(|&(flag, desc)| (flag.into(), desc.into()))
                .collect();
        }
        if matches!(pending, Some("-p" | "-i")) || host && pending.is_none() {
            return vec![];
        }
        let (user, query) = word.rfind('@').map_or(("", word), |i| word.split_at(i + 1));
        let query = query.to_ascii_lowercase();
        let hosts = self.ssh_hosts.get_or_init(|| aliases().unwrap_or_default());
        // A complete alias must submit even when another alias shares its prefix.
        if hosts.iter().any(|s| s.eq_ignore_ascii_case(&query)) {
            return vec![];
        }
        hosts
            .iter()
            .filter(|s| s.to_ascii_lowercase().starts_with(&query))
            .map(|s| (format!("{user}{s}"), "SSH config alias".into()))
            .collect()
    }

    pub(super) fn remote_hint(&self) -> Option<&'static str> {
        let (args, _) = self.remote_argument()?;
        match args.split_whitespace().next()? {
            "ssh" => Some("ssh [user@]host [-p PORT] [-i KEY] [-J JUMP]"),
            "cd" => Some("cd PATH · quote paths containing spaces"),
            "exec" => Some("exec COMMAND · output stays private"),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_completion_respects_arguments_and_existing_suffix() {
        let mut e = Editor::default();
        e.ssh_hosts.set(vec!["dev".into(), "dev2".into()]).unwrap();
        e.draft.set("/remote ssh -p 2222 me@Dexx -i ~/key");
        e.draft.pos = "/remote ssh -p 2222 me@De".len();
        let items = e.remote_choices().unwrap();
        assert_eq!(items.len(), 2);
        e.complete(&items[1].0);
        assert_eq!(e.draft.text, "/remote ssh -p 2222 me@dev2 -i ~/key");
        for input in [
            "/remote ssh dev",
            "/remote ssh -i ",
            "/remote ssh dev -p ",
            "/remote disconnect",
            "/remote cd /",
            "/remote exec echo @",
        ] {
            e.draft.set(input);
            assert!(e.remote_choices().unwrap().is_empty(), "{input}");
        }
        for input in ["/remote", "/remotely ssh ", "//remote ", "use /remote "] {
            e.draft.set(input);
            assert!(e.remote_choices().is_none(), "{input}");
        }
    }
}
