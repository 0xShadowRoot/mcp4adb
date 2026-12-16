//! Tool framework.
//!
//! A tool is a plain Rust type implementing [`Tool`]:
//!
//! ```ignore
//! #[derive(Deserialize, JsonSchema)]
//! pub struct TapArgs {
//!     /// X coordinate in screen pixels
//!     x: u32,
//!     /// Y coordinate in screen pixels
//!     y: u32,
//! }
//!
//! pub struct Tap;
//! impl Tool for Tap {
//!     type Args = TapArgs;
//!     const SPEC: ToolSpec = ToolSpec { name: "adb_tap", ... };
//!     fn run(&self, ctx: &ToolContext, a: TapArgs) -> Result<ToolOutput> { ... }
//! }
//! ```
//!
//! The JSON Schema advertised in `tools/list` is *generated* from `Args`
//! (doc comments become descriptions, `Option<T>` becomes optional), and the
//! same type is used to deserialize `tools/call` arguments. Schema and parser can
//! never drift apart, and there is no `json!` macro tree to hit the recursion limit.

pub mod schema;

mod app;
mod components;
mod device;
mod diagnostics;
mod files;
mod input;
mod network;
mod settings;
mod simulation;

use crate::adb::{self, Device};
use crate::config::Config;
use crate::protocol::{CallToolResult, Content, ToolAnnotations, ToolDescriptor};
use anyhow::Result;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Metadata
// ---------------------------------------------------------------------------

/// Logical groups that can be enabled/disabled via `MCP4ADB_TOOLSETS`, letting
/// agents load only what they need (smaller prompts, better tool selection).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Toolset {
    Device,
    Input,
    App,
    Diagnostics,
    Files,
    Network,
    Settings,
    Simulation,
}

impl Toolset {
    pub const ALL: &'static [Toolset] = &[
        Toolset::Device,
        Toolset::Input,
        Toolset::App,
        Toolset::Diagnostics,
        Toolset::Files,
        Toolset::Network,
        Toolset::Settings,
        Toolset::Simulation,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Toolset::Device => "device",
            Toolset::Input => "input",
            Toolset::App => "app",
            Toolset::Diagnostics => "diagnostics",
            Toolset::Files => "files",
            Toolset::Network => "network",
            Toolset::Settings => "settings",
            Toolset::Simulation => "simulation",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|t| t.as_str().eq_ignore_ascii_case(s))
    }
}

/// Behavioural hints surfaced as MCP `annotations`.
#[derive(Debug, Clone, Copy)]
pub struct Hints {
    pub read_only: bool,
    pub destructive: bool,
    pub idempotent: bool,
    pub open_world: bool,
}

impl Hints {
    /// Observes state only.
    pub const READ_ONLY: Hints = Hints { read_only: true, destructive: false, idempotent: true, open_world: false };
    /// Changes device state, safely repeatable (e.g. set battery level).
    pub const IDEMPOTENT: Hints = Hints { read_only: false, destructive: false, idempotent: true, open_world: false };
    /// Changes device state; repeating has additional effect (e.g. tap).
    pub const ACTION: Hints = Hints { read_only: false, destructive: false, idempotent: false, open_world: false };
    /// May irreversibly delete data or disrupt the device.
    pub const DESTRUCTIVE: Hints = Hints { read_only: false, destructive: true, idempotent: false, open_world: false };
}

/// Whether a tool operates on a specific device. Device tools automatically get
/// an optional `serial` argument and a resolved [`Device`] in their context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Device,
    Host,
}

#[derive(Debug, Clone, Copy)]
pub struct ToolSpec {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub toolset: Toolset,
    pub hints: Hints,
    pub target: Target,
}

// ---------------------------------------------------------------------------
// Shared argument types
// ---------------------------------------------------------------------------

/// For tools without parameters (renders as `{"type":"object","properties":{}}`).
#[derive(serde::Deserialize, JsonSchema)]
pub struct NoArgs {}

#[derive(serde::Deserialize, JsonSchema)]
pub struct PackageArgs {
    /// Application package name, e.g. com.example.app
    pub package_name: String,
}

