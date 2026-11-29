//! Power button: a small separate taskbar button that opens a power menu with
//! "Shut down" and "Reboot to <partition>" for every other Windows install.
//!
//! Rebooting into another install sets a one-time boot target (`bcdedit /bootsequence {GUID}`),
//! so the boot manager starts it directly without showing its menu. That needs admin rights, so
//! a one-time elevated setup registers one scheduled task per install, running as SYSTEM, that
//! any signed-in user may start. The menu then starts that task through the Task Scheduler API.

use crate::config::{AppConfig, BootEntryConfig};
use crate::ui::taskbar::{
    get_cursor_physical_pos, get_window_physical_rect, is_primary_mouse_button_down,
    set_window_physical_pos,
};
use egui::{Color32, CornerRadius, Pos2, Stroke, Vec2};
use std::sync::Mutex;
use std::time::Duration;

pub const TASK_FOLDER: &str = "\\BatteryDock";
pub const POWER_WINDOW_TITLE: &str = "BatteryDock-Power";
pub const POWER_BUTTON_LOGICAL_W: f32 = 32.0;
/// Lets SYSTEM and Administrators manage the task, and authenticated users read and run it.
const TASK_SDDL: &str = "D:(A;;FA;;;SY)(A;;FA;;;BA)(A;;GRGX;;;AU)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PowerAction {
    ShutDown,
    /// Reboot into the boot entry with this GUID.
    RebootTo(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootEntry {
    pub guid: String,
    pub description: String,
}

/// Accepts only a braced GUID like `{01234567-89ab-cdef-0123-456789abcdef}`, so it is safe to
/// pass to bcdedit and to embed in a scheduled task.
pub fn is_valid_boot_guid(guid: &str) -> bool {
    let Some(inner) = guid.strip_prefix('{').and_then(|g| g.strip_suffix('}')) else {
        return false;
    };
    let parts: Vec<&str> = inner.split('-').collect();
    let lens = [8, 4, 4, 4, 12];
    parts.len() == 5
        && parts
            .iter()
            .zip(lens)
            .all(|(p, l)| p.len() == l && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Task name for rebooting into `guid`, e.g. `RebootTo-0123abcd-...`.
pub fn task_name_for(guid: &str) -> String {
    format!(
        "RebootTo-{}",
        guid.trim_matches(|c| c == '{' || c == '}').to_ascii_lowercase()
    )
}

fn split_fields(block: &str) -> Vec<(String, String)> {
    block
        .lines()
        .filter_map(|line| {
            let line = line.trim_end();
            let split = line.find(char::is_whitespace)?;
            let (key, value) = line.split_at(split);
            let value = value.trim();
            if key.is_empty() || value.is_empty() || key.starts_with('-') {
                None
            } else {
                Some((key.to_lowercase(), value.to_string()))
            }
        })
        .collect()
}

/// Parses `bcdedit /enum osloader /v` output into Windows installs.
///
/// Leaves out Windows Recovery Environment entries (they boot from a RAM disk) and duplicate
/// entries pointing at the same partition. bcdedit's labels are localized, so the GUID and
/// devices are recognized by their values; the description by its usual label in common
/// languages, falling back to the field after `path` (bcdedit prints identifier, device, path,
/// description in that order for boot loaders).
pub fn parse_bcdedit_osloaders(output: &str) -> Vec<BootEntry> {
    const DESCRIPTION_LABELS: [&str; 8] = [
        "description",
        "beschreibung",
        "descripción",
        "descrizione",
        "beschrijving",
        "opis",
        "descrição",
        "beskrivning",
    ];
    const YES: [&str; 7] = ["yes", "ja", "oui", "sí", "si", "sim", "tak"];

    let mut entries = Vec::new();
    let mut seen_devices = Vec::new();
    for block in output.replace("\r\n", "\n").split("\n\n") {
        let fields = split_fields(block);
        let Some(guid_idx) = fields.iter().position(|(_, v)| is_valid_boot_guid(v)) else {
            continue;
        };
        let is_recovery = fields.iter().any(|(k, v)| {
            v.to_ascii_lowercase().starts_with("ramdisk=")
                || (k == "winpe" && YES.contains(&v.to_lowercase().as_str()))
        });
        if is_recovery {
            continue;
        }
        let device = fields
            .iter()
            .map(|(_, v)| v.to_ascii_lowercase())
            .find(|v| v.starts_with("partition="));
        if let Some(dev) = &device {
            if seen_devices.contains(dev) {
                continue;
            }
            seen_devices.push(dev.clone());
        }
        let guid = fields[guid_idx].1.to_ascii_lowercase();
        let description = fields
            .iter()
            .find(|(k, _)| DESCRIPTION_LABELS.contains(&k.as_str()))
            .map(|(_, v)| v.clone())
            .or_else(|| fields.get(guid_idx + 3).map(|(_, v)| v.clone()))
            .unwrap_or_else(|| guid.clone());
        if !entries.iter().any(|e: &BootEntry| e.guid == guid) {
            entries.push(BootEntry { guid, description });
        }
    }
    entries
}

/// First boot entry GUID in `bcdedit /enum {current} /v` output.
pub fn parse_current_guid(output: &str) -> Option<String> {
    output
        .split_whitespace()
        .find(|t| is_valid_boot_guid(t))
        .map(|g| g.to_ascii_lowercase())
}

/// Task Scheduler XML for rebooting into `guid`: two steps run in order, setting the one-time
/// boot target and then restarting. No shell is involved.
pub fn build_task_xml(guid: &str) -> Option<String> {
    if !is_valid_boot_guid(guid) {
        return None;
    }
    Some(format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Author>BatteryDock</Author>
    <Description>BatteryDock power menu: restart once into boot entry {guid}.</Description>
  </RegistrationInfo>
  <Principals>
    <Principal id="System">
      <UserId>S-1-5-18</UserId>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <ExecutionTimeLimit>PT5M</ExecutionTimeLimit>
  </Settings>
  <Actions Context="System">
    <Exec>
      <Command>%SystemRoot%\System32\bcdedit.exe</Command>
      <Arguments>/bootsequence {guid}</Arguments>
    </Exec>
    <Exec>
      <Command>%SystemRoot%\System32\shutdown.exe</Command>
      <Arguments>/r /t 2</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    ))
}

/// Merges a fresh scan into the saved entries, keeping the user's names and hidden flags.
pub fn merge_scanned_entries(saved: &[BootEntryConfig], scanned: &[BootEntry]) -> Vec<BootEntryConfig> {
    scanned
        .iter()
        .map(|s| {
            let old = saved.iter().find(|e| e.guid == s.guid);
            BootEntryConfig {
                guid: s.guid.clone(),
                description: s.description.clone(),
                name: old.and_then(|o| o.name.clone()),
                hidden: old.is_some_and(|o| o.hidden),
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Button rendering
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PowerButtonEvent {
    None,
    OpenMenu,
    /// Dragged to a new physical top-left position.
    Moved(i32, i32),
}

pub struct PowerButton {
    drag_anchor: Option<(i32, i32, i32, i32)>,
    dragging: bool,
    pub force_background: bool,
}

impl PowerButton {
    pub fn new() -> Self {
        Self {
            drag_anchor: None,
            dragging: false,
            force_background: false,
        }
    }

    pub fn is_dragging(&self) -> bool {
        self.drag_anchor.is_some()
    }

    /// Draws the power glyph. `drag_hwnd` enables dragging of that window.
    pub fn render(
        &mut self,
        ctx: &egui::Context,
        config: &AppConfig,
        drag_hwnd: Option<isize>,
    ) -> PowerButtonEvent {
        let mut event = PowerButtonEvent::None;
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::TRANSPARENT))
            .show(ctx, |ui| {
                let rect = ui.available_rect_before_wrap();
                let is_light = config.is_effective_light_theme();
                let hovered = ui.rect_contains_pointer(rect);

                if config.native_look && !self.force_background {
                    let fill = match (hovered, is_light) {
                        (true, true) => Color32::from_black_alpha(14),
                        (true, false) => Color32::from_white_alpha(18),
                        (false, _) => Color32::from_black_alpha(1),
                    };
                    ui.painter()
                        .rect_filled(rect.shrink(1.0), CornerRadius::same(5), fill);
                } else {
                    let bg = if is_light {
                        Color32::from_rgba_premultiplied(242, 244, 247, 228)
                    } else {
                        Color32::from_rgba_premultiplied(16, 18, 22, 226)
                    };
                    ui.painter().rect_filled(rect, CornerRadius::same(14), bg);
                }

                let color = if is_light {
                    Color32::from_black_alpha(if hovered { 235 } else { 205 })
                } else {
                    Color32::from_white_alpha(if hovered { 245 } else { 215 })
                };
                paint_power_glyph(ui.painter(), rect.center(), 6.5, color);

                let response = ui.interact(
                    rect,
                    ui.id().with("power_button"),
                    egui::Sense::click_and_drag(),
                );

                let mut was_dragging = false;
                if let Some(hwnd) = drag_hwnd {
                    if ui.input(|i| i.pointer.primary_pressed()) && hovered {
                        if let (Some((cx, cy)), Some(r)) =
                            (get_cursor_physical_pos(), get_window_physical_rect(hwnd))
                        {
                            self.drag_anchor = Some((cx, cy, r.left, r.top));
                            self.dragging = false;
                        }
                    }
                    if let Some((cx0, cy0, wx0, wy0)) = self.drag_anchor {
                        if is_primary_mouse_button_down() {
                            if let Some((cx, cy)) = get_cursor_physical_pos() {
                                let (dx, dy) = (cx - cx0, cy - cy0);
                                if !self.dragging && (dx.abs() > 5 || dy.abs() > 5) {
                                    self.dragging = true;
                                }
                                if self.dragging {
                                    set_window_physical_pos(hwnd, wx0 + dx, wy0 + dy);
                                }
                            }
                            ctx.request_repaint_after(Duration::from_millis(16));
                        } else {
                            was_dragging = self.dragging;
                            if self.dragging {
                                if let Some(r) = get_window_physical_rect(hwnd) {
                                    event = PowerButtonEvent::Moved(r.left, r.top);
                                }
                            }
                            self.drag_anchor = None;
                            self.dragging = false;
                        }
                    }
                }

                if (response.clicked() && !was_dragging) || response.secondary_clicked() {
                    event = PowerButtonEvent::OpenMenu;
                }
            });
        event
    }
}

/// Vector power symbol: an open ring with a vertical bar through the gap.
fn paint_power_glyph(painter: &egui::Painter, center: Pos2, radius: f32, color: Color32) {
    let stroke = Stroke::new(1.6_f32, color);
    let gap = 0.75_f32; // radians either side of the top
    let steps = 28;
    let start = -std::f32::consts::FRAC_PI_2 + gap;
    let end = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU - gap;
    let points: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let a = start + (end - start) * (i as f32 / steps as f32);
            center + Vec2::new(a.cos(), a.sin()) * radius
        })
        .collect();
    painter.add(egui::Shape::line(points, stroke));
    painter.line_segment(
        [
            center + Vec2::new(0.0, -radius - 1.2),
            center + Vec2::new(0.0, -radius * 0.15),
        ],
        stroke,
    );
}

// ---------------------------------------------------------------------------------------------
// Menu and actions (Windows)
// ---------------------------------------------------------------------------------------------

/// Shows the power fly-out: "Shut down", then "Reboot to <name>" for each `(guid, name)`.
#[cfg(windows)]
pub fn show_power_menu(hwnd_val: isize, targets: &[(String, String)]) -> Option<PowerAction> {
    use std::ffi::c_void;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, IsWindow, PostMessageW,
        SetForegroundWindow, TrackPopupMenuEx, MF_GRAYED, MF_SEPARATOR, MF_STRING,
        TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_NULL,
    };

    if hwnd_val == 0 {
        return None;
    }
    const CMD_SHUTDOWN: usize = 2001;
    const CMD_REBOOT_BASE: usize = 2100;

    unsafe {
        let hwnd = HWND(hwnd_val as *mut c_void);
        if !IsWindow(hwnd).as_bool() {
            return None;
        }
        let Ok(menu) = CreatePopupMenu() else {
            return None;
        };
        let append = |flags, id: usize, text: &str| {
            // '&' marks a mnemonic in menus; double it so names show as typed
            let wide: Vec<u16> = text
                .replace('&', "&&")
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
        };
        append(MF_STRING, CMD_SHUTDOWN, "Shut down");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        if targets.is_empty() {
            append(
                MF_STRING | MF_GRAYED,
                CMD_REBOOT_BASE,
                "Reboot to… (scan partitions in Settings)",
            );
        }
        for (i, (_, name)) in targets.iter().enumerate() {
            append(MF_STRING, CMD_REBOOT_BASE + 1 + i, &format!("Reboot to {name}"));
        }

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN).0,
            pt.x,
            pt.y,
            hwnd,
            None,
        );
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        match cmd.0 as usize {
            CMD_SHUTDOWN => Some(PowerAction::ShutDown),
            n if n > CMD_REBOOT_BASE => targets
                .get(n - CMD_REBOOT_BASE - 1)
                .map(|(guid, _)| PowerAction::RebootTo(guid.clone())),
            _ => None,
        }
    }
}

