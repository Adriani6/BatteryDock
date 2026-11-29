//! Logitech G PRO X 2 LIGHTSPEED headset (receiver `046d:0af7`).
//!
//! The receiver does not speak HID++. It uses 64-byte frames with report ID `0x51` on the
//! vendor usage page `0xFFA0`, as documented by HeadsetControl and the Linux
//! `hid-logitech-headset` battery patch. Offsets below include the report ID at byte 0.

use super::{with_hid_api, BatterySource, DeviceBattery, DeviceType};
use std::time::{Duration, Instant};

pub const PROX2_VID: u16 = 0x046D;
pub const PROX2_PID: u16 = 0x0AF7;
pub const PROX2_USAGE_PAGE: u16 = 0xFFA0;
const REPORT_ID: u8 = 0x51;
const FRAME_LEN: usize = 64;

/// Fixed battery request: no handshake is needed before it.
pub const BATTERY_REQUEST: [u8; 10] = [0x51, 0x08, 0x00, 0x03, 0x1a, 0x00, 0x03, 0x00, 0x04, 0x0a];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProX2Frame {
    /// Battery reply: level 0-100 and charging state.
    Battery { level: u8, charging: bool },
    /// Power event saying the headset has been switched off.
    PoweredOff,
    /// Acknowledgement or any other frame we don't use.
    Ignored,
}

/// Parses one input frame read from the receiver.
pub fn parse_prox2_frame(frame: &[u8]) -> ProX2Frame {
    if frame.len() < 2 || frame[0] != REPORT_ID {
        return ProX2Frame::Ignored;
    }
    match frame[1] {
        // Battery frame: byte 8 tags the battery feature, level at byte 10, state at byte 12.
        0x0b if frame.len() >= 13 && frame[8] == 0x04 && frame[10] <= 100 => ProX2Frame::Battery {
            level: frame[10],
            charging: frame[12] == 0x02,
        },
        // Power frame: byte 6 is zero once the headset is switched off.
        0x05 if frame.len() >= 7 && frame[6] == 0x00 => ProX2Frame::PoweredOff,
        _ => ProX2Frame::Ignored,
    }
}

pub fn build_battery_request() -> [u8; FRAME_LEN] {
    let mut req = [0u8; FRAME_LEN];
    req[..BATTERY_REQUEST.len()].copy_from_slice(&BATTERY_REQUEST);
    req
}

/// Outcome of one poll of a PRO X 2 receiver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProX2Reading {
    Battery { level: u8, charging: bool },
    PoweredOff,
    NoAnswer,
}

/// Sends the battery request on an open receiver handle and reads up to a few replies.
/// `trace` receives every raw frame (used by `--diagnose`).
pub fn query_prox2_battery(
    device: &hidapi::HidDevice,
    mut trace: impl FnMut(&str, &[u8]),
) -> ProX2Reading {
    // Drop stale unsolicited frames so the reply we parse belongs to this request
    let mut buf = [0u8; FRAME_LEN];
    for _ in 0..8 {
        match device.read_timeout(&mut buf, 0) {
            Ok(n) if n > 0 => trace("stale", &buf[..n]),
            _ => break,
        }
    }

    let req = build_battery_request();
    if device.write(&req).is_err() {
        trace("write failed", &req[..BATTERY_REQUEST.len()]);
        return ProX2Reading::NoAnswer;
    }
    trace("sent", &req[..BATTERY_REQUEST.len()]);

    let deadline = Instant::now() + Duration::from_millis(900);
    let mut reads = 0;
    while reads < 6 && Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now()).as_millis() as i32;
        let Ok(n) = device.read_timeout(&mut buf, left.clamp(1, 300)) else {
            break;
        };
        if n == 0 {
            continue;
        }
        reads += 1;
        trace("recv", &buf[..n]);
        match parse_prox2_frame(&buf[..n]) {
            ProX2Frame::Battery { level, charging } => {
                return ProX2Reading::Battery { level, charging }
            }
            ProX2Frame::PoweredOff => return ProX2Reading::PoweredOff,
            ProX2Frame::Ignored => {}
        }
    }
    ProX2Reading::NoAnswer
}

pub fn device_id(path_hash: u64) -> String {
    format!("logi_prox2_{:04x}_{path_hash:08x}", PROX2_PID)
}

