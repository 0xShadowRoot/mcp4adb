//! Device discovery, observation (screenshot / UI tree) and raw shell.

use super::{Hints, NoArgs, RegistryBuilder, Target, Tool, ToolContext, ToolOutput, ToolSpec, Toolset};
use crate::adb;
use anyhow::{bail, Context, Result};
use base64::Engine;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub fn register(r: &mut RegistryBuilder) {
    r.add(ListDevices).add(DeviceInfo).add(Screenshot).add(UiDump).add(CurrentActivity).add(Shell);
}

// ---------------------------------------------------------------------------

pub struct ListDevices;
impl Tool for ListDevices {
    type Args = NoArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_list_devices",
        title: "List devices",
        description: "List connected Android devices and emulators with serial, state and model. Call this first; pass a serial to other tools when several devices are attached.",
        toolset: Toolset::Device,
        hints: Hints::READ_ONLY,
        target: Target::Host,
    };
    fn run(&self, ctx: &ToolContext, _: NoArgs) -> Result<ToolOutput> {
        let devices = adb::list_devices(ctx.config())?;
        let text = if devices.is_empty() {
            "No Android devices connected.".to_string()
        } else {
            devices
                .iter()
                .map(|d| {
                    format!(
                        "{}\t{}\t{}{}",
                        d.serial,
                        d.state,
                        d.model.as_deref().unwrap_or("-"),
                        if d.is_emulator { "\t(emulator)" } else { "" }
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        Ok(ToolOutput::text(text).with_structured(serde_json::json!({ "devices": devices })))
    }
}

// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct DeviceSummary {
    serial: String,
    manufacturer: String,
    model: String,
    android_version: String,
    sdk: String,
    abi: String,
    screen_size: String,
    density: String,
    battery_level: String,
}

pub struct DeviceInfo;
impl Tool for DeviceInfo {
    type Args = NoArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_device_info",
        title: "Device info",
        description: "Get model, Android version/SDK, CPU ABI, screen resolution, density and battery level. Use the resolution to compute tap/swipe coordinates.",
        toolset: Toolset::Device,
        hints: Hints::READ_ONLY,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, _: NoArgs) -> Result<ToolOutput> {
        let mut d = ctx.device()?;
        // One round-trip, newline separated.
        let raw = d.shell(
            "getprop ro.product.manufacturer; getprop ro.product.model; getprop ro.build.version.release; \
             getprop ro.build.version.sdk; getprop ro.product.cpu.abi; wm size; wm density; \
             dumpsys battery | grep -m1 level",
        )?;
        let lines: Vec<&str> = raw.lines().map(str::trim).collect();
        let get = |i: usize| lines.get(i).copied().unwrap_or("").to_string();
        let after_colon = |s: String| s.rsplit(':').next().unwrap_or("").trim().to_string();
        let summary = DeviceSummary {
            serial: d.serial.clone(),
            manufacturer: get(0),
            model: get(1),
            android_version: get(2),
            sdk: get(3),
            abi: get(4),
            // "Override size" (if any) appears last and wins.
            screen_size: lines.iter().rfind(|l| l.contains("size:")).map(|l| after_colon(l.to_string())).unwrap_or_default(),
            density: lines.iter().rfind(|l| l.contains("density:")).map(|l| after_colon(l.to_string())).unwrap_or_default(),
            battery_level: lines.iter().find(|l| l.starts_with("level")).map(|l| after_colon(l.to_string())).unwrap_or_default(),
        };
        let text = format!(
            "{} {} | Android {} (SDK {}) | {} | screen {} @ {}dpi | battery {}%",
            summary.manufacturer, summary.model, summary.android_version, summary.sdk, summary.abi,
            summary.screen_size, summary.density, summary.battery_level
        );
        Ok(ToolOutput::text(text).with_structured(summary))
    }
}

// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct ScreenshotArgs {
    /// Save the PNG to this host path instead of returning image data (saves context tokens).
    save_to: Option<String>,
}

