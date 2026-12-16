//! MCP request dispatcher. Transport-agnostic: takes a raw JSON line, returns
//! an optional JSON line. stdio today; an HTTP transport can reuse it as-is.

use crate::config::Config;
use crate::logger::{log_error, log_info};
use crate::protocol::*;
use crate::tools::{ToolContext, ToolError, ToolRegistry};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::sync::Arc;

const INSTRUCTIONS: &str = "\
mcp4adb controls Android devices and emulators through ADB.
Recommended agent loop:
1. adb_list_devices to discover targets. If more than one device is listed, pass `serial` on every call.
2. adb_device_info for screen size/density before computing coordinates.
3. Observe with adb_ui_dump (structured, cheap: element text, ids and tap centers) and use adb_screenshot only when visual detail is needed.
4. Act with adb_tap / adb_swipe / adb_text / adb_keyevent, then observe again to verify.
5. Debug with adb_logcat (filter by package/priority) and the diagnostics tools.
Tools annotated destructiveHint=true (adb_shell, adb_clear_app_data, adb_uninstall_app, ...) can lose data; confirm intent first.
Long outputs are truncated; prefer filters over raw dumps.";

pub struct Server {
    config: Arc<Config>,
    registry: ToolRegistry,
    tools_list: Value,
}

impl Server {
    pub fn new(config: Config) -> Self {
        let registry = ToolRegistry::new(&config);
        let tools_list = serde_json::to_value(ListToolsResult { tools: registry.descriptors().to_vec() })
            .expect("tool descriptors serialize");
        log_info("SERVER", &format!("Registered {} tools", registry.len()));
        Self { config: Arc::new(config), registry, tools_list }
    }

    pub fn tools_list(&self) -> &Value {
        &self.tools_list
    }

    /// Handle one framed message (single request, notification or batch).
    pub async fn handle_line(&self, line: &str) -> Option<String> {
        let parsed: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                log_error("SERVER", &format!("Unparseable message: {e}"));
                return encode(&Response::failure(Value::Null, RpcError::parse_error(e)));
            }
        };

        match parsed {
            Value::Array(items) if items.is_empty() => {
                encode(&Response::failure(Value::Null, RpcError::invalid_request("empty batch")))
            }
            Value::Array(items) => {
                let mut out = Vec::new();
                for item in items {
                    if let Some(resp) = self.handle_message(item).await {
                        out.push(resp);
                    }
                }
                if out.is_empty() { None } else { encode(&out) }
            }
            single => self.handle_message(single).await.and_then(|r| encode(&r)),
        }
    }

    async fn handle_message(&self, raw: Value) -> Option<Response> {
        let msg: IncomingMessage = match serde_json::from_value(raw) {
            Ok(m) => m,
            Err(e) => return Some(Response::failure(Value::Null, RpcError::invalid_request(e))),
        };
        // Responses to server-initiated requests: nothing to do (we send none).
        let method = msg.method?;
        let Some(id) = msg.id else {
            log_info("SERVER", &format!("Notification: {method}"));
            return None;
        };
        log_info("SERVER", &format!("Request {id}: {method}"));
        Some(match self.dispatch(&method, msg.params).await {
            Ok(result) => Response::success(id, result),
            Err(err) => {
                log_error("SERVER", &format!("{method} failed: {}", err.message));
                Response::failure(id, err)
            }
        })
    }

    async fn dispatch(&self, method: &str, params: Option<Value>) -> Result<Value, RpcError> {
        match method {
            "initialize" => self.initialize(params),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(self.tools_list.clone()),
            "tools/call" => self.call_tool(params).await,
            _ => Err(RpcError::method_not_found(method)),
        }
    }

    fn initialize(&self, params: Option<Value>) -> Result<Value, RpcError> {
        let p: InitializeParams = parse_params(params)?;
        let negotiated = p
            .protocol_version
            .as_deref()
            .filter(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(v))
            .unwrap_or(SUPPORTED_PROTOCOL_VERSIONS[0]);
        to_value(InitializeResult {
            protocol_version: negotiated.to_string(),
            capabilities: ServerCapabilities { tools: ToolsCapability { list_changed: false } },
            server_info: Implementation {
                name: env!("CARGO_PKG_NAME"),
                title: "MCP4ADB - Android Debug Bridge",
                version: env!("CARGO_PKG_VERSION"),
            },
            instructions: INSTRUCTIONS.to_string(),
        })
    }

    async fn call_tool(&self, params: Option<Value>) -> Result<Value, RpcError> {
        let p: CallToolParams = parse_params(params)?;
        let tool = self
            .registry
            .get(&p.name)
            .ok_or_else(|| RpcError::invalid_params(format!("Unknown tool: {}", p.name)))?;

        let ctx = ToolContext::new(self.config.clone());
        let args = p.arguments.unwrap_or(Value::Null);
        let name = p.name.clone();

        // radb is blocking; keep the async reactor free so pings and parallel
        // tool calls are still served while a long capture runs.
        let task = tokio::task::spawn_blocking(move || tool.invoke(ctx, args));
        let mut result = match tokio::time::timeout(self.config.tool_timeout, task).await {
            Err(_) => CallToolResult::error(format!(
                "Tool '{name}' timed out after {}s (MCP4ADB_TOOL_TIMEOUT_SECS).",
                self.config.tool_timeout.as_secs()
            )),
            Ok(Err(join_err)) => CallToolResult::error(format!("Tool '{name}' crashed: {join_err}")),
            Ok(Ok(Ok(output))) => output.into(),
            Ok(Ok(Err(err))) => {
                log_error("TOOL", &format!("{name}: {err}"));
                let hint = match err {
                    ToolError::InvalidArguments(_) => " Check the tool's inputSchema and retry.",
                    ToolError::Execution(_) => "",
                };
                CallToolResult::error(format!("{err}{hint}"))
            }
        };
        result.truncate_text(self.config.max_output_chars);
        to_value(result)
    }
}