/// Polls every connected PRO X 2 receiver. A switched-off headset comes back with
/// `is_connected = false` so the engine removes it instead of showing a stale reading.
pub fn poll_prox2_devices() -> Vec<DeviceBattery> {
    with_hid_api(|api| {
        let mut out = Vec::new();
        for info in api.device_list() {
            if info.vendor_id() != PROX2_VID
                || info.product_id() != PROX2_PID
                || info.usage_page() != PROX2_USAGE_PAGE
            {
                continue;
            }
            let Ok(device) = api.open_path(info.path()) else {
                continue;
            };
            let id = device_id(stable_hash(info.path().to_bytes()));
            let name = "Logitech PRO X 2 LIGHTSPEED";
            match query_prox2_battery(&device, |_, _| {}) {
                ProX2Reading::Battery { level, charging } => out.push(DeviceBattery::new(
                    id,
                    name,
                    DeviceType::Headset,
                    level,
                    charging,
                    true,
                    BatterySource::LogitechHidpp,
                )),
                ProX2Reading::PoweredOff => out.push(DeviceBattery::new(
                    id,
                    name,
                    DeviceType::Headset,
                    0,
                    false,
                    false,
                    BatterySource::LogitechHidpp,
                )),
                ProX2Reading::NoAnswer => {}
            }
            // One answering interface per receiver is enough
            if out.last().is_some() {
                break;
            }
        }
        out
    })
    .unwrap_or_default()
}

/// FNV-1a: stable across runs (std's hasher is randomly seeded).
pub fn stable_hash(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h & 0xFFFF_FFFF
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad(bytes: &[u8]) -> Vec<u8> {
        let mut v = bytes.to_vec();
        v.resize(FRAME_LEN, 0);
        v
    }

    #[test]
    fn test_request_matches_documented_frame() {
        let req = build_battery_request();
        assert_eq!(req.len(), 64);
        assert_eq!(&req[..10], &[0x51, 0x08, 0x00, 0x03, 0x1a, 0x00, 0x03, 0x00, 0x04, 0x0a]);
        assert!(req[10..].iter().all(|&b| b == 0));
    }

    #[test]
    fn test_parse_kernel_patch_sample_frame() {
        // Sample from the kernel patch (510b000310000600040a3232): 50%, discharging
        let frame = pad(&[0x51, 0x0b, 0x00, 0x03, 0x10, 0x00, 0x06, 0x00, 0x04, 0x0a, 0x32, 0x32]);
        assert_eq!(
            parse_prox2_frame(&frame),
            ProX2Frame::Battery { level: 50, charging: false }
        );
    }

    #[test]
    fn test_parse_charging_power_off_and_ack() {
        let mut charging = pad(&[0x51, 0x0b, 0x00, 0x03, 0x10, 0x00, 0x06, 0x00, 0x04, 0x0a, 87]);
        charging[12] = 0x02;
        assert_eq!(
            parse_prox2_frame(&charging),
            ProX2Frame::Battery { level: 87, charging: true }
        );

        let off = pad(&[0x51, 0x05, 0x00, 0x03, 0x00, 0x00, 0x00]);
        assert_eq!(parse_prox2_frame(&off), ProX2Frame::PoweredOff);

        let on = pad(&[0x51, 0x05, 0x00, 0x03, 0x00, 0x00, 0x01]);
        assert_eq!(parse_prox2_frame(&on), ProX2Frame::Ignored);

        let ack = pad(&[0x51, 0x03, 0x00, 0x03]);
        assert_eq!(parse_prox2_frame(&ack), ProX2Frame::Ignored);
    }

    #[test]
    fn test_parse_rejects_bad_frames() {
        // Wrong report ID
        assert_eq!(parse_prox2_frame(&pad(&[0x11, 0x0b])), ProX2Frame::Ignored);
        // Battery kind but wrong tag
        let wrong_tag = pad(&[0x51, 0x0b, 0, 0, 0, 0, 0, 0, 0x05, 0, 50]);
        assert_eq!(parse_prox2_frame(&wrong_tag), ProX2Frame::Ignored);
        // Out-of-range level
        let bad_level = pad(&[0x51, 0x0b, 0, 0, 0, 0, 0, 0, 0x04, 0, 200]);
        assert_eq!(parse_prox2_frame(&bad_level), ProX2Frame::Ignored);
        // Truncated
        assert_eq!(parse_prox2_frame(&[0x51, 0x0b, 0, 0, 0, 0, 0, 0, 0x04]), ProX2Frame::Ignored);
        assert_eq!(parse_prox2_frame(&[]), ProX2Frame::Ignored);
    }

    #[test]
    fn test_stable_hash_is_deterministic() {
        assert_eq!(stable_hash(b"abc"), stable_hash(b"abc"));
        assert_ne!(stable_hash(b"abc"), stable_hash(b"abd"));
    }
}
