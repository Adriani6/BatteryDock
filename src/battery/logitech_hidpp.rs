use super::{with_hid_api, BatteryCollector, BatterySource, DeviceBattery, DeviceType};
use hidapi::HidDevice;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

pub struct LogitechHidppCollector;

/// Encodes a client-masked RFC 6455 text frame (supports payloads up to 64KB+).
pub fn ws_encode_text_frame(payload: &str) -> Vec<u8> {
    let bytes = payload.as_bytes();
    let len = bytes.len();
    let mask = [0x37u8, 0xFA, 0x21, 0x9C];

    let mut frame = Vec::with_capacity(len + 14);
    frame.push(0x81); // FIN + text frame
    if len < 126 {
        frame.push(0x80 | (len as u8));
    } else if len <= 65535 {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    for (i, &b) in bytes.iter().enumerate() {
        frame.push(b ^ mask[i & 3]);
    }
    frame
}

/// Decodes one complete RFC 6455 frame from `buf`, returning `(opcode, payload, consumed_bytes)`.
pub fn ws_try_decode_frame(buf: &[u8]) -> Option<(u8, Vec<u8>, usize)> {
    if buf.len() < 2 {
        return None;
    }
    let opcode = buf[0] & 0x0F;
    let masked = (buf[1] & 0x80) != 0;
    let mut offset = 2usize;

    let payload_len: usize = match buf[1] & 0x7F {
        n if n < 126 => n as usize,
        126 => {
            if buf.len() < offset + 2 {
                return None;
            }
            let v = u16::from_be_bytes([buf[offset], buf[offset + 1]]) as usize;
            offset += 2;
            v
        }
        _ => {
            if buf.len() < offset + 8 {
                return None;
            }
            let v = u64::from_be_bytes([
                buf[offset],
                buf[offset + 1],
                buf[offset + 2],
                buf[offset + 3],
                buf[offset + 4],
                buf[offset + 5],
                buf[offset + 6],
                buf[offset + 7],
            ]) as usize;
            offset += 8;
            v
        }
    };

    let mask_key = if masked {
        if buf.len() < offset + 4 {
            return None;
        }
        let k = [
            buf[offset],
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
        ];
        offset += 4;
        Some(k)
    } else {
        None
    };

    if buf.len() < offset + payload_len {
        return None;
    }

    let mut payload = buf[offset..offset + payload_len].to_vec();
    if let Some(k) = mask_key {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= k[i & 3];
        }
    }
    Some((opcode, payload, offset + payload_len))
}

fn ws_read_matching_json(
    stream: &mut TcpStream,
    rx_buf: &mut Vec<u8>,
    expected_path: &str,
    timeout: Duration,
) -> Option<String> {
    let deadline = Instant::now() + timeout;
    let mut chunk = [0u8; 4096];

    loop {
        // First drain any already-buffered frames
        while let Some((opcode, payload, consumed)) = ws_try_decode_frame(rx_buf) {
            rx_buf.drain(..consumed);

            match opcode {
                0x8 => return None, // Connection close
                0x9 => {
                    // Respond to Ping with masked Pong
                    let mut pong = vec![0x8A, 0x80 | (payload.len().min(125) as u8), 0, 0, 0, 0];
                    pong.extend_from_slice(&payload[..payload.len().min(125)]);
                    let _ = stream.write_all(&pong);
                }
                0x0..=0x2 => {
                    let text = String::from_utf8_lossy(&payload).to_string();
                    if text.contains(expected_path) {
                        return Some(text);
                    }
                }
                _ => {}
            }
        }

        if Instant::now() >= deadline {
            return None;
        }

        match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(n) => rx_buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                if Instant::now() >= deadline {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}

fn find_json_field_value_start<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{}\"", key);
    let mut search_from = 0usize;
    while let Some(rel) = json[search_from..].find(&needle) {
        let after_key = search_from + rel + needle.len();
        let rest = json[after_key..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':') {
            return Some(after_colon.trim_start());
        }
        search_from = after_key;
    }
    None
}

fn parse_json_string_field(json: &str, key: &str) -> Option<String> {
    let val = find_json_field_value_start(json, key)?;
    let inner = val.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => {
                if let Some(esc) = chars.next() {
                    out.push(match esc {
                        '"' => '"',
                        '\\' => '\\',
                        '/' => '/',
                        'n' => '\n',
                        't' => '\t',
                        other => other,
                    });
                }
            }
            other => out.push(other),
        }
    }
    None
}

