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
  <a href="#native-tools">Native tools</a> ·
  <a href="#scripting">Scripting</a> ·
  <a href="integrations/magpie/README.md">Magpie integration</a>
</p>

Run novi in your project directory and describe what you want to do. It can search your code, edit files, and run tests. Ask follow-up questions in the terminal or run a single task from a script and read JSON events one line at a time.

## Design

novi runs a single [task loop](src/agent.rs). The model decides what to do next based on the conversation. novi runs authorized tools on your machine and sends the results back to the model. The model can then inspect more code, make a change, or check the result. The loop ends when the model replies or the task stops.

- **Read code on demand.** For example, novi can list the functions in a file and read just the relevant implementation. Built-in Rust tools handle search and edits. Builds and tests use your project's own commands.
- **Review each step.** Start with `--ask` to review each operation before it runs. Press Ctrl+O to inspect tool output and diffs afterward.
- **Control the context.** novi saves sessions locally. Use `/context show` to inspect the current context or `/context` to remove irrelevant material in your editor before continuing.

## Installation

### Homebrew (macOS)

This repository doubles as a Homebrew tap. Specify its URL the first time you add it. The [formula](Formula/novi.rb) builds from source until the first release, then installs a universal binary for Apple Silicon and Intel.

```sh
brew tap mephsito23/novi https://github.com/Mephsito23/novi.git
brew install mephsito23/novi/novi
novi --version
```

To upgrade, run `brew update && brew upgrade mephsito23/novi/novi`.

### Direct download (macOS, Linux)

