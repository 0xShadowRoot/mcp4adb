# MCP4ADB 🚀📱

**MCP4ADB** is a fast, modular **Model Context Protocol (MCP)** server written in **Rust** that bridges AI agents (Gemini, Claude, Cursor, Antigravity, ...) with the **Android Debug Bridge (ADB)**.

It lets agents discover devices, *see* the screen (structured UI tree or screenshot), act (tap/swipe/type/keys), manage apps, read logs, profile memory, move files and simulate environment conditions (GPS, SMS, calls, battery, proxy).

---

## 🌟 Tools (30, grouped into toolsets)

| Toolset | Tools |
| :--- | :--- |
| **device** | `adb_list_devices`, `adb_device_info`, `adb_screenshot`, `adb_ui_dump`, `adb_current_activity`, `adb_shell` |
| **input** | `adb_tap`, `adb_swipe`, `adb_text`, `adb_keyevent` |
| **app** | `adb_list_packages`, `adb_install_app`, `adb_launch_app`, `adb_force_stop`, `adb_clear_app_data`, `adb_uninstall_app` |
| **diagnostics** | `adb_logcat`, `adb_cpu_mem_usage`, `adb_memory_stats`, `adb_dump_heap` |
| **files** | `adb_pull_file`, `adb_push_file`, `adb_extract_app_data` |
| **network** | `adb_set_proxy`, `adb_tcpdump_capture` |
| **simulation** | `adb_mock_location`, `adb_simulate_sms`, `adb_simulate_call`, `adb_set_battery`, `adb_set_locale` |

Run `mcp4adb --list-tools` to print the full generated catalogue (schemas + annotations).

### Built for agents

- **Multi-device targeting** – every device tool accepts an optional `serial`. With one device it is picked automatically; with several the agent gets an actionable error listing the serials.
- **Cheap observation** – `adb_ui_dump` returns a compact list of labelled/clickable elements with tap-ready `center` coordinates; `adb_screenshot` returns real MCP `image` content with pixel dimensions.
- **Structured results** – tools return `structuredContent` (devices, packages, UI elements, ...) alongside text, so agents can chain calls without parsing prose.
- **Safety annotations** – `readOnlyHint` / `destructiveHint` / `idempotentHint` on every tool so clients can auto-approve observation and ask before destructive calls.
- **Self-correcting errors** – bad arguments come back as `isError` tool results (`missing field 'y'`), not protocol failures, so the model can retry.
- **Context protection** – long outputs are truncated with a hint to narrow the request; logcat supports package/priority/grep/crash-buffer filters.
- **Server `instructions`** – `initialize` ships a recommended observe → act → verify loop.
- **Concurrency** – requests are handled concurrently; blocking ADB I/O runs on a blocking pool with a per-call timeout, so `ping` keeps working during a long capture.
- **Shell-injection hardening** – every interpolated value is POSIX-quoted or validated (package names, key codes, locales, phone numbers).

---

## ⚙️ Configuration (environment variables)

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `MCP4ADB_ADB_SERVER` | `127.0.0.1:5037` | ADB server address |
| `MCP4ADB_ADB_PATH` | `adb` | Host `adb` binary (push/pull/install/emu) |
| `MCP4ADB_SERIAL` / `ANDROID_SERIAL` | – | Default device when `serial` is omitted |
| `MCP4ADB_TOOLSETS` | all | Comma list, e.g. `device,input,app` – expose only what the agent needs |
| `MCP4ADB_READ_ONLY` | `false` | Expose only read-only tools |
| `MCP4ADB_MAX_OUTPUT_CHARS` | `60000` | Truncate long text outputs |
| `MCP4ADB_TOOL_TIMEOUT_SECS` | `300` | Per tool-call timeout |

Example client config:

```json
{
  "mcpServers": {
    "adb": {
      "command": "/path/to/mcp4adb",
      "env": { "MCP4ADB_TOOLSETS": "device,input,app,diagnostics" }
    }
  }
}
```

---

## 🏗️ Architecture

```text
src/
├── main.rs            # stdio transport: line reader, concurrent tasks, single stdout writer
├── server.rs          # transport-agnostic MCP dispatcher (initialize, ping, tools/*, batches, notifications)
├── protocol.rs        # typed JSON-RPC + MCP structs (no json! literals)
├── config.rs          # env-driven configuration
├── adb.rs             # device listing/resolution, Device wrapper (shell, exec-out, host adb, emu), quoting
├── logger.rs          # stderr logging (stdout is reserved for JSON-RPC)
└── tools/
    ├── mod.rs         # Tool trait, ToolSpec/Hints/Toolset, DynTool facade, ToolRegistry
    ├── schema.rs      # JSON Schema generation + normalization for cross-client compatibility
    ├── device.rs  input.rs  app.rs  diagnostics.rs  files.rs  network.rs  simulation.rs
```

### Why there is no giant `json!` anymore

The old `tools/list` was one nested `serde_json::json!` literal. Every tool added
tokens to a single macro invocation until it hit `recursion_limit`. Raising the
limit only postpones the problem and the hand-written schemas could silently drift
from the argument parsing code.

Now each tool's **argument struct is the single source of truth**:

```rust
#[derive(Deserialize, JsonSchema)]
pub struct TapArgs {
    /// X coordinate in screen pixels.
    x: u32,
    /// Y coordinate in screen pixels.
    y: u32,
    /// Hold duration in ms to perform a long-press instead of a tap.
    long_press_ms: Option<u32>,
}
```

- `schemars` generates the `inputSchema` (doc comments → descriptions, `Option` → optional, `#[serde(default)]` → `default`).
- `schema.rs` normalizes it to the subset every client accepts (no `$ref`, no `["T","null"]` unions, no Rust numeric formats) and injects the shared `serial` property.
- The same struct deserializes `tools/call` arguments, so schema and parser cannot drift.
- Schemas are generated **once at startup** and cached; `tools/list` is a clone of a prebuilt value.

### Adding a tool

1. Define an args struct (`#[derive(Deserialize, JsonSchema)]`, documented fields).
2. Implement `Tool`:

```rust
pub struct Reboot;
impl Tool for Reboot {
    type Args = NoArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_reboot",
        title: "Reboot device",
        description: "Reboot the device.",
        toolset: Toolset::Device,
        hints: Hints::DESTRUCTIVE,
        target: Target::Device, // auto `serial` arg + device resolution
    };
    fn run(&self, ctx: &ToolContext, _: NoArgs) -> Result<ToolOutput> {
        ctx.device()?.shell("reboot")?;
        Ok(ToolOutput::text("Rebooting."))
    }
}
```

3. Register it in the module's `register()` – `r.add(Reboot)`.

The registry tests automatically check the new schema for agent compatibility.

---

## 🧪 Development

```bash
cargo test            # protocol, schema, parsing and registry tests (no device needed)
cargo clippy --all-targets
cargo run -- --list-tools
```
