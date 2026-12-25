use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::MissedTickBehavior;
use tracing::{error, info, warn};

use crate::config::DeviceConfig;
use crate::core::CoreRouter;
use crate::device::mirajazz::MirajazzDevice;
use crate::device::{DeckDevice, DeviceCommand, DeviceError};
use crate::render::KeyRenderer;
use crate::types::{CoreOutput, HardwareEvent, MqttInbound, MqttPublish};

pub const DEFAULT_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(2);
const INITIAL_RECONNECT_BACKOFF: Duration = Duration::from_secs(1);
const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(10);

struct AbortOnDrop(Option<tokio::task::JoinHandle<()>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

pub struct CoreChannels {
    pub hw_event_rx: mpsc::Receiver<HardwareEvent>,
    pub hw_connected_rx: mpsc::Receiver<()>,
    pub mqtt_in_rx: mpsc::Receiver<MqttInbound>,
    pub hw_cmd_tx: mpsc::Sender<DeviceCommand>,
    pub mqtt_out_tx: mpsc::Sender<MqttPublish>,
}

pub async fn run_core_task(
    mut router: CoreRouter,
    renderer: Arc<KeyRenderer>,
    channels: CoreChannels,
    mut shutdown: watch::Receiver<bool>,
) {
    let CoreChannels {
        mut hw_event_rx,
        mut hw_connected_rx,
        mut mqtt_in_rx,
        hw_cmd_tx,
        mqtt_out_tx,
    } = channels;
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    info!("core task shutting down");
                    break;
                }
            }
            maybe_event = hw_event_rx.recv() => {
                match maybe_event {
                    Some(event) => {
                        let outputs = router.handle_hardware_event(event);
                        dispatch_outputs(outputs, &renderer, &hw_cmd_tx, &mqtt_out_tx).await;
                    }
                    None => {
                        info!("hardware event channel closed; stopping core task");
                        break;
                    }
                }
            }
            maybe_conn = hw_connected_rx.recv() => {
                if maybe_conn.is_some() {
                    info!(
                        profile = router.active_profile(),
                        "hardware connected; flushing active profile"
                    );
                    let outputs = router.flush_active_profile();
                    dispatch_outputs(outputs, &renderer, &hw_cmd_tx, &mqtt_out_tx).await;
                }
            }
            maybe_msg = mqtt_in_rx.recv() => {
                match maybe_msg {
                    Some(msg) => {
                        let outputs = router.handle_mqtt_inbound(msg);
                        dispatch_outputs(outputs, &renderer, &hw_cmd_tx, &mqtt_out_tx).await;
                    }
                    None => {
                        info!("MQTT inbound channel closed; stopping core task");
                        break;
                    }
                }
            }
        }
    }
}

async fn dispatch_outputs(
    outputs: Vec<CoreOutput>,
    renderer: &KeyRenderer,
    hw_cmd_tx: &mpsc::Sender<DeviceCommand>,
    mqtt_out_tx: &mpsc::Sender<MqttPublish>,
) {
    let mut render_batch = Vec::new();

    for output in outputs {
        match output {
            CoreOutput::Publish(msg) => {
                if mqtt_out_tx.send(msg).await.is_err() {
                    warn!("failed to send outbound MQTT message: channel closed");
                }
            }
            CoreOutput::SetBrightness(percent) => {
                let _ = hw_cmd_tx.send(DeviceCommand::SetBrightness(percent)).await;
            }
            CoreOutput::Render(cmd) => match renderer.render(&cmd.state) {
                Ok(jpeg) => render_batch.push((cmd.key, jpeg)),
                Err(err) => {
                    error!(key = cmd.key, error = %err, "failed to render key image");
                }
            },
        }
    }

    if render_batch.len() == 1 {
        let (key, jpeg) = render_batch.pop().expect("len == 1");
        let _ = hw_cmd_tx.send(DeviceCommand::RenderKey { key, jpeg }).await;
    } else if render_batch.len() > 1 {
        let _ = hw_cmd_tx.send(DeviceCommand::RenderBatch(render_batch)).await;
    }
}