fn parse_params<T: DeserializeOwned + Default>(params: Option<Value>) -> Result<T, RpcError> {
    match params {
        None | Some(Value::Null) => Ok(T::default()),
        Some(v) => serde_json::from_value(v).map_err(RpcError::invalid_params),
    }
}

fn to_value<T: serde::Serialize>(v: T) -> Result<Value, RpcError> {
    serde_json::to_value(v).map_err(RpcError::internal)
}

fn encode<T: serde::Serialize>(v: &T) -> Option<String> {
    serde_json::to_string(v).map_err(|e| log_error("SERVER", &format!("Serialize failed: {e}"))).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn call(server: &Server, msg: Value) -> Option<Value> {
        server.handle_line(&msg.to_string()).await.map(|s| serde_json::from_str(&s).unwrap())
    }

    #[tokio::test]
    async fn initialize_negotiates_version() {
        let s = Server::new(Config::default());
        let r = call(&s, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}))
            .await
            .unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2024-11-05");
        assert!(r["result"]["instructions"].as_str().unwrap().contains("adb_list_devices"));

        let r = call(&s, json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}))
            .await
            .unwrap();
        assert_eq!(r["result"]["protocolVersion"], SUPPORTED_PROTOCOL_VERSIONS[0]);
    }

    #[tokio::test]
    async fn notifications_get_no_response() {
        let s = Server::new(Config::default());
        assert!(call(&s, json!({"jsonrpc":"2.0","method":"notifications/initialized"})).await.is_none());
    }

    #[tokio::test]
    async fn errors_use_jsonrpc_codes() {
        let s = Server::new(Config::default());
        let r = call(&s, json!({"jsonrpc":"2.0","id":3,"method":"nope"})).await.unwrap();
        assert_eq!(r["error"]["code"], -32601);

        let r = call(&s, json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"adb_missing"}}))
            .await
            .unwrap();
        assert_eq!(r["error"]["code"], -32602);

        let r = s.handle_line("{not json").await.unwrap();
        assert!(r.contains("-32700"));
    }

    #[tokio::test]
    async fn bad_arguments_become_tool_errors() {
        let s = Server::new(Config::default());
        let r = call(&s, json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"adb_tap","arguments":{"x":1}}}))
            .await
            .unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("missing field `y`"));
    }

    #[tokio::test]
    async fn ping_and_batch() {
        let s = Server::new(Config::default());
        let r = call(&s, json!([
            {"jsonrpc":"2.0","id":1,"method":"ping"},
            {"jsonrpc":"2.0","method":"notifications/initialized"},
            {"jsonrpc":"2.0","id":2,"method":"tools/list"}
        ]))
        .await
        .unwrap();
        let arr = r.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert!(arr[1]["result"]["tools"].as_array().unwrap().len() >= 25);
    }
}
