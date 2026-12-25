use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use clap::Parser;
use tokio::sync::{mpsc, watch};
use tracing::info;
use tracing_subscriber::EnvFilter;

use ssc_mqtt_bridge::config::Config;
use ssc_mqtt_bridge::core::CoreRouter;
use ssc_mqtt_bridge::daemon;
use ssc_mqtt_bridge::device::DeckDevice;
use ssc_mqtt_bridge::device::mock::MockDevice;
use ssc_mqtt_bridge::device::probe::{print_probe_table, probe_hid_devices};
use ssc_mqtt_bridge::mqtt::run_mqtt_worker;
use ssc_mqtt_bridge::render::KeyRenderer;

#[derive(Debug, Parser)]
#[command(
    name = "ssc-mqtt-bridge",
    about = "Expose a Streonor Stream Controller Mini S6 (Mirabox N3 / Ajazz AKP03) as virtual decks over MQTT"
)]
struct Cli {
    /// Path to TOML configuration file
    #[arg(short, long, default_value = "config.toml")]
    config: PathBuf,

    /// Run using the in-memory MockDevice instead of real USB hardware
    #[arg(long)]
    mock: bool,

    /// Enumerate attached USB HID devices (VID/PID) and exit
    #[arg(long)]
    probe: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let cli = Cli::parse();

    if cli.probe {
        let devices = probe_hid_devices()
            .await
            .context("failed to enumerate HID devices")?;
        print_probe_table(&devices);
        return Ok(());
    }

    let config = Config::from_file(&cli.config)
        .with_context(|| format!("failed to load config from {}", cli.config.display()))?;

    let renderer = Arc::new(
        KeyRenderer::from_config(&config.display).context("failed to initialize key renderer")?,
    );

    let initial_profile = config.profiles.initial_profile().to_string();
    let router = CoreRouter::new(
        config.device.id.clone(),
        config.profiles.names.clone(),
        initial_profile,
        config.profiles.switch_mode,
        config.device.brightness,
    );

    let (hw_event_tx, hw_event_rx) = mpsc::channel(64);
    let (hw_connected_tx, hw_connected_rx) = mpsc::channel(8);
    let (hw_cmd_tx, hw_cmd_rx) = mpsc::channel(64);
    let (mqtt_in_tx, mqtt_in_rx) = mpsc::channel(64);
    let (mqtt_out_tx, mqtt_out_rx) = mpsc::channel(64);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let mqtt_task = tokio::spawn(run_mqtt_worker(
        config.mqtt.clone(),
        config.device.id.clone(),
        mqtt_in_tx,
        mqtt_out_rx,
        shutdown_rx.clone(),
    ));

    let core_task = tokio::spawn(daemon::run_core_task(
        router,
        renderer,
        daemon::CoreChannels {
            hw_event_rx,
            hw_connected_rx,
            mqtt_in_rx,
            hw_cmd_tx,
            mqtt_out_tx,
        },
        shutdown_rx.clone(),
    ));

    let hw_task = if cli.mock {
        info!("starting daemon with MockDevice");
        let (mock_device, _handle) = MockDevice::new();
        let dev: Arc<dyn DeckDevice> = Arc::new(mock_device);
        tokio::spawn(daemon::run_with_mock_device(
            dev,
            hw_event_tx,
            hw_connected_tx,
            hw_cmd_rx,
            shutdown_rx.clone(),
        ))
    } else {
        info!("starting daemon with MirajazzDevice auto-reconnect supervisor");
        tokio::spawn(daemon::run_with_mirajazz_supervisor(
            config.device.clone(),
            hw_event_tx,
            hw_connected_tx,
            hw_cmd_rx,
            shutdown_rx.clone(),
        ))
    };

    wait_for_shutdown_signal().await;
    info!("shutdown signal received");
    let _ = shutdown_tx.send(true);

    let _ = tokio::join!(hw_task, core_task, mqtt_task);
    info!("ssc-mqtt-bridge stopped cleanly");
    Ok(())
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm =
            signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
