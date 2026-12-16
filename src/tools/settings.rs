//! Device configuration: clock, display, theme, debug overlays, connectivity.

use super::{Hints, RegistryBuilder, Target, Tool, ToolContext, ToolOutput, ToolSpec, Toolset};
use crate::adb::sh_quote;
use anyhow::{bail, Result};
use schemars::JsonSchema;
use serde::Deserialize;

pub fn register(r: &mut RegistryBuilder) {
    r.add(SetTime)
        .add(ToggleAutoTime)
        .add(SetDisplaySize)
        .add(SetDisplayDensity)
        .add(SetDarkMode)
        .add(ToggleLayoutBounds)
        .add(ToggleConnectivity);
}

#[derive(Deserialize, JsonSchema)]
pub struct EnabledArgs {
    /// true to enable, false to disable.
    enabled: bool,
}

// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct SetTimeArgs {
    /// New clock value in toybox `date` format MMDDhhmm[[CC]YY][.ss], e.g. `123123592026.00`. Requires root.
    datetime: Option<String>,
    /// IANA timezone, e.g. `Asia/Kolkata`, `America/New_York`.
    timezone: Option<String>,
}

pub struct SetTime;
impl Tool for SetTime {
    type Args = SetTimeArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_set_time",
        title: "Set clock / timezone",
        description: "Change the device clock (root) and/or timezone to test time-dependent logic, expiry and scheduling. Disable auto time first with adb_toggle_auto_time.",
        toolset: Toolset::Settings,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: SetTimeArgs) -> Result<ToolOutput> {
        if a.datetime.is_none() && a.timezone.is_none() {
            bail!("Provide `datetime` and/or `timezone`.");
        }
        let mut d = ctx.device()?;
        let mut report = Vec::new();
        if let Some(tz) = &a.timezone {
            if !tz.chars().all(|c| c.is_ascii_alphanumeric() || "_/+-".contains(c)) {
                bail!("Invalid timezone '{tz}'");
            }
            let out = d.shell(format!("setprop persist.sys.timezone {} 2>&1", sh_quote(tz)))?;
            if out.contains("Failed") || out.contains("denied") {
                bail!("Setting the timezone failed (root may be required): {}", out.trim());
            }
            report.push(format!("Timezone -> {tz}. {}", out.trim()));
        }
        if let Some(dt) = &a.datetime {
            if dt.is_empty() || !dt.chars().all(|c| c.is_ascii_digit() || c == '.') {
                bail!("Invalid datetime '{dt}' (expected MMDDhhmm[[CC]YY][.ss])");
            }
            let out = d.shell_trim(format!("date {dt} 2>&1"))?;
            if out.contains("Operation not permitted") || out.contains("bad date") {
                bail!("Setting the clock failed (root required, check format): {out}");
            }
            report.push(format!("Clock -> {out}"));
        }
        Ok(ToolOutput::text(report.join("\n")))
    }
}

pub struct ToggleAutoTime;
impl Tool for ToggleAutoTime {
    type Args = EnabledArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_toggle_auto_time",
        title: "Toggle automatic time",
        description: "Enable or disable network-provided automatic date/time and timezone.",
        toolset: Toolset::Settings,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: EnabledArgs) -> Result<ToolOutput> {
        let v = u8::from(a.enabled);
        ctx.device()?
            .shell(format!("settings put global auto_time {v}; settings put global auto_time_zone {v}"))?;
        Ok(ToolOutput::text(format!("Automatic time {}.", if a.enabled { "enabled" } else { "disabled" })))
    }
}

// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct DisplaySizeArgs {
    /// Width in pixels. Omit width and height to reset to the physical size.
    width: Option<u32>,
    /// Height in pixels.
    height: Option<u32>,
}

