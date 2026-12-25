use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use mirajazz::device::{Device, DeviceQuery, list_devices};
use mirajazz::error::MirajazzError;
use mirajazz::state::{DeviceStateReader, DeviceStateUpdate};
use mirajazz::types::DeviceInput;
use tracing::{debug, info};

use crate::config::{DEFAULT_USAGE_ID, DEFAULT_USAGE_PAGE, DeviceConfig};
use crate::device::{DeckDevice, DeviceError};
use crate::types::{DISPLAY_KEY_COUNT, ENCODER_COUNT, HardwareEvent, SCENE_BUTTON_COUNT};

const TOTAL_BUTTON_COUNT: usize = DISPLAY_KEY_COUNT + SCENE_BUTTON_COUNT;
const READ_TIMEOUT: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy)]
pub struct KnownDeviceSpec {
    pub vid: u16,
    pub pid: u16,
    pub name: &'static str,
    pub protocol_version: usize,
}

pub const KNOWN_DEVICES: &[KnownDeviceSpec] = &[
    KnownDeviceSpec {
        vid: 0x1500,
        pid: 0x3006,
        name: "Streonor Stream Controller Mini S6",
        protocol_version: 3,
    },
    KnownDeviceSpec {
        vid: 0x1500,
        pid: 0x3001,
        name: "Soomfon Stream Controller SE",
        protocol_version: 3,
    },
    KnownDeviceSpec {
        vid: 0x0300,
        pid: 0x1001,
        name: "Ajazz AKP03",
        protocol_version: 2,
    },
    KnownDeviceSpec {
        vid: 0x0300,
        pid: 0x1002,
        name: "Ajazz AKP03E",
        protocol_version: 2,
    },
    KnownDeviceSpec {
        vid: 0x0300,
        pid: 0x1003,
        name: "Ajazz AKP03R",
        protocol_version: 2,
    },
    KnownDeviceSpec {
        vid: 0x0300,
        pid: 0x3002,
        name: "Ajazz AKP03E (rev. 2)",
        protocol_version: 3,
    },
    KnownDeviceSpec {
        vid: 0x0300,
        pid: 0x3003,
        name: "Ajazz AKP03R (rev. 2)",
        protocol_version: 3,
    },
    KnownDeviceSpec {
        vid: 0x6602,
        pid: 0x1000,
        name: "Mirabox N3 (6602:1000)",
        protocol_version: 2,
    },
    KnownDeviceSpec {
        vid: 0x6602,
        pid: 0x1002,
        name: "Mirabox N3 (6602:1002)",
        protocol_version: 2,
    },
    KnownDeviceSpec {
        vid: 0x6603,
        pid: 0x1002,
        name: "Mirabox N3 (6603:1002)",
        protocol_version: 3,
    },
    KnownDeviceSpec {
        vid: 0x6603,
        pid: 0x1003,
        name: "Mirabox N3 (6603:1003)",
        protocol_version: 3,
    },
    KnownDeviceSpec {
        vid: 0x0B00,
        pid: 0x1001,
        name: "Mars Gaming MSD-TWO",
        protocol_version: 2,
    },
    KnownDeviceSpec {
        vid: 0x5548,
        pid: 0x1001,
        name: "TreasLin N3",
        protocol_version: 3,
    },
    KnownDeviceSpec {
        vid: 0x0200,
        pid: 0x2000,
        name: "Redragon Skyrider SS-551",
        protocol_version: 3,
    },
];

pub fn lookup_known_device(vid: u16, pid: u16) -> Option<&'static KnownDeviceSpec> {
    KNOWN_DEVICES
        .iter()
        .find(|spec| spec.vid == vid && spec.pid == pid)
}

fn build_queries(cfg: &DeviceConfig) -> Vec<DeviceQuery> {
    let usage_page = if cfg.usage_page == 0 {
        DEFAULT_USAGE_PAGE
    } else {
        cfg.usage_page
    };
    let usage_id = if cfg.usage_id == 0 {
        DEFAULT_USAGE_ID
    } else {
        cfg.usage_id
    };

    if let (Some(vid), Some(pid)) = (cfg.vid, cfg.pid) {
        return vec![DeviceQuery::new(usage_page, usage_id, vid, pid)];
    }

    KNOWN_DEVICES
        .iter()
        .filter(|spec| cfg.vid.is_none_or(|v| v == spec.vid))
        .filter(|spec| cfg.pid.is_none_or(|p| p == spec.pid))
        .map(|spec| DeviceQuery::new(usage_page, usage_id, spec.vid, spec.pid))
        .collect()
}