#[cfg(not(windows))]
pub fn show_power_menu(_hwnd_val: isize, _targets: &[(String, String)]) -> Option<PowerAction> {
    None
}

#[cfg(windows)]
fn message_box(text: &str) {
    use windows::core::PCWSTR;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK};
    let text_w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let title_w: Vec<u16> = "BatteryDock".encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(None, PCWSTR(text_w.as_ptr()), PCWSTR(title_w.as_ptr()), MB_OK | MB_ICONWARNING);
    }
}

/// Plain (not hybrid) shutdown through the Windows API. Hybrid "fast startup" shutdowns leave
/// the volume hibernated, which is unsafe when another Windows install can mount it.
#[cfg(windows)]
fn shut_down() -> Result<(), String> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
        SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::Shutdown::{
        ExitWindowsEx, EWX_POWEROFF, EWX_SHUTDOWN, SHTDN_REASON_FLAG_PLANNED,
        SHTDN_REASON_MAJOR_OTHER,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token)
            .map_err(|e| e.to_string())?;
        let mut luid = LUID::default();
        let looked_up = LookupPrivilegeValueW(None, SE_SHUTDOWN_NAME, &mut luid);
        if looked_up.is_ok() {
            let privileges = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES {
                    Luid: luid,
                    Attributes: SE_PRIVILEGE_ENABLED,
                }],
            };
            let _ = AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None);
        }
        let _ = CloseHandle(token);
        looked_up.map_err(|e| e.to_string())?;
        ExitWindowsEx(
            EWX_SHUTDOWN | EWX_POWEROFF,
            SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_FLAG_PLANNED,
        )
        .map_err(|e| e.to_string())
    }
}

