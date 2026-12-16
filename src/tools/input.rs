//! Touch and keyboard input simulation.

use super::{Hints, RegistryBuilder, Target, Tool, ToolContext, ToolOutput, ToolSpec, Toolset};
use crate::adb::sh_quote;
use anyhow::{bail, Result};
use schemars::JsonSchema;
use serde::Deserialize;

pub fn register(r: &mut RegistryBuilder) {
    r.add(Tap).add(Swipe).add(Text).add(KeyEvent);
}

#[derive(Deserialize, JsonSchema)]
pub struct TapArgs {
    /// X coordinate in screen pixels (see adb_ui_dump centers or adb_device_info resolution).
    x: u32,
    /// Y coordinate in screen pixels.
    y: u32,
    /// Hold duration in ms to perform a long-press instead of a tap.
    long_press_ms: Option<u32>,
}

pub struct Tap;
impl Tool for Tap {
    type Args = TapArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_tap",
        title: "Tap",
        description: "Tap (or long-press) the screen at pixel coordinates (x, y).",
        toolset: Toolset::Input,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: TapArgs) -> Result<ToolOutput> {
        let mut d = ctx.device()?;
        let cmd = match a.long_press_ms {
            Some(ms) => format!("input swipe {x} {y} {x} {y} {ms}", x = a.x, y = a.y),
            None => format!("input tap {} {}", a.x, a.y),
        };
        let out = d.shell(cmd)?;
        Ok(ToolOutput::text(format!("Tapped ({}, {}). {}", a.x, a.y, out.trim())))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct SwipeArgs {
    /// Start X in pixels.
    x1: u32,
    /// Start Y in pixels.
    y1: u32,
    /// End X in pixels.
    x2: u32,
    /// End Y in pixels.
    y2: u32,
    /// Gesture duration in milliseconds (default 300). Longer = slower scroll.
    #[serde(default = "default_swipe_ms")]
    duration_ms: u32,
}

fn default_swipe_ms() -> u32 {
    300
}

pub struct Swipe;
impl Tool for Swipe {
    type Args = SwipeArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_swipe",
        title: "Swipe",
        description: "Swipe from (x1, y1) to (x2, y2). To scroll content down, swipe upwards (y1 > y2).",
        toolset: Toolset::Input,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: SwipeArgs) -> Result<ToolOutput> {
        let out = ctx
            .device()?
            .shell(format!("input swipe {} {} {} {} {}", a.x1, a.y1, a.x2, a.y2, a.duration_ms))?;
        Ok(ToolOutput::text(format!(
            "Swiped ({}, {}) -> ({}, {}) in {}ms. {}",
            a.x1, a.y1, a.x2, a.y2, a.duration_ms, out.trim()
        )))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct TextArgs {
    /// Text to type into the focused field (ASCII; tap the field first).
    text: String,
    /// Press Enter after typing (submit forms / search).
    #[serde(default)]
    submit: bool,
}

pub struct Text;
impl Tool for Text {
    type Args = TextArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_text",
        title: "Type text",
        description: "Type text into the currently focused input field, optionally pressing Enter afterwards.",
        toolset: Toolset::Input,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: TextArgs) -> Result<ToolOutput> {
        if a.text.is_empty() {
            bail!("`text` must not be empty");
        }
        let mut d = ctx.device()?;
        // `input text` treats %s as space; the whole arg is shell-quoted against injection.
        let encoded = a.text.replace(' ', "%s");
        let mut out = d.shell(format!("input text {}", sh_quote(&encoded)))?;
        if a.submit {
            out.push_str(&d.shell("input keyevent KEYCODE_ENTER")?);
        }
        Ok(ToolOutput::text(format!(
            "Typed {} characters{}. {}",
            a.text.chars().count(),
            if a.submit { " and pressed Enter" } else { "" },
            out.trim()
        )))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct KeyEventArgs {
    /// Key name or code: BACK, HOME, ENTER, APP_SWITCH, POWER, VOLUME_UP, DEL, TAB, DPAD_DOWN, or KEYCODE_* / numeric code.
    #[serde(alias = "key_code", deserialize_with = "string_or_number")]
    key: String,
    /// Send as a long press.
    #[serde(default)]
    long_press: bool,
}

pub struct KeyEvent;
impl Tool for KeyEvent {
    type Args = KeyEventArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_keyevent",
        title: "Press key",
        description: "Send a hardware/system key event such as BACK, HOME, ENTER or APP_SWITCH.",
        toolset: Toolset::Input,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: KeyEventArgs) -> Result<ToolOutput> {
        let key = normalize_keycode(&a.key)?;
        let flag = if a.long_press { "--longpress " } else { "" };
        let out = ctx.device()?.shell(format!("input keyevent {flag}{key}"))?;
        Ok(ToolOutput::text(format!("Sent {key}. {}", out.trim())))
    }
}

/// Accepts `"BACK"` as well as `4` (legacy `key_code` integer callers).
fn string_or_number<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) => Ok(s),
        serde_json::Value::Number(n) => Ok(n.to_string()),
        other => Err(serde::de::Error::custom(format!("expected key name or code, got {other}"))),
    }
}

pub fn normalize_keycode(key: &str) -> Result<String> {
    let k = key.trim().to_ascii_uppercase();
    if k.is_empty() || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        bail!("Invalid key '{key}'");
    }
    if k.chars().all(|c| c.is_ascii_digit()) || k.starts_with("KEYCODE_") {
        Ok(k)
    } else {
        Ok(format!("KEYCODE_{k}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keycodes() {
        assert_eq!(normalize_keycode("back").unwrap(), "KEYCODE_BACK");
        assert_eq!(normalize_keycode("KEYCODE_HOME").unwrap(), "KEYCODE_HOME");
        assert_eq!(normalize_keycode("66").unwrap(), "66");
        assert!(normalize_keycode("HOME; reboot").is_err());
    }
}