pub async fn run_hardware_session(
    device: Arc<dyn DeckDevice>,
    hw_event_tx: &mpsc::Sender<HardwareEvent>,
    hw_cmd_rx: &mut mpsc::Receiver<DeviceCommand>,
    shutdown: &mut watch::Receiver<bool>,
    keep_alive_interval: Option<Duration>,
) -> Result<(), DeviceError> {
    // Dedicated keep-alive task matching ssc-tester: fires immediately on connect, then every period.
    let (ka_err_tx, mut ka_err_rx) = oneshot::channel::<DeviceError>();
    let _keep_alive_guard = AbortOnDrop(keep_alive_interval.map(|period| {
        let ka_device = Arc::clone(&device);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(period);
            interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                if let Err(err) = ka_device.keep_alive().await {
                    let _ = ka_err_tx.send(err);
                    break;
                }
            }
        })
    }));
    let keep_alive_enabled = keep_alive_interval.is_some();

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    info!("hardware session shutting down");
                    let _ = device.shutdown().await;
                    return Ok(());
                }
            }
            ka_res = &mut ka_err_rx, if keep_alive_enabled => {
                match ka_res {
                    Ok(err) => return Err(err),
                    Err(_) => return Err(DeviceError::Disconnected),
                }
            }
            events_res = device.read_events() => {
                let events = events_res?;
                for event in events {
                    if hw_event_tx.send(event).await.is_err() {
                        return Ok(());
                    }
                }
            }
            maybe_cmd = hw_cmd_rx.recv() => {
                match maybe_cmd {
                    Some(DeviceCommand::RenderKey { key, jpeg }) => {
                        device.set_key_image(key, jpeg).await?;
                    }
                    Some(DeviceCommand::RenderBatch(batch)) => {
                        device.set_key_images(batch).await?;
                    }
                    Some(DeviceCommand::SetBrightness(percent)) => {
                        device.set_brightness(percent).await?;
                    }
                    None => {
                        let _ = device.shutdown().await;
                        return Ok(());
                    }
                }
            }
        }
    }
}

pub async fn run_with_mock_device(
    device: Arc<dyn DeckDevice>,
    hw_event_tx: mpsc::Sender<HardwareEvent>,
    hw_connected_tx: mpsc::Sender<()>,
    mut hw_cmd_rx: mpsc::Receiver<DeviceCommand>,
    mut shutdown: watch::Receiver<bool>,
) {
    let _ = hw_connected_tx.send(()).await;
    if let Err(err) = run_hardware_session(
        device,
        &hw_event_tx,
        &mut hw_cmd_rx,
        &mut shutdown,
        Some(DEFAULT_KEEP_ALIVE_INTERVAL),
    )
    .await
    {
        warn!(error = %err, "mock hardware session ended with error");
    }
}