Choose the `macos-universal`, `linux-x86_64`, or `linux-arm64` archive from [GitHub Releases](https://github.com/Mephsito23/novi/releases). Compare `shasum -a 256 filename.tar.gz` with the matching entry in that release's `SHA256SUMS`. Extract the archive, run `./novi --version`, and put `novi` in a directory on your `PATH`. Linux binaries are built on Ubuntu 24.04 and require Bash, OpenSSL 3, and the D-Bus runtime libraries.

### Cargo (macOS, Linux, Windows)

Building from source requires Git, [Rust 1.95 or later and Cargo](https://www.rust-lang.org/tools/install), a C compiler, and Bash. Linux also requires pkg-config and the development packages for OpenSSL and D-Bus.

| System | Setup |
| --- | --- |
| macOS | Run `xcode-select --install` to install the Command Line Tools. |
| Ubuntu / Debian | Run `sudo apt install git build-essential bash pkg-config libssl-dev libdbus-1-dev`. |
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
novi --ask
```

1. Type `/login` inside novi. Choose ChatGPT, GitHub Copilot, an API provider, or a custom gateway and follow the prompts. Skip this step if you already have a working connection.
2. Type `/model` to check or select a model. Then send a message such as “Read `AGENTS.md` and tell me how to run the tests. Don't run any commands yet.”
3. Review the tool requests and approve just the reads you need. Once you have an answer, try “Run `cargo test --locked --test compaction` and explain how these tests check what happens to long conversations.” Check the Bash command before approving it.
4. Type `/exit` to quit. Run `novi --ask -c` in the same directory to resume with approvals enabled.

> **Bash runs without a sandbox.** Interactive sessions run tools automatically by default. Include `--ask` each time you start novi to approve each call. Pressing Esc stops the task but leaves any changes in place.

## Model configuration

Use `/login` to change connections. An existing conversation keeps its connection, so type `/new` to use the new one. Use `/effort` to adjust reasoning effort. Supply API keys through environment variables or the dedicated key prompt during login. Keep them out of the conversation and `~/.novi/config.json`.

If novi prompts you to sign in when you send your first message, press Enter again after signing in to send it. You can also check your local settings from the terminal.

```sh
novi status  # Show the active connection and credential source
novi doctor  # Check local configuration without contacting the model provider
```

If you use Magpie, run [`./scripts/magpie-install.sh`](scripts/magpie-install.sh) from the repository root to register the plugin. You can then manage models, skills, and MCP servers in Magpie. See the [Magpie integration guide](integrations/magpie/README.md) (in Chinese).

## Everyday use

```sh
novi                        # Start a new conversation
novi -c                     # Resume the latest interactive session in this directory
novi --resume               # Choose a session from a list
novi --ask --trust-project  # Load project instructions and command templates and approve each tool call
```

`--ask` makes novi prompt you before running each tool. `--trust-project` lets novi load instructions and command templates from the repository. Use it only in projects you trust. You can combine both flags.

| In a conversation | Action |
| --- | --- |
| `@` / Ctrl+V | Complete a file path or paste a screenshot. novi sends images referenced by paths inside the project as attachments. |
| `!git status` / `!!git status` | Run a local command. `!` shares the output with the model. `!!` shows it only in the terminal. |
| Mouse wheel / PgUp, PgDn | Scroll up to pause auto-scroll. Click `↓ … newer lines`, scroll to the bottom, or press End to resume. |
| Drag to select | Release to copy without the left-hand guides, preserving code indentation. Use `/mouse on` if your terminal handles selection instead of novi. |
| Ctrl+O / Ctrl+F | Expand or collapse all tool groups, or search the conversation. |
| `/model` / Alt+P | Type to filter models by name. Use ↑↓ to navigate, Enter to select, and Esc to cancel. Choose `Use “…”` to enter a model outside the list. |
| `/context show` / `/context` | View the context or open it in your editor. |
| `/new` / `/clear` | Return to the welcome screen to start a new conversation. The previous session stays saved. |
| `/usage` | View session usage and cost. |
| `/fork` / `/export` | Continue in a copy of the session or export it as HTML or Markdown. |
| `/help` / `/exit` | Show commands and shortcuts or quit novi. |

### Streaming Markdown

The interactive view formats headings, emphasis, links, quotes, task lists, tables, and code blocks as the reply arrives. `-p` also formats replies in a color terminal, aligning tables once the column widths are known. Redirected output, pipes, and `--json` retain the original Markdown.

### Using project skills

Project skills are enabled by default, without `--trust-project`. Write the skill instructions in `skills/check/SKILL.md` in your project. Run `novi skills` to check names and source paths, or type `/skills` in a conversation to list available skills and `/check` to use one.

novi loads `~/.novi/skills/` first. In a Git repository it then checks each directory from the repository root down to the startup directory. Outside Git it checks only the startup directory. At each level it looks for `<name>/SKILL.md` in `skills/`, `.github/skills/`, `.cursor/skills/`, `.codex/skills/`, `.claude/skills/`, `.agents/skills/`, and `.novi/skills/`, in that order. Later skills override earlier ones with the same name.

By default, novi includes project skill names, descriptions, and paths in the model context for new conversations. For unfamiliar repositories, you can set `"project_skills": false` in `~/.novi/config.json` and restart novi. Global skills remain available, and `--trust-project` does not override this setting.

### Inspecting tool calls

By default, novi groups tool calls by operation and previews the most recent error without separate exit codes or failure counts. Commands that take at least one second show their duration next to the command. When a full diff is available for an `edit` or a file overwrite, `+3 -1` in the summary means three lines added and one removed. Press Ctrl+O or click `▸ Expand` to see the details.

- `read`, `search`, and `ast_search` use the file extension to highlight syntax for supported languages. Line numbers stay gray.
- In unified diffs for file changes and `git diff` output, green `+` marks additions, red `-` marks deletions, and blue `@@` marks the location of each change. These symbols remain visible when color is off.

In this example, `›` marks a native tool call and `$` marks a Bash command. The output of each step is omitted.

```text
 ├─ Read 2 files, edited 1 file, ran 1 command · +3 -1
 │  › read "src/main.rs" "tests/runtime.rs"
 │  › edit "src/main.rs"
 │  $ cargo test · 7.4s
```

On macOS and Linux, the Bash tool and `!` / `!!` commands run without access to novi's controlling terminal. Run programs that require interactive input in a separate terminal.

### Saving and resuming sessions

If you see `session in use`, wait for the original task to finish, type `/exit` in the original terminal, then run `novi --resume <session-id>`. Pressing Esc stops the current task but keeps the session locked.

novi stores sessions in `~/.novi/sessions/`. Forking copies only the conversation and leaves project files in place. When the conversation approaches the model's context limit, novi tries to summarize it. This may incur additional charges.

## Native tools

novi includes eight tools that run in the same process. You don't need to install `rg`, `fd`, or `ast-grep` separately. The model can request multiple operations in a single response. novi runs them in order and returns the results together. Builds, tests, and Git commands still run through Bash.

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
| `view_image` | Attaches snapshots of PNG, JPEG, GIF, or WebP files in the project to the next model request, up to eight images per turn. |

### Code structure and language support

`ast_search` and `symbols` support 17 languages including Rust, JavaScript, TypeScript, TSX, Python, Go, Java, C, C++, C#, Swift, GDScript, Lua, CSS, HTML, JSON, and Bash. `ast_search` requires a `language` argument. `symbols` infers the language from the file extension unless you specify one.

In GDScript searches, `$X` in `print($X)` is a pattern variable. `$Sprite2D` and `$HUD/Score` match Godot node paths. Escape a standalone uppercase node name as in `\$HUD.hide()` or `"\\$HUD.hide()"` in JSON.

### File access and write safeguards

- Native tools use project-relative paths and reject `..`, symbolic links, `.env`, and common credential files. Text files are limited to 4 MB.
- Directory searches respect `.gitignore` and skip hidden files and common build directories by default.
- Use `read` before modifying an existing file. Before writing, novi checks the file's content fingerprint and refuses to overwrite a file that has changed since the last read. If the check passes, novi replaces the file using a temporary file in the same directory. Read the file again after restarting novi.

Configured `pre_bash` and `post_bash` hooks also receive native tool calls. The `tool` field identifies the tool. For Bash, `command` contains the original command. For native tools, it contains the tool name followed by the full JSON arguments. Treat this field as data. Avoid executing its contents or logging sensitive values.

## MCP servers

Type `/mcp` in a conversation to browse tools. You can also manage servers from the terminal.

```sh
novi mcp list        # List configured servers without starting them
novi mcp add --help  # Show connection options for stdio and HTTP servers
novi mcp tools demo  # Replace demo with a configured server name to list its tools
```

Remote URLs require HTTPS. Loopback addresses also support HTTP. Environment variables and headers in the configuration support `${NAME}` and `${env:NAME}` substitutions, such as `Bearer ${MCP_TOKEN}`.

## Scripting

```sh
novi -p 'Explain the Result type in Rust'
printf 'Explain the Result type in Rust\n' | novi -p - --json
```

`-p` runs a single task and exits. novi writes the final answer to stdout and progress and errors to stderr. With `--json`, stdout carries one JSON event per line.

With `-p` or piped input, novi disables all tools by default, including read-only tools. To grant project access, pass `--yes`. This also allows file writes and unsandboxed Bash commands.

Run `novi --help` for more options. See [AGENTS.md](AGENTS.md) (in Chinese) for development and testing instructions.

## Publishing a release (maintainers)

Commit and push the release code and [workflow](.github/workflows/release.yml) to `master` first. Enable GitHub Actions and make sure repository rules allow the built-in `GITHUB_TOKEN` to create releases and push `Formula/novi.rb` directly to the default branch. No separate personal token is needed.

The tag must match the version in `Cargo.toml`. For example, for version `0.1.0`, run these commands on the pushed release commit:

```sh
git tag -a v0.1.0 -m "novi 0.1.0"
git push origin v0.1.0
```

Only newly pushed `vX.Y.Z` tags trigger the workflow. It runs tests on macOS, waits for all builds and version checks, publishes the archives and checksums, then [updates the Homebrew formula](scripts/publish-release.sh). If publication succeeds but the formula push fails, resolve any branch restrictions or conflicts and rerun the failed job in Actions. It reuses the published files.

For the next release, run `git pull --ff-only` to pick up the formula update, bump `Cargo.toml`, and run `cargo check` to refresh `Cargo.lock`. Commit and push before tagging. Never move a published tag.

## Credits and third-party licenses

novi's task loop and [initial prompt](src/prompt.md) draw on [FreeHand](https://github.com/microsoft/FreeHand). The [context compaction module](src/compaction.rs) adapts the rolling summary algorithm and prompts from FreeHand and pi-mono. The repository includes the [FreeHand](LICENSE-FreeHand) and [pi-mono](LICENSE-pi-mono) license notices. You can build and run novi without installing FreeHand or Pi.
