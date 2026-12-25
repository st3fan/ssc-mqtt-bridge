pub mod mirajazz;
pub mod mock;
pub mod probe;

use async_trait::async_trait;
use thiserror::Error;

use crate::types::HardwareEvent;

#[derive(Debug, Error)]
pub enum DeviceError {
    #[error("device disconnected")]
    Disconnected,
    #[error("I/O error: {0}")]
    Io(String),
    #[error("mirajazz error: {0}")]
    Mirajazz(#[from] ::mirajazz::error::MirajazzError),
    #[error("matching HID device not found")]
    NotFound,
    #[error("device event channel closed")]
    ChannelClosed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceCommand {
    RenderKey { key: u8, jpeg: Vec<u8> },
    RenderBatch(Vec<(u8, Vec<u8>)>),
    SetBrightness(u8),
}

#[async_trait]
pub trait DeckDevice: Send + Sync {
    async fn read_events(&self) -> Result<Vec<HardwareEvent>, DeviceError>;

    async fn set_key_image(&self, key: u8, jpeg_bytes: Vec<u8>) -> Result<(), DeviceError>;

    async fn set_brightness(&self, percent: u8) -> Result<(), DeviceError>;

    async fn set_key_images(&self, images: Vec<(u8, Vec<u8>)>) -> Result<(), DeviceError> {
        for (key, jpeg_bytes) in images {
            self.set_key_image(key, jpeg_bytes).await?;
        }
        Ok(())
    }

    async fn keep_alive(&self) -> Result<(), DeviceError> {
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), DeviceError> {
        Ok(())
    }
}
