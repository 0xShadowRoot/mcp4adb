//! Environment simulation: GPS, telephony, battery, locale.

use super::{Hints, RegistryBuilder, Target, Tool, ToolContext, ToolOutput, ToolSpec, Toolset};
use crate::adb::sh_quote;
use anyhow::{bail, Result};
use schemars::JsonSchema;
use serde::Deserialize;

pub fn register(r: &mut RegistryBuilder) {
    r.add(MockLocation)
        .add(SimulateSensor)
        .add(MockBiometric)
        .add(SimulateSms)
        .add(SimulateMms)
        .add(SimulateSmsDelivery)
        .add(SimulateCall)
        .add(SimulateCallState)
        .add(SimulateUssd)
        .add(SetBattery)
        .add(SetLocale);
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

// ---------------------------------------------------------------------------
// Sensors & biometrics (emulator console)
// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct SensorArgs {
    /// Emulator sensor name: acceleration, gyroscope, magnetic-field, orientation, temperature, proximity, light, pressure, humidity.
    sensor: String,
    /// Colon-separated values, e.g. `50` for light or `0:9.8:0` for acceleration.
    values: String,
}

pub struct SimulateSensor;
impl Tool for SimulateSensor {
    type Args = SensorArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_simulate_sensor",
        title: "Inject sensor values",
        description: "Set virtual sensor readings on the emulator (light, proximity, acceleration, ...). Emulator only.",
        toolset: Toolset::Simulation,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: SensorArgs) -> Result<ToolOutput> {
        if a.sensor.is_empty() || !a.sensor.chars().all(|c| c.is_ascii_lowercase() || c == '-') {
            bail!("Invalid sensor name '{}'", a.sensor);
        }
        if a.values.is_empty() || !a.values.chars().all(|c| c.is_ascii_digit() || ".:-".contains(c)) {
            bail!("Invalid sensor values '{}' (numbers separated by ':')", a.values);
        }
        ctx.device()?.emu(&["sensor", "set", &a.sensor, &a.values])?;
        Ok(ToolOutput::text(format!("Sensor {} set to {}.", a.sensor, a.values)))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct BiometricArgs {
    /// true = touch an enrolled finger (auth succeeds), false = touch an unknown finger (auth fails).
    #[serde(default = "yes")]
    success: bool,
    /// Fingerprint id enrolled in Settings (default 1).
    #[serde(default = "one")]
    finger_id: u32,
}

fn yes() -> bool {
    true
}
fn one() -> u32 {
    1
}

pub struct MockBiometric;
impl Tool for MockBiometric {
    type Args = BiometricArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_mock_biometric",
        title: "Simulate fingerprint",
        description: "Simulate a fingerprint touch on the emulator while a BiometricPrompt is showing. Enroll a fingerprint (using the same finger_id) in Settings first. Emulator only.",
        toolset: Toolset::Simulation,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: BiometricArgs) -> Result<ToolOutput> {
        // An id that was never enrolled is rejected by the framework -> failed auth.
        let id = if a.success { a.finger_id } else { 9999 };
        ctx.device()?.emu(&["finger", "touch", &id.to_string()])?;
        Ok(ToolOutput::text(format!(
            "Fingerprint touch sent (expected result: {}).",
            if a.success { "success" } else { "failure" }
        )))
    }
}

// ---------------------------------------------------------------------------
// Additional telephony
// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct MmsArgs {
    /// Sender phone number (default +15555215554).
    #[serde(default = "default_number")]
    sender: String,
    /// MMS subject line.
    #[serde(default = "default_subject")]
    subject: String,
}

fn default_subject() -> String {
    "MMS Test Subject".into()
}