fn parse_json_bool_field(json: &str, key: &str) -> Option<bool> {
    let val = find_json_field_value_start(json, key)?;
    if val.starts_with("true") {
        Some(true)
    } else if val.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn parse_json_number_u8(json: &str, key: &str) -> Option<u8> {
    let val = find_json_field_value_start(json, key)?;
    let end = val
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(val.len());
    if end == 0 {
        return None;
    }
    let num: f32 = val[..end].parse().ok()?;
    Some(num.round().clamp(0.0, 100.0) as u8)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhubDeviceInfo {
    pub id: String,
    pub name: String,
    pub has_battery: bool,
}

/// Splits top-level device objects inside G HUB `/devices/list` JSON and extracts id, display name,
/// and whether the device supports battery reporting.
pub fn parse_ghub_devices_list(json: &str) -> Vec<GhubDeviceInfo> {
    let mut devices = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();

    // Locate `"deviceInfos"` array if present, otherwise scan from start
    let slice = if let Some(val) = find_json_field_value_start(json, "deviceInfos") {
        val
    } else {
        json
    };

    let bytes = slice.as_bytes();
    let mut i = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    let mut depth = 0i32;
    let mut obj_start: Option<usize> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'{' => {
                    if depth == 0 {
                        obj_start = Some(i);
                    }
                    depth += 1;
                }
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        if let Some(start) = obj_start.take() {
                            let obj = &slice[start..=i];
                            if let Some(id) = parse_json_string_field(obj, "id") {
                                if id.starts_with("dev") && seen_ids.insert(id.clone()) {
                                    let raw_name =
                                        parse_json_string_field(obj, "extendedDisplayName")
                                            .or_else(|| parse_json_string_field(obj, "displayName"))
                                            .unwrap_or_else(|| format!("Logitech Device {}", id));
                                    let name = if raw_name.to_ascii_lowercase().contains("logitech")
                                    {
                                        raw_name
                                    } else {
                                        format!("Logitech {}", raw_name)
                                    };
                                    let has_battery =
                                        parse_json_bool_field(obj, "hasBatteryStatus")
                                            .unwrap_or_else(|| {
                                                find_json_field_value_start(obj, "capabilities")
                                                    .is_none()
                                            });
                                    devices.push(GhubDeviceInfo {
                                        id,
                                        name,
                                        has_battery,
                                    });
                                }
                            }
                        }
                    }
                }
                b']' if depth == 0 && obj_start.is_none() => break,
                _ => {}
            }
        }
        i += 1;
    }

    devices
}

/// Parses a G HUB `/battery/{id}/state` JSON response, returning `Some((percentage, is_charging))`.
pub fn parse_ghub_battery_state(json: &str, expected_path: &str) -> Option<(u8, bool)> {
    if !json.contains(expected_path) {
        return None;
    }
    let code = parse_json_string_field(json, "code")?;
    if !code.eq_ignore_ascii_case("SUCCESS") {
        return None;
    }
    if parse_json_bool_field(json, "isBatteryRemoved") == Some(true) {
        return None;
    }
    let pct = parse_json_number_u8(json, "percentage")?;
    let charging = parse_json_bool_field(json, "charging").unwrap_or(false);
    Some((pct, charging))
}

/// Validates and parses an HID++ 2.0 battery status reply (`0x1004` get_status or `0x1000` getBatteryLevelStatus).
pub fn parse_hidpp_battery_response_for_feature(
    resp: &[u8],
    expected_dev_idx: u8,
    expected_feat_idx: u8,
    expected_sw_id: u8,
    is_unified_battery: bool,
) -> Option<(u8, bool)> {
    if resp.len() < 7 {
        return None;
    }
    if resp[0] != 0x11 || resp[1] != expected_dev_idx || resp[2] != expected_feat_idx {
        return None;
    }
    if (resp[3] & 0x0F) != (expected_sw_id & 0x0F) {
        return None;
    }
    let pct = resp[4].min(100);
    let charging = if is_unified_battery {
        // 0x1004: 1=charging, 2=charging_slow, 3=charge_complete (plugged in); 4=charging_error
        matches!(resp[6], 1..=3)
    } else {
        // 0x1000: 1=recharging, 2=final_stage, 3=charge_complete, 4=recharging_below_optimal
        matches!(resp[6], 1..=4)
    };
    Some((pct, charging))
}

#[allow(dead_code)]
pub fn parse_hidpp_battery_response(
    resp: &[u8],
    expected_dev_idx: u8,
    expected_feat_idx: u8,
    expected_sw_id: u8,
) -> Option<(u8, bool)> {
    parse_hidpp_battery_response_for_feature(
        resp,
        expected_dev_idx,
        expected_feat_idx,
        expected_sw_id,
        false,
    )
}

/// How long to wait for the first reply from a device slot. A wireless mouse waking
/// from sleep can take well over 500 ms to answer through its receiver.
const SLOT_WAKE_TIMEOUT_MS: u64 = 700;
/// First-reply wait for a slot that has answered before, so a sleeping device is still found.
const PAIRED_WAKE_TIMEOUT_MS: u64 = 1500;
/// Wait for follow-up replies once the slot has answered.
const REPLY_TIMEOUT_MS: u64 = 250;

/// Slots seen answering this session, keyed by (product id, slot). Includes replies that
/// arrived too late, while a later slot was being asked.
static ANSWERED_SLOTS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashSet<(u16, u8)>>,
> = std::sync::OnceLock::new();

fn note_slot_answered(pid: u16, dev_idx: u8) {
    if let Ok(mut set) = ANSWERED_SLOTS.get_or_init(Default::default).lock() {
        set.insert((pid, dev_idx));
    }
}

fn slot_has_answered(pid: u16, dev_idx: u8) -> bool {
    ANSWERED_SLOTS
        .get_or_init(Default::default)
        .lock()
        .is_ok_and(|set| set.contains(&(pid, dev_idx)))
}

