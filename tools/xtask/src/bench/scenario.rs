use std::{fs, path::Path};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct Scenario {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(rename = "step")]
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Step {
    WaitIdle,
    Sleep {
        ms: u64,
    },
    Status,
    AssertScreen {
        screen: String,
    },
    Screenshot {
        name: String,
    },
    UiTree {
        #[serde(default)]
        save: Option<String>,
    },
    Button {
        button: ScenarioButton,
        #[serde(default = "default_repeat")]
        repeat: u32,
        #[serde(default = "default_true")]
        wait_idle: bool,
    },
    Tap {
        x: i32,
        y: i32,
        #[serde(default = "default_repeat")]
        repeat: u32,
        #[serde(default = "default_true")]
        wait_idle: bool,
    },
    TapId {
        id: String,
        #[serde(default = "default_repeat")]
        repeat: u32,
        #[serde(default = "default_true")]
        wait_idle: bool,
    },
    TapText {
        text: String,
        #[serde(default = "default_repeat")]
        repeat: u32,
        #[serde(default = "default_true")]
        wait_idle: bool,
    },
    LongPress {
        x: i32,
        y: i32,
        #[serde(default = "default_true")]
        wait_idle: bool,
    },
    Drag {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        #[serde(default = "default_drag_steps")]
        steps: u32,
        #[serde(default = "default_true")]
        wait_idle: bool,
    },
    TraceMark {
        label: String,
    },
    TraceFlush,
    TraceReset,
    Reboot {
        #[serde(default)]
        wait_boot_ms: Option<u64>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScenarioButton {
    Left,
    Right,
    Home,
    PowerShort,
    PowerLong,
}

impl ScenarioButton {
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Home => "home",
            Self::PowerShort => "power-short",
            Self::PowerLong => "power-long",
        }
    }
}

const fn default_repeat() -> u32 {
    1
}

const fn default_drag_steps() -> u32 {
    4
}

const fn default_true() -> bool {
    true
}

impl Scenario {
    pub fn load(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path)
            .with_context(|| format!("failed to read scenario {}", path.display()))?;
        Self::parse(&content)
            .with_context(|| format!("failed to parse scenario {}", path.display()))
    }

    pub fn parse(source: &str) -> Result<Self> {
        let scenario: Self = toml::from_str(source)?;
        if scenario.name.trim().is_empty() {
            bail!("scenario `name` must not be empty");
        }
        if scenario.steps.is_empty() {
            bail!("scenario must contain at least one `[[step]]`");
        }
        Ok(scenario)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_scenario_toml() {
        let src = r#"
name = "sample"
description = "demo run"

[[step]]
action = "wait_idle"

[[step]]
action = "screenshot"
name = "boot.png"

[[step]]
action = "trace_mark"
label = "open_settings"

[[step]]
action = "tap_text"
text = "Settings"

[[step]]
action = "assert_screen"
screen = "settings"

[[step]]
action = "button"
button = "right"
repeat = 3
wait_idle = true
"#;

        let scenario = Scenario::parse(src).unwrap();
        assert_eq!(scenario.name, "sample");
        assert_eq!(scenario.steps.len(), 6);
        assert!(matches!(
            scenario.steps[5],
            Step::Button {
                button: ScenarioButton::Right,
                repeat: 3,
                wait_idle: true,
            }
        ));
    }

    #[test]
    fn parses_bundled_settings_roundtrip_scenario() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("scenarios/settings_roundtrip.toml");
        let scenario = Scenario::load(&path).unwrap();
        assert_eq!(scenario.name, "settings_roundtrip");
        assert!(!scenario.steps.is_empty());
    }
}
