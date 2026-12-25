use serde::Deserialize;
use thiserror::Error;

use crate::types::{DISPLAY_KEY_COUNT, KeyState, MqttInbound};

#[derive(Debug, Error)]
pub enum TopicParseError {
    #[error("invalid key index '{0}'")]
    InvalidKeyIndex(String),
    #[error("invalid JSON payload on '{topic}': {source}")]
    InvalidJson {
        topic: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid profile payload on '{topic}': {reason}")]
    InvalidProfile { topic: String, reason: String },
    #[error("invalid brightness payload on '{topic}': {reason}")]
    InvalidBrightness { topic: String, reason: String },
}

pub fn status_topic(device_id: &str) -> String {
    format!("deck/_system/{device_id}/status")
}

pub fn profile_state_topic(device_id: &str) -> String {
    format!("deck/_system/{device_id}/profile/state")
}

pub fn brightness_state_topic(device_id: &str) -> String {
    format!("deck/_system/{device_id}/brightness/state")
}

pub fn key_set_filter(device_id: &str) -> String {
    format!("deck/+/{device_id}/key/+/set")
}

pub fn system_set_filter(device_id: &str) -> String {
    format!("deck/_system/{device_id}/+/set")
}

pub fn key_event_topic(profile: &str, device_id: &str, key: u8) -> String {
    format!("deck/{profile}/{device_id}/key/{key}/event")
}

pub fn scene_event_topic(profile: &str, device_id: &str, scene: u8) -> String {
    format!("deck/{profile}/{device_id}/scene/{scene}/event")
}

pub fn encoder_event_topic(profile: &str, device_id: &str, encoder: u8) -> String {
    format!("deck/{profile}/{device_id}/encoder/{encoder}/event")
}

#[derive(Deserialize)]
struct ProfilePayload {
    profile: String,
}

#[derive(Deserialize)]
struct BrightnessPayload {
    brightness: u8,
}

pub fn parse_inbound(
    device_id: &str,
    topic: &str,
    payload: &[u8],
) -> Result<Option<MqttInbound>, TopicParseError> {
    let parts: Vec<&str> = topic.split('/').collect();

    match parts.as_slice() {
        ["deck", "_system", dev, "profile", "set"] if *dev == device_id => {
            let profile = parse_profile_payload(topic, payload)?;
            Ok(Some(MqttInbound::SetProfile { profile }))
        }
        ["deck", "_system", dev, "brightness", "set"] if *dev == device_id => {
            let percent = parse_brightness_payload(topic, payload)?;
            Ok(Some(MqttInbound::SetBrightness { percent }))
        }
        ["deck", profile, dev, "key", key_str, "set"]
            if *dev == device_id && *profile != "_system" =>
        {
            let key: u8 = key_str
                .parse()
                .map_err(|_| TopicParseError::InvalidKeyIndex((*key_str).to_string()))?;
            if usize::from(key) >= DISPLAY_KEY_COUNT {
                return Err(TopicParseError::InvalidKeyIndex((*key_str).to_string()));
            }
            let state = if payload.iter().all(|b| b.is_ascii_whitespace()) {
                KeyState::default()
            } else {
                serde_json::from_slice::<KeyState>(payload).map_err(|source| {
                    TopicParseError::InvalidJson {
                        topic: topic.to_string(),
                        source,
                    }
                })?
            };
            Ok(Some(MqttInbound::SetKey {
                profile: (*profile).to_string(),
                key,
                state,
            }))
        }
        _ => Ok(None),
    }
}

fn parse_profile_payload(topic: &str, payload: &[u8]) -> Result<String, TopicParseError> {
    let text = std::str::from_utf8(payload)
        .map_err(|_| TopicParseError::InvalidProfile {
            topic: topic.to_string(),
            reason: "payload is not valid UTF-8".to_string(),
        })?
        .trim();

    if text.is_empty() {
        return Err(TopicParseError::InvalidProfile {
            topic: topic.to_string(),
            reason: "empty profile name".to_string(),
        });
    }

    if text.starts_with('{') {
        let parsed: ProfilePayload =
            serde_json::from_str(text).map_err(|source| TopicParseError::InvalidJson {
                topic: topic.to_string(),
                source,
            })?;
        let name = parsed.profile.trim();
        if name.is_empty() {
            return Err(TopicParseError::InvalidProfile {
                topic: topic.to_string(),
                reason: "empty profile name".to_string(),
            });
        }
        Ok(name.to_string())
    } else {
        Ok(text.to_string())
    }
}

fn parse_brightness_payload(topic: &str, payload: &[u8]) -> Result<u8, TopicParseError> {
    let text = std::str::from_utf8(payload)
        .map_err(|_| TopicParseError::InvalidBrightness {
            topic: topic.to_string(),
            reason: "payload is not valid UTF-8".to_string(),
        })?
        .trim();

    if text.starts_with('{') {
        let parsed: BrightnessPayload =
            serde_json::from_str(text).map_err(|source| TopicParseError::InvalidJson {
                topic: topic.to_string(),
                source,
            })?;
        Ok(parsed.brightness)
    } else {
        text.parse::<u8>()
            .map_err(|_| TopicParseError::InvalidBrightness {
                topic: topic.to_string(),
                reason: format!("expected integer 0..=100, got '{text}'"),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_key_set_json_and_empty_clear() {
        let msg = parse_inbound(
            "s6",
            "deck/work/s6/key/3/set",
            br##"{"label":"BUILD","bg":"#112233","fg":"#ffffff"}"##,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            msg,
            MqttInbound::SetKey {
                profile: "work".to_string(),
                key: 3,
                state: KeyState {
                    label: Some("BUILD".to_string()),
                    bg: Some("#112233".to_string()),
                    fg: Some("#ffffff".to_string()),
                    icon: None,
                    image_base64: None,
                },
            }
        );

        let clear = parse_inbound("s6", "deck/work/s6/key/0/set", b"   ")
            .unwrap()
            .unwrap();
        assert_eq!(
            clear,
            MqttInbound::SetKey {
                profile: "work".to_string(),
                key: 0,
                state: KeyState::default(),
            }
        );
    }

    #[test]
    fn parses_profile_and_brightness_plain_and_json() {
        assert_eq!(
            parse_inbound("s6", "deck/_system/s6/profile/set", b" obs ")
                .unwrap()
                .unwrap(),
            MqttInbound::SetProfile {
                profile: "obs".to_string(),
            }
        );
        assert_eq!(
            parse_inbound("s6", "deck/_system/s6/profile/set", br#"{"profile":"media"}"#)
                .unwrap()
                .unwrap(),
            MqttInbound::SetProfile {
                profile: "media".to_string(),
            }
        );
        assert_eq!(
            parse_inbound("s6", "deck/_system/s6/brightness/set", b"75")
                .unwrap()
                .unwrap(),
            MqttInbound::SetBrightness { percent: 75 }
        );
        assert_eq!(
            parse_inbound(
                "s6",
                "deck/_system/s6/brightness/set",
                br#"{"brightness":42}"#
            )
            .unwrap()
            .unwrap(),
            MqttInbound::SetBrightness { percent: 42 }
        );
    }

    #[test]
    fn ignores_unrelated_and_rejects_invalid() {
        assert_eq!(
            parse_inbound("s6", "deck/work/other/key/0/set", b"{}").unwrap(),
            None
        );
        assert_eq!(
            parse_inbound("s6", "deck/_system/s6/key/0/set", b"{}").unwrap(),
            None
        );
        assert_eq!(
            parse_inbound("s6", "deck/work/s6/key/0/event", b"{}").unwrap(),
            None
        );
        assert!(parse_inbound("s6", "deck/work/s6/key/6/set", b"{}").is_err());
        assert!(parse_inbound("s6", "deck/work/s6/key/abc/set", b"{}").is_err());
        assert!(parse_inbound("s6", "deck/work/s6/key/0/set", b"{bad").is_err());
        assert!(parse_inbound("s6", "deck/_system/s6/profile/set", b"  ").is_err());
        assert!(parse_inbound("s6", "deck/_system/s6/brightness/set", b"loud").is_err());
    }
}
