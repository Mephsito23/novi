<p align="center">
  <img src="assets/novi.svg" width="96" height="96" alt="novi Logo">
</p>
<h1 align="center">novi</h1>
<p align="center">A terminal coding assistant written in Rust</p>
<p align="center"><strong>English</strong> · <a href="README.zh-CN.md">简体中文</a></p>
<p align="center">
  <a href="#design">Design</a> ·
  <a href="#installation">Installation</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#everyday-use">Everyday use</a> ·
  <a href="#saving-and-resuming-sessions">Sessions</a> ·
  <a href="#native-tools">Native tools</a> ·
  <a href="#scripting">Scripting</a> ·
  <a href="integrations/magpie/README.md">Magpie integration</a>
</p>

Run novi in your project directory and describe what you want to do. It can search your code, edit files, and run tests. Ask follow-up questions in the terminal or run a single task from a script and read JSON events one line at a time.

## Design

novi runs a single [task loop](src/agent.rs). The model decides what to do next based on the conversation. novi runs authorized tools locally or in the selected SSH workspace and sends the results back to the model. The model can then inspect more code, make a change, or check the result. The loop ends when the model replies or the task stops.

- **Read code on demand.** For example, novi can list the functions in a file and read just the relevant implementation. Built-in Rust tools handle search and edits. Builds and tests use your project's own commands.
- **Review each step.** Start with `--ask` to review each operation before it runs. Press Ctrl+O to inspect tool output and diffs afterward.
- **Control the context.** novi saves sessions locally. Use `/context show` to inspect the current context or `/context` to remove irrelevant material in your editor before continuing.

## Installation

### Homebrew (macOS)

This repository doubles as a Homebrew tap. Specify its URL the first time you add it. Until the first release, the [formula](Formula/novi.rb) builds a pinned commit, not the latest `master`. After release it installs a universal binary for Apple Silicon and Intel. To try the latest changes, build the checkout with Cargo instead.

```sh
brew tap mephsito23/novi https://github.com/Mephsito23/novi.git
brew install mephsito23/novi/novi
novi --version
```

To upgrade, run `brew update && brew upgrade mephsito23/novi/novi`.

### Arch Linux (AUR recipe)

The [`novi-bin` recipe](aur/novi-bin/PKGBUILD) uses prebuilt GitHub Releases for Arch Linux (x86_64) and Arch Linux ARM (aarch64). No Rust toolchain is required. From the repository root:

```sh
sudo pacman -Syu --needed base-devel
cd aur/novi-bin
makepkg -si
novi --version
```

Run `makepkg` as a regular user. It verifies SHA-256 checksums and installs `/usr/bin/novi` through pacman. Update the checkout and rebuild to upgrade, or run `sudo pacman -R novi-bin` to uninstall. This works before [AUR publication](aur/README.md). Once published, `yay -S novi-bin` or `paru -S novi-bin` also works.

### Direct download (macOS, Linux)