// ---------------------------------------------------------------------------
// Output
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct ToolOutput {
    pub content: Vec<Content>,
    /// Machine-readable result (MCP `structuredContent`) so agents can chain
    /// calls without re-parsing prose.
    pub structured: Option<Value>,
}

impl ToolOutput {
    pub fn text(text: impl Into<String>) -> Self {
        Self { content: vec![Content::Text { text: text.into() }], structured: None }
    }

    pub fn with_image(mut self, base64_data: String, mime_type: &str) -> Self {
        self.content.push(Content::Image { data: base64_data, mime_type: mime_type.into() });
        self
    }

    pub fn with_structured(mut self, value: impl Serialize) -> Self {
        self.structured = serde_json::to_value(value).ok();
        self
    }
}

impl From<ToolOutput> for CallToolResult {
    fn from(o: ToolOutput) -> Self {
        CallToolResult { content: o.content, structured_content: o.structured, is_error: false }
    }
}

// ---------------------------------------------------------------------------
// Context & trait
// ---------------------------------------------------------------------------

pub struct ToolContext {
    config: Arc<Config>,
    serial: Option<String>,
}

impl ToolContext {
    pub fn new(config: Arc<Config>) -> Self {
        Self { config, serial: None }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Resolve the device for this call (explicit `serial` > default > sole device).
    pub fn device(&self) -> Result<Device> {
        adb::resolve_device(&self.config, self.serial.as_deref())
    }
}

pub trait Tool: Send + Sync + 'static {
    type Args: DeserializeOwned + JsonSchema;
    const SPEC: ToolSpec;
    fn run(&self, ctx: &ToolContext, args: Self::Args) -> Result<ToolOutput>;
}

/// Object-safe facade so heterogeneous tools can live in one registry.
pub trait DynTool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    fn input_schema(&self) -> Value;
    fn invoke(&self, ctx: ToolContext, args: Value) -> Result<ToolOutput, ToolError>;
}

#[derive(Debug)]
pub enum ToolError {
    /// Arguments did not match the schema. Reported back as `isError` so the
    /// model can correct itself and retry.
    InvalidArguments(String),
    Execution(anyhow::Error),
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ToolError::InvalidArguments(m) => write!(f, "Invalid arguments: {m}"),
            ToolError::Execution(e) => write!(f, "{e:#}"),
        }
    }
}

impl<T: Tool> DynTool for T {
    fn spec(&self) -> ToolSpec {
        T::SPEC
    }

    fn input_schema(&self) -> Value {
        let mut schema = schema::input_schema_for::<T::Args>();
        if T::SPEC.target == Target::Device {
            schema::add_serial_property(&mut schema);
        }
        schema
    }

    fn invoke(&self, mut ctx: ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let mut map = match args {
            Value::Null => Map::new(),
            Value::Object(m) => m,
            other => return Err(ToolError::InvalidArguments(format!("expected an object, got {other}"))),
        };
        if T::SPEC.target == Target::Device {
            ctx.serial = match map.remove("serial") {
                Some(Value::String(s)) if !s.trim().is_empty() => Some(s),
                _ => None,
            };
        }
        let typed: T::Args = serde_json::from_value(Value::Object(map))
            .map_err(|e| ToolError::InvalidArguments(e.to_string()))?;
        self.run(&ctx, typed).map_err(ToolError::Execution)
    }
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

pub struct ToolRegistry {
    tools: Vec<Arc<dyn DynTool>>,
    index: HashMap<&'static str, usize>,
    descriptors: Vec<ToolDescriptor>,
}

pub struct RegistryBuilder<'a> {
    config: &'a Config,
    tools: Vec<Arc<dyn DynTool>>,
}

impl RegistryBuilder<'_> {
    pub fn add<T: Tool>(&mut self, tool: T) -> &mut Self {
        let spec = &T::SPEC;
        let enabled_set = self.config.toolsets.as_ref().is_none_or(|s| s.contains(&spec.toolset));
        let allowed = !self.config.read_only || spec.hints.read_only;
        if enabled_set && allowed {
            self.tools.push(Arc::new(tool));
        }
        self
    }
}