/// Runs a power action. Called from a background thread so the UI never blocks.
#[cfg(windows)]
pub fn execute_power_action(action: PowerAction) {
    match action {
        PowerAction::ShutDown => {
            if let Err(e) = shut_down() {
                message_box(&format!("Shutting down failed: {e}"));
            }
        }
        PowerAction::RebootTo(guid) => {
            if let Err(e) = tasks::run(&task_name_for(&guid)) {
                message_box(&format!(
                    "That partition isn't set up on this Windows yet, or its task couldn't start.\n\n\
                     Open BatteryDock Settings > Partitions and press \"Scan and set up\".\n\n{e}"
                ));
            }
        }
    }
}

#[cfg(not(windows))]
pub fn execute_power_action(_action: PowerAction) {}

/// Task Scheduler through its COM API (no schtasks.exe).
#[cfg(windows)]
mod tasks {
    use super::{TASK_FOLDER, TASK_SDDL};
    use windows::core::{BSTR, VARIANT};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };
    use windows::Win32::System::TaskScheduler::{
        ITaskFolder, ITaskService, TaskScheduler, TASK_CREATE_OR_UPDATE, TASK_ENUM_HIDDEN,
        TASK_LOGON_SERVICE_ACCOUNT,
    };

    fn service() -> windows::core::Result<ITaskService> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let svc: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let empty = VARIANT::default();
            svc.Connect(&empty, &empty, &empty, &empty)?;
            Ok(svc)
        }
    }

    fn folder(svc: &ITaskService, create: bool) -> windows::core::Result<ITaskFolder> {
        unsafe {
            match svc.GetFolder(&BSTR::from(TASK_FOLDER)) {
                Ok(f) => Ok(f),
                Err(e) if create => {
                    let root = svc.GetFolder(&BSTR::from("\\"))?;
                    root.CreateFolder(
                        &BSTR::from(TASK_FOLDER.trim_start_matches('\\')),
                        &VARIANT::from(BSTR::from(TASK_SDDL)),
                    )
                    .or(Err(e))
                }
                Err(e) => Err(e),
            }
        }
    }

    pub fn run(name: &str) -> Result<(), String> {
        unsafe {
            let svc = service().map_err(|e| e.to_string())?;
            let f = folder(&svc, false).map_err(|e| e.to_string())?;
            let task = f.GetTask(&BSTR::from(name)).map_err(|e| e.to_string())?;
            task.Run(&VARIANT::default()).map(|_| ()).map_err(|e| e.to_string())
        }
    }

    pub fn exists(name: &str) -> bool {
        unsafe {
            service()
                .and_then(|svc| folder(&svc, false))
                .and_then(|f| f.GetTask(&BSTR::from(name)))
                .is_ok()
        }
    }

    /// Replaces every task in the BatteryDock folder with `tasks` (name, XML). Needs admin.
    pub fn replace_all(tasks: &[(String, String)]) -> Result<(), String> {
        unsafe {
            let svc = service().map_err(|e| e.to_string())?;
            let f = folder(&svc, true).map_err(|e| e.to_string())?;
            if let Ok(existing) = f.GetTasks(TASK_ENUM_HIDDEN.0) {
                let count = existing.Count().unwrap_or(0);
                let mut names = Vec::new();
                for i in 1..=count {
                    if let Ok(t) = existing.get_Item(&VARIANT::from(i)) {
                        if let Ok(n) = t.Name() {
                            names.push(n);
                        }
                    }
                }
                for n in names {
                    let _ = f.DeleteTask(&n, 0);
                }
            }
            for (name, xml) in tasks {
                f.RegisterTask(
                    &BSTR::from(name.as_str()),
                    &BSTR::from(xml.as_str()),
                    TASK_CREATE_OR_UPDATE.0,
                    &VARIANT::from(BSTR::from("S-1-5-18")),
                    &VARIANT::default(),
                    TASK_LOGON_SERVICE_ACCOUNT,
                    &VARIANT::from(BSTR::from(TASK_SDDL)),
                )
                .map_err(|e| format!("{name}: {e}"))?;
            }
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------------------------
// One-time elevated setup (Settings window)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct SetupState {
    pub busy: bool,
    pub status: String,
    /// Result of the last scan, picked up and saved by the Settings window.
    pub scanned: Option<(Vec<BootEntry>, Option<String>)>,
    /// Which saved entries have their task on this Windows (guid -> ready).
    pub ready: Vec<(String, bool)>,
}

pub static SETUP_STATE: Mutex<SetupState> = Mutex::new(SetupState {
    busy: false,
    status: String::new(),
    scanned: None,
    ready: Vec::new(),
});

/// Re-launches this exe elevated (UAC prompt) with `args` and waits for it.
#[cfg(windows)]
fn run_self_elevated(args: &str) -> Result<u32, String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let exe_w = wide(&exe.to_string_lossy());
    let args_w = wide(args);
    let verb_w = wide("runas");
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb_w.as_ptr()),
        lpFile: PCWSTR(exe_w.as_ptr()),
        lpParameters: PCWSTR(args_w.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).map_err(|_| "Admin permission was declined.".to_string())?;
        if info.hProcess.is_invalid() {
            return Err("Could not start the setup helper.".to_string());
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        Ok(code)
    }
}

