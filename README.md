# Defold MCP

[![CI](https://github.com/asugan/defold-mcp-rust/actions/workflows/ci.yml/badge.svg)](https://github.com/asugan/defold-mcp-rust/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Rust 1.94+](https://img.shields.io/badge/rust-1.94%2B-orange.svg)
![MCP over stdio](https://img.shields.io/badge/MCP-stdio-6e56cf.svg)

**Let your AI agent build, run and playtest your [Defold](https://defold.com/) game.**

![Defold MCP: an AI agent builds the game, runs it, clicks Start and takes a screenshot](docs/assets/thumbnail.png)

Defold MCP is a [Model Context Protocol](https://modelcontextprotocol.io/) server that gives coding agents (Claude Code, Cursor, Pi and any other MCP client) structured access to a local Defold project. The agent can edit scripts and resources, build with Bob, launch the game, read Lua errors with file and line, look at the screen and then click, press keys and drag inside the running game to check its own work.

- **One small executable.** Starts in about 2 ms and uses about 7 MiB of memory. No Node.js, Python or ImageMagick.
- **A complete debug loop.** Build → read diagnostics → patch → validate → run → read logs and stack traces → screenshot → stop.
- **Real playtesting.** Clicks, key presses, drags and replayable scenarios, delivered only to the game window and checked against focus loss.
- **Knows Defold.** Collections, game objects, GUI nodes, input bindings and resource dependencies, plus Lua syntax checks with a real parser.
- **Safe by default.** Edits stay inside the project, writes are atomic with backups, destructive tools need confirmation and no shell is exposed.
- **Follows your workspace.** Finds the project from the client's workspace roots; switch projects without restarting.

## Quick start

**1. Build** (Rust 1.94 or newer):

```sh
git clone https://github.com/asugan/defold-mcp-rust.git
cd defold-mcp-rust
cargo build --release --locked
```

The executable is `target/release/defold-mcp`.

**2. Add it to your MCP client.** Pass the Defold editor executable so builds and runs work.

Claude Code:

```sh
claude mcp add defold -- /path/to/defold-mcp-rust/target/release/defold-mcp \
  --defold-path /path/to/Defold/Defold
```

Clients configured with JSON (Claude Desktop, Cursor, Pi and others):

```json
{
  "mcpServers": {
    "defold": {
      "command": "/path/to/defold-mcp-rust/target/release/defold-mcp",
      "args": ["--defold-path", "/path/to/Defold/Defold"]
    }
  }
}
```

**3. Open your game's folder in the client and ask.** For example:

> Build and run the game, then tell me about any Lua errors.

> Add a jump action on SPACE and make the player script react to it. Validate and rebuild.

> Run the game, click Start, hold RIGHT for half a second and show me a screenshot.

> Review the project for missing resources and duplicate game object IDs.

## Requirements

| To use | You need |
| --- | --- |
| File, resource and analysis tools | Only this server |
| `defold_build` | The Defold editor with its `packages/bob.jar`. The editor's bundled JDK (`packages/jdk-*`) is used automatically, otherwise `java` on `PATH`. |
| `defold_run` | The above and a desktop session |
| `defold_screenshot` and game input | Linux with an X11 or XWayland display, X-Resource 1.2 and a 24/32-bit TrueColor visual |

Developed and tested on Linux x86-64 with Defold 1.14.2. macOS and Windows builds are not tested yet; screenshots and game input are Linux-only.

## Configuration

| Option | Environment variable | Purpose |
| --- | --- | --- |
| `--defold-path <path>` | `DEFOLD_PATH` | Defold editor executable (with `../packages/bob.jar`) |
| `--project <path>` | `DEFOLD_PROJECT_ROOT` | Pin the server to one project and hide `defold_set_project` |
| `--log-level <level>` | `DEFOLD_MCP_LOG_LEVEL` | `debug`, `info`, `warn` or `error` |

The server talks JSON-RPC on stdin/stdout and exits when the client disconnects or on `SIGTERM`.

### Choosing the project

You usually don't need to configure anything. For each request the server looks for the nearest `game.project` in the client's workspace roots and their parent folders, then in its own working directory and its parents. It never scans subfolders.

If no project or more than one project matches, project tools return an error instead of guessing. Then:

- `defold_set_project` with `{"path": "/path/to/game"}` (or the `game.project` file) selects a project for this session.
- `{"path": "auto"}` returns to automatic discovery.
- `defold_get_project` shows the active project.

Games you started keep running and stay controllable after switching projects.

## Tools

### Project and files

| Tool | What it does |
| --- | --- |
| `defold_get_project` | Active project path, `game.project` settings, files and Defold detection |
| `defold_set_project` | Select a project for this session, or `"auto"` for discovery |
| `defold_list_files` | List files and folders, optionally filtered by extension |
| `defold_read_file` | Read a text file |
| `defold_write_file` | Write a file atomically, keeping a backup by default |
| `defold_create_file` | Create a new file; never overwrites |
| `defold_delete_file` | Delete a file or folder (`confirm: true` required) |
| `defold_search` | Literal text search with file, line and column |
| `defold_apply_patch` | Replace unique text, insert before or after it, or replace/delete a line range |
| `defold_git_status` | Branch plus staged, modified and untracked files |

### Defold resources and analysis

| Tool | What it does |
| --- | --- |
| `defold_project_context` | Compact project summary: collections, scripts, GUIs, inputs, bootstrap |
| `defold_analyze_project` | The summary plus duplicate game object IDs and missing resources |
| `defold_analyze_lua` | Functions, locals, `require`, `msg.post`, `go.*`, factory and collection proxy calls, syntax errors |
| `defold_validate` | Lua syntax errors and missing resource references, for one file or the whole project |
| `defold_dependencies` | What a resource uses and what uses it |
| `defold_read_collection` | Game objects with transforms and components |
| `defold_create_collection` | Create an empty collection |
| `defold_add_game_object_to_collection` | Add an embedded game object at a position |
| `defold_remove_game_object_from_collection` | Remove a game object by ID (`confirm: true` required) |
| `defold_create_gui` | Create a GUI file with an optional script |
| `defold_create_gui_node` | Add a box, text, pie, template or particlefx node |
| `defold_get_input_bindings` | Read the bindings configured in `game.project` |
| `defold_add_input_binding` | Add a binding such as `KEY_SPACE` → `jump` |

### Build, run and playtest

| Tool | What it does |
| --- | --- |
| `defold_build` | Build with Bob for this computer, or for a Bob platform such as `js-web` |
| `defold_get_build_errors` | Turn build output into file and line diagnostics |
| `defold_run` | Build (optional) and launch the game; returns a `processId` and startup logs |
| `defold_get_process_output` | Live or recent logs, exit status and Lua errors with file and line |
| `defold_screenshot` | PNG of the game window |
| `defold_click` | Left-click a point in the game |
| `defold_key` | Press or hold a key |
| `defold_drag` | Drag with the left mouse button |
| `defold_play_sequence` | Replay up to 64 clicks, key presses, drags and waits |
| `defold_stop` | Stop a game started in this session |
| `defold_list_processes` | List running games from this session |

**Resources:** `defold://project` (project info) and `defold://project/tree` (file tree).
**Prompts:** `defold_debug_game`, `defold_create_feature` and `defold_review_project` guide the agent through common workflows.

## Playtesting

Start the game with `defold_run` and keep its `processId`. Take a `defold_screenshot` first: coordinates are pixels in that screenshot, with `(0, 0)` at the top left. Then replay a scenario:

```json
{
  "processId": 12345,
  "steps": [
    { "type": "click", "x": 400, "y": 300 },
    { "type": "wait", "durationMs": 250 },
    { "type": "key", "key": "RIGHT", "durationMs": 500 },
    { "type": "drag", "from": { "x": 120, "y": 400 }, "to": { "x": 320, "y": 400 }, "durationMs": 350 }
  ]
}
```

Check the result with `defold_get_process_output` and another screenshot.

- **Keys:** `A`–`Z`, `0`–`9`, `F1`–`F12`, `LEFT`, `RIGHT`, `UP`, `DOWN`, `SPACE`, `ENTER`, `ESCAPE`, `TAB`, `BACKSPACE`, `DELETE`, `HOME`, `END`, `PAGE_UP`, `PAGE_DOWN`. One key per step.
- **Limits:** 1–64 steps, each lasting 1–10,000 ms, at most 30,000 ms in total (a click counts as 60 ms). The whole sequence is checked before the first event.
- **Order:** requests for the same game run one after another. Each request times out after 40 seconds, including time spent waiting.
- **Results:** `completedSteps` and `elapsedMs`; a failed run also reports `failedStepIndex` and `reason`.

> [!WARNING]
> Mouse steps move your real pointer. Keep the game focused, fully on screen and uncovered while a scenario runs.

Before every event the server checks, while holding the X server, that the window belongs to the game's process, has focus and that the point is not covered. The event is sent to that window only; the server never sends desktop-wide input or brings windows to the front. Focus loss, cancellation, the game exiting or a timeout stops the scenario, and held keys and buttons are always released.

## Security

- All paths stay inside the project. Absolute paths elsewhere, `..`, drive letters, null bytes and **symlinks anywhere in a path** are rejected.
- Writes go to a temporary file and are then renamed into place. Overwrites keep a copy in `.defold-mcp-backups/`.
- Deleting files or removing game objects requires `confirm: true`. The project folder itself cannot be deleted.
- There is no shell tool. `defold_git_status` only reads `git status`.
- Only games started in the current session can be inspected, controlled or stopped. Stopping sends `SIGTERM`, then `SIGKILL` after 2 seconds. The engine runs from a private temporary folder that is removed when the game exits.
- `defold_run` runs the project's Lua code on your computer. Only run projects you trust.

## Performance

Measured on Linux x86-64 with `tests/benchmark.py`:

| Measurement | Result |
| --- | ---: |
| Startup and tool listing | 2.4 ms |
| Memory after start | 7.4 MiB |
| `defold_project_context` on the test project | 0.29 ms |
| `defold_validate`, 100 / 1,000 game object files | 1.5 / 15.6 ms |

Builds take as long as Bob takes; the server adds almost nothing on top.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

The tests start the compiled server and talk to it over stdio like a real client. They cover project discovery and switching, path safety and symlinks, edits and patches, Defold resources, analysis, argument validation and shutdown.

Ignored tests build with Bob and run real games: Lua diagnostics, screenshots, rendered pixels, input, cancellation, concurrent requests, focus loss and cleanup. **They move the pointer and change focus**, so run them on a private virtual display:

```sh
DEFOLD_PATH=/path/to/Defold/Defold scripts/test-x11.sh
```

This needs `xvfb-run`, `xauth` and a window manager (`openbox` by default; set `WINDOW_MANAGER` to use another). No GPU or sound device is required: the engine falls back to software rendering.

[CI](.github/workflows/ci.yml) runs both on every push and pull request: format, lint and tests, plus a real Bob build, game runs and playtests on a virtual display with Defold 1.14.2 and Java 25.

Measure performance with `cargo build --release --locked && python3 tests/benchmark.py`.

### Code map

| File | Responsibility |
| --- | --- |
| `src/main.rs` | MCP server, resources and prompts |
| `src/api.rs` | Tool table: names, descriptions, schemas and argument decoding |
| `src/project.rs` | Project discovery, selection and `game.project` settings |
| `src/files.rs` | Path checks, atomic writes, search, patches and Git status |
| `src/resource.rs` | Defold text format parser, collection, GUI and input binding edits |
| `src/analysis.rs` | Lua analysis, validation, dependencies and project summaries |
| `src/game.rs` | Bob builds, game processes and logs |
| `src/play.rs`, `src/x11.rs` | Playtest validation, screenshots and X11 input |

## Contributing

Issues and pull requests are welcome. Please run the checks above. For changes to building, running or input, also run `scripts/test-x11.sh`.

## License

[MIT](LICENSE). Defold is a product of the Defold Foundation; this project is not affiliated with it.
