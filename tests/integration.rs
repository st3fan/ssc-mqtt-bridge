use std::sync::Arc;
use std::time::Duration;

use ssc_mqtt_bridge::config::{DisplayConfig, MqttConfig};
use ssc_mqtt_bridge::core::CoreRouter;
use ssc_mqtt_bridge::daemon;
use ssc_mqtt_bridge::device::DeckDevice;
use ssc_mqtt_bridge::device::mock::MockDevice;
use ssc_mqtt_bridge::mqtt::run_mqtt_worker;
use ssc_mqtt_bridge::render::KeyRenderer;
use ssc_mqtt_bridge::types::{DISPLAY_KEY_COUNT, HardwareEvent, ProfileSwitchMode, Rotation};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, mpsc, watch};

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedPublish {
    topic: String,
    payload: Vec<u8>,
    retain: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedWill {
    topic: String,
    payload: Vec<u8>,
    retain: bool,
}

#[derive(Default)]
struct BrokerState {
    will: Option<RecordedWill>,
    subscriptions: Vec<String>,
    publishes: Vec<RecordedPublish>,
}

struct TestBroker {
    port: u16,
    state: Arc<Mutex<BrokerState>>,
    inject_tx: mpsc::Sender<(String, Vec<u8>)>,
    pub_notify_rx: Mutex<mpsc::Receiver<RecordedPublish>>,
    sub_notify_rx: Mutex<mpsc::Receiver<String>>,
}

impl TestBroker {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(BrokerState::default()));
        let (inject_tx, inject_rx) = mpsc::channel::<(String, Vec<u8>)>(64);
        let (pub_notify_tx, pub_notify_rx) = mpsc::channel::<RecordedPublish>(64);
        let (sub_notify_tx, sub_notify_rx) = mpsc::channel::<String>(32);

        let state_bg = Arc::clone(&state);
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            run_broker_connection(
                stream,
                state_bg,
                inject_rx,
                pub_notify_tx,
                sub_notify_tx,
            )
            .await;
        });

        Self {
            port,
            state,
            inject_tx,
            pub_notify_rx: Mutex::new(pub_notify_rx),
            sub_notify_rx: Mutex::new(sub_notify_rx),
        }
    }

    async fn publish_to_client(&self, topic: &str, payload: &[u8]) {
        self.inject_tx
            .send((topic.to_string(), payload.to_vec()))
            .await
            .unwrap();
    }

    async fn wait_for_publish<F>(&self, predicate: F) -> RecordedPublish
    where
        F: Fn(&RecordedPublish) -> bool,
    {
        let mut rx = self.pub_notify_rx.lock().await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(pub_msg) = rx.recv().await {
                if predicate(&pub_msg) {
                    return pub_msg;
                }
            }
            panic!("broker publish notification channel closed before matching message");
        })
        .await
        .expect("timed out waiting for expected MQTT publish")
    }

    async fn wait_for_subscription(&self, expected: &str) {
        {
            let guard = self.state.lock().await;
            if guard.subscriptions.iter().any(|s| s == expected) {
                return;
            }
        }
        let mut rx = self.sub_notify_rx.lock().await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(filter) = rx.recv().await {
                if filter == expected {
                    return;
                }
            }
            panic!("broker subscription notification channel closed before {expected}");
        })
        .await
        .expect("timed out waiting for MQTT subscription");
    }

    async fn captured_will(&self) -> Option<RecordedWill> {
        self.state.lock().await.will.clone()
    }
}

async fn read_remaining_length(stream: &mut TcpStream) -> std::io::Result<usize> {
    let mut multiplier = 1usize;
    let mut value = 0usize;
    loop {
        let byte = stream.read_u8().await?;
        value += usize::from(byte & 0x7F) * multiplier;
        if (byte & 0x80) == 0 {
            return Ok(value);
        }
        multiplier *= 128;
    }
}

fn encode_remaining_length(mut len: usize, out: &mut Vec<u8>) {
    loop {
        let mut byte = (len % 128) as u8;
        len /= 128;
        if len > 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if len == 0 {
            break;
        }
    }
}

fn read_mqtt_string(buf: &[u8], pos: &mut usize) -> String {
    let len = u16::from_be_bytes([buf[*pos], buf[*pos + 1]]) as usize;
    *pos += 2;
    let s = std::str::from_utf8(&buf[*pos..*pos + len])
        .unwrap()
        .to_string();
    *pos += len;
    s
}

fn read_mqtt_bytes(buf: &[u8], pos: &mut usize) -> Vec<u8> {
    let len = u16::from_be_bytes([buf[*pos], buf[*pos + 1]]) as usize;
    *pos += 2;
    let data = buf[*pos..*pos + len].to_vec();
    *pos += len;
    data
}

fn build_publish_packet(topic: &str, payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(2 + topic.len() + payload.len());
    body.extend_from_slice(&(topic.len() as u16).to_be_bytes());
    body.extend_from_slice(topic.as_bytes());
    body.extend_from_slice(payload);

    let mut pkt = Vec::with_capacity(1 + 4 + body.len());
    pkt.push(0x30); // PUBLISH, QoS 0, retain 0
    encode_remaining_length(body.len(), &mut pkt);
    pkt.extend_from_slice(&body);
    pkt
}

