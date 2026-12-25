pub mod topics;

use std::time::Duration;

use rumqttc::{AsyncClient, Event, Incoming, LastWill, MqttOptions, QoS};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use crate::config::MqttConfig;
use crate::types::{MqttInbound, MqttPublish};

const MQTT_CLIENT_CAPACITY: usize = 64;
const RECONNECT_BACKOFF: Duration = Duration::from_secs(1);

pub async fn run_mqtt_worker(
    config: MqttConfig,
    device_id: String,
    inbound_tx: mpsc::Sender<MqttInbound>,
    mut outbound_rx: mpsc::Receiver<MqttPublish>,
    mut shutdown: watch::Receiver<bool>,
) {
    let status_topic = topics::status_topic(&device_id);
    let key_filter = topics::key_set_filter(&device_id);
    let system_filter = topics::system_set_filter(&device_id);

    let mut opts = MqttOptions::new(&config.client_id, &config.host, config.port);
    opts.set_keep_alive(Duration::from_secs(config.keep_alive_secs));
    opts.set_last_will(LastWill::new(
        status_topic.clone(),
        "offline",
        QoS::AtLeastOnce,
        true,
    ));

    if let Some(username) = &config.username {
        let password = config.password.clone().unwrap_or_default();
        opts.set_credentials(username, password);
    }

    let (client, mut eventloop) = AsyncClient::new(opts, MQTT_CLIENT_CAPACITY);

    info!(
        host = %config.host,
        port = config.port,
        client_id = %config.client_id,
        status_topic = %status_topic,
        "starting MQTT worker"
    );

    let outbound_client = client.clone();
    let outbound_task = tokio::spawn(async move {
        while let Some(msg) = outbound_rx.recv().await {
            if let Err(err) = outbound_client
                .publish(msg.topic, QoS::AtLeastOnce, msg.retain, msg.payload)
                .await
            {
                warn!(error = %err, "failed to enqueue outbound MQTT publish");
            }
        }
    });

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    info!("MQTT worker shutting down; publishing offline status");
                    let _ = client
                        .publish(status_topic.clone(), QoS::AtLeastOnce, true, "offline")
                        .await;
                    let _ = client.disconnect().await;
                    // Drain briefly so the broker receives offline + DISCONNECT.
                    let deadline = tokio::time::sleep(Duration::from_millis(250));
                    tokio::pin!(deadline);
                    loop {
                        tokio::select! {
                            res = eventloop.poll() => {
                                if res.is_err() {
                                    break;
                                }
                            }
                            _ = &mut deadline => break,
                        }
                    }
                    break;
                }
            }
            event = eventloop.poll() => {
                match event {
                    Ok(Event::Incoming(Incoming::ConnAck(_))) => {
                        info!("connected to MQTT broker");
                        let c = client.clone();
                        let st = status_topic.clone();
                        let kf = key_filter.clone();
                        let sf = system_filter.clone();
                        let tx = inbound_tx.clone();
                        // Spawn so eventloop.poll() is never blocked by client channel capacity.
                        tokio::spawn(async move {
                            if let Err(err) = c.publish(st, QoS::AtLeastOnce, true, "online").await {
                                warn!(error = %err, "failed to publish online status");
                            }
                            if let Err(err) = c.subscribe(&kf, QoS::AtLeastOnce).await {
                                warn!(filter = %kf, error = %err, "failed to subscribe to key set filter");
                            }
                            if let Err(err) = c.subscribe(&sf, QoS::AtLeastOnce).await {
                                warn!(filter = %sf, error = %err, "failed to subscribe to system set filter");
                            }
                            let _ = tx.send(MqttInbound::MqttConnected).await;
                        });
                    }
                    Ok(Event::Incoming(Incoming::Publish(publish))) => {
                        debug!(
                            topic = %publish.topic,
                            bytes = publish.payload.len(),
                            "received MQTT publish"
                        );
                        match topics::parse_inbound(&device_id, &publish.topic, &publish.payload) {
                            Ok(Some(msg)) => {
                                if inbound_tx.send(msg).await.is_err() {
                                    info!("core inbound channel closed; stopping MQTT worker");
                                    break;
                                }
                            }
                            Ok(None) => {
                                debug!(topic = %publish.topic, "ignoring unmatched MQTT topic");
                            }
                            Err(err) => {
                                warn!(
                                    topic = %publish.topic,
                                    error = %err,
                                    "failed to parse inbound MQTT message"
                                );
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(err) => {
                        warn!(error = %err, "MQTT eventloop error; retrying");
                        tokio::select! {
                            _ = tokio::time::sleep(RECONNECT_BACKOFF) => {}
                            _ = shutdown.changed() => {
                                if *shutdown.borrow() {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    outbound_task.abort();
}