pub struct SimulateMms;
impl Tool for SimulateMms {
    type Args = MmsArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_simulate_mms",
        title: "Simulate MMS broadcast",
        description: "Broadcast a synthetic incoming-MMS/data-SMS intent to exercise receivers. This is a protected broadcast: requires root (or a receiver that does not check the sender).",
        toolset: Toolset::Simulation,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: MmsArgs) -> Result<ToolOutput> {
        validate_phone(&a.sender)?;
        let out = ctx.device()?.shell(format!(
            "am broadcast -a android.intent.action.DATA_SMS_RECEIVED -d mms://localhost --es subject {} --es originating_address {}",
            sh_quote(&a.subject),
            sh_quote(&a.sender)
        ))?;
        protected_broadcast_result(out)
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct SmsDeliveryArgs {
    /// Recipient phone number the delivery report refers to.
    #[serde(default = "default_number")]
    recipient: String,
}

pub struct SimulateSmsDelivery;
impl Tool for SimulateSmsDelivery {
    type Args = SmsDeliveryArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_simulate_sms_delivery",
        title: "Simulate SMS delivery report",
        description: "Broadcast a synthetic SMS delivery intent to exercise delivery-report handling. Protected broadcast: requires root.",
        toolset: Toolset::Simulation,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: SmsDeliveryArgs) -> Result<ToolOutput> {
        validate_phone(&a.recipient)?;
        let out = ctx.device()?.shell(format!(
            "am broadcast -a android.provider.Telephony.SMS_DELIVER --es recipient {}",
            sh_quote(&a.recipient)
        ))?;
        protected_broadcast_result(out)
    }
}

fn protected_broadcast_result(out: String) -> Result<ToolOutput> {
    if out.contains("SecurityException") {
        bail!("Android rejected the protected broadcast (root required).\n{}", out.trim());
    }
    Ok(ToolOutput::text(out.trim().to_string()))
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "UPPERCASE")]
pub enum CallState {
    Ringing,
    Offhook,
    Idle,
    Hold,
    Busy,
}

#[derive(Deserialize, JsonSchema)]
pub struct CallStateArgs {
    /// Target telephony state.
    state: CallState,
    /// Phone number of the call (default +15555215554).
    #[serde(default = "default_number")]
    phone_number: String,
}

pub struct SimulateCallState;
impl Tool for SimulateCallState {
    type Args = CallStateArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_simulate_call_state",
        title: "Change call state",
        description: "Drive an emulated phone call through its lifecycle: RINGING (incoming), OFFHOOK (answer), HOLD, BUSY, IDLE (hang up). Emulator only.",
        toolset: Toolset::Simulation,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: CallStateArgs) -> Result<ToolOutput> {
        validate_phone(&a.phone_number)?;
        let verb = match a.state {
            CallState::Ringing => "call",
            CallState::Offhook => "accept",
            CallState::Idle => "cancel",
            CallState::Hold => "hold",
            CallState::Busy => "busy",
        };
        ctx.device()?.emu(&["gsm", verb, &a.phone_number])?;
        Ok(ToolOutput::text(format!("Call {} -> gsm {verb}.", a.phone_number)))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct UssdArgs {
    /// USSD / MMI code such as `*#06#` or `*123#`.
    ussd_code: String,
}

pub struct SimulateUssd;
impl Tool for SimulateUssd {
    type Args = UssdArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_simulate_ussd",
        title: "Dial USSD code",
        description: "Dial a USSD/MMI code through the dialer (e.g. *#06# for IMEI) to test USSD handling.",
        toolset: Toolset::Simulation,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: UssdArgs) -> Result<ToolOutput> {
        if a.ussd_code.is_empty() || !a.ussd_code.chars().all(|c| c.is_ascii_digit() || c == '*' || c == '#') {
            bail!("Invalid USSD code '{}' (digits, * and # only)", a.ussd_code);
        }
        let encoded = a.ussd_code.replace('#', "%23");
        let out = ctx
            .device()?
            .shell(format!("am start -a android.intent.action.CALL -d {}", sh_quote(&format!("tel:{encoded}"))))?;
        Ok(ToolOutput::text(format!("Dialed {}. {}", a.ussd_code, out.trim())))
    }
}
