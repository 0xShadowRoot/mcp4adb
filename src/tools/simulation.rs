//! Environment simulation: GPS, telephony, battery, locale.

use super::{Hints, RegistryBuilder, Target, Tool, ToolContext, ToolOutput, ToolSpec, Toolset};
use crate::adb::sh_quote;
use anyhow::{bail, Result};
use schemars::JsonSchema;
use serde::Deserialize;

pub fn register(r: &mut RegistryBuilder) {
    r.add(MockLocation).add(SimulateSms).add(SimulateCall).add(SetBattery).add(SetLocale);
}

#[derive(Deserialize, JsonSchema)]
pub struct LocationArgs {
    /// Latitude in decimal degrees (-90..90).
    latitude: f64,
    /// Longitude in decimal degrees (-180..180).
    longitude: f64,
}

pub struct MockLocation;
impl Tool for MockLocation {
    type Args = LocationArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_mock_location",
        title: "Mock GPS location",
        description: "Set the emulator's GPS position (emulator only, via `adb emu geo fix`).",
        toolset: Toolset::Simulation,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: LocationArgs) -> Result<ToolOutput> {
        if !(-90.0..=90.0).contains(&a.latitude) || !(-180.0..=180.0).contains(&a.longitude) {
            bail!("Coordinates out of range: ({}, {})", a.latitude, a.longitude);
        }
        // geo fix takes longitude first.
        ctx.device()?.emu(&["geo", "fix", &a.longitude.to_string(), &a.latitude.to_string()])?;
        Ok(ToolOutput::text(format!("GPS set to lat {}, lon {}.", a.latitude, a.longitude)))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct SmsArgs {
    /// Message body.
    message: String,
    /// Sender phone number (default +15555215554).
    #[serde(default = "default_number")]
    sender: String,
}

fn default_number() -> String {
    "+15555215554".into()
}

fn validate_phone(n: &str) -> Result<()> {
    if n.is_empty() || !n.chars().all(|c| c.is_ascii_digit() || c == '+') {
        bail!("Invalid phone number '{n}' (digits and leading + only)");
    }
    Ok(())
}

pub struct SimulateSms;
impl Tool for SimulateSms {
    type Args = SmsArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_simulate_sms",
        title: "Simulate incoming SMS",
        description: "Deliver an incoming SMS to the emulator (emulator only). Useful for OTP / verification flows.",
        toolset: Toolset::Simulation,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: SmsArgs) -> Result<ToolOutput> {
        validate_phone(&a.sender)?;
        ctx.device()?.emu(&["sms", "send", &a.sender, &a.message])?;
        Ok(ToolOutput::text(format!("SMS from {} delivered.", a.sender)))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct CallArgs {
    /// Caller phone number (default +15555215554).
    #[serde(default = "default_number")]
    phone_number: String,
}

pub struct SimulateCall;
impl Tool for SimulateCall {
    type Args = CallArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_simulate_call",
        title: "Simulate incoming call",
        description: "Trigger an incoming phone call on the emulator (emulator only). End it with adb_keyevent ENDCALL.",
        toolset: Toolset::Simulation,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: CallArgs) -> Result<ToolOutput> {
        validate_phone(&a.phone_number)?;
        ctx.device()?.emu(&["gsm", "call", &a.phone_number])?;
        Ok(ToolOutput::text(format!("Incoming call from {} started.", a.phone_number)))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct BatteryArgs {
    /// Battery percentage 0-100.
    level: Option<u8>,
    /// true = charging, false = discharging/unplugged.
    charging: Option<bool>,
    /// Restore real battery reporting (ignores other fields).
    #[serde(default)]
    reset: bool,
}

pub struct SetBattery;
impl Tool for SetBattery {
    type Args = BatteryArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_set_battery",
        title: "Override battery state",
        description: "Fake the battery level and/or charging state (works on emulators and most devices), or reset to real values.",
        toolset: Toolset::Simulation,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: BatteryArgs) -> Result<ToolOutput> {
        let mut d = ctx.device()?;
        if a.reset {
            d.shell("dumpsys battery reset")?;
            return Ok(ToolOutput::text("Battery reporting reset to real values."));
        }
        if a.level.is_none() && a.charging.is_none() {
            bail!("Provide `level`, `charging`, or `reset: true`.");
        }
        if let Some(level) = a.level {
            if level > 100 {
                bail!("level must be 0-100");
            }
            d.shell(format!("dumpsys battery set level {level}"))?;
        }
        if let Some(charging) = a.charging {
            if charging {
                d.shell("dumpsys battery set ac 1; dumpsys battery set status 2")?;
            } else {
                d.shell("dumpsys battery unplug; dumpsys battery set status 3")?;
            }
        }
        Ok(ToolOutput::text(format!("Battery overridden: level={:?}, charging={:?}.", a.level, a.charging)))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct LocaleArgs {
    /// BCP-47 locale tag, e.g. `es-ES`, `ja-JP`, `ar-EG`.
    locale: String,
}

pub struct SetLocale;
impl Tool for SetLocale {
    type Args = LocaleArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_set_locale",
        title: "Change system locale",
        description: "Change the system locale and soft-restart the Android runtime to apply it. Requires a rooted/userdebug device or emulator image; the device UI restarts.",
        toolset: Toolset::Simulation,
        hints: Hints::DESTRUCTIVE,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: LocaleArgs) -> Result<ToolOutput> {
        let tag = a.locale.replace('_', "-");
        if tag.is_empty() || !tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            bail!("Invalid locale '{}'", a.locale);
        }
        let mut d = ctx.device()?;
        let out = d.shell(format!(
            "setprop persist.sys.locale {q} && setprop ctl.restart zygote",
            q = sh_quote(&tag)
        ))?;
        if out.contains("Failed") || out.contains("denied") {
            bail!("Could not change locale (root required): {}", out.trim());
        }
        Ok(ToolOutput::text(format!("Locale set to {tag}; runtime restarting (wait ~10-30s before the next action).")))
    }
}