async fn run_broker_connection(
    mut stream: TcpStream,
    state: Arc<Mutex<BrokerState>>,
    mut inject_rx: mpsc::Receiver<(String, Vec<u8>)>,
    pub_notify_tx: mpsc::Sender<RecordedPublish>,
    sub_notify_tx: mpsc::Sender<String>,
) {
    loop {
        tokio::select! {
            maybe_inject = inject_rx.recv() => {
                if let Some((topic, payload)) = maybe_inject {
                    let pkt = build_publish_packet(&topic, &payload);
                    if stream.write_all(&pkt).await.is_err() {
                        break;
                    }
                }
            }
            header_res = stream.read_u8() => {
                let header = match header_res {
                    Ok(h) => h,
                    Err(_) => break,
                };
                let packet_type = header >> 4;
                let flags = header & 0x0F;
                let rem_len = match read_remaining_length(&mut stream).await {
                    Ok(n) => n,
                    Err(_) => break,
                };
                let mut body = vec![0u8; rem_len];
                if rem_len > 0 && stream.read_exact(&mut body).await.is_err() {
                    break;
                }

                match packet_type {
                    // CONNECT
                    1 => {
                        let mut pos = 0;
                        let _proto_name = read_mqtt_string(&body, &mut pos);
                        let _proto_level = body[pos];
                        pos += 1;
                        let connect_flags = body[pos];
                        pos += 1;
                        let _keep_alive = u16::from_be_bytes([body[pos], body[pos + 1]]);
                        pos += 2;
                        let _client_id = read_mqtt_string(&body, &mut pos);

                        if (connect_flags & 0x04) != 0 {
                            let will_retain = (connect_flags & 0x20) != 0;
                            let will_topic = read_mqtt_string(&body, &mut pos);
                            let will_payload = read_mqtt_bytes(&body, &mut pos);
                            state.lock().await.will = Some(RecordedWill {
                                topic: will_topic,
                                payload: will_payload,
                                retain: will_retain,
                            });
                        }

                        // CONNACK: session present = 0, return code = 0
                        if stream.write_all(&[0x20, 0x02, 0x00, 0x00]).await.is_err() {
                            break;
                        }
                    }
                    // PUBLISH
                    3 => {
                        let retain = (flags & 0x01) != 0;
                        let qos = (flags >> 1) & 0x03;
                        let mut pos = 0;
                        let topic = read_mqtt_string(&body, &mut pos);
                        let mut pkt_id = None;
                        if qos > 0 {
                            pkt_id = Some([body[pos], body[pos + 1]]);
                            pos += 2;
                        }
                        let payload = body[pos..].to_vec();
                        let recorded = RecordedPublish {
                            topic,
                            payload,
                            retain,
                        };
                        state.lock().await.publishes.push(recorded.clone());
                        let _ = pub_notify_tx.send(recorded).await;

                        if qos == 1
                            && let Some(id) = pkt_id
                            && stream.write_all(&[0x40, 0x02, id[0], id[1]]).await.is_err()
                        {
                            break;
                        }
                    }
                    // SUBSCRIBE
                    8 => {
                        let mut pos = 0;
                        let pkt_id = [body[pos], body[pos + 1]];
                        pos += 2;
                        let mut granted = Vec::new();
                        while pos < body.len() {
                            let filter = read_mqtt_string(&body, &mut pos);
                            let qos = body[pos];
                            pos += 1;
                            state.lock().await.subscriptions.push(filter.clone());
                            let _ = sub_notify_tx.send(filter).await;
                            granted.push(qos.min(1));
                        }
                        let mut suback = Vec::with_capacity(4 + granted.len());
                        suback.push(0x90);
                        encode_remaining_length(2 + granted.len(), &mut suback);
                        suback.extend_from_slice(&pkt_id);
                        suback.extend_from_slice(&granted);
                        if stream.write_all(&suback).await.is_err() {
                            break;
                        }
                    }
                    // PINGREQ
                    12 => {
                        if stream.write_all(&[0xD0, 0x00]).await.is_err() {
                            break;
                        }
                    }
                    // DISCONNECT
                    14 => break,
                    _ => {}
                }
            }
        }
    }
}

