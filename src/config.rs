//! Runtime configuration, sourced from environment variables so that every MCP
//! client (Claude Desktop, Cursor, Gemini CLI, Antigravity, ...) can tune the
//! server from its `env` block without code changes.

use crate::tools::Toolset;
use std::collections::HashSet;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Config {
    /// Address of the ADB server (`adb start-server`). `MCP4ADB_ADB_SERVER`.
    pub adb_server: String,
    /// Host `adb` binary, used for push/pull/install/emu. `MCP4ADB_ADB_PATH`.
    pub adb_path: String,
    /// Device used when a tool call does not pass `serial`.
    /// `MCP4ADB_SERIAL`, falling back to the standard `ANDROID_SERIAL`.
    pub default_serial: Option<String>,
    /// Only expose these toolsets (None = all). `MCP4ADB_TOOLSETS=device,input,app`.
    pub toolsets: Option<HashSet<Toolset>>,
    /// Only expose tools annotated as read-only. `MCP4ADB_READ_ONLY=1`.
    pub read_only: bool,
    /// Text output longer than this is truncated to protect the agent's context
    /// window. `MCP4ADB_MAX_OUTPUT_CHARS`.
    pub max_output_chars: usize,
    /// Hard limit for a single tool call. `MCP4ADB_TOOL_TIMEOUT_SECS`.
    pub tool_timeout: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            adb_server: "127.0.0.1:5037".into(),
            adb_path: "adb".into(),
            default_serial: None,
            toolsets: None,
            read_only: false,
            max_output_chars: 60_000,
            tool_timeout: Duration::from_secs(300),
        }
    }
}

impl Config {
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());

        if let Some(v) = var("MCP4ADB_ADB_SERVER") {
            cfg.adb_server = v;
        }
        if let Some(v) = var("MCP4ADB_ADB_PATH") {
            cfg.adb_path = v;
        }
        cfg.default_serial = var("MCP4ADB_SERIAL").or_else(|| var("ANDROID_SERIAL"));
        if let Some(v) = var("MCP4ADB_TOOLSETS") {
            let sets: HashSet<Toolset> = v
                .split(',')
                .filter_map(|s| {
                    let parsed = Toolset::parse(s.trim());
                    if parsed.is_none() {
                        crate::logger::log_error("CONFIG", &format!("Ignoring unknown toolset '{}'", s.trim()));
                    }
                    parsed
                })
                .collect();
            cfg.toolsets = Some(sets);
        }
        if let Some(v) = var("MCP4ADB_READ_ONLY") {
            cfg.read_only = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
        }
        if let Some(n) = var("MCP4ADB_MAX_OUTPUT_CHARS").and_then(|v| v.parse().ok()) {
            cfg.max_output_chars = n;
        }
        if let Some(n) = var("MCP4ADB_TOOL_TIMEOUT_SECS").and_then(|v| v.parse().ok()) {
            cfg.tool_timeout = Duration::from_secs(n);
        }
        cfg
    }
}