pub struct Screenshot;
impl Tool for Screenshot {
    type Args = ScreenshotArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_screenshot",
        title: "Screenshot",
        description: "Capture the current screen as a PNG image (MCP image content) with its pixel dimensions. Prefer adb_ui_dump for locating elements; use this for visual verification.",
        toolset: Toolset::Device,
        hints: Hints::READ_ONLY,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: ScreenshotArgs) -> Result<ToolOutput> {
        let mut d = ctx.device()?;
        let png = d.exec_out("screencap -p")?;
        let (w, h) = png_dimensions(&png).with_context(|| {
            format!("Device did not return a PNG (got {} bytes): {}", png.len(), String::from_utf8_lossy(&png[..png.len().min(200)]))
        })?;
        let meta = serde_json::json!({ "width": w, "height": h, "bytes": png.len() });
        if let Some(path) = a.save_to {
            std::fs::write(&path, &png).with_context(|| format!("Cannot write {path}"))?;
            return Ok(ToolOutput::text(format!("Screenshot {w}x{h} saved to {path}")).with_structured(meta));
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        Ok(ToolOutput::text(format!("Screenshot {w}x{h} px (coordinates for adb_tap use this pixel space)."))
            .with_image(b64, "image/png")
            .with_structured(meta))
    }
}