#[cfg(not(windows))]
fn run_self_elevated(_args: &str) -> Result<u32, String> {
    Err("Only available on Windows.".to_string())
}

fn scan_result_path() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("batterydock-boot-scan-{}.txt", std::process::id()))
}

/// Settings: one admin prompt that lists the Windows installs, finds the current one and
/// sets up a reboot task for every other one.
pub fn start_scan_and_setup() {
    {
        let mut st = SETUP_STATE.lock().unwrap();
        if st.busy {
            return;
        }
        st.busy = true;
        st.status = "Waiting for admin permission…".to_string();
    }
    std::thread::spawn(|| {
        let out_path = scan_result_path();
        let res = run_self_elevated(&format!("--setup-boot-targets \"{}\"", out_path.display()));
        let text = std::fs::read_to_string(&out_path).unwrap_or_default();
        let _ = std::fs::remove_file(&out_path);
        let mut st = SETUP_STATE.lock().unwrap();
        st.busy = false;
        match res {
            Ok(code) if code == 0 || code == 6 => {
                let (entries, current) = parse_scan_result(&text);
                st.status = if entries.is_empty() {
                    "No Windows installs found in the boot configuration.".to_string()
                } else if code == 6 {
                    format!("Found {} Windows installs, but setting up the reboot tasks failed.", entries.len())
                } else {
                    format!("Found {} Windows installs. Reboot options are ready.", entries.len())
                };
                st.scanned = Some((entries, current));
            }
            Ok(code) => st.status = format!("Scanning failed (code {code})."),
            Err(e) => st.status = e,
        }
    });
}