impl ToolRegistry {
    pub fn new(config: &Config) -> Self {
        let mut b = RegistryBuilder { config, tools: Vec::new() };
        device::register(&mut b);
        input::register(&mut b);
        app::register(&mut b);
        components::register(&mut b);
        diagnostics::register(&mut b);
        files::register(&mut b);
        network::register(&mut b);
        settings::register(&mut b);
        simulation::register(&mut b);

        let mut index = HashMap::new();
        let mut descriptors = Vec::with_capacity(b.tools.len());
        for (i, tool) in b.tools.iter().enumerate() {
            let spec = tool.spec();
            assert!(index.insert(spec.name, i).is_none(), "duplicate tool name: {}", spec.name);
            descriptors.push(ToolDescriptor {
                name: spec.name,
                title: spec.title,
                description: format!("[{}] {}", spec.toolset.as_str(), spec.description),
                input_schema: tool.input_schema(),
                annotations: ToolAnnotations {
                    title: spec.title,
                    read_only_hint: spec.hints.read_only,
                    destructive_hint: spec.hints.destructive,
                    idempotent_hint: spec.hints.idempotent,
                    open_world_hint: spec.hints.open_world,
                },
            });
        }
        Self { tools: b.tools, index, descriptors }
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn DynTool>> {
        self.index.get(name).map(|&i| self.tools[i].clone())
    }

    /// Schemas are generated once at startup and reused for every `tools/list`.
    pub fn descriptors(&self) -> &[ToolDescriptor] {
        &self.descriptors
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_schema_is_agent_friendly() {
        let reg = ToolRegistry::new(&Config::default());
        assert!(reg.len() >= 50);
        for d in reg.descriptors() {
            assert!(d.name.starts_with("adb_"), "{}", d.name);
            assert!(d.name.len() <= 64, "{}", d.name);
            let s = &d.input_schema;
            assert_eq!(s["type"], "object", "{}", d.name);
            assert!(s["properties"].is_object(), "{}", d.name);
            let text = s.to_string();
            assert!(!text.contains("\"null\""), "{} has nullable types: {text}", d.name);
            assert!(!text.contains("$ref"), "{} has $ref: {text}", d.name);
            assert!(!text.contains("oneOf") && !text.contains("anyOf"), "{} has unions: {text}", d.name);
            assert!(!text.contains("$schema"), "{} leaks $schema", d.name);
        }
    }

    #[test]
    fn device_tools_get_serial() {
        let reg = ToolRegistry::new(&Config::default());
        let tap = reg.descriptors().iter().find(|d| d.name == "adb_tap").unwrap();
        assert!(tap.input_schema["properties"]["serial"].is_object());
        let required = tap.input_schema["required"].as_array().unwrap();
        assert!(required.iter().any(|v| v == "x"));
        assert!(!required.iter().any(|v| v == "serial"));
        let list = reg.descriptors().iter().find(|d| d.name == "adb_list_devices").unwrap();
        assert!(list.input_schema["properties"].get("serial").is_none());
    }

    #[test]
    fn filters_by_toolset_and_read_only() {
        let cfg = Config { toolsets: Some([Toolset::Input].into_iter().collect()), ..Default::default() };
        let reg = ToolRegistry::new(&cfg);
        assert!(reg.descriptors().iter().all(|d| d.description.starts_with("[input]")));

        let cfg = Config { read_only: true, ..Default::default() };
        let reg = ToolRegistry::new(&cfg);
        assert!(reg.get("adb_shell").is_none());
        assert!(reg.get("adb_screenshot").is_some());
        assert!(reg.descriptors().iter().all(|d| d.annotations.read_only_hint));
    }

    #[test]
    fn invalid_arguments_are_reported() {
        let reg = ToolRegistry::new(&Config::default());
        let tap = reg.get("adb_tap").unwrap();
        let err = tap
            .invoke(ToolContext::new(Arc::new(Config::default())), serde_json::json!({ "x": "left" }))
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)), "{err}");
    }
}