pub fn png_dimensions(png: &[u8]) -> Option<(u32, u32)> {
    const SIG: &[u8] = b"\x89PNG\r\n\x1a\n";
    if png.len() < 24 || &png[..8] != SIG || &png[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(png[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(png[20..24].try_into().ok()?);
    Some((w, h))
}

// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct UiDumpArgs {
    /// Return the full uiautomator XML instead of the compact element list.
    #[serde(default)]
    raw: bool,
    /// Only include elements whose text, content-desc or resource-id contains this (case-insensitive).
    filter: Option<String>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct UiNode {
    pub text: String,
    pub resource_id: String,
    pub content_desc: String,
    pub class: String,
    pub clickable: bool,
    pub scrollable: bool,
    pub enabled: bool,
    pub bounds: [i32; 4],
    pub center: [i32; 2],
}

pub struct UiDump;
impl Tool for UiDump {
    type Args = UiDumpArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_ui_dump",
        title: "Dump UI hierarchy",
        description: "Dump the on-screen UI hierarchy via uiautomator. Returns a compact list of meaningful elements (text, resource-id, content-desc, clickable) with tap-ready center coordinates. Cheaper and more precise than a screenshot for finding what to tap.",
        toolset: Toolset::Device,
        hints: Hints::READ_ONLY,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: UiDumpArgs) -> Result<ToolOutput> {
        let mut d = ctx.device()?;
        let path = "/sdcard/mcp4adb_window.xml";
        let xml = d.shell(format!("uiautomator dump {path} >/dev/null 2>&1; cat {path}; rm -f {path}"))?;
        let start = xml.find("<?xml").or_else(|| xml.find("<hierarchy"));
        let Some(start) = start else {
            bail!("uiautomator dump failed (screen may be secure or animating): {}", xml.trim());
        };
        let xml = &xml[start..];
        if a.raw {
            return Ok(ToolOutput::text(xml.to_string()));
        }
        let needle = a.filter.map(|f| f.to_lowercase());
        let nodes: Vec<UiNode> = parse_ui_nodes(xml)
            .into_iter()
            .filter(|n| match &needle {
                None => true,
                Some(f) => [&n.text, &n.content_desc, &n.resource_id].iter().any(|s| s.to_lowercase().contains(f)),
            })
            .collect();
        let text = if nodes.is_empty() {
            "No matching interactive or labelled elements on screen.".to_string()
        } else {
            nodes
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let mut parts = vec![format!("[{i}] {}", n.class.rsplit('.').next().unwrap_or(&n.class))];
                    if !n.text.is_empty() { parts.push(format!("text=\"{}\"", n.text)); }
                    if !n.content_desc.is_empty() { parts.push(format!("desc=\"{}\"", n.content_desc)); }
                    if !n.resource_id.is_empty() { parts.push(format!("id={}", n.resource_id)); }
                    if n.clickable { parts.push("clickable".into()); }
                    if n.scrollable { parts.push("scrollable".into()); }
                    if !n.enabled { parts.push("disabled".into()); }
                    parts.push(format!("center=({},{})", n.center[0], n.center[1]));
                    parts.join(" ")
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        Ok(ToolOutput::text(text).with_structured(serde_json::json!({ "elements": nodes })))
    }
}

/// Minimal, dependency-free extraction of `<node .../>` attributes from a uiautomator dump.
pub fn parse_ui_nodes(xml: &str) -> Vec<UiNode> {
    xml.split("<node ")
        .skip(1)
        .filter_map(|chunk| {
            let tag = &chunk[..chunk.find('>').unwrap_or(chunk.len())];
            let attr = |k: &str| xml_attr(tag, k).unwrap_or_default();
            let flag = |k: &str| attr(k) == "true";
            let bounds = parse_bounds(&attr("bounds"))?;
            let node = UiNode {
                text: attr("text"),
                resource_id: attr("resource-id"),
                content_desc: attr("content-desc"),
                class: attr("class"),
                clickable: flag("clickable") || flag("long-clickable"),
                scrollable: flag("scrollable"),
                enabled: flag("enabled"),
                center: [(bounds[0] + bounds[2]) / 2, (bounds[1] + bounds[3]) / 2],
                bounds,
            };
            let meaningful = !node.text.is_empty()
                || !node.content_desc.is_empty()
                || node.clickable
                || node.scrollable
                || node.class.ends_with("EditText");
            meaningful.then_some(node)
        })
        .collect()
}

fn xml_attr(tag: &str, key: &str) -> Option<String> {
    let pat = format!(" {key}=\"");
    let padded = format!(" {tag}");
    let start = padded.find(&pat)? + pat.len();
    let end = padded[start..].find('"')? + start;
    Some(
        padded[start..end]
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&#10;", " ")
            .replace("&amp;", "&"),
    )
}

fn parse_bounds(s: &str) -> Option<[i32; 4]> {
    // "[x1,y1][x2,y2]"
    let nums: Vec<i32> = s
        .split(|c: char| !c.is_ascii_digit() && c != '-')
        .filter(|p| !p.is_empty())
        .filter_map(|p| p.parse().ok())
        .collect();
    (nums.len() == 4).then(|| [nums[0], nums[1], nums[2], nums[3]])
}

// ---------------------------------------------------------------------------

pub struct CurrentActivity;
impl Tool for CurrentActivity {
    type Args = NoArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_current_activity",
        title: "Foreground activity",
        description: "Return the package and activity currently in the foreground (resumed). Useful to verify navigation succeeded.",
        toolset: Toolset::Device,
        hints: Hints::READ_ONLY,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, _: NoArgs) -> Result<ToolOutput> {
        let mut d = ctx.device()?;
        let out = d.shell("dumpsys activity activities | grep -E 'mResumedActivity|topResumedActivity|ResumedActivity:' | head -n 3")?;
        let component = out
            .split_whitespace()
            .find(|tok| tok.contains('/') && tok.contains('.'))
            .map(|s| s.trim_end_matches('}').to_string());
        match component {
            Some(c) => {
                let (pkg, act) = c.split_once('/').unwrap_or((&c, ""));
                Ok(ToolOutput::text(c.clone())
                    .with_structured(serde_json::json!({ "package": pkg, "activity": act, "component": c })))
            }
            None => Ok(ToolOutput::text(format!("Could not determine foreground activity. Raw:\n{}", out.trim()))),
        }
    }
}

// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct ShellArgs {
    /// Shell command to run on the device, e.g. `getprop ro.build.version.sdk`.
    command: String,
}

pub struct Shell;
impl Tool for Shell {
    type Args = ShellArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_shell",
        title: "Run shell command",
        description: "Run an arbitrary shell command on the device and return its output. Escape hatch for anything not covered by a dedicated tool; prefer dedicated tools when available.",
        toolset: Toolset::Device,
        hints: Hints::DESTRUCTIVE,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: ShellArgs) -> Result<ToolOutput> {
        if a.command.trim().is_empty() {
            bail!("`command` must not be empty");
        }
        let out = ctx.device()?.shell(&a.command)?;
        Ok(ToolOutput::text(if out.is_empty() { "(no output)".to_string() } else { out }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ui_nodes() {
        let xml = r#"<?xml version='1.0'?><hierarchy rotation="0">
          <node index="0" text="" resource-id="" class="android.widget.FrameLayout" clickable="false" enabled="true" bounds="[0,0][1080,2400]">
            <node index="1" text="Sign in &amp; go" resource-id="com.x:id/login" class="android.widget.Button" content-desc="" clickable="true" enabled="true" scrollable="false" bounds="[100,200][300,260]" />
            <node index="2" text="" resource-id="com.x:id/email" class="android.widget.EditText" clickable="false" enabled="true" bounds="[0,10][1080,110]" />
          </node></hierarchy>"#;
        let nodes = parse_ui_nodes(xml);
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].text, "Sign in & go");
        assert_eq!(nodes[0].center, [200, 230]);
        assert!(nodes[0].clickable);
        assert_eq!(nodes[1].resource_id, "com.x:id/email");
    }

    #[test]
    fn reads_png_dimensions() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&1080u32.to_be_bytes());
        png.extend_from_slice(&2400u32.to_be_bytes());
        assert_eq!(png_dimensions(&png), Some((1080, 2400)));
        assert_eq!(png_dimensions(b"error: no devices"), None);
    }
}