#[tokio::test]
async fn test_e2e_mock_daemon_with_mqtt_broker() {
    let broker = TestBroker::start().await;

    let display_cfg = DisplayConfig {
        width: 64,
        height: 64,
        rotation: Rotation::Rot90,
        jpeg_quality: 90,
        font_path: None,
        icons_dir: None,
    };
    let renderer = Arc::new(KeyRenderer::from_config(&display_cfg).unwrap());
    let router = CoreRouter::new(
        "test-s6".to_string(),
        vec!["work".to_string(), "obs".to_string()],
        "work".to_string(),
        ProfileSwitchMode::Cycle,
        80,
    );

    let mqtt_cfg = MqttConfig {
        host: "127.0.0.1".to_string(),
        port: broker.port,
        client_id: "test-bridge".to_string(),
        keep_alive_secs: 30,
        username: None,
        password: None,
    };

    let (mock_device, mock_handle) = MockDevice::new();
    let device: Arc<dyn DeckDevice> = Arc::new(mock_device);

    let (hw_event_tx, hw_event_rx) = mpsc::channel(64);
    let (hw_connected_tx, hw_connected_rx) = mpsc::channel(8);
    let (hw_cmd_tx, hw_cmd_rx) = mpsc::channel(64);
    let (mqtt_in_tx, mqtt_in_rx) = mpsc::channel(64);
    let (mqtt_out_tx, mqtt_out_rx) = mpsc::channel(64);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let mqtt_task = tokio::spawn(run_mqtt_worker(
        mqtt_cfg,
        "test-s6".to_string(),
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
    let hw_task = tokio::spawn(daemon::run_with_mock_device(
        device,
        hw_event_tx,
        hw_connected_tx,
        hw_cmd_rx,
        shutdown_rx.clone(),
    ));

    // Wait for initial hardware flush (6 keys).
    mock_handle.wait_for_render_count(DISPLAY_KEY_COUNT).await;
    assert_eq!(mock_handle.brightness().await, 80);

    // Wait for online status + subscriptions + initial retained profile/state.
    let online = broker
        .wait_for_publish(|p| p.topic == "deck/_system/test-s6/status" && p.payload == b"online")
        .await;
    assert!(online.retain);

    let will = broker.captured_will().await.expect("LWT must be set");
    assert_eq!(will.topic, "deck/_system/test-s6/status");
    assert_eq!(will.payload, b"offline");
    assert!(will.retain);

    broker.wait_for_subscription("deck/+/test-s6/key/+/set").await;
    broker.wait_for_subscription("deck/_system/test-s6/+/set").await;

    let initial_profile = broker
        .wait_for_publish(|p| p.topic == "deck/_system/test-s6/profile/state")
        .await;
    assert_eq!(initial_profile.payload, b"work");
    assert!(initial_profile.retain);

    // Background profile update: obs key 2 must NOT overwrite work key 2 on device.
    let key2_before = mock_handle.key_image(2).await.unwrap();
    let count_before_bg = mock_handle.render_count();
    broker
        .publish_to_client(
            "deck/obs/test-s6/key/2/set",
            br##"{"label":"REC","bg":"#cc0000"}"##,
        )
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(mock_handle.render_count(), count_before_bg);
    assert_eq!(mock_handle.key_image(2).await.unwrap(), key2_before);

    // Active profile update: work key 0 MUST render immediately.
    let count_before_active = mock_handle.render_count();
    broker
        .publish_to_client(
            "deck/work/test-s6/key/0/set",
            br##"{"label":"BUILD","bg":"#0044aa"}"##,
        )
        .await;
    mock_handle
        .wait_for_render_count(count_before_active + 1)
        .await;
    let work_key0_jpeg = mock_handle.key_image(0).await.unwrap();
    let decoded = image::load_from_memory(&work_key0_jpeg).unwrap();
    assert_eq!(decoded.width(), 64);
    assert_eq!(decoded.height(), 64);

    // Hardware key press routes to active profile "work".
    mock_handle
        .inject_event(HardwareEvent::KeyDown { key: 0 })
        .await
        .unwrap();
    let ev = broker
        .wait_for_publish(|p| p.topic == "deck/work/test-s6/key/0/event")
        .await;
    assert_eq!(ev.payload, br#"{"event":"down"}"#);
    assert!(!ev.retain);

    // scene_0 press cycles to "obs", publishes retained profile/state, and flushes all 6 keys.
    let count_before_switch = mock_handle.render_count();
    mock_handle
        .inject_event(HardwareEvent::SceneDown { scene: 0 })
        .await
        .unwrap();
    let switched = broker
        .wait_for_publish(|p| p.topic == "deck/_system/test-s6/profile/state" && p.payload == b"obs")
        .await;
    assert!(switched.retain);
    mock_handle
        .wait_for_render_count(count_before_switch + DISPLAY_KEY_COUNT)
        .await;
    // The previously staged background update for obs key 2 is now rendered!
    let obs_key2_jpeg = mock_handle.key_image(2).await.unwrap();
    assert_ne!(obs_key2_jpeg, key2_before);
    let decoded_obs = image::load_from_memory(&obs_key2_jpeg).unwrap();
    assert_eq!(decoded_obs.width(), 64);
    assert_eq!(decoded_obs.height(), 64);

    // Subsequent key press now routes to "obs".
    mock_handle
        .inject_event(HardwareEvent::KeyDown { key: 2 })
        .await
        .unwrap();
    let ev_obs = broker
        .wait_for_publish(|p| p.topic == "deck/obs/test-s6/key/2/event")
        .await;
    assert_eq!(ev_obs.payload, br#"{"event":"down"}"#);

    // Graceful shutdown publishes retained "offline".
    let _ = shutdown_tx.send(true);
    let offline = broker
        .wait_for_publish(|p| p.topic == "deck/_system/test-s6/status" && p.payload == b"offline")
        .await;
    assert!(offline.retain);

    let _ = tokio::join!(hw_task, core_task, mqtt_task);
}
