use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tracing::{error, info, warn};

use crate::config::DeviceConfig;
use crate::core::CoreRouter;
use crate::device::mirajazz::MirajazzDevice;
use crate::device::{DeckDevice, DeviceCommand, DeviceError};
use crate::render::KeyRenderer;
use crate::types::{CoreOutput, HardwareEvent, MqttInbound, MqttPublish};

const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(30);
const INITIAL_RECONNECT_BACKOFF: Duration = Duration::from_secs(1);
const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(10);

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
) -> Result<(), DeviceError> {
    let mut keep_alive = tokio::time::interval(KEEP_ALIVE_INTERVAL);
    keep_alive.tick().await;

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    info!("hardware session shutting down");
                    let _ = device.shutdown().await;
                    return Ok(());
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
            _ = keep_alive.tick() => {
                device.keep_alive().await?;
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
    if let Err(err) = run_hardware_session(device, &hw_event_tx, &mut hw_cmd_rx, &mut shutdown).await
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

                match run_hardware_session(device, &hw_event_tx, &mut hw_cmd_rx, &mut shutdown)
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