/// Settings: checks which saved entries have their task on this Windows (no admin needed).
pub fn refresh_ready(guids: Vec<String>) {
    std::thread::spawn(move || {
        #[cfg(windows)]
        let ready = guids
            .into_iter()
            .map(|g| {
                let ok = tasks::exists(&task_name_for(&g));
                (g, ok)
            })
            .collect();
        #[cfg(not(windows))]
        let ready = guids.into_iter().map(|g| (g, false)).collect();
        SETUP_STATE.lock().unwrap().ready = ready;
    });
}

/// Scan result file: one `guid<TAB>description<TAB>current(0|1)` line per install.
fn format_scan_result(entries: &[BootEntry], current: Option<&str>) -> String {
    entries
        .iter()
        .map(|e| {
            let is_current = current == Some(e.guid.as_str());
            format!("{}\t{}\t{}\n", e.guid, e.description.replace('\t', " "), is_current as u8)
        })
        .collect()
}

pub fn parse_scan_result(text: &str) -> (Vec<BootEntry>, Option<String>) {
    let mut entries = Vec::new();
    let mut current = None;
    for line in text.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(guid), Some(desc), Some(cur)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if !is_valid_boot_guid(guid) {
            continue;
        }
        if cur.trim() == "1" {
            current = Some(guid.to_string());
        }
        entries.push(BootEntry {
            guid: guid.to_string(),
            description: desc.to_string(),
        });
    }
    (entries, current)
}

