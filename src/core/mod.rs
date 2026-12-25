use std::collections::HashMap;

use serde_json::json;
use tracing::warn;

use crate::mqtt::topics;
use crate::types::{
    CoreOutput, DISPLAY_KEY_COUNT, HardwareEvent, KeyState, MqttInbound, MqttPublish,
    ProfileSwitchMode, RenderCommand,
};

/// Pure in-memory shadow buffer storing all 6 key states for every configured profile.
#[derive(Debug, Clone)]
pub struct ShadowState {
    profiles: HashMap<String, [KeyState; DISPLAY_KEY_COUNT]>,
}

impl ShadowState {
    pub fn new(profile_names: &[String]) -> Self {
        let mut profiles = HashMap::with_capacity(profile_names.len());
        for name in profile_names {
            profiles.insert(name.clone(), std::array::from_fn(|_| KeyState::default()));
        }
        Self { profiles }
    }

    pub fn get(&self, profile: &str, key: u8) -> Option<&KeyState> {
        let idx = usize::from(key);
        self.profiles.get(profile).and_then(|keys| keys.get(idx))
    }

    pub fn set(&mut self, profile: &str, key: u8, state: KeyState) {
        let idx = usize::from(key);
        if idx >= DISPLAY_KEY_COUNT {
            return;
        }
        let keys = self
            .profiles
            .entry(profile.to_string())
            .or_insert_with(|| std::array::from_fn(|_| KeyState::default()));
        keys[idx] = state;
    }

    pub fn profile_keys(&self, profile: &str) -> Option<&[KeyState; DISPLAY_KEY_COUNT]> {
        self.profiles.get(profile)
    }
}

/// Pure, I/O-free state machine routing hardware inputs and MQTT downlinks across virtual profiles.
#[derive(Debug, Clone)]
pub struct CoreRouter {
    device_id: String,
    active_profile: String,
    profiles: Vec<String>,
    switch_mode: ProfileSwitchMode,
    shadow: ShadowState,
    brightness: u8,
}

impl CoreRouter {
    pub fn new(
        device_id: String,
        profiles: Vec<String>,
        initial_profile: String,
        switch_mode: ProfileSwitchMode,
        brightness: u8,
    ) -> Self {
        assert!(!profiles.is_empty(), "profiles must not be empty");
        assert!(
            profiles.contains(&initial_profile),
            "initial_profile must be present in profiles"
        );

        let shadow = ShadowState::new(&profiles);
        Self {
            device_id,
            active_profile: initial_profile,
            profiles,
            switch_mode,
            shadow,
            brightness: brightness.min(100),
        }
    }

    pub fn active_profile(&self) -> &str {
        &self.active_profile
    }

    pub fn profiles(&self) -> &[String] {
        &self.profiles
    }

    pub fn shadow(&self) -> &ShadowState {
        &self.shadow
    }

    pub fn brightness(&self) -> u8 {
        self.brightness
    }

    pub fn handle_hardware_event(&mut self, event: HardwareEvent) -> Vec<CoreOutput> {
        match event {
            HardwareEvent::KeyDown { key } => {
                vec![self.publish_event(
                    topics::key_event_topic(&self.active_profile, &self.device_id, key),
                    json!({ "event": "down" }),
                )]
            }
            HardwareEvent::KeyUp { key } => {
                vec![self.publish_event(
                    topics::key_event_topic(&self.active_profile, &self.device_id, key),
                    json!({ "event": "up" }),
                )]
            }
            HardwareEvent::SceneDown { scene } => match self.switch_mode {
                ProfileSwitchMode::Cycle => {
                    if scene == 0 {
                        self.cycle_profile()
                    } else {
                        vec![self.publish_event(
                            topics::scene_event_topic(&self.active_profile, &self.device_id, scene),
                            json!({ "event": "down" }),
                        )]
                    }
                }
                ProfileSwitchMode::Direct => {
                    if let Some(target) = self.profiles.get(usize::from(scene)).cloned() {
                        self.switch_profile(target)
                    } else {
                        Vec::new()
                    }
                }
            },
            HardwareEvent::SceneUp { scene } => match self.switch_mode {
                ProfileSwitchMode::Cycle => {
                    if scene == 0 {
                        Vec::new()
                    } else {
                        vec![self.publish_event(
                            topics::scene_event_topic(&self.active_profile, &self.device_id, scene),
                            json!({ "event": "up" }),
                        )]
                    }
                }
                ProfileSwitchMode::Direct => {
                    if usize::from(scene) <= 2 {
                        Vec::new()
                    } else {
                        vec![self.publish_event(
                            topics::scene_event_topic(&self.active_profile, &self.device_id, scene),
                            json!({ "event": "up" }),
                        )]
                    }
                }
            },
            HardwareEvent::EncoderTwist { encoder, delta } => {
                vec![self.publish_event(
                    topics::encoder_event_topic(&self.active_profile, &self.device_id, encoder),
                    json!({ "event": "twist", "delta": delta }),
                )]
            }
            HardwareEvent::EncoderDown { encoder } => {
                vec![self.publish_event(
                    topics::encoder_event_topic(&self.active_profile, &self.device_id, encoder),
                    json!({ "event": "down" }),
                )]
            }
            HardwareEvent::EncoderUp { encoder } => {
                vec![self.publish_event(
                    topics::encoder_event_topic(&self.active_profile, &self.device_id, encoder),
                    json!({ "event": "up" }),
                )]
            }
        }
    }