fn trace_hidpp(label: &str, pid: u16, bytes: &[u8]) {
    if crate::diag::hid_trace_enabled() {
        crate::diag::log(&format!(
            "  hid++ pid={pid:04x} {label}: {}",
            crate::diag::hex(bytes)
        ));
    }
}

/// Writes `req`, then reads until a reply for `dev_idx` passes `accept` or the deadline passes.
/// HID++ error replies (feature byte 0xFF) end the wait early.
fn hidpp_transact(
    device: &HidDevice,
    pid: u16,
    req: &[u8; 20],
    timeout_ms: u64,
    mut accept: impl FnMut(&[u8]) -> bool,
) -> HidppReply {
    if device.write(req).is_err() {
        return HidppReply::NoAnswer;
    }
    trace_hidpp("sent", pid, req);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut resp = [0u8; 20];
    while Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now()).as_millis() as i32;
        let Ok(n) = device.read_timeout(&mut resp, left.max(1)) else {
            break;
        };
        if n == 0 {
            continue;
        }
        trace_hidpp("recv", pid, &resp[..n]);
        if n >= 7 && resp[0] == 0x11 && resp[1] != req[1] && resp[2] != 0xFF {
            // A late reply from a slot asked earlier: that device is there, just slow to wake
            note_slot_answered(pid, resp[1]);
        }
        if n < 7 || resp[0] != 0x11 || resp[1] != req[1] {
            continue;
        }
        if resp[2] != 0xFF {
            note_slot_answered(pid, req[1]);
        }
        if resp[2] == 0xFF {
            return HidppReply::Error(resp[5]);
        }
        if accept(&resp[..n]) {
            return HidppReply::Ok(resp);
        }
    }
    HidppReply::NoAnswer
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HidppReply {
    Ok([u8; 20]),
    Error(u8),
    NoAnswer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FeatureLookup {
    Index(u8),
    NotSupported,
    /// Nothing answered: no device paired in this slot, or it is asleep.
    NoAnswer,
}

fn query_hidpp_feature_index(
    device: &HidDevice,
    pid: u16,
    dev_idx: u8,
    feature: u16,
    sw_id: u8,
    timeout_ms: u64,
) -> FeatureLookup {
    let mut req = [0u8; 20];
    req[0] = 0x11;
    req[1] = dev_idx;
    req[2] = 0x00; // Root feature 0x0000
    req[3] = sw_id & 0x0F; // Function 0: getFeature(featureID)
    req[4] = (feature >> 8) as u8;
    req[5] = (feature & 0xFF) as u8;

    match hidpp_transact(device, pid, &req, timeout_ms, |r| {
        r[2] == 0x00 && (r[3] & 0x0F) == (sw_id & 0x0F)
    }) {
        HidppReply::Ok(r) if r[4] != 0 => FeatureLookup::Index(r[4]),
        HidppReply::Ok(_) | HidppReply::Error(_) => FeatureLookup::NotSupported,
        HidppReply::NoAnswer => FeatureLookup::NoAnswer,
    }
}

/// Reads the device's own name via HID++ feature `0x0005` (DeviceNameType), e.g.
/// "PRO X SUPERLIGHT 2", instead of the receiver's product string ("USB Receiver").
fn query_hidpp_device_name(device: &HidDevice, pid: u16, dev_idx: u8, sw_id: u8) -> Option<(String, Option<u8>)> {
    let FeatureLookup::Index(feat) =
        query_hidpp_feature_index(device, pid, dev_idx, 0x0005, sw_id, REPLY_TIMEOUT_MS)
    else {
        return None;
    };
    let call = |function: u8, param: u8| -> Option<[u8; 20]> {
        let mut req = [0u8; 20];
        req[0] = 0x11;
        req[1] = dev_idx;
        req[2] = feat;
        req[3] = ((function & 0x0F) << 4) | (sw_id & 0x0F);
        req[4] = param;
        match hidpp_transact(device, pid, &req, REPLY_TIMEOUT_MS, |r| {
            r[2] == feat && (r[3] >> 4) == function
        }) {
            HidppReply::Ok(r) => Some(r),
            _ => None,
        }
    };

    let len = call(0, 0)?[4] as usize;
    if len == 0 || len > 64 {
        return None;
    }
    let mut name = Vec::with_capacity(len);
    while name.len() < len {
        let chunk = call(1, name.len() as u8)?;
        let take = (len - name.len()).min(16);
        name.extend_from_slice(&chunk[4..4 + take]);
    }
    let name = String::from_utf8_lossy(&name)
        .trim_matches(char::from(0))
        .trim()
        .to_string();
    let dev_type = call(2, 0).map(|r| r[4]);
    if name.is_empty() {
        None
    } else {
        Some((name, dev_type))
    }
}

/// Maps the HID++ 0x0005 device type code to our device type.
pub fn device_type_from_hidpp_code(code: u8) -> DeviceType {
    match code {
        0 | 2 => DeviceType::Keyboard,
        3..=5 => DeviceType::Mouse,
        8 => DeviceType::Headset,
        9 => DeviceType::Camera,
        10 => DeviceType::Wheel,
        11 | 12 => DeviceType::Gamepad,
        _ => DeviceType::Unknown,
    }
}

fn query_hidpp_battery_feature(
    device: &HidDevice,
    dev_idx: u8,
    feat_idx: u8,
    function_id: u8,
    sw_id: u8,
    is_unified_battery: bool,
) -> Option<(u8, bool)> {
    let mut req = [0u8; 20];
    req[0] = 0x11;
    req[1] = dev_idx;
    req[2] = feat_idx;
    req[3] = ((function_id & 0x0F) << 4) | (sw_id & 0x0F);

    device.write(&req).ok()?;
    let mut resp = [0u8; 20];
    for _ in 0..5 {
        let Ok(n) = device.read_timeout(&mut resp, REPLY_TIMEOUT_MS as i32) else {
            break;
        };
        if n < 7 || resp[0] != 0x11 || resp[1] != dev_idx {
            continue;
        }
        if resp[2] == 0xFF {
            return None;
        }
        if let Some(parsed) = parse_hidpp_battery_response_for_feature(
            &resp[..n],
            dev_idx,
            feat_idx,
            sw_id,
            is_unified_battery,
        ) {
            return Some(parsed);
        }
    }
    None
}

/// Queries HID++ 2.0 feature `0x1001` (BatteryVoltage) used by Logitech wireless headsets (G733, G935, G533).
fn query_hidpp_voltage_feature(
    device: &HidDevice,
    dev_idx: u8,
    feat_idx: u8,
    sw_id: u8,
) -> Option<(u8, bool)> {
    let mut req = [0u8; 20];
    req[0] = 0x11;
    req[1] = dev_idx;
    req[2] = feat_idx;
    req[3] = sw_id & 0x0F; // Function 0: getBatteryVoltage

    device.write(&req).ok()?;
    let mut resp = [0u8; 20];
    for _ in 0..5 {
        let Ok(n) = device.read_timeout(&mut resp, 80) else {
            break;
        };
        if n < 7 || resp[0] != 0x11 || resp[1] != dev_idx {
            continue;
        }
        if resp[2] == 0xFF {
            return None;
        }
        if resp[2] == feat_idx && (resp[3] & 0x0F) == (sw_id & 0x0F) {
            let mv = u16::from_be_bytes([resp[4], resp[5]]);
            if mv == 0 {
                return None;
            }
            let flags = resp[6];
            let charging = (flags & 0x80) != 0 || matches!(flags & 0x07, 1 | 2 | 3);
            // Map typical Li-ion 3.45V..4.15V to 0..100%
            let pct = (((mv as i32 - 3450) * 100) / 700).clamp(0, 100) as u8;
            return Some((pct, charging));
        }
    }
    None
}

/// Queries HID++ 2.0 feature `0x1F20` (ADC Measurement) used by Logitech G733 / G935 / PRO X headsets.
fn query_hidpp_adc_1f20_feature(
    device: &HidDevice,
    dev_idx: u8,
    feat_idx: u8,
    sw_id: u8,
) -> Option<(u8, bool)> {
    let mut req = [0u8; 20];
    req[0] = 0x11;
    req[1] = dev_idx;
    req[2] = feat_idx;
    req[3] = sw_id & 0x0F; // Function 0: getAdcMeasurement

    device.write(&req).ok()?;
    let mut resp = [0u8; 20];
    for _ in 0..5 {
        let Ok(n) = device.read_timeout(&mut resp, 80) else {
            break;
        };
        if n < 7 || resp[0] != 0x11 || resp[1] != dev_idx {
            continue;
        }
        if resp[2] == 0xFF {
            return None;
        }
        if resp[2] == feat_idx && (resp[3] & 0x0F) == (sw_id & 0x0F) {
            let mv = u16::from_be_bytes([resp[4], resp[5]]);
            let flags = resp[6];
            if mv == 0 || flags == 0 {
                return None;
            }
            let charging = (flags & 0x02) != 0 || flags == 0x03 || flags == 0x07;
            let pct = (((mv as i32 - 3500) * 100) / 700).clamp(0, 100) as u8;
            return Some((pct, charging));
        }
    }
    None
}

impl LogitechHidppCollector {
    pub fn new() -> Self {
        Self
    }

    /// Queries Logitech G HUB's local WebSocket IPC server on port 9010 if active.
    fn poll_ghub_ws() -> Option<Vec<DeviceBattery>> {
        let mut stream = TcpStream::connect("127.0.0.1:9010").ok()?;
        stream
            .set_read_timeout(Some(Duration::from_millis(800)))
            .ok()?;
        stream
            .set_write_timeout(Some(Duration::from_millis(800)))
            .ok()?;

        let handshake = "GET / HTTP/1.1\r\n\
Host: 127.0.0.1:9010\r\n\
Upgrade: websocket\r\n\
Connection: Upgrade\r\n\
Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
Sec-WebSocket-Version: 13\r\n\
Sec-WebSocket-Protocol: json\r\n\
Origin: file://\r\n\r\n";

        stream.write_all(handshake.as_bytes()).ok()?;

        // Read until end of HTTP 101 headers cleanly, keeping any trailing WS bytes in rx_buf
        let mut raw = Vec::with_capacity(2048);
        let mut tmp = [0u8; 1024];
        let header_end;
        loop {
            let n = stream.read(&mut tmp).ok()?;
            if n == 0 {
                return None;
            }
            raw.extend_from_slice(&tmp[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
            if raw.len() > 8192 {
                return None;
            }
        }

        let headers = String::from_utf8_lossy(&raw[..header_end]);
        if !headers.contains("101 Switching Protocols") {
            return None;
        }

        let mut rx_buf = raw[header_end..].to_vec();

        // 1. Query actual connected/known devices from /devices/list
        let list_req = r#"{"verb":"GET","path":"/devices/list"}"#;
        stream.write_all(&ws_encode_text_frame(list_req)).ok()?;

        let dev_infos = if let Some(list_json) = ws_read_matching_json(
            &mut stream,
            &mut rx_buf,
            "/devices/list",
            Duration::from_millis(1000),
        ) {
            parse_ghub_devices_list(&list_json)
        } else {
            Vec::new()
        };

        let query_targets: Vec<GhubDeviceInfo> = if dev_infos.is_empty() {
            (0..=3)
                .map(|slot| GhubDeviceInfo {
                    id: format!("dev{:08x}", slot),
                    name: format!("Logitech Wireless Device #{}", slot + 1),
                    has_battery: true,
                })
                .collect()
        } else {
            dev_infos.into_iter().filter(|d| d.has_battery).collect()
        };

        // 2. Query /battery/{id}/state for each battery-capable device
        let mut results = Vec::new();
        for target in query_targets {
            let bat_path = format!("/battery/{}/state", target.id);
            let bat_req = format!(r#"{{"verb":"GET","path":"{}"}}"#, bat_path);
            if stream.write_all(&ws_encode_text_frame(&bat_req)).is_err() {
                break;
            }
            if let Some(bat_json) = ws_read_matching_json(
                &mut stream,
                &mut rx_buf,
                &bat_path,
                Duration::from_millis(800),
            ) {
                if let Some((pct, charging)) = parse_ghub_battery_state(&bat_json, &bat_path) {
                    results.push(DeviceBattery::new(
                        format!("ghub_{}", target.id),
                        target.name.clone(),
                        DeviceType::guess_from_name(&target.name),
                        pct,
                        charging,
                        true,
                        BatterySource::LogitechHidpp,
                    ));
                }
            }
        }

        if results.is_empty() {
            None
        } else {
            Some(results)
        }
    }

    /// Queries Logitech devices directly via HID++ 2.0. Runs alongside G HUB, because G HUB
    /// often reports only some devices (e.g. a headset but not a PRO X SUPERLIGHT 2).
    fn query_direct_hidpp() -> Vec<DeviceBattery> {
        with_hid_api(move |api| {
            let mut devices = Vec::new();
            let mut seen_keys = std::collections::HashSet::new();
            let now = Instant::now();

            for dev_info in api.device_list() {
                if dev_info.vendor_id() != 0x046D {
                    continue;
                }
                let usage_page = dev_info.usage_page();
                if usage_page != 0xFF00 && usage_page != 0xFF43 {
                    continue;
                }

                let Ok(device) = api.open_path(dev_info.path()) else {
                    continue;
                };

                let pid = dev_info.product_id();
                let sw_id = 0x01;
                let base_name = dev_info
                    .product_string()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Logitech Wireless Device".to_string());
                let path_key = super::logitech_prox2::stable_hash(dev_info.path().to_bytes());
                if crate::diag::hid_trace_enabled() {
                    crate::diag::log(&format!(
                        "hid++ probing pid={pid:04x} usage_page={usage_page:04x} usage={:04x} product={base_name:?}",
                        dev_info.usage()
                    ));
                }

                // Paired device slots first (mouse behind a receiver), then the device itself (0xFF)
                let mut slot_answered = false;
                for dev_idx in [0x01u8, 0x02, 0x03, 0x04, 0xFF] {
                    let dedup_key = (pid, dev_idx);
                    if seen_keys.contains(&dedup_key) || (dev_idx == 0xFF && slot_answered) {
                        continue;
                    }
                    // A slot that has answered before is always asked (and given longer to
                    // wake); only slots that never answered are skipped for a while.
                    let paired = slot_has_answered(pid, dev_idx);
                    if !paired && slot_recently_silent(path_key, dev_idx, now) {
                        continue;
                    }

                    // Prefer Unified Battery 0x1004 (function 1 = get_status),
                    // fallback 0x1000 (function 0), then 0x1001 (BatteryVoltage, used by G733/G935/G533)
                    // and 0x1F20 (ADC). The first lookup waits long enough for a sleeping device to wake.
                    let mut battery_opt = None;
                    let mut timeout = if paired {
                        PAIRED_WAKE_TIMEOUT_MS
                    } else {
                        SLOT_WAKE_TIMEOUT_MS
                    };
                    let mut silent = false;
                    for feature in [0x1004u16, 0x1000, 0x1001, 0x1F20] {
                        match query_hidpp_feature_index(&device, pid, dev_idx, feature, sw_id, timeout) {
                            FeatureLookup::Index(feat) => {
                                battery_opt = match feature {
                                    0x1004 => query_hidpp_battery_feature(&device, dev_idx, feat, 1, sw_id, true),
                                    0x1000 => query_hidpp_battery_feature(&device, dev_idx, feat, 0, sw_id, false),
                                    0x1001 => query_hidpp_voltage_feature(&device, dev_idx, feat, sw_id),
                                    _ => query_hidpp_adc_1f20_feature(&device, dev_idx, feat, sw_id),
                                };
                                break;
                            }
                            FeatureLookup::NotSupported => timeout = REPLY_TIMEOUT_MS,
                            FeatureLookup::NoAnswer => {
                                silent = true;
                                break;
                            }
                        }
                    }
                    mark_slot(path_key, dev_idx, silent, now);

                    if let Some((pct, charging)) = battery_opt {
                        seen_keys.insert(dedup_key);
                        slot_answered = true;
                        let (name, dev_type) = match query_hidpp_device_name(&device, pid, dev_idx, sw_id) {
                            Some((n, code)) => {
                                let full = if n.to_ascii_lowercase().contains("logitech") {
                                    n
                                } else {
                                    format!("Logitech {n}")
                                };
                                let guessed = DeviceType::guess_from_name(&full);
                                let t = if guessed == DeviceType::Unknown {
                                    code.map(device_type_from_hidpp_code).unwrap_or(DeviceType::Unknown)
                                } else {
                                    guessed
                                };
                                (full, t)
                            }
                            None => (base_name.clone(), DeviceType::guess_from_name(&base_name)),
                        };
                        if crate::diag::hid_trace_enabled() {
                            crate::diag::log(&format!(
                                "hid++ pid={pid:04x} slot={dev_idx:#04x} -> {name} ({dev_type:?}) {pct}% charging={charging}"
                            ));
                        }
                        devices.push(DeviceBattery::new(
                            format!("logi_hid_{:04x}_{}", pid, dev_idx),
                            name,
                            dev_type,
                            pct,
                            charging,
                            true,
                            BatterySource::LogitechHidpp,
                        ));
                        if dev_idx == 0xFF {
                            break; // Direct dongle device responded on 0xFF
                        }
                    }
                }
            }
            devices
        })
        .unwrap_or_default()
    }
}

/// Slots that gave no answer are skipped for a while, so empty receiver slots
/// don't add their wake-up timeout to every poll.
static SILENT_SLOTS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<(u64, u8), Instant>>,
> = std::sync::OnceLock::new();
const SILENT_SLOT_RETRY: Duration = Duration::from_secs(30);

fn slot_recently_silent(path_key: u64, dev_idx: u8, now: Instant) -> bool {
    let map = SILENT_SLOTS.get_or_init(Default::default);
    let guard = map.lock().unwrap();
    guard
        .get(&(path_key, dev_idx))
        .is_some_and(|t| now.duration_since(*t) < SILENT_SLOT_RETRY)
}

fn mark_slot(path_key: u64, dev_idx: u8, silent: bool, now: Instant) {
    let map = SILENT_SLOTS.get_or_init(Default::default);
    let mut guard = map.lock().unwrap();
    if silent {
        guard.insert((path_key, dev_idx), now);
    } else {
        guard.remove(&(path_key, dev_idx));
    }
}

/// Lower-cased name with "logitech" and punctuation removed, for matching the same device
/// reported by G HUB and by direct HID.
pub fn normalize_device_name(name: &str) -> String {
    name.to_ascii_lowercase()
        .replace("logitech", "")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

pub fn same_device_name(a: &str, b: &str) -> bool {
    let (a, b) = (normalize_device_name(a), normalize_device_name(b));
    if a.len() < 4 || b.len() < 4 {
        return a == b;
    }
    a.contains(&b) || b.contains(&a)
}

/// Combines G HUB results with direct HID results. G HUB wins for devices it reports;
/// devices only seen directly are added.
pub fn merge_logitech_results(
    ghub: Vec<DeviceBattery>,
    direct: Vec<DeviceBattery>,
) -> Vec<DeviceBattery> {
    let mut out = ghub;
    let ghub_count = out.len();
    for dev in direct {
        let dup = out[..ghub_count]
            .iter()
            .any(|g| same_device(g, &dev));
        if !dup {
            out.push(dev);
        }
    }
    out
}

/// The first id seen for each device name this session. G HUB and direct HID give the same
/// device different ids; without this, a poll where G HUB doesn't answer would swap the id,
/// making the device vanish, reappear as "new" and lose its hidden/order settings.
static STABLE_IDS: std::sync::OnceLock<std::sync::Mutex<Vec<DeviceBattery>>> =
    std::sync::OnceLock::new();

pub fn assign_stable_ids(devices: &mut [DeviceBattery], known: &mut Vec<DeviceBattery>) {
    for dev in devices.iter_mut() {
        if let Some(first) = known.iter().find(|k| same_device(k, dev)) {
            dev.id = first.id.clone();
        } else {
            known.push(dev.clone());
        }
    }
}

/// Same name and no conflicting type: the mouse reports itself as "PRO X 2", which the name
/// alone would match to the "PRO X 2 LIGHTSPEED" headset.
pub fn same_device(a: &DeviceBattery, b: &DeviceBattery) -> bool {
    let types_agree = a.device_type == b.device_type
        || a.device_type == DeviceType::Unknown
        || b.device_type == DeviceType::Unknown;
    types_agree && same_device_name(&a.name, &b.name)
}

impl BatteryCollector for LogitechHidppCollector {
    fn poll_devices(&self) -> Vec<DeviceBattery> {
        let ghub = Self::poll_ghub_ws();
        let mut direct = super::logitech_prox2::poll_prox2_devices();
        direct.extend(Self::query_direct_hidpp());

        if crate::diag::enabled() {
            let names = |v: &[DeviceBattery]| {
                v.iter()
                    .map(|d| {
                        let off = if d.is_connected { "" } else { " (off)" };
                        format!("{}={}%{off}", d.name, d.percentage)
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let ghub_part = match &ghub {
                Some(g) => format!("[{}]", names(g)),
                None => "no answer".to_string(),
            };
            let line = format!("g hub: {ghub_part} | direct: [{}]", names(&direct));
            crate::diag::log_decision("logitech-poll", &line);
        }

        let mut merged = merge_logitech_results(ghub.unwrap_or_default(), direct);
        if let Ok(mut known) = STABLE_IDS.get_or_init(Default::default).lock() {
            assign_stable_ids(&mut merged, &mut known);
        }
        merged
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ws_frame_encode_and_decode_roundtrip() {
        let msg = r#"{"verb":"GET","path":"/devices/list"}"#;
        let encoded = ws_encode_text_frame(msg);
        let (opcode, payload, consumed) = ws_try_decode_frame(&encoded).expect("Decode failed");
        assert_eq!(opcode, 0x1);
        assert_eq!(consumed, encoded.len());
        assert_eq!(String::from_utf8(payload).unwrap(), msg);

        // Partial frame should return None until rest arrives
        assert!(ws_try_decode_frame(&encoded[..encoded.len() - 1]).is_none());

        // Extended 16-bit payload (>125 bytes)
        let long_msg = "x".repeat(300);
        let long_enc = ws_encode_text_frame(&long_msg);
        let (op2, pay2, cons2) = ws_try_decode_frame(&long_enc).expect("Extended decode failed");
        assert_eq!(op2, 0x1);
        assert_eq!(cons2, long_enc.len());
        assert_eq!(pay2.len(), 300);
    }

    #[test]
    fn test_parse_ghub_devices_list_and_battery_state() {
        let list_json = r#"{
            "path": "/devices/list",
            "payload": {
                "deviceInfos": [
                    {
                        "id": "dev00000000",
                        "extendedDisplayName": "G733 Gaming Headset",
                        "capabilities": { "hasBatteryStatus": true },
                        "state": "NOT_CONNECTED"
                    },
                    {
                        "id": "dev00000001",
                        "extendedDisplayName": "G502 HERO Gaming Mouse",
                        "capabilities": { "hasBatteryStatus": false },
                        "state": "ACTIVE"
                    },
                    {
                        "id": "dev00000002",
                        "displayName": "Logitech G PRO X SUPERLIGHT",
                        "capabilities": { "hasBatteryStatus": true },
                        "state": "ACTIVE"
                    },
                    {
                        "id": "dev00000003",
                        "extendedDisplayName": "G513 Mechanical Keyboard",
                        "capabilities": { "lightingSupport": {} },
                        "state": "ACTIVE"
                    }
                ]
            },
            "result": { "code": "SUCCESS" }
        }"#;

        let parsed = parse_ghub_devices_list(list_json);
        assert_eq!(parsed.len(), 4);
        assert_eq!(parsed[0].id, "dev00000000");
        assert_eq!(parsed[0].name, "Logitech G733 Gaming Headset");
        assert!(parsed[0].has_battery);
        assert!(!parsed[1].has_battery);
        assert_eq!(parsed[2].name, "Logitech G PRO X SUPERLIGHT");
        assert!(parsed[2].has_battery);
        assert!(
            !parsed[3].has_battery,
            "Wired device with capabilities but no hasBatteryStatus must default false"
        );

        let charging_json = r#"{"path":"/battery/dev00000000/state","payload":{"charging":true,"percentage":64.0},"result":{"code":"SUCCESS"}}"#;
        assert_eq!(
            parse_ghub_battery_state(charging_json, "/battery/dev00000000/state"),
            Some((64, true))
        );

        let discharging_json = r#"{"path": "/battery/dev00000000/state", "payload": {"charging": false, "percentage": 27}, "result": {"code": "SUCCESS"}}"#;
        assert_eq!(
            parse_ghub_battery_state(discharging_json, "/battery/dev00000000/state"),
            Some((27, false))
        );

        assert_eq!(
            parse_ghub_battery_state(discharging_json, "/battery/dev00000002/state"),
            None
        );

        let removed_json = r#"{"path":"/battery/dev00000000/state","payload":{"charging":false,"isBatteryRemoved":true,"percentage":0},"result":{"code":"SUCCESS"}}"#;
        assert_eq!(
            parse_ghub_battery_state(removed_json, "/battery/dev00000000/state"),
            None
        );
    }

    #[test]
    fn test_parse_hidpp_battery_response_validation() {
        // Valid 0x1004 / 0x1000 reply on feat 0x05, dev 0xFF, sw_id 1: 78%, charging (1)
        let valid = [0x11u8, 0xFF, 0x05, 0x11, 78, 0, 1];
        assert_eq!(
            parse_hidpp_battery_response(&valid, 0xFF, 0x05, 1),
            Some((78, true))
        );

        // Discharging status (0)
        let discharging = [0x11u8, 0xFF, 0x05, 0x11, 42, 0, 0];
        assert_eq!(
            parse_hidpp_battery_response(&discharging, 0xFF, 0x05, 1),
            Some((42, false))
        );

        // HID++ error frame (feat = 0xFF) must be rejected
        let err_frame = [0x11u8, 0xFF, 0xFF, 0x11, 0x08, 0, 0];
        assert_eq!(
            parse_hidpp_battery_response(&err_frame, 0xFF, 0x05, 1),
            None
        );

        // Unrelated notification feature must be rejected
        let wrong_feat = [0x11u8, 0xFF, 0x02, 0x11, 55, 0, 1];
        assert_eq!(
            parse_hidpp_battery_response(&wrong_feat, 0xFF, 0x05, 1),
            None
        );

        // 0x1004 charge complete (3) is charging/plugged, while 4 is charging_error (not charging)
        let unified_complete = [0x11u8, 0xFF, 0x05, 0x11, 100, 0, 3];
        assert_eq!(
            parse_hidpp_battery_response_for_feature(&unified_complete, 0xFF, 0x05, 1, true),
            Some((100, true))
        );
        let unified_err = [0x11u8, 0xFF, 0x05, 0x11, 50, 0, 4];
        assert_eq!(
            parse_hidpp_battery_response_for_feature(&unified_err, 0xFF, 0x05, 1, true),
            Some((50, false))
        );
        assert_eq!(
            parse_hidpp_battery_response_for_feature(&unified_err, 0xFF, 0x05, 1, false),
            Some((50, true))
        );
    }

    fn dev(id: &str, name: &str, pct: u8) -> DeviceBattery {
        DeviceBattery::new(id, name, DeviceType::Mouse, pct, false, true, BatterySource::LogitechHidpp)
    }

    #[test]
    fn test_stable_ids_survive_source_switch() {
        let mut known = Vec::new();
        let mut first = vec![dev("ghub_dev1", "Logitech PRO X 2 LIGHTSPEED", 70)];
        assign_stable_ids(&mut first, &mut known);
        assert_eq!(first[0].id, "ghub_dev1");

        // G HUB missed this poll; the direct HID reading must keep the same id
        let mut second = vec![dev("prox2_abc", "PRO X 2 LIGHTSPEED", 69)];
        assign_stable_ids(&mut second, &mut known);
        assert_eq!(second[0].id, "ghub_dev1");

        let mut other = vec![dev("hidpp_x", "PRO X SUPERLIGHT 2", 50)];
        assign_stable_ids(&mut other, &mut known);
        assert_eq!(other[0].id, "hidpp_x");

        // The Superlight 2 names itself "PRO X 2"; it must not take the headset's id
        let mut known = Vec::new();
        let mut headset = vec![dev("prox2_abc", "Logitech PRO X 2 LIGHTSPEED", 60)];
        headset[0].device_type = DeviceType::Headset;
        assign_stable_ids(&mut headset, &mut known);
        let mut mouse = vec![dev("logi_hid_c54d_1", "Logitech PRO X 2", 80)];
        assign_stable_ids(&mut mouse, &mut known);
        assert_eq!(mouse[0].id, "logi_hid_c54d_1");
        assert_eq!(merge_logitech_results(headset, mouse).len(), 2);
    }

    #[test]
    fn test_merge_keeps_ghub_and_adds_direct_only_devices() {
        let ghub = vec![dev("ghub_dev1", "Logitech PRO X 2 LIGHTSPEED", 70)];
        let direct = vec![
            dev("logi_prox2_0af7_1", "Logitech PRO X 2 LIGHTSPEED", 69),
            dev("logi_hid_c54d_1", "Logitech PRO X SUPERLIGHT 2", 55),
        ];
        let merged = merge_logitech_results(ghub, direct);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].id, "ghub_dev1");
        assert_eq!(merged[1].id, "logi_hid_c54d_1");
    }

    #[test]
    fn test_same_device_name_matching() {
        assert!(same_device_name("Logitech PRO X 2 LIGHTSPEED", "PRO X 2 LIGHTSPEED"));
        assert!(same_device_name(
            "Logitech PRO X SUPERLIGHT 2",
            "Logitech PRO X SUPERLIGHT 2 Wireless Gaming Mouse"
        ));
        assert!(!same_device_name("Logitech PRO X 2 LIGHTSPEED", "Logitech PRO X SUPERLIGHT 2"));
        assert!(!same_device_name("Logitech G", "Logitech G733"));
    }

    #[test]
    fn test_device_type_from_hidpp_code() {
        assert_eq!(device_type_from_hidpp_code(0), DeviceType::Keyboard);
        assert_eq!(device_type_from_hidpp_code(3), DeviceType::Mouse);
        assert_eq!(device_type_from_hidpp_code(8), DeviceType::Headset);
        assert_eq!(device_type_from_hidpp_code(7), DeviceType::Unknown);
    }

    #[test]
    fn test_logitech_collector_poll() {
        let collector = LogitechHidppCollector::new();
        let devs = collector.poll_devices();
        println!("Logitech Devices polled: {}", devs.len());
        for d in &devs {
            println!(
                "  -> {} | Battery: {}% [charging: {}]",
                d.name, d.percentage, d.is_charging
            );
        }
    }
}