#[cfg(windows)]
fn run_bcdedit(args: &[&str]) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    let out = std::process::Command::new(format!("{system_root}\\System32\\bcdedit.exe"))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

/// Elevated helper: `--setup-boot-targets <out file>`. Returns the process exit code
/// (0 ok, 2 bcdedit failed, 3 can't write result, 6 tasks failed).
#[cfg(windows)]
pub fn helper_setup_boot_targets(out_path: &str) -> i32 {
    let Some(listing) = run_bcdedit(&["/enum", "osloader", "/v"]) else {
        return 2;
    };
    let entries = parse_bcdedit_osloaders(&listing);
    let current = run_bcdedit(&["/enum", "{current}", "/v"]).and_then(|o| parse_current_guid(&o));

    let task_list: Vec<(String, String)> = entries
        .iter()
        .filter(|e| Some(&e.guid) != current.as_ref())
        .filter_map(|e| build_task_xml(&e.guid).map(|xml| (task_name_for(&e.guid), xml)))
        .collect();
    let tasks_ok = tasks::replace_all(&task_list).is_ok();

    if std::fs::write(out_path, format_scan_result(&entries, current.as_deref())).is_err() {
        return 3;
    }
    if tasks_ok {
        0
    } else {
        6
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = "Windows Boot Loader\r\n-------------------\r\nidentifier              {11111111-2222-3333-4444-555555555555}\r\ndevice                  partition=C:\r\npath                    \\WINDOWS\\system32\\winload.efi\r\ndescription             Windows 11\r\nlocale                  en-US\r\nrecoverysequence        {99999999-2222-3333-4444-555555555555}\r\nosdevice                partition=C:\r\n\r\nWindows Boot Loader\r\n-------------------\r\nidentifier              {99999999-2222-3333-4444-555555555555}\r\ndevice                  ramdisk=[\\Device\\HarddiskVolume5]\\Recovery\\WindowsRE\\Winre.wim,{aaaaaaaa-0000-0000-0000-000000000000}\r\npath                    \\windows\\system32\\winload.efi\r\ndescription             Windows Recovery Environment\r\nosdevice                ramdisk=[\\Device\\HarddiskVolume5]\\Recovery\\WindowsRE\\Winre.wim,{aaaaaaaa-0000-0000-0000-000000000000}\r\nwinpe                   Yes\r\n\r\nWindows Boot Loader\r\n-------------------\r\nidentifier              {aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee}\r\ndevice                  partition=D:\r\npath                    \\WINDOWS\\system32\\winload.efi\r\ndescription             Windows 11\r\nosdevice                partition=D:\r\n\r\nWindows Boot Loader\r\n-------------------\r\nidentifier              {bbbbbbbb-bbbb-cccc-dddd-eeeeeeeeeeee}\r\ndevice                  ramdisk=[D:]\\Recovery\\WindowsRE\\Winre.wim,{bbbbbbbb-0000-0000-0000-000000000000}\r\npath                    \\windows\\system32\\winload.efi\r\ndescription             Windows Recovery Environment\r\nwinpe                   Yes\r\n";

    #[test]
    fn test_guid_validation() {
        assert!(is_valid_boot_guid("{01234567-89ab-cdef-0123-456789ABCDEF}"));
        assert!(!is_valid_boot_guid("{current}"));
        assert!(!is_valid_boot_guid("01234567-89ab-cdef-0123-456789abcdef"));
        assert!(!is_valid_boot_guid("{01234567-89ab-cdef-0123-456789abcdeg}"));
        assert!(!is_valid_boot_guid("{01234567-89ab-cdef-0123-456789abcdef} & calc"));
    }

    #[test]
    fn test_parse_skips_recovery_entries() {
        let entries = parse_bcdedit_osloaders(LISTING);
        assert_eq!(entries.len(), 2, "two Windows installs, recovery entries left out");
        assert_eq!(entries[0].guid, "{11111111-2222-3333-4444-555555555555}");
        assert_eq!(entries[1].guid, "{aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee}");
    }

    #[test]
    fn test_parse_dedupes_same_partition_and_localized_labels() {
        let dup = format!(
            "{LISTING}\nWindows Boot Loader\n-\nidentifier {{cccccccc-bbbb-cccc-dddd-eeeeeeeeeeee}}\ndevice partition=D:\npath \\WINDOWS\\system32\\winload.efi\ndescription Old copy\n"
        );
        assert_eq!(parse_bcdedit_osloaders(&dup).len(), 2);

        let german = "Windows-Startladeprogramm\n--------------------------\nBezeichner              {11111111-2222-3333-4444-555555555555}\nGerät                   partition=C:\nPfad                    \\WINDOWS\\system32\\winload.efi\nBeschreibung            Arbeit\n";
        let entries = parse_bcdedit_osloaders(german);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].description, "Arbeit");

        // Unknown language: falls back to the field after `path`
        let other = "X\n-\nkenmerk  {11111111-2222-3333-4444-555555555555}\napparaat partition=C:\npad      \\WINDOWS\\system32\\winload.efi\nomschrijving Werk\n";
        assert_eq!(parse_bcdedit_osloaders(other)[0].description, "Werk");
    }

    #[test]
    fn test_parse_current_guid() {
        let out = "Windows Boot Loader\n---\nidentifier {AAAAAAAA-bbbb-cccc-dddd-eeeeeeeeeeee}\ndevice partition=C:\n";
        assert_eq!(
            parse_current_guid(out).as_deref(),
            Some("{aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee}")
        );
        assert_eq!(parse_current_guid("nothing here"), None);
    }

    #[test]
    fn test_scan_result_roundtrip() {
        let entries = parse_bcdedit_osloaders(LISTING);
        let text = format_scan_result(&entries, Some("{11111111-2222-3333-4444-555555555555}"));
        let (back, current) = parse_scan_result(&text);
        assert_eq!(back, entries);
        assert_eq!(current.as_deref(), Some("{11111111-2222-3333-4444-555555555555}"));
    }

    #[test]
    fn test_merge_keeps_names_and_hidden() {
        let saved = vec![BootEntryConfig {
            guid: "{aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee}".into(),
            description: "Windows 11".into(),
            name: Some("Work".into()),
            hidden: true,
        }];
        let merged = merge_scanned_entries(&saved, &parse_bcdedit_osloaders(LISTING));
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].name, None);
        assert_eq!(merged[1].display_name(), "Work");
        assert!(merged[1].hidden);
    }

    #[test]
    fn test_task_xml_has_no_shell_and_validates_guid() {
        assert!(build_task_xml("{current}").is_none());
        let xml = build_task_xml("{aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee}").unwrap();
        assert!(xml.contains("<Arguments>/bootsequence {aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee}</Arguments>"));
        assert!(xml.contains("<UserId>S-1-5-18</UserId>"));
        assert!(!xml.contains("cmd.exe"));
        assert_eq!(
            task_name_for("{AAAAAAAA-bbbb-cccc-dddd-eeeeeeeeeeee}"),
            "RebootTo-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        );
    }
}
