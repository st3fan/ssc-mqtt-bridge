use async_hid::HidBackend;
use futures_lite::StreamExt;

use crate::device::DeviceError;
use crate::device::mirajazz::lookup_known_device;

#[derive(Debug, Clone)]
pub struct ProbedDevice {
    pub vendor_id: u16,
    pub product_id: u16,
    pub usage_page: u16,
    pub usage_id: u16,
    pub serial_number: Option<String>,
    pub name: String,
    pub known_model: Option<&'static str>,
}

pub async fn probe_hid_devices() -> Result<Vec<ProbedDevice>, DeviceError> {
    let backend = HidBackend::default();
    let stream = backend
        .enumerate()
        .await
        .map_err(|e| DeviceError::Io(e.to_string()))?;

    let mut devices: Vec<ProbedDevice> = stream
        .map(|dev| ProbedDevice {
            vendor_id: dev.vendor_id,
            product_id: dev.product_id,
            usage_page: dev.usage_page,
            usage_id: dev.usage_id,
            serial_number: dev.serial_number.clone(),
            name: dev.name.clone(),
            known_model: lookup_known_device(dev.vendor_id, dev.product_id).map(|s| s.name),
        })
        .collect()
        .await;

    devices.sort_by_key(|d| (d.vendor_id, d.product_id, d.usage_page, d.usage_id));
    Ok(devices)
}

pub fn print_probe_table(devices: &[ProbedDevice]) {
    if devices.is_empty() {
        println!("No USB HID devices found.");
        return;
    }

    println!(
        "{:<10} {:<12} {:<16} {:<30} MATCH",
        "VID:PID", "USAGE", "SERIAL", "NAME"
    );
    println!("{}", "-".repeat(96));

    for dev in devices {
        let vid_pid = format!("{:04x}:{:04x}", dev.vendor_id, dev.product_id);
        let usage = format!("{}:{}", dev.usage_page, dev.usage_id);
        let serial = dev.serial_number.as_deref().unwrap_or("-");
        let matched = dev.known_model.unwrap_or("");
        println!(
            "{:<10} {:<12} {:<16} {:<30} {}",
            vid_pid, usage, serial, dev.name, matched
        );
    }
}