    pub fn handle_mqtt_inbound(&mut self, msg: MqttInbound) -> Vec<CoreOutput> {
        match msg {
            MqttInbound::SetKey {
                profile,
                key,
                state,
            } => {
                if usize::from(key) >= DISPLAY_KEY_COUNT {
                    warn!(
                        profile = %profile,
                        key,
                        "ignoring key update outside 0..{}",
                        DISPLAY_KEY_COUNT
                    );
                    return Vec::new();
                }

                self.shadow.set(&profile, key, state.clone());

                if profile == self.active_profile {
                    vec![CoreOutput::Render(RenderCommand { key, state })]
                } else {
                    Vec::new()
                }
            }
            MqttInbound::SetProfile { profile } => {
                if !self.profiles.contains(&profile) {
                    warn!(profile = %profile, "ignoring SetProfile for unknown profile");
                    return Vec::new();
                }
                self.switch_profile(profile)
            }
            MqttInbound::SetBrightness { percent } => {
                let clamped = percent.min(100);
                self.brightness = clamped;
                vec![
                    CoreOutput::SetBrightness(clamped),
                    self.brightness_state_publish(),
                ]
            }
            MqttInbound::MqttConnected => {
                vec![
                    self.profile_state_publish(),
                    self.brightness_state_publish(),
                ]
            }
        }
    }

    pub fn flush_active_profile(&self) -> Vec<CoreOutput> {
        let mut outputs = Vec::with_capacity(DISPLAY_KEY_COUNT + 1);
        outputs.push(CoreOutput::SetBrightness(self.brightness));
        outputs.extend(self.render_all_active_keys());
        outputs
    }

    fn cycle_profile(&mut self) -> Vec<CoreOutput> {
        if self.profiles.len() <= 1 {
            return Vec::new();
        }
        let current_idx = self
            .profiles
            .iter()
            .position(|p| p == &self.active_profile)
            .unwrap_or(0);
        let next_idx = (current_idx + 1) % self.profiles.len();
        let next = self.profiles[next_idx].clone();
        self.switch_profile(next)
    }

    fn switch_profile(&mut self, target: String) -> Vec<CoreOutput> {
        if target == self.active_profile {
            return Vec::new();
        }
        self.active_profile = target;
        let mut outputs = self.render_all_active_keys();
        outputs.push(self.profile_state_publish());
        outputs
    }

    fn render_all_active_keys(&self) -> Vec<CoreOutput> {
        let keys = self.shadow.profile_keys(&self.active_profile);
        (0..DISPLAY_KEY_COUNT)
            .map(|idx| {
                let state = keys.map(|arr| arr[idx].clone()).unwrap_or_default();
                CoreOutput::Render(RenderCommand {
                    key: idx as u8,
                    state,
                })
            })
            .collect()
    }

    fn profile_state_publish(&self) -> CoreOutput {
        CoreOutput::Publish(MqttPublish {
            topic: topics::profile_state_topic(&self.device_id),
            payload: self.active_profile.as_bytes().to_vec(),
            retain: true,
        })
    }

    fn brightness_state_publish(&self) -> CoreOutput {
        CoreOutput::Publish(MqttPublish {
            topic: topics::brightness_state_topic(&self.device_id),
            payload: self.brightness.to_string().into_bytes(),
            retain: true,
        })
    }