Choose the `macos-universal`, `linux-x86_64`, or `linux-arm64` archive from [GitHub Releases](https://github.com/Mephsito23/novi/releases). Compare `shasum -a 256 filename.tar.gz` with the matching entry in that release's `SHA256SUMS`. Extract the archive, run `./novi --version`, and put `novi` in a directory on your `PATH`. Linux binaries are built on Ubuntu 24.04 and require Bash, OpenSSL 3, and the D-Bus runtime libraries.

### Cargo (macOS, Linux, Windows)

Building from source requires Git, [Rust 1.95 or later and Cargo](https://www.rust-lang.org/tools/install), a C compiler, and Bash. Linux also requires pkg-config and the development packages for OpenSSL and D-Bus.

| System | Setup |
| --- | --- |
| macOS | Run `xcode-select --install` to install the Command Line Tools. |
| Ubuntu / Debian | Run `sudo apt install git build-essential bash pkg-config libssl-dev libdbus-1-dev`. |
| Arch Linux | Run `sudo pacman -Syu --needed base-devel git rust openssl dbus`. |
| Windows | Install Visual Studio Build Tools with the Desktop development with C++ workload and [Git for Windows](https://gitforwindows.org/). |

```sh
git clone https://github.com/Mephsito23/novi.git
cd novi
cargo install --path . --locked
novi --version
```

If your shell can't find `novi`, add Cargo's binary directory to `PATH` and reopen the terminal. The default is `~/.cargo/bin` on macOS and Linux or `%USERPROFILE%\.cargo\bin` on Windows.

To upgrade, update the checkout and rerun `cargo install --path . --locked`.

**Local development on macOS:** [`./scripts/brew-install.sh`](scripts/brew-install.sh) installs your working tree through the `local/novi` tap. It requires Homebrew, Python 3, and the build tools above. Don't install it alongside the published formula: both are named `novi`.

## Quick start

Start novi in your project's root directory. This example uses the novi repository. Substitute your project's file names and test command.

```sh
novi
```

1. Type `/login` inside novi. Choose ChatGPT, GitHub Copilot, an API provider, or a custom gateway and follow the prompts. Skip this step if you already have a working connection.
2. Type `/model` to check or select a model. Then send a message such as “Read `AGENTS.md` and tell me how to run the tests. Don't run any commands yet.”
3. Press Ctrl+O to inspect tool output. Once you have an answer, try “Run `cargo test --locked --test compaction` and explain how these tests check what happens to long conversations.”
4. Type `/exit` to quit. On leaving full-screen mode, novi prints only the session save notice, not the conversation or tool output. Run `novi -c` in the same directory to resume.

> **Bash runs without a sandbox.** novi runs tools automatically by default, including file writes and shell commands. Use trusted tasks only. Start an interactive session with `novi --ask` to approve each call. Pressing Esc stops the task but leaves any changes in place.

## Model configuration

Use `/login` to change connections. An existing conversation keeps its connection, so type `/new` to use the new one. Use `/effort` to adjust reasoning effort. Supply API keys through environment variables or the dedicated key prompt during login. Keep them out of the conversation and `~/.novi/config.json`.

If novi prompts you to sign in when you send your first message, press Enter again after signing in to send it. To troubleshoot a connection, start with the local checks:

```sh
novi status  # Show the connection and credential source for new sessions
novi doctor  # Validate local configuration without contacting the provider
```

`novi check --list-only` checks the provider's model list without running inference. For an end-to-end test, `novi check` makes two potentially billable model calls to verify tool use without running a shell command.

If you use Magpie, run [`./scripts/magpie-install.sh`](scripts/magpie-install.sh) from the repository root to register the plugin. You can then manage models, skills, and MCP servers in Magpie. See the [Magpie integration guide](integrations/magpie/README.md) (in Chinese).

## Everyday use

```sh
novi                        # Start a new conversation
novi -c                     # Resume an interactive session here, preferring this tab's last session
novi --resume               # Choose a session from a list
novi --ask --trust-project  # Load project instructions and command templates and approve each tool call
```

`--ask` controls tool approval. `--trust-project` controls which project instructions and command templates novi loads. Use it only in trusted repositories. Type `/trust` to check the project root and trust setting. [Project skills](#using-project-skills) have a separate setting.

| In a conversation | Action |
| --- | --- |
| Enter / Ctrl+J | Send a message or insert a new line. During a task, Enter queues a follow-up. |
| Ctrl+G / Ctrl+R | Edit the draft in an external editor or search your input history. |
| `@` / Ctrl+V | Complete a file path or paste a screenshot. novi sends images referenced by paths inside the project as attachments. |
| `!git status` / `!!git status` | Run a command in the current workspace. `!` adds the result to the model context. `!!` keeps the result out of the conversation. |
| Mouse wheel / PgUp, PgDn | Scroll up to pause auto-scroll. Click `↓ … newer lines`, scroll to the bottom, or press End to resume. |
| Drag to select | Release to copy without the left-hand guides, preserving code indentation. Use `/mouse on` if your terminal handles selection instead of novi. |
| Ctrl+C | Copy selected text or clear the draft. Only interrupts a running task when the input is empty. |
| Ctrl+O / Alt+O | Toggle one scrollable preview / expand or fold all tool groups in full. |
| Alt+↑ / ↓ or Ctrl+↑ / ↓ | Jump to your previous or next message. Press End to return to the latest output. |
| Ctrl+F | Search the conversation. Press Tab to search only your messages, or leave the query blank in that mode to browse them. Use ↑ / ↓ to move between results and Esc to close. |
| `/copy` / `/copy code` | Copy the latest reply or a code block from it. Use `/copy 2` for the previous reply. |
| `/review` / `/init` | Ask the model to review uncommitted changes or create or update `AGENTS.md`. |
| `/model` / Alt+P | Type to filter models by name. Use ↑↓ to navigate, Enter to select, and Esc to cancel. Choose `Use “…”` to enter a model outside the list. |
| `/context show` / `/context` | View the context or open it in your editor. |
| `/new` / `/clear` | Return to the welcome screen to start a new conversation. The previous session stays saved. |
| `/status` | See the model, context usage, window source, request and session cache hit rates, and gateway. |
| `/usage` | View session usage, cost, and ranked tool and Bash command counts for this branch. |
| `/sessions` / `/resume` | List saved sessions or switch to one without quitting novi. |
| `/fork` / `/export` | Continue in a copy or export the session as HTML. Use `/export notes.md` for Markdown. |
| `/help` / `/exit` | Show commands and shortcuts or quit novi. |

### SSH workspaces

Use OpenSSH locally. First run `ssh dev 'uname -sm'` in a separate terminal to verify the host fingerprint and login. SSH aliases, keys and `ssh-agent` are supported. Novi requires a known host and does not prompt for passwords or passphrases. No model credentials or daemon are needed on the host.

Without `novi` on the remote host, a POSIX system with Bash and Python 3.8+ is enough. Novi runs an embedded helper over SSH without installing software. This mode supports Bash, `read`, `edit`, `write`, `search`, `glob` and `view_image` (without resizing). Searches use Python regex and path matching and do not parse `.gitignore`. For syntax tools, Git ignore rules and Bash helpers such as `nread`, put the same build of `novi` with `ssh-worker` on the remote non-interactive SSH `PATH`, then use `/remote reconnect`.

```text
/remote ssh dev
/remote cd /srv/app
/remote status
/remote exec git status --short
/remote disconnect
/remote reconnect
```

In full-screen mode, type `/remote ` with a trailing space to see subcommands and descriptions. Choose with ↑↓, fill with Tab or Enter, and dismiss with Esc. After `/remote ssh `, the menu suggests literal `Host` aliases declared directly in `~/.ssh/config`. Type `-` to see SSH options. Completion never starts a connection. Press Enter on the completed command to run it.

You can also use `/remote ssh user@host -p 2202 -i ~/.ssh/id_ed25519 -J bastion`. The footer and model context identify the host and directory. Available file tools, Bash, `!` and `!!` run remotely. Like `!!`, `/remote exec` keeps the result out of model context. Use `/remote cd` to change directories across calls, quoting paths with spaces. `/remote disconnect` returns to local tools; `/remote` reconnects to the last target in this session.

```sh
novi --ask --remote dev --remote-dir /srv/app
novi -p --remote 'user@host -p 2202' --remote-dir /srv/app 'Investigate test failures'
```

- Local session metadata records the SSH options, key path if specified, and remote directory, not the private key. `/new` and `/fork` inherit the active workspace. Interactive `/resume` and `-c` restore the selected session's workspace. Non-interactive SSH runs, including resumes, require an explicit `--remote HOST`. Missing SSH options or a failed connection check leave no new `--fork` session. ACP cannot load SSH-enabled sessions.
- Each operation uses a separate SSH invocation and returns output on completion. A failure never replays the operation or falls back to local tools. Failed switches leave the previous workspace selected. Check `/remote status` before proceeding and inspect for partial changes after disconnects or cancellations.
- `--ask`, version checks and timeouts still apply. Bash is unsandboxed. Model requests, sessions, attachments, `@` completion, skills, MCP configuration and hooks stay local. `read` resolves registered `SKILL.md` references locally by exact absolute path. Read remote project files in a separate call. Remote Bash has no local `$NOVI_SESSION`. Switching does not clear existing conversation history; use `/new` when changing projects.

### Streaming Markdown

Replies stream in the main conversation, not inside tool previews. New text appears faster when large chunks arrive. Scrolling back, selecting reply text, or searching skips the animation. The full answer appears as soon as the reply finishes.

The interactive view formats headings, emphasis, links, quotes, task lists, tables, and code blocks as the reply arrives. `-p` also formats replies in a color terminal, aligning tables once the column widths are known. Redirected output, pipes, and `--json` retain the original Markdown.

The terminal renders flowcharts, class, sequence, state and entity-relationship diagrams, mind maps and pie charts in `mermaid` fences. States appear as rows of transitions with their conditions. Pie charts appear as horizontal percentage bars. Flowcharts (including `subgraph` groups), class diagrams and simple sequence diagrams can also start with a standalone header such as `flowchart TD`, `classDiagram` or `sequenceDiagram` without a fence. For top-down workflows with a clear main path, novi draws decision diamonds with Unicode Braille dots, keeps labels as text and routes branches and loops along the sides. Task names can wrap inside boxes. When the connections do not fit, long workflows can appear as a single column of numbered steps. `▸` jumps ahead and `↶` returns to the indicated step. When a flowchart is too wide or an arrow connects to a group, novi can list edges under nested group headings. Arrows use the group titles and duplicate labels include their IDs. Simple sequence diagrams can show messages beside the lifelines, with `↻─` and `↻┄` for solid and dashed self-messages. If a diagram is too large, still too wide or cannot be laid out reliably (such as a cyclic class diagram or a wide sequence diagram with notes), novi shows the source. Use `/copy code` to copy the original fenced source.

### Project instructions and command templates

In a trusted project, novi checks each directory from the Git root down to the startup directory for `AGENTS.md`, falling back to `CLAUDE.md` in each directory. The first message captures these instructions. Start a new conversation with `/new` to pick up changes.

For a reusable prompt, create `.novi/commands/explain.md` at the repository root or in the startup directory. If it contains `Explain $ARGUMENTS and list its callers.`, typing `/explain Agent::turn` inserts `Agent::turn` into the prompt. Templates in `~/.novi/commands/` are available across projects.

### Using project skills

Project skills are enabled by default, without `--trust-project`. Write the skill instructions in `skills/check/SKILL.md` in your project. Run `novi skills` to check names and source paths, or type `/skills` in a conversation to list available skills and `/check` to use one.

novi loads `~/.novi/skills/` first. In a Git repository it then checks each directory from the repository root down to the startup directory. Outside Git it checks only the startup directory. At each level it looks for `<name>/SKILL.md` in `skills/`, `.github/skills/`, `.cursor/skills/`, `.codex/skills/`, `.claude/skills/`, `.agents/skills/`, and `.novi/skills/`, in that order. Later skills override earlier ones with the same name.

By default, novi includes project skill names, descriptions, and paths in the model context for new conversations. Set `disable-model-invocation: true` in a skill's front matter to omit it from this list while keeping its slash command. For unfamiliar repositories, you can set `"project_skills": false` in `~/.novi/config.json` and restart novi. Global skills remain available, and `--trust-project` does not override this setting.

### Inspecting tool calls

By default, novi groups tool calls by operation and previews the most recent error without separate exit codes or failure counts. Commands that take at least one second show their duration next to the command. When a full diff is available for an `edit` or a file overwrite, `+3 -1` in the summary means three lines added and one removed.

- **When a tool starts**, novi opens just that command below the summary and follows up to eight rows of live output. The next call closes the previous preview, even within the same group. Manually opened groups stay open. Closing a preview keeps it closed for that call.
- **Local commands** stream output in the bottom pane. A concurrent local command has a separate `local $` pane. Completed `!` and `!!` commands show up to eight wrapped rows, starting at the end unless you scrolled up during execution.
- **To inspect a group**, click `▸ Expand` or `▾ Collapse`. A finished group opens at the beginning. Ctrl+O toggles the latest group, or the last visible one when scrolled back. Alt+O expands or folds all groups in full.
- **To read earlier output**, scroll up inside the pane to pause following. Scroll back to the bottom to resume, or outside the pane to move through the conversation. `1–8/31 ↓` shows the first eight of 31 rows. `↕` means there is more in both directions, `↑` only above. Drag to the pane's edge to select across rows as it scrolls.

When reading code and diffs:

- `read`, `search`, and `ast_search` use the file extension to highlight syntax for supported languages. Line numbers stay gray. If a line is too long or exceeds the parser’s step limit, novi displays that line and the rest of the snippet in one color, preserving the text. The same rule applies to code blocks in replies.
- In unified diffs for file changes and `git diff` output, green `+` marks additions, red `-` marks deletions, and blue `@@` marks the location of each change. These symbols remain visible when color is off.

In this example, `›` marks a native tool call and `$` marks a Bash command. The output of each step is omitted.

```text
 ├─ Read 2 files, edited 1 file, ran 1 command · +3 -1
 │  › read "src/main.rs" "tests/runtime.rs"
 │  › edit "src/main.rs"
 │  $ cargo test · 7.4s
```

On macOS and Linux, the Bash tool and `!` / `!!` commands run without access to novi's controlling terminal. Run programs that require interactive input in a separate terminal.

### Tool usage

```sh
novi stats --tools                           # Current folder, most frequent first
novi stats --tools --all --days 7 --by-model # All projects over 7 days, by model and overall
```

`Tool calls` counts calls started after argument validation, approval, and pre-hooks, including failed runs. One `read` of multiple files counts once. Unused built-ins appear with a zero. During a run, `/status` shows a summary and `/usage` shows the full rankings.

`Bash commands` counts command names in the script. For example, `rg foo | head; rg bar` counts as one `bash`, two `rg`, and one `head`. This is static analysis, not a process trace: skipped branches can count, loops count as written, and dynamic commands and child scripts aren't expanded. Manual `!` and `!!` commands don't count.

The breakdown starts with new calls after upgrading. The local session's `usage.jsonl` records tool and command names without copying arguments or output. Forks don't double-count inherited history.

### Saving and resuming sessions

`novi -c` and `novi --resume` restore saved history without rerunning commands. If the process stops while saving tool results, recovery checks the journal and appends only the missing records. Scroll back or press Ctrl+F to search immediately. Tool groups start collapsed. Shared `!` results return in scrollable panes; private `!!` results do not return.

Interactive `novi -c` prefers the last session used in this terminal tab and directory. If the tab is unknown, has no saved session, or its session is busy, novi opens the most recent available interactive session here, or starts a new one if none are free. For sessions saved before upgrading, use `novi --resume ID` once in each tab. With an explicit ID, a task, `--fork`, or non-interactive input, a busy session still reports an error instead of switching contexts.

Use `novi sessions` to find an ID or unique prefix. Replace `ID` below with that value:

```sh
novi sessions --all                      # List sessions across projects
novi --ask --resume ID --fork            # Continue in a copy, with tool approvals
novi sessions export ID -o notes.md      # Export locally without overwriting a file
novi sessions --trash                    # List sessions moved to trash
novi sessions restore ID                 # Restore a trashed session
```

Forking copies the session, not your project files. If you see `session in use`, wait for the original task to finish and type `/exit` in the original terminal. Esc stops the task but keeps the session locked.

**History and model context are different.** novi stores sessions in `~/.novi/sessions/`. Near the context limit, novi may make an extra, potentially billable request to summarize earlier messages. Use `/context show` to inspect the active context. Editing it with `/context` changes what the model sees next, not the saved conversation history.

The footer, `/status`, and `/context show` show the latest main request's input tokens under `Context`, including cached input. `≈` marks an estimate after an edit. `Window source` identifies the configuration setting or model catalog that supplied the limit. `Request cache` covers the latest main request. `Session cache` covers the entire session. Before the next request, automatic compaction checks the measured input for an unchanged prefix plus an estimate for new replies, tool results, and messages. `Session total` adds up usage across requests, including summaries, and stays cumulative after compaction.

## Native tools

novi includes eleven tools that run in the same process. You don't need to install `rg`, `fd`, or `ast-grep` separately. The model can request multiple operations in a single response. novi runs them in order and returns the results together. Builds, tests, and Git commands still run through Bash.

For example, try this prompt in the novi repository.

> Outline `src/agent.rs`, then read just the `turn` function and explain how it handles tool calls.

`symbols` lists declarations and their line ranges so the model can use `read` to fetch just the relevant code.

| Tool | What it does |
| --- | --- |
| `search` | Searches for regular expressions or literal text using ripgrep's Rust libraries. Supports file filters, surrounding context, file names, and counts of matching lines. |
| `glob` | Matches file names or paths against patterns such as `**/*.rs` using `globset`. |
| `ast_search` | Matches code structure with ast-grep. For example, the Rust pattern `$X.unwrap()` skips calls inside comments. |
| `symbols` | Uses Tree-sitter to list declarations, nesting, and line ranges in one file. `offset` starts at 1 and `limit` defaults to 200. |
| `read` | Reads up to 16 UTF-8 files at once with line numbers. You can specify the starting line and number of lines. |
| `edit` | Applies exact text replacements in order. Each match must be unique. Saves only if all replacements succeed and returns a diff generated by `similar`. |
| `write` | Creates a file in an existing directory. Overwriting a file requires a prior read and an explicit `overwrite=true`. |
| `mkdir` | Creates one directory under an existing parent. |
| `move` | Moves a file or small directory to an unused path. Read each file first. Local directory moves require macOS or Linux. |
| `delete` | Removes a previously read file or an empty directory. Deletion is permanent. |
| `view_image` | Attaches snapshots of PNG, JPEG, GIF, or WebP files in the project to the next model request, up to eight images per turn. |

### Read-only tools from the terminal

`novi tool` runs locally without starting a session or calling a model. Try these commands from the novi checkout:

```sh
novi tool search --glob '*.rs' --mode files 'impl Agent' src
novi tool symbols src/agent.rs --limit 10
novi tool read src/main.rs --limit 8
```

`glob` and `ast_search` are also available. Run `novi tool --help` for the full list. Paths are relative to the directory where you start novi, even in a Git subdirectory.

### Compose native tools in Bash

Inside novi's Bash commands, the same five tools are available as shell functions. For example, the model can combine them with pipes and loops:

```bash
nsearch --glob '*.rs' --mode files 'impl Agent' src | while IFS= read -r f; do nsymbols -- "$f"; done
nast_search rust '$X.unwrap()' src | head -30
nglob '*.rs' src | sort
nread src/main.rs --offset 10 --limit 8
```

Each function launches the running novi binary in a read-only subprocess. Paths stay relative to the startup directory even after `cd`. Search results go to stdout; diagnostics such as no matches and truncation go to stderr. Approval, hooks, and tool counts apply to the model's entire Bash script. Helper names appear under `Bash commands`, not as additional direct calls.

Neither `nread` nor `novi tool read` registers a file version in the session. Call `read` directly before editing an existing file. `edit`, `write`, `mkdir`, `move`, `delete`, and `view_image` are session-only tools.

### Code structure and language support

`ast_search` and `symbols` support 17 languages including Rust, JavaScript, TypeScript, TSX, Python, Go, Java, C, C++, C#, Swift, GDScript, Lua, CSS, HTML, JSON, and Bash. `ast_search` requires a `language` argument. `symbols` infers the language from the file extension unless you specify one.

In GDScript searches, `$X` in `print($X)` is a pattern variable. `$Sprite2D` and `$HUD/Score` match Godot node paths. Escape a standalone uppercase node name as in `\$HUD.hide()` or `"\\$HUD.hide()"` in JSON.

### File access and write safeguards

- Native tools use project-relative paths and reject `..`, symbolic links, `.env`, and common credential files. Text files are limited to 4 MB.
- The session `read` tool also accepts the exact absolute path of a listed `SKILL.md`. If you explicitly invoke a manual skill by reference, that file is readable for the current task. This includes skills over 40,000 bytes that switch to reference mode automatically. These reads grant no edit access or access to neighboring files. `novi tool read` and `nread` still require project-relative paths.
- Directory searches respect `.gitignore` and skip hidden files and common build directories by default.
- Use `read` before modifying an existing file. Before writing, novi checks the file's content fingerprint and refuses to overwrite a file that has changed since the last read. If the check passes, novi replaces the file using a temporary file in the same directory. Read the file again after restarting novi.

When you start or resume an interactive session, novi runs `on_session_start` once before waiting for input. Sending the first message does not trigger it again.

Configured `pre_bash` and `post_bash` hooks also receive native tool calls. The `tool` field identifies the tool. For Bash, `command` contains the original command. For native tools, it contains the tool name followed by the full JSON arguments. Treat this field as data. Avoid executing its contents or logging sensitive values.

## MCP servers

Type `/mcp` in a conversation to browse tools. You can also manage servers from the terminal.

```sh
novi mcp list        # List configured servers without starting them
novi mcp add --help  # Show connection options for stdio and HTTP servers
novi mcp tools demo  # Replace demo with a configured server name to list its tools
```

Remote URLs require HTTPS. Loopback addresses also support HTTP. Environment variables and headers in the configuration support `${NAME}` and `${env:NAME}` substitutions, such as `Bearer ${MCP_TOKEN}`. On macOS and Linux, when the agent uses Bash to invoke a configured MCP server, Novi resolves these references in the parent process without exporting the referenced variables to Bash. Reopen the session to pick up changes to these settings.

## Editor connections over ACP

Configure your model and credentials in the terminal first. In an Agent Client Protocol v1 client, set the command to `novi`, the arguments to `["acp"]` and the working directory to the project root. The process exchanges newline-delimited JSON-RPC 2.0 messages over stdio. Each input message can be up to 16 MiB.

- For idle sessions, use `session/set_model` with `sessionId` and `modelId`, or `session/close` with `sessionId` to release the lock while retaining local history.
- After `initialize`, use `session/new` or restore history with `session/load` and a full `sessionId`. Use the absolute launch directory for `cwd`. One connection supports up to 64 open sessions with concurrent prompts across sessions. Start a separate process for each project.
- `session/prompt` accepts text, images, embedded resources and resource links. Each prompt can include up to eight PNG, JPEG, GIF or WebP images. Links are passed as text. `session/update` streams replies, visible reasoning summaries and tool status. `session/cancel` interrupts the current prompt in the specified session. Cancellation during a model request can leave the cost unknown. With `max_cost_usd` set, Novi then blocks further model requests in that session.
- `novi acp` runs tools automatically by default, including file writes and unsandboxed Bash. Use only trusted clients and projects. Use `novi acp --policy FILE` to restrict tools and reject client-supplied MCP servers. On macOS and Linux, pass `mcpServers` on session creation or load for stdio and Streamable HTTP. The URL restrictions above apply. Environment values and headers are passed literally. Novi redacts header values and credentials from results. Ordinary environment values such as `LOG_LEVEL=info` leave tool names and schema identifiers intact. Only server names are saved in session settings. Supply connection details again on load. Omitting the list or passing `[]` removes previous client servers on successful load. A failed load keeps the open session and its connections.

## Long-running goals

Use `novi goal` for a local foreground task that needs multiple sessions. A read-only planner creates milestones, workers take them one at a time, and a fresh read-only reviewer can reopen work. A normal reply is not a completion signal. Supply explicit acceptance criteria and an optional repeatable `--check` for deterministic verification after each milestone and before final approval.

```sh
novi goal 'Split the parser without changing the public API; keep all tests passing' \
  --policy "$HOME/worker.json" --check 'cargo test' --max-cost-usd 10
novi goal status ID --json
novi goal pause ID
novi goal resume ID --policy "$HOME/worker.json" --check 'cargo test'
```

Keep `NOVI_HOME` outside the workspace. For example, `worker.json` can contain `{"tools":{"read":"allow","glob":"allow","search":"allow","edit":"allow","write":"allow","bash":"allow"},"bash_commands":["cargo test"]}`. Checks run unsandboxed and may execute project scripts. `novi goal` and `/goal TEXT` allow all tools by default for change tasks. Use them only in trusted projects. To restrict tools, pass `--policy FILE` on both start and resume. `/goal status ID` and `/goal resume ID` work from a local terminal. Goal sessions start without the chat transcript. The foreground process must stay open; a pause takes effect at a session boundary. After an interruption inspect partial changes before using `resume ID --ack-interrupted`.

Each milestone has a stable ID. For change tasks, `done` requires recorded file changes. If the goal was already met, `already_satisfied` instead requires no recorded changes for this milestone, a successful native read-only inspection in this session and no unresolved tool failures. The optional `--check` and independent final review still apply. Final approval must be a standalone JSON object, optionally enclosed in a Markdown code fence. Quoted examples in prose require clarification before acceptance.

Analysis tasks are read-only. Command verification (`verify`) requires a successful authorized Bash command, not an edit. To convert only a blocked analysis milestone, review its scope first, then add `--verify-analysis` to `novi goal resume ID` with the original check and a suitable policy. Bash is **not** sandboxed. Native `read` tracks each attempted path separately. A successful read cannot hide another file’s failure in the same batch. Missing files are recorded without counting as successful evidence or blocking acceptance on their own. In `verify`, a successful corrected or alternative inline Node/Python probe of the same targets can resolve a recognized probe error, including in a later session of that milestone. For a broken inline probe in a compound command, a read-only Replanner can compare the failure with later successful commands and confirm that split checks cover all requirements. Other unresolved failures require a successful retry or a passing controller check. Bash changes are estimated from project file metadata when `glob` is allowed. This does not replace tests.

When a planner, worker or reviewer reports a blocker, an independent read-only **Replanner** session examines the goal, evidence and remaining work. It can propose another approach, move independent work forward, add prerequisites or ask the user to intervene. Deferred milestones keep their original checks and failure evidence. Repeated blockers on the same phase or milestone without progress count toward `--max-stagnation`. Replanning counts toward the session, time and cost limits. Permission restrictions, interruptions and configured limits still apply.

External tools can inspect the latest checkpoint with `novi goal supervisor status ID --json`, request a read-only assessment with `novi goal supervisor review ID --request-id audit-1 --json`, or submit feedback with `novi goal supervisor steer ID 'Prioritize the UI' --request-id ticket-42 --json`. Poll `status ID --request-id ticket-42 --json` under the same `goal supervisor` prefix. Requests are processed at session boundaries, not by the submitting process. See the [automation guide](docs/automation.md) for receipts and retries.

During `/goal`, the footer pins the current phase, milestone progress and session number/limit, with cumulative cost and goal ID when space allows. The plan summary has a one-line preview. Milestone instructions, acceptance results, retry reasons and blocked reports wrap in full in the log. Use Page Up to read earlier lines and End to return to the bottom. Revisit the report with `/goal status ID` and use `/goal resume ID` once the issue is resolved. Use `novi goal status ID --json` in another terminal for full records or `novi goal pause ID` to pause. Esc interrupts immediately.

Defaults: 32 sessions, 7200 active seconds, 3 consecutive stalled attempts or 3 reopenings of a milestone. Goal sessions require at least two model steps. A hard exit can charge up to five extra seconds for an unfinished interval. Use `--max-iterations`, `--max-runtime`, `--max-stagnation` and per-session `--max-turns` to tune them. Time, session count and optional goal cost limits carry across resumes; raise total limits explicitly. Unknown spending blocks further requests under a cost limit. A final request can exceed the cap. Checkpoints in `$NOVI_HOME/goals/ID/state.json` contain sensitive goal text and reports. See [automation](docs/automation.md) for recovery and permissions.

## Scripting

Automatic title requests count toward the budget even if the title is unusable. Before generation, compaction, title requests and cache refreshes, Novi saves an unknown cost on disk. If the process stops during the request, the response is truncated or malformed, or the stream fails after generation starts, the cost stays unknown on resume. With `max_cost_usd` set, an unknown or exhausted budget blocks further model requests. Rejected messages stay out of the history. If the first message is rejected, you can still resume the empty session.

`result.run_usage.tool_calls` and `novi stats --tools` count tools that entered execution after approval and pre-tool hooks. Denied and blocked calls are excluded.

```sh
novi -p 'Explain the Result type in Rust'
printf 'Explain the Result type in Rust\n' | novi -p - --json
```

`-p` runs a single task and exits. Use `-p -` to read the prompt from stdin. In plain text mode, novi writes the final answer to stdout and progress and errors to stderr.

`-p --json` emits Schema 2 JSONL. Save `session_id` for `--resume`. Track events by `run_id` and `seq`. Check the final `result` and exit code. `done` and `replied` mean the conversation ended normally in a new or resumed session. Inspect `tool_summary` and `native_file_changes` and verify the work independently. Charge `run_usage` once per run. `session_usage` is cumulative.

Drain stdout continuously. With `--control`, match `control_ack` by `command_id` and wait for `applied`, `rejected` or `expired`. `--max-cost-usd` limits the current invocation. `--record-events` keeps up to 100 MiB per run by default. Check `result.event_log_truncated` before relying on replay. Use `novi sessions check ID --json` to validate recovery before resuming.

Use `novi capabilities --json` to probe the binary. Set `NOVI_HOME` to a private absolute directory. For local tasks, both `novi -p` and `novi acp` accept `--policy FILE`. A minimal policy such as `{"tools":{"read":"allow","search":"allow"}}` denies unlisted tools. Native `mkdir`, `move` and `delete` work without Bash. See the [automation guide](docs/automation.md) (Chinese) for file rules, stdin controls, limits, shutdown and event replay.

**Upgrading scripts** — Remove `--yes` from existing commands. With `-p` or piped input, novi now runs tools automatically by default, including file writes and unsandboxed Bash. If a script relied on tools being disabled, use `-p --policy FILE` with `{"tools":{}}`.

Run `novi --help` for more options. See [AGENTS.md](AGENTS.md) for development and testing instructions and [Offline benchmarks](benchmarks/README.md) for a comparison with FreeHand using a local mock server. Both guides are in Chinese.

[Linux CI](.github/workflows/ci.yml) runs only when a pull request is opened, reopened, or updated with new commits. It checks formatting and runs Clippy and the full test suite on Ubuntu x86_64.

With [act](https://github.com/nektos/act) installed and Docker running, run [`./scripts/ci-local.sh`](scripts/ci-local.sh) to execute only the `linux` job, not the release workflow. The script uses `DOCKER_HOST` or the active Docker context (including OrbStack) and runs Ubuntu 24.04 on the Docker server's architecture (ARM64 on Apple Silicon). Docker volumes cache Rust toolchains and Cargo dependencies, but network access is still required. Output is appended to `act.log` and the script exits nonzero on failure.

## Publishing a release (maintainers)

Enable GitHub Actions and make sure repository rules allow the [release workflow](.github/workflows/release.yml) to use the built-in `GITHUB_TOKEN` to create releases and push `Formula/novi.rb` directly to the default branch. No separate personal token is needed.

Choose an unused `vX.Y.Z` tag, set `Cargo.toml` to `X.Y.Z`, and run `cargo check` to update `Cargo.lock`. Before committing, run `./scripts/ci-local.sh v0.1.1` with your intended tag. The script uses local Cargo and `jq` to run the same tag check as Release before starting Linux CI. Omit the tag for Linux CI alone.

Commit both version files with the code and push to `master`. From a clean checkout of that release commit, derive the tag from Cargo:

```sh
version=$(cargo metadata --locked --no-deps --format-version 1 | jq -er '.packages[0].version') &&
  git tag -a "v$version" -m "novi $version" &&
  git push origin "refs/tags/v$version"
```

Only new `vX.Y.Z` tags start Release. Preflight checks the version and default branch history once. It reuses successful PR checks only for the exact tested merge commit. Otherwise it runs formatting, Clippy and Linux x86_64 tests before starting the three builds. The macOS build also runs tests. Each build verifies its binary version.

`publish` creates the GitHub Release with archives and checksums. The separate `homebrew` job verifies the published files and [updates both the Homebrew formula and the Arch recipe](scripts/publish-release.sh) in this repository. [Publishing to the AUR](aur/README.md) is a separate maintainer step. If the recipe push fails, resolve the branch restrictions or conflicts and rerun just `homebrew` in Actions. No rebuild or republishing is needed.

Before the next release, run `git pull --ff-only` to pick up the formula update. Reruns use the original tagged commit. If that commit has the wrong version, correct the version and use a new tag. Leave existing tags in place.

## Credits and third-party licenses

novi's task loop and [initial prompt](src/prompt.md) draw on [FreeHand](https://github.com/microsoft/FreeHand). The [context compaction module](src/compaction.rs) adapts the rolling summary algorithm and prompts from FreeHand and pi-mono. The repository includes the [FreeHand](LICENSE-FreeHand) and [pi-mono](LICENSE-pi-mono) license notices. You can build and run novi without installing FreeHand or Pi.
