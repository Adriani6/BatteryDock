use crate::battery::DeviceBattery;
use std::collections::BTreeSet;
use std::fmt::Write as _;

/// Generates an anonymized Markdown hardware diagnostic report (detected devices,
/// USB-HID VID/PID/UsagePage table, and Bluetooth PnP battery nodes) ready to paste
/// into a GitHub device-support issue.
pub fn build_hardware_diagnostics_report(detected_devices: &[DeviceBattery]) -> String {
    let mut out = String::with_capacity(2048);

    let _ = writeln!(out, "### BatteryDock Hardware Diagnostics");
    let _ = writeln!(out, "- **App Version:** v{}", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(out, "- **OS:** {}", std::env::consts::OS);
    let _ = writeln!(out);

    let _ = writeln!(
        out,
        "#### 1. Detected Battery Devices ({})",
        detected_devices.len()
    );
    if detected_devices.is_empty() {
        let _ = writeln!(out, "- *(none)*");
    } else {
        for dev in detected_devices {
            let _ = writeln!(
                out,
                "- `{}` | type={:?} | source={} | battery={}% | charging={} | asleep={}",
                dev.name,
                dev.device_type,
                dev.source.display_name(),
                dev.percentage,
                dev.is_charging,
                dev.is_asleep
            );
        }
    }
    let _ = writeln!(out);

    // 2. USB-HID enumeration (deduplicated by VID/PID/UsagePage/Usage, no serial numbers)
    let _ = writeln!(out, "#### 2. USB-HID Interfaces (Anonymized)");
    if let Some(hid_section) = super::with_hid_api(move |api| {
        let mut sec = String::new();
        let mut entries: BTreeSet<(u16, u16, u16, u16, String, String)> = BTreeSet::new();
        for info in api.device_list() {
            let mfg = info
                .manufacturer_string()
                .unwrap_or("")
                .trim()
                .to_string();
            let prod = info.product_string().unwrap_or("").trim().to_string();
            entries.insert((
                info.vendor_id(),
                info.product_id(),
                info.usage_page(),
                info.usage(),
                mfg,
                prod,
            ));
        }
        if entries.is_empty() {
            let _ = writeln!(sec, "- *(no HID devices found)*");
        } else {
            let _ = writeln!(sec, "```text");
            for (vid, pid, up, u, mfg, prod) in entries {
                let label = match (mfg.is_empty(), prod.is_empty()) {
                    (false, false) => format!("{mfg} - {prod}"),
                    (false, true) => mfg,
                    (true, false) => prod,
                    (true, true) => "(unnamed)".to_string(),
                };
                let _ = writeln!(
                    sec,
                    "VID_{vid:04X} PID_{pid:04X} | UsagePage=0x{up:04X} Usage=0x{u:04X} | {label}"
                );
            }
            let _ = writeln!(sec, "```");
        }
        sec
    }) {
        out.push_str(&hid_section);
    } else {
        let _ = writeln!(out, "- *(HID enumeration unavailable)*");
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "#### 3. Bluetooth & PnP Battery Nodes");
    let bt_lines = collect_bluetooth_diagnostic_lines();
    if bt_lines.is_empty() {
        let _ = writeln!(out, "- *(no Bluetooth battery nodes reported)*");
    } else {
        let _ = writeln!(out, "```text");
        for line in bt_lines {
            let _ = writeln!(out, "{line}");
        }
        let _ = writeln!(out, "```");
    }

    out
}

/// `--diagnose` startup probe: writes the hardware report, every Logitech HID interface
/// (product ID, usage page, usage) and the raw replies of the PRO X 2 headset receiver.
pub fn log_startup_probe() {
    if !crate::diag::enabled() {
        return;
    }
    crate::diag::log_block("Hardware report", &build_hardware_diagnostics_report(&[]));

    let lines = super::with_hid_api(|api| {
        let mut lines = Vec::new();
        for info in api.device_list() {
            if info.vendor_id() != 0x046D {
                continue;
            }
            lines.push(format!(
                "logitech hid: pid={:04x} usage_page={:04x} usage={:04x} interface={} product={:?}",
                info.product_id(),
                info.usage_page(),
                info.usage(),
                info.interface_number(),
                info.product_string().unwrap_or("")
            ));
            if info.product_id() == super::logitech_prox2::PROX2_PID
                && info.usage_page() == super::logitech_prox2::PROX2_USAGE_PAGE
            {
                match api.open_path(info.path()) {
                    Ok(dev) => {
                        let mut trace = Vec::new();
                        let reading = super::logitech_prox2::query_prox2_battery(&dev, |label, bytes| {
                            trace.push(format!("    pro x 2 {label}: {}", crate::diag::hex(bytes)));
                        });
                        lines.extend(trace);
                        lines.push(format!("    pro x 2 result: {reading:?}"));
                    }
                    Err(e) => lines.push(format!("    pro x 2 open failed: {e}")),
                }
            }
        }
        // HID++ receivers: Windows splits short (0x10) and long (0x11) reports into separate
        // interfaces, and "device asleep/unreachable" errors arrive on the short one. Ping each
        // slot and listen on both, so the log shows which slots hold an answering device.
        let receivers: std::collections::BTreeSet<u16> = api
            .device_list()
            .filter(|i| i.vendor_id() == 0x046D && i.usage_page() == 0xFF00)
            .map(|i| i.product_id())
            .collect();
        for pid in receivers {
            let open = |usage: u16| {
                api.device_list()
                    .find(|i| {
                        i.vendor_id() == 0x046D
                            && i.product_id() == pid
                            && i.usage_page() == 0xFF00
                            && i.usage() == usage
                    })
                    .and_then(|i| api.open_path(i.path()).ok())
            };
            let (Some(short), Some(long)) = (open(0x0001), open(0x0002)) else {
                lines.push(format!("hid++ receiver {pid:04x}: short/long interfaces not both found"));
                continue;
            };
            for slot in [0x01u8, 0x02, 0x03, 0x04, 0x05, 0x06, 0xFF] {
                // HID++ 2.0 root ping (function 1), software id 0xA, ping byte 0x5A
                let mut req = [0u8; 20];
                req[..7].copy_from_slice(&[0x11, slot, 0x00, 0x1A, 0x00, 0x00, 0x5A]);
                let wrote = long.write(&req).is_ok();
                let mut got = Vec::new();
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
                let mut buf = [0u8; 20];
                while std::time::Instant::now() < deadline {
                    for (name, dev) in [("short", &short), ("long", &long)] {
                        if let Ok(n) = dev.read_timeout(&mut buf, 20) {
                            if n > 0 && buf[1] == slot {
                                got.push(format!("{name}: {}", crate::diag::hex(&buf[..n])));
                            }
                        }
                    }
                }
                lines.push(format!(
                    "hid++ receiver {pid:04x} slot {slot:#04x} ping (write ok={wrote}): {}",
                    if got.is_empty() { "no reply".to_string() } else { got.join(" | ") }
                ));
            }
        }

        if lines.is_empty() {
            lines.push("no Logitech HID interfaces found".to_string());
        }
        lines
    })
    .unwrap_or_else(|| vec!["HID enumeration unavailable".to_string()]);
    crate::diag::log_block("Logitech HID interfaces", &lines.join("\n"));
}

#[cfg(windows)]
fn collect_bluetooth_diagnostic_lines() -> Vec<String> {
    use crate::battery::bluetooth::{make_hstring_iterable, DEVPKEY_BLUETOOTH_BATTERY};
    use windows::core::{Interface, HSTRING};
    use windows::Devices::Enumeration::{DeviceInformation, DeviceInformationKind};
    use windows::Foundation::IPropertyValue;

    let mut lines = Vec::new();
    let aqs = HSTRING::from("System.Devices.Present:=System.StructuredQueryType.Boolean#True");
    let props_req = make_hstring_iterable(&[
        DEVPKEY_BLUETOOTH_BATTERY,
        "System.Devices.BatteryLife",
        "System.Devices.DeviceInstanceId",
    ]);
    let Ok(op) = DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(
        &aqs,
        &props_req,
        DeviceInformationKind::Device,
    ) else {
        return lines;
    };
    let Ok(results) = op.get() else {
        return lines;
    };

    for dev in results {
        let name = dev.Name().map(|h| h.to_string()).unwrap_or_default();
        let id = dev.Id().map(|h| h.to_string()).unwrap_or_default();
        if !crate::battery::bluetooth::is_bluetooth_pnp_instance_id(&id) {
            continue;
        }
        let Ok(props) = dev.Properties() else {
            continue;
        };
        let read_batt = |key: &str| {
            props
                .Lookup(&HSTRING::from(key))
                .ok()
                .and_then(|v| v.cast::<IPropertyValue>().ok())
                .and_then(|pv| {
                    pv.GetUInt8()
                        .ok()
                        .or_else(|| pv.GetUInt32().ok().map(|x| x as u8))
                })
        };
        let Some(pct) = read_batt(DEVPKEY_BLUETOOTH_BATTERY)
            .or_else(|| read_batt("System.Devices.BatteryLife"))
        else {
            continue;
        };

        // Redact trailing hardware instance/MAC segment after the second backslash for privacy
        let safe_id = redact_instance_id(&id);
        lines.push(format!("{safe_id} | {name} | battery={pct}%"));
    }

    lines
}

#[cfg(not(windows))]
fn collect_bluetooth_diagnostic_lines() -> Vec<String> {
    Vec::new()
}

pub fn redact_instance_id(instance_id: &str) -> String {
    let mut parts = instance_id.split('\\');
    match (parts.next(), parts.next()) {
        (Some(p1), Some(p2)) => format!("{p1}\\{p2}\\<redacted>"),
        _ => instance_id.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::battery::{BatterySource, DeviceType};

    #[test]
    fn test_redact_instance_id_hides_mac_suffix() {
        let raw = "BTHENUM\\{0000111E-0000-1000-8000-00805F9B34FB}_VID&0002054C_PID&0EAF\\A&31DAB596&0&00A41C94297E_C00000000";
        let redacted = redact_instance_id(raw);
        assert_eq!(
            redacted,
            "BTHENUM\\{0000111E-0000-1000-8000-00805F9B34FB}_VID&0002054C_PID&0EAF\\<redacted>"
        );
        assert!(!redacted.contains("00A41C94297E"));
    }

    #[test]
    fn test_build_hardware_diagnostics_report_contains_sections() {
        let dev = DeviceBattery::new(
            "dev_1",
            "Test Headset",
            DeviceType::Headset,
            72,
            false,
            true,
            BatterySource::LogitechHidpp,
        );
        let report = build_hardware_diagnostics_report(&[dev]);
        assert!(report.contains("### BatteryDock Hardware Diagnostics"));
        assert!(report.contains("Test Headset"));
        assert!(report.contains("battery=72%"));
        assert!(report.contains("#### 2. USB-HID Interfaces"));
        assert!(report.contains("#### 3. Bluetooth & PnP Battery Nodes"));
    }
}
