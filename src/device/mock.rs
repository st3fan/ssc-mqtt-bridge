use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use tokio::sync::{Mutex, Notify, mpsc};
use tracing::info;

use crate::device::{DeckDevice, DeviceError};
use crate::types::{DISPLAY_KEY_COUNT, HardwareEvent};

/// Shared in-memory state of a `MockDevice` for local runs and automated tests.
struct MockInner {
    key_images: Mutex<[Option<Vec<u8>>; DISPLAY_KEY_COUNT]>,
    brightness: Mutex<u8>,
    render_count: AtomicUsize,
    update_notify: Notify,
}

/// Cloneable control/inspection handle paired with a `MockDevice`.
#[derive(Clone)]
pub struct MockHandle {
    event_tx: mpsc::Sender<HardwareEvent>,
    inner: Arc<MockInner>,
}

impl MockHandle {
    pub async fn inject_event(&self, event: HardwareEvent) -> Result<(), DeviceError> {
        self.event_tx
            .send(event)
            .await
            .map_err(|_| DeviceError::ChannelClosed)
    }

    pub async fn key_image(&self, key: u8) -> Option<Vec<u8>> {
        let images = self.inner.key_images.lock().await;
        images.get(usize::from(key)).cloned().flatten()
    }

    pub async fn brightness(&self) -> u8 {
        *self.inner.brightness.lock().await
    }

    pub fn render_count(&self) -> usize {
        self.inner.render_count.load(Ordering::Acquire)
    }

    /// Waits until `render_count` reaches at least `target`.
    pub async fn wait_for_render_count(&self, target: usize) {
        loop {
            let notified = self.inner.update_notify.notified();
            if self.render_count() >= target {
                return;
            }
            notified.await;
        }
    }
}

/// Software-only `DeckDevice` implementation for testing and CI without USB hardware.
pub struct MockDevice {
    event_rx: Mutex<mpsc::Receiver<HardwareEvent>>,
    inner: Arc<MockInner>,
}

impl MockDevice {
    pub fn new() -> (Self, MockHandle) {
        let (event_tx, event_rx) = mpsc::channel(64);
        let inner = Arc::new(MockInner {
            key_images: Mutex::new(std::array::from_fn(|_| None)),
            brightness: Mutex::new(0),
            render_count: AtomicUsize::new(0),
            update_notify: Notify::new(),
        });

        let device = Self {
            event_rx: Mutex::new(event_rx),
            inner: Arc::clone(&inner),
        };
        let handle = MockHandle { event_tx, inner };
        (device, handle)
    }
}

#[async_trait]
impl DeckDevice for MockDevice {
    async fn read_events(&self) -> Result<Vec<HardwareEvent>, DeviceError> {
        let mut rx = self.event_rx.lock().await;
        match rx.recv().await {
            Some(event) => Ok(vec![event]),
            None => Err(DeviceError::Disconnected),
        }
    }

    async fn set_key_image(&self, key: u8, jpeg_bytes: Vec<u8>) -> Result<(), DeviceError> {
        info!(key, bytes = jpeg_bytes.len(), "mock set_key_image");
        if let Some(slot) = self.inner.key_images.lock().await.get_mut(usize::from(key)) {
            *slot = Some(jpeg_bytes);
        }
        self.inner.render_count.fetch_add(1, Ordering::AcqRel);
        self.inner.update_notify.notify_waiters();
        Ok(())
    }

    async fn set_brightness(&self, percent: u8) -> Result<(), DeviceError> {
        let clamped = percent.min(100);
        info!(brightness = clamped, "mock set_brightness");
        *self.inner.brightness.lock().await = clamped;
        Ok(())
    }
}
