use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

pub const DISPLAY_KEY_COUNT: usize = 6;
pub const SCENE_BUTTON_COUNT: usize = 3;
pub const ENCODER_COUNT: usize = 3;

/// Clockwise image rotation applied prior to JPEG encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rotation {
    Rot0,
    #[default]
    Rot90,
    Rot180,
    Rot270,
}

impl Rotation {
    pub fn degrees(self) -> u16 {
        match self {
            Rotation::Rot0 => 0,
            Rotation::Rot90 => 90,
            Rotation::Rot180 => 180,
            Rotation::Rot270 => 270,
        }
    }

    pub fn from_degrees(degrees: u16) -> Option<Self> {
        match degrees {
            0 => Some(Rotation::Rot0),
            90 => Some(Rotation::Rot90),
            180 => Some(Rotation::Rot180),
            270 => Some(Rotation::Rot270),
            _ => None,
        }
    }
}

impl Serialize for Rotation {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_u16(self.degrees())
    }
}

impl<'de> Deserialize<'de> for Rotation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let degrees = u16::deserialize(deserializer)?;
        Rotation::from_degrees(degrees).ok_or_else(|| {
            de::Error::invalid_value(
                de::Unexpected::Unsigned(u64::from(degrees)),
                &"one of 0, 90, 180, 270",
            )
        })
    }
}

/// How the physical scene buttons (`scene_0..2`) behave.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProfileSwitchMode {
    /// `scene_0` cycles through configured profiles; `scene_1` and `scene_2` publish as normal inputs.
    #[default]
    Cycle,
    /// `scene_0..2` switch directly to `profiles[0..2]`.
    Direct,
}

/// Declarative or base64 image state stored in the shadow buffer for a single LCD key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct KeyState {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub bg: Option<String>,
    #[serde(default)]
    pub fg: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub image_base64: Option<String>,
}

/// Events produced by a physical (or mock) deck device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HardwareEvent {
    KeyDown { key: u8 },
    KeyUp { key: u8 },
    SceneDown { scene: u8 },
    SceneUp { scene: u8 },
    EncoderTwist { encoder: u8, delta: i8 },
    EncoderDown { encoder: u8 },
    EncoderUp { encoder: u8 },
}

/// Inbound events received from the MQTT worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MqttInbound {
    SetKey {
        profile: String,
        key: u8,
        state: KeyState,
    },
    SetProfile {
        profile: String,
    },
    SetBrightness {
        percent: u8,
    },
    MqttConnected,
}

/// Outbound MQTT publish instruction emitted by the core router.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MqttPublish {
    pub topic: String,
    pub payload: Vec<u8>,
    pub retain: bool,
}

/// Command to render a key state and display it on the active hardware device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderCommand {
    pub key: u8,
    pub state: KeyState,
}

/// Side-effect instructions emitted by the pure core router.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreOutput {
    Publish(MqttPublish),
    Render(RenderCommand),
    SetBrightness(u8),
}