pub async fn run_with_mirajazz_supervisor(
    device_config: DeviceConfig,
    hw_event_tx: mpsc::Sender<HardwareEvent>,
    hw_connected_tx: mpsc::Sender<()>,
    mut hw_cmd_rx: mpsc::Receiver<DeviceCommand>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut backoff = INITIAL_RECONNECT_BACKOFF;
    let keep_alive_interval = if device_config.keep_alive_secs == 0 {
        None
    } else {
        Some(Duration::from_secs(device_config.keep_alive_secs))
    };

    loop {
        if *shutdown.borrow() {
            break;
        }

        match MirajazzDevice::connect(&device_config).await {
            Ok(dev) => {
                backoff = INITIAL_RECONNECT_BACKOFF;
                let device: Arc<dyn DeckDevice> = Arc::new(dev);

                // Drop stale commands queued while disconnected; Core will flush the active profile.
                while hw_cmd_rx.try_recv().is_ok() {}
                let _ = hw_connected_tx.send(()).await;

                match run_hardware_session(
                    device,
                    &hw_event_tx,
                    &mut hw_cmd_rx,
                    &mut shutdown,
                    keep_alive_interval,
                )
                .await
                {
                    Ok(()) => {
                        if *shutdown.borrow() {
                            break;
                        }
                        warn!("hardware session ended; attempting reconnect");
                    }
                    Err(err) => {
                        warn!(error = %err, "hardware disconnected/errored; reconnecting");
                    }
                }
            }
            Err(err) => {
                warn!(
                    error = %err,
                    retry_secs = backoff.as_secs(),
                    "failed to connect to HID device; retrying"
                );
            }
        }

        tokio::select! {
            _ = tokio::time::sleep(backoff) => {
                backoff = (backoff * 2).min(MAX_RECONNECT_BACKOFF);
            }
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    struct KeepAliveTestDevice {
        calls: AtomicUsize,
        fail_on: Option<usize>,
        notify: Notify,
    }

    #[async_trait]
    impl DeckDevice for KeepAliveTestDevice {
        async fn read_events(&self) -> Result<Vec<HardwareEvent>, DeviceError> {
            std::future::pending().await
        }

        async fn set_key_image(&self, _key: u8, _jpeg_bytes: Vec<u8>) -> Result<(), DeviceError> {
            Ok(())
        }

        async fn set_brightness(&self, _percent: u8) -> Result<(), DeviceError> {
            Ok(())
        }

        async fn keep_alive(&self) -> Result<(), DeviceError> {
            let n = self.calls.fetch_add(1, Ordering::AcqRel) + 1;
            self.notify.notify_waiters();
            if self.fail_on == Some(n) {
                return Err(DeviceError::Disconnected);
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn keep_alive_fires_immediately_and_repeats() {
        let dev = Arc::new(KeepAliveTestDevice {
            calls: AtomicUsize::new(0),
            fail_on: None,
            notify: Notify::new(),
        });
        let device: Arc<dyn DeckDevice> = dev.clone();
        let (hw_event_tx, _hw_event_rx) = mpsc::channel(4);
        let (_hw_cmd_tx, mut hw_cmd_rx) = mpsc::channel(4);
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let task = tokio::spawn(async move {
            run_hardware_session(
                device,
                &hw_event_tx,
                &mut hw_cmd_rx,
                &mut shutdown_rx,
                Some(Duration::from_millis(20)),
            )
            .await
        });

        tokio::time::timeout(Duration::from_secs(1), async {
            while dev.calls.load(Ordering::Acquire) < 3 {
                dev.notify.notified().await;
            }
        })
        .await
        .expect("expected keep_alive to fire immediately and repeat");

        let _ = shutdown_tx.send(true);
        let res = task.await.unwrap();
        assert!(res.is_ok());
    }

    #[tokio::test]
    async fn keep_alive_error_terminates_session() {
        let dev = Arc::new(KeepAliveTestDevice {
            calls: AtomicUsize::new(0),
            fail_on: Some(1),
            notify: Notify::new(),
        });
        let device: Arc<dyn DeckDevice> = dev.clone();
        let (hw_event_tx, _hw_event_rx) = mpsc::channel(4);
        let (_hw_cmd_tx, mut hw_cmd_rx) = mpsc::channel(4);
        let (_shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let res = tokio::time::timeout(
            Duration::from_secs(1),
            run_hardware_session(
                device,
                &hw_event_tx,
                &mut hw_cmd_rx,
                &mut shutdown_rx,
                Some(Duration::from_secs(60)),
            ),
        )
        .await
        .expect("session should exit promptly on immediate keep_alive error");

        assert!(matches!(res, Err(DeviceError::Disconnected)));
        assert_eq!(dev.calls.load(Ordering::Acquire), 1);
    }
}
