<p align="center">
  <img src="assets/novi.svg" width="96" height="96" alt="novi Logo">
</p>
<h1 align="center">novi</h1>
<p align="center">A terminal coding assistant written in Rust</p>
<p align="center"><strong>English</strong> · <a href="README.zh-CN.md">简体中文</a></p>
<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#everyday-use">Everyday use</a> ·
  <a href="#native-tools">Native tools</a> ·
  <a href="#scripting">Scripting</a> ·
  <a href="integrations/magpie/README.md">Magpie integration</a>
</p>

Run novi in your project directory and describe what you want to do. It can search your code, edit files, and run tests. Ask follow-up questions in the terminal or run a single task from a script and read JSON events one line at a time.

## Quick start

To install from source, you need Rust 1.95 or later, Cargo, a C compiler, and Bash. On Linux, also install pkg-config and the development packages for OpenSSL and D-Bus. On Windows, install Git for Windows.

```sh
# Install from the novi source directory
cargo install --path . --locked

# Switch to your project
cd /path/to/project
novi --ask 'Walk me through the project structure and tell me how to run the tests'
```

If novi can't find credentials when you send your first message, follow the prompts to choose a connection and sign in. Press Enter again to send the message. On macOS, you can also use the [Homebrew install script](scripts/brew-install.sh) to install or update novi.

> **Bash runs without a sandbox.** In interactive sessions, novi runs all tools automatically by default. Use `--ask` to approve each call. Pressing Esc stops the task but leaves any changes in place.

## Model configuration

Type `/login` in a conversation to connect to ChatGPT, an API provider, or a custom gateway. Use `/model` to switch models and `/effort` to adjust reasoning effort. Keep API keys out of the configuration file at `~/.novi/config.json`.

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
novi --ask --trust-project  # Load project instructions, skills, and command templates and approve each tool call
```

`--ask` makes novi prompt you before running each tool. `--trust-project` lets novi load instructions, skills, and command templates from the repository. Use it only in projects you trust. You can combine both flags.

| In a conversation | Action |
| --- | --- |
| `@` / Ctrl+V | Complete a file path or paste a screenshot. novi sends images referenced by paths inside the project as attachments. |
| `!git status` / `!!git status` | Run a local command. `!` shares the output with the model. `!!` shows it only in the terminal. |
| Mouse wheel / PgUp, PgDn | Scroll up to pause auto-scroll while the model keeps responding. Scroll to the bottom or press End to resume. |
| Ctrl+O / Ctrl+F | Expand or collapse all tool groups, or search the conversation. |
| `/model` / Alt+P | Type to filter models by name. Use ↑↓ to navigate, Enter to select, and Esc to cancel. Choose `Use “…”` to enter a model outside the list. |
| `/context show` / `/context` | View the context or open it in your editor. |
| `/new` / `/clear` | Return to the welcome screen to start a new conversation. The previous session stays saved. |
| `/usage` | View session usage and cost. |
| `/fork` / `/export` | Continue in a copy of the session or export it as HTML or Markdown. |
| `/help` / `/exit` | Show commands and shortcuts or quit novi. |

### Inspecting tool calls

By default, novi groups tool calls by operation and previews the most recent error if a call fails. When a full diff is available for an `edit` or a file overwrite, `+3 -1` in the summary means three lines added and one removed. Press Ctrl+O or click `▸ Expand` to see the details.

- `read`, `search`, and `ast_search` use the file extension to highlight syntax for supported languages. Line numbers stay gray.
- In unified diffs for file changes and `git diff` output, green `+` marks additions, red `-` marks deletions, and blue `@@` marks the location of each change. These symbols remain visible when color is off.

In this example, `›` marks a native tool call and `$` marks a Bash command. The output of each step is omitted.

```text
 ├─ Read 2 files, edited 1 file, ran 1 command · +3 -1
 │  › read "src/main.rs" "tests/runtime.rs"
 │  › edit "src/main.rs"
 │  $ cargo test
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

novi draws on [FreeHand](https://github.com/microsoft/FreeHand) and pi-mono. See [LICENSE-FreeHand](LICENSE-FreeHand) and [LICENSE-pi-mono](LICENSE-pi-mono) for their respective licenses.