/// Maps raw AKP03 / N3 / S6 HID event codes into `mirajazz::types::DeviceInput`.
pub fn process_akp03_input(input: u8, state: u8) -> Result<DeviceInput, MirajazzError> {
    debug!(input, state, "raw HID input");

    match input {
        0 => Ok(DeviceInput::ButtonStateChange(vec![
            false;
            TOTAL_BUTTON_COUNT
        ])),
        1..=6 => {
            let mut buttons = vec![false; TOTAL_BUTTON_COUNT];
            buttons[usize::from(input - 1)] = state != 0;
            Ok(DeviceInput::ButtonStateChange(buttons))
        }
        0x25 | 0x30 | 0x31 => {
            let mut buttons = vec![false; TOTAL_BUTTON_COUNT];
            let idx = match input {
                0x25 => 6, // scene_0
                0x30 => 7, // scene_1
                0x31 => 8, // scene_2
                _ => unreachable!(),
            };
            buttons[idx] = state != 0;
            Ok(DeviceInput::ButtonStateChange(buttons))
        }
        0x90 | 0x91 | 0x50 | 0x51 | 0x60 | 0x61 => {
            let mut twist = vec![0i8; ENCODER_COUNT];
            let (enc, delta) = match input {
                0x90 => (0, -1),
                0x91 => (0, 1),
                0x50 => (1, -1),
                0x51 => (1, 1),
                0x60 => (2, -1),
                0x61 => (2, 1),
                _ => unreachable!(),
            };
            twist[enc] = delta;
            Ok(DeviceInput::EncoderTwist(twist))
        }
        0x33..=0x35 => {
            let mut encoders = vec![false; ENCODER_COUNT];
            let enc = match input {
                0x33 => 0, // left encoder
                0x35 => 1, // middle encoder
                0x34 => 2, // right encoder
                _ => unreachable!(),
            };
            encoders[enc] = state != 0;
            Ok(DeviceInput::EncoderStateChange(encoders))
        }
        _ => {
            debug!(input, state, "ignoring unrecognized HID input code");
            Ok(DeviceInput::NoData)
        }
    }
}

fn map_state_update(update: DeviceStateUpdate) -> Option<HardwareEvent> {
    match update {
        DeviceStateUpdate::ButtonDown(idx) if usize::from(idx) < DISPLAY_KEY_COUNT => {
            Some(HardwareEvent::KeyDown { key: idx })
        }
        DeviceStateUpdate::ButtonUp(idx) if usize::from(idx) < DISPLAY_KEY_COUNT => {
            Some(HardwareEvent::KeyUp { key: idx })
        }
        DeviceStateUpdate::ButtonDown(idx) if usize::from(idx) < TOTAL_BUTTON_COUNT => {
            Some(HardwareEvent::SceneDown {
                scene: idx - DISPLAY_KEY_COUNT as u8,
            })
        }
        DeviceStateUpdate::ButtonUp(idx) if usize::from(idx) < TOTAL_BUTTON_COUNT => {
            Some(HardwareEvent::SceneUp {
                scene: idx - DISPLAY_KEY_COUNT as u8,
            })
        }
        DeviceStateUpdate::EncoderDown(encoder) => Some(HardwareEvent::EncoderDown { encoder }),
        DeviceStateUpdate::EncoderUp(encoder) => Some(HardwareEvent::EncoderUp { encoder }),
        DeviceStateUpdate::EncoderTwist(encoder, delta) => {
            Some(HardwareEvent::EncoderTwist { encoder, delta })
        }
        _ => None,
    }
}

pub struct MirajazzDevice {
    device: Device,
    reader: Arc<DeviceStateReader>,
}

impl MirajazzDevice {
    pub async fn connect(cfg: &DeviceConfig) -> Result<Self, DeviceError> {
        let queries = build_queries(cfg);
        let devices = list_devices(&queries).await?;

        let selected = devices
            .into_iter()
            .find(|dev| {
                cfg.serial
                    .as_deref()
                    .is_none_or(|want| dev.serial_number.as_deref() == Some(want))
            })
            .ok_or(DeviceError::NotFound)?;

        let spec = lookup_known_device(selected.vendor_id, selected.product_id);
        let protocol_version = cfg
            .protocol_version
            .or_else(|| spec.map(|s| s.protocol_version))
            .unwrap_or(3);

        info!(
            vid = format_args!("{:04x}", selected.vendor_id),
            pid = format_args!("{:04x}", selected.product_id),
            serial = ?selected.serial_number,
            model = spec.map_or("unknown", |s| s.name),
            protocol_version,
            "connecting to HID deck"
        );

        let device = Device::connect(
            &selected,
            protocol_version,
            TOTAL_BUTTON_COUNT,
            ENCODER_COUNT,
        )
        .await?;

        device.set_brightness(cfg.brightness.min(100)).await?;
        device.clear_all_button_images().await?;
        device.flush().await?;

        let reader = device.get_reader(process_akp03_input);

        info!(
            serial = %device.serial_number(),
            fw = ?device.firmware_version,
            "HID deck initialized"
        );

        Ok(Self { device, reader })
    }
}

#[async_trait]
impl DeckDevice for MirajazzDevice {
    async fn read_events(&self) -> Result<Vec<HardwareEvent>, DeviceError> {
        let updates = self.reader.read(Some(READ_TIMEOUT)).await?;
        Ok(updates.into_iter().filter_map(map_state_update).collect())
    }

    async fn set_key_image(&self, key: u8, jpeg_bytes: Vec<u8>) -> Result<(), DeviceError> {
        // Use write_image + flush directly so mirajazz never re-encodes or double-rotates our JPEG.
        self.device.write_image(key, &jpeg_bytes).await?;
        self.device.flush().await?;
        Ok(())
    }

    async fn set_key_images(&self, images: Vec<(u8, Vec<u8>)>) -> Result<(), DeviceError> {
        for (key, jpeg_bytes) in images {
            self.device.write_image(key, &jpeg_bytes).await?;
        }
        self.device.flush().await?;
        Ok(())
    }

    async fn set_brightness(&self, percent: u8) -> Result<(), DeviceError> {
        self.device.set_brightness(percent.min(100)).await?;
        Ok(())
    }

    async fn keep_alive(&self) -> Result<(), DeviceError> {
        self.device.keep_alive().await?;
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), DeviceError> {
        self.device.shutdown().await?;
        Ok(())
    }
}