    fn publish_event(&self, topic: String, body: serde_json::Value) -> CoreOutput {
        CoreOutput::Publish(MqttPublish {
            topic,
            payload: body.to_string().into_bytes(),
            retain: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_router(mode: ProfileSwitchMode) -> CoreRouter {
        CoreRouter::new(
            "s6".to_string(),
            vec!["work".to_string(), "obs".to_string(), "media".to_string()],
            "work".to_string(),
            mode,
            80,
        )
    }

    fn labeled(label: &str) -> KeyState {
        KeyState {
            label: Some(label.to_string()),
            ..KeyState::default()
        }
    }

    #[test]
    fn background_update_updates_shadow_without_rendering() {
        let mut router = make_router(ProfileSwitchMode::Cycle);
        let outputs = router.handle_mqtt_inbound(MqttInbound::SetKey {
            profile: "obs".to_string(),
            key: 2,
            state: labeled("REC"),
        });

        assert!(outputs.is_empty());
        assert_eq!(router.shadow().get("obs", 2), Some(&labeled("REC")));
        assert_eq!(router.shadow().get("work", 2), Some(&KeyState::default()));
    }

    #[test]
    fn active_profile_update_emits_single_render_command() {
        let mut router = make_router(ProfileSwitchMode::Cycle);
        let outputs = router.handle_mqtt_inbound(MqttInbound::SetKey {
            profile: "work".to_string(),
            key: 4,
            state: labeled("BUILD"),
        });

        assert_eq!(
            outputs,
            vec![CoreOutput::Render(RenderCommand {
                key: 4,
                state: labeled("BUILD"),
            })]
        );
    }

    #[test]
    fn cycle_mode_wraps_profiles_flushes_all_keys_and_publishes_retained_state() {
        let mut router = make_router(ProfileSwitchMode::Cycle);

        // Stage a background update on "obs" key 2.
        assert!(
            router
                .handle_mqtt_inbound(MqttInbound::SetKey {
                    profile: "obs".to_string(),
                    key: 2,
                    state: labeled("REC"),
                })
                .is_empty()
        );

        // scene_0 down switches "work" -> "obs" and flushes all 6 keys.
        let outputs = router.handle_hardware_event(HardwareEvent::SceneDown { scene: 0 });
        assert_eq!(router.active_profile(), "obs");
        let renders: Vec<_> = outputs
            .iter()
            .filter_map(|o| match o {
                CoreOutput::Render(r) => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(renders.len(), DISPLAY_KEY_COUNT);
        assert_eq!(renders[2].key, 2);
        assert_eq!(renders[2].state, labeled("REC"));
        assert!(outputs.contains(&CoreOutput::Publish(MqttPublish {
            topic: "deck/_system/s6/profile/state".to_string(),
            payload: b"obs".to_vec(),
            retain: true,
        })));

        // scene_0 up is swallowed in cycle mode.
        assert!(
            router
                .handle_hardware_event(HardwareEvent::SceneUp { scene: 0 })
                .is_empty()
        );

        // scene_1 down/up still route to the active profile.
        assert_eq!(
            router.handle_hardware_event(HardwareEvent::SceneDown { scene: 1 }),
            vec![CoreOutput::Publish(MqttPublish {
                topic: "deck/obs/s6/scene/1/event".to_string(),
                payload: br#"{"event":"down"}"#.to_vec(),
                retain: false,
            })]
        );
        assert_eq!(
            router.handle_hardware_event(HardwareEvent::SceneUp { scene: 2 }),
            vec![CoreOutput::Publish(MqttPublish {
                topic: "deck/obs/s6/scene/2/event".to_string(),
                payload: br#"{"event":"up"}"#.to_vec(),
                retain: false,
            })]
        );

        // Cycle to "media" and wrap back to "work".
        let _ = router.handle_hardware_event(HardwareEvent::SceneDown { scene: 0 });
        assert_eq!(router.active_profile(), "media");
        let _ = router.handle_hardware_event(HardwareEvent::SceneDown { scene: 0 });
        assert_eq!(router.active_profile(), "work");
    }

    #[test]
    fn direct_mode_switches_directly_and_swallows_releases() {
        let mut router = make_router(ProfileSwitchMode::Direct);
        let outputs = router.handle_hardware_event(HardwareEvent::SceneDown { scene: 2 });
        assert_eq!(router.active_profile(), "media");
        assert!(outputs.contains(&CoreOutput::Publish(MqttPublish {
            topic: "deck/_system/s6/profile/state".to_string(),
            payload: b"media".to_vec(),
            retain: true,
        })));

        // Switching to the already-active profile is a no-op.
        assert!(
            router
                .handle_hardware_event(HardwareEvent::SceneDown { scene: 2 })
                .is_empty()
        );
        // Out-of-range scene index is ignored.
        assert!(
            router
                .handle_hardware_event(HardwareEvent::SceneDown { scene: 5 })
                .is_empty()
        );
        // Scene releases are swallowed.
        for s in 0..=2 {
            assert!(
                router
                    .handle_hardware_event(HardwareEvent::SceneUp { scene: s })
                    .is_empty()
            );
        }
    }

    #[test]
    fn remote_set_profile_switches_ignores_unknown_and_noop_same() {
        let mut router = make_router(ProfileSwitchMode::Cycle);
        router.handle_mqtt_inbound(MqttInbound::SetKey {
            profile: "media".to_string(),
            key: 0,
            state: labeled("PLAY"),
        });

        // Unknown profile ignored.
        assert!(
            router
                .handle_mqtt_inbound(MqttInbound::SetProfile {
                    profile: "nonexistent".to_string(),
                })
                .is_empty()
        );
        assert_eq!(router.active_profile(), "work");

        // Same profile is a no-op.
        assert!(
            router
                .handle_mqtt_inbound(MqttInbound::SetProfile {
                    profile: "work".to_string(),
                })
                .is_empty()
        );

        // Valid remote switch flushes 6 keys and publishes retained state.
        let outputs = router.handle_mqtt_inbound(MqttInbound::SetProfile {
            profile: "media".to_string(),
        });
        assert_eq!(router.active_profile(), "media");
        assert_eq!(outputs.len(), DISPLAY_KEY_COUNT + 1);
        assert_eq!(
            outputs[0],
            CoreOutput::Render(RenderCommand {
                key: 0,
                state: labeled("PLAY"),
            })
        );
        assert_eq!(
            outputs[DISPLAY_KEY_COUNT],
            CoreOutput::Publish(MqttPublish {
                topic: "deck/_system/s6/profile/state".to_string(),
                payload: b"media".to_vec(),
                retain: true,
            })
        );
    }

    #[test]
    fn inputs_follow_active_profile() {
        let mut router = make_router(ProfileSwitchMode::Cycle);
        assert_eq!(
            router.handle_hardware_event(HardwareEvent::KeyDown { key: 1 }),
            vec![CoreOutput::Publish(MqttPublish {
                topic: "deck/work/s6/key/1/event".to_string(),
                payload: br#"{"event":"down"}"#.to_vec(),
                retain: false,
            })]
        );
        assert_eq!(
            router.handle_hardware_event(HardwareEvent::EncoderTwist {
                encoder: 0,
                delta: -1,
            }),
            vec![CoreOutput::Publish(MqttPublish {
                topic: "deck/work/s6/encoder/0/event".to_string(),
                payload: br#"{"delta":-1,"event":"twist"}"#.to_vec(),
                retain: false,
            })]
        );

        router.handle_mqtt_inbound(MqttInbound::SetProfile {
            profile: "obs".to_string(),
        });
        assert_eq!(
            router.handle_hardware_event(HardwareEvent::EncoderDown { encoder: 2 }),
            vec![CoreOutput::Publish(MqttPublish {
                topic: "deck/obs/s6/encoder/2/event".to_string(),
                payload: br#"{"event":"down"}"#.to_vec(),
                retain: false,
            })]
        );
        assert_eq!(
            router.handle_hardware_event(HardwareEvent::EncoderUp { encoder: 2 }),
            vec![CoreOutput::Publish(MqttPublish {
                topic: "deck/obs/s6/encoder/2/event".to_string(),
                payload: br#"{"event":"up"}"#.to_vec(),
                retain: false,
            })]
        );
    }

    #[test]
    fn brightness_clamps_and_out_of_range_key_is_ignored() {
        let mut router = make_router(ProfileSwitchMode::Cycle);
        let outputs = router.handle_mqtt_inbound(MqttInbound::SetBrightness { percent: 150 });
        assert_eq!(router.brightness(), 100);
        assert_eq!(
            outputs,
            vec![
                CoreOutput::SetBrightness(100),
                CoreOutput::Publish(MqttPublish {
                    topic: "deck/_system/s6/brightness/state".to_string(),
                    payload: b"100".to_vec(),
                    retain: true,
                }),
            ]
        );

        assert!(
            router
                .handle_mqtt_inbound(MqttInbound::SetKey {
                    profile: "work".to_string(),
                    key: 6,
                    state: labeled("NOPE"),
                })
                .is_empty()
        );
    }
}