pub struct SetDisplaySize;
impl Tool for SetDisplaySize {
    type Args = DisplaySizeArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_set_display_size",
        title: "Override screen resolution",
        description: "Override the screen resolution (wm size) to test other form factors, or reset it when width/height are omitted.",
        toolset: Toolset::Settings,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: DisplaySizeArgs) -> Result<ToolOutput> {
        let cmd = match (a.width, a.height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => format!("wm size {w}x{h}"),
            (None, None) => "wm size reset".to_string(),
            _ => bail!("Provide both width and height (>0), or neither to reset."),
        };
        let out = ctx.device()?.shell(&cmd)?;
        Ok(ToolOutput::text(format!("`{cmd}` applied. {}", out.trim())))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct DensityArgs {
    /// Density in dpi (e.g. 320, 420, 560). Omit to reset.
    density: Option<u32>,
}

pub struct SetDisplayDensity;
impl Tool for SetDisplayDensity {
    type Args = DensityArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_set_display_density",
        title: "Override screen density",
        description: "Override the display density (wm density) to test layout scaling, or reset it when omitted.",
        toolset: Toolset::Settings,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: DensityArgs) -> Result<ToolOutput> {
        let cmd = match a.density {
            Some(0) => bail!("density must be > 0"),
            Some(dpi) => format!("wm density {dpi}"),
            None => "wm density reset".to_string(),
        };
        let out = ctx.device()?.shell(&cmd)?;
        Ok(ToolOutput::text(format!("`{cmd}` applied. {}", out.trim())))
    }
}

pub struct SetDarkMode;
impl Tool for SetDarkMode {
    type Args = EnabledArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_set_dark_mode",
        title: "Toggle dark mode",
        description: "Switch the system UI theme between dark and light mode.",
        toolset: Toolset::Settings,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: EnabledArgs) -> Result<ToolOutput> {
        let mode = if a.enabled { "yes" } else { "no" };
        let out = ctx.device()?.shell(format!("cmd uimode night {mode}"))?;
        Ok(ToolOutput::text(format!("Dark mode {}. {}", if a.enabled { "on" } else { "off" }, out.trim())))
    }
}

pub struct ToggleLayoutBounds;
impl Tool for ToggleLayoutBounds {
    type Args = EnabledArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_toggle_layout_bounds",
        title: "Toggle layout bounds",
        description: "Show or hide the developer 'layout bounds' overlay (view outlines, margins) for UI debugging.",
        toolset: Toolset::Settings,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: EnabledArgs) -> Result<ToolOutput> {
        // SYSPROPS_TRANSACTION (1599295570) makes running apps pick up the new property.
        ctx.device()?.shell(format!(
            "setprop debug.layout {}; service call activity 1599295570 >/dev/null",
            a.enabled
        ))?;
        Ok(ToolOutput::text(format!("Layout bounds {}.", if a.enabled { "shown" } else { "hidden" })))
    }
}

// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct ConnectivityArgs {
    /// Turn Wi-Fi on/off.
    wifi: Option<bool>,
    /// Turn mobile data on/off.
    mobile_data: Option<bool>,
    /// Turn airplane mode on/off.
    airplane_mode: Option<bool>,
}

pub struct ToggleConnectivity;
impl Tool for ToggleConnectivity {
    type Args = ConnectivityArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_toggle_connectivity",
        title: "Toggle connectivity",
        description: "Turn Wi-Fi, mobile data and/or airplane mode on or off to test offline and flaky-network behaviour. Only the provided fields change.",
        toolset: Toolset::Settings,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: ConnectivityArgs) -> Result<ToolOutput> {
        if a.wifi.is_none() && a.mobile_data.is_none() && a.airplane_mode.is_none() {
            bail!("Provide at least one of `wifi`, `mobile_data`, `airplane_mode`.");
        }
        let onoff = |b: bool| if b { "enable" } else { "disable" };
        let mut d = ctx.device()?;
        let mut report = Vec::new();
        if let Some(on) = a.airplane_mode {
            // `cmd connectivity` (Android 11+) with a settings+broadcast fallback for older releases.
            d.shell(format!(
                "cmd connectivity airplane-mode {} 2>/dev/null || {{ settings put global airplane_mode_on {}; am broadcast -a android.intent.action.AIRPLANE_MODE --ez state {on} >/dev/null; }}",
                onoff(on),
                u8::from(on)
            ))?;
            report.push(format!("airplane_mode={on}"));
        }
        if let Some(on) = a.wifi {
            d.shell(format!("svc wifi {}", onoff(on)))?;
            report.push(format!("wifi={on}"));
        }
        if let Some(on) = a.mobile_data {
            d.shell(format!("svc data {}", onoff(on)))?;
            report.push(format!("mobile_data={on}"));
        }
        Ok(ToolOutput::text(format!("Connectivity updated: {}", report.join(", "))))
    }
}
