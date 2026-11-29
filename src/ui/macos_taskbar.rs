use super::taskbar::{DockContextMenuAction, MonitorTaskbarGeometry, TaskbarGeometry, RECT};
use crate::config::OverlayHotkey;
use crate::i18n::Language;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{msg_send, Encode, Encoding};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

unsafe impl Encode for CGPoint {
    const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

unsafe impl Encode for CGSize {
    const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

unsafe impl Encode for CGRect {
    const ENCODING: Encoding = Encoding::Struct("CGRect", &[CGPoint::ENCODING, CGSize::ENCODING]);
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGMainDisplayID() -> u32;
    fn CGGetActiveDisplayList(
        max_displays: u32,
        active_displays: *mut u32,
        display_count: *mut u32,
    ) -> i32;
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGDisplayCopyDisplayMode(display: u32) -> *const c_void;
    fn CGDisplayModeRelease(mode: *const c_void);
    fn CGDisplayModeGetWidth(mode: *const c_void) -> usize;
    fn CGDisplayModeGetPixelWidth(mode: *const c_void) -> usize;
    fn CGDisplayIsMain(display: u32) -> i32;
    fn CGEventCreate(source: *const c_void) -> *const c_void;
    fn CGEventGetLocation(event: *const c_void) -> CGPoint;
    fn CGEventSourceButtonState(state_id: u32, button: u32) -> bool;
    fn CGEventSourceKeyState(state_id: u32, key: u16) -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: *const c_void);
}

extern "C" {
    fn pthread_main_np() -> i32;
}

const K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE: u32 = 0;
const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;

// macOS NSWindow levels & collection behaviors
const NS_STATUS_WINDOW_LEVEL: isize = 25;
const NS_POPUP_MENU_WINDOW_LEVEL: isize = 101;
const NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES: usize = 1 << 0;
const NS_WINDOW_COLLECTION_BEHAVIOR_STATIONARY: usize = 1 << 4;
const NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE: usize = 1 << 6;
const NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY: usize = 1 << 8;

static VISIBILITY_CACHE: OnceLock<Mutex<HashMap<isize, bool>>> = OnceLock::new();
static RECT_CACHE: OnceLock<Mutex<HashMap<isize, RECT>>> = OnceLock::new();

fn visibility_cache() -> &'static Mutex<HashMap<isize, bool>> {
    VISIBILITY_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn rect_cache() -> &'static Mutex<HashMap<isize, RECT>> {
    RECT_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn run_on_main_thread<F: FnOnce() + Send + 'static>(f: F) {
    let is_main = unsafe { pthread_main_np() != 0 };
    if is_main {
        f();
    } else {
        dispatch2::DispatchQueue::main().exec_async(f);
    }
}

fn display_scale(display_id: u32) -> f32 {
    unsafe {
        let mode = CGDisplayCopyDisplayMode(display_id);
        if mode.is_null() {
            return 1.0;
        }
        let logical_w = CGDisplayModeGetWidth(mode);
        let pixel_w = CGDisplayModeGetPixelWidth(mode);
        CGDisplayModeRelease(mode);
        if logical_w > 0 && pixel_w >= logical_w {
            (pixel_w as f32 / logical_w as f32).clamp(1.0, 4.0)
        } else {
            1.0
        }
    }
}

fn primary_screen_height_pts() -> f64 {
    unsafe {
        let main_id = CGMainDisplayID();
        let bounds = CGDisplayBounds(main_id);
        if bounds.size.height > 0.0 {
            bounds.size.height
        } else {
            900.0
        }
    }
}

fn scale_for_logical_point(x: f64, y: f64) -> f32 {
    unsafe {
        let mut displays = [0u32; 16];
        let mut count = 0u32;
        if CGGetActiveDisplayList(16, displays.as_mut_ptr(), &mut count) == 0 {
            for &d in &displays[..count as usize] {
                let b = CGDisplayBounds(d);
                if x >= b.origin.x
                    && x < b.origin.x + b.size.width
                    && y >= b.origin.y
                    && y < b.origin.y + b.size.height
                {
                    return display_scale(d);
                }
            }
        }
        display_scale(CGMainDisplayID())
    }
}

fn scale_for_physical_rect(rect: RECT) -> f32 {
    unsafe {
        let mut displays = [0u32; 16];
        let mut count = 0u32;
        let cx = (rect.left + rect.right) / 2;
        let cy = (rect.top + rect.bottom) / 2;
        if CGGetActiveDisplayList(16, displays.as_mut_ptr(), &mut count) == 0 {
            for &d in &displays[..count as usize] {
                let s = display_scale(d);
                let b = CGDisplayBounds(d);
                let l = (b.origin.x * s as f64).round() as i32;
                let t = (b.origin.y * s as f64).round() as i32;
                let r = ((b.origin.x + b.size.width) * s as f64).round() as i32;
                let bt = ((b.origin.y + b.size.height) * s as f64).round() as i32;
                if cx >= l && cx < r && cy >= t && cy < bt {
                    return s;
                }
            }
        }
        display_scale(CGMainDisplayID())
    }
}

fn build_geometry_for_display(display_id: u32) -> MonitorTaskbarGeometry {
    unsafe {
        let b = CGDisplayBounds(display_id);
        let scale = display_scale(display_id);
        let is_main = CGDisplayIsMain(display_id) != 0;

        let mon_l = (b.origin.x * scale as f64).round() as i32;
        let mon_t = (b.origin.y * scale as f64).round() as i32;
        let mon_r = ((b.origin.x + b.size.width) * scale as f64).round() as i32;
        let mon_b = ((b.origin.y + b.size.height) * scale as f64).round() as i32;

        let monitor_rect = RECT {
            left: mon_l,
            top: mon_t,
            right: mon_r,
            bottom: mon_b,
        };

        // macOS Menu Bar sits at the top of the screen (~28-34pt)
        let menu_bar_h = (34.0 * scale).round() as i32;
        let taskbar_rect = RECT {
            left: mon_l,
            top: mon_t,
            right: mon_r,
            bottom: mon_t + menu_bar_h,
        };

        // Reserve right ~260pt for Control Center, Wi-Fi, Clock, and Menu Bar tray icons
        let tray_w = (260.0 * scale).round() as i32;
        let tray_rect = Some(RECT {
            left: (mon_r - tray_w).max(mon_l),
            top: mon_t,
            right: mon_r,
            bottom: mon_t + menu_bar_h,
        });

        let work_rect = RECT {
            left: mon_l,
            top: mon_t + menu_bar_h,
            right: mon_r,
            bottom: mon_b,
        };

        MonitorTaskbarGeometry {
            monitor_id: display_id as usize,
            is_primary: is_main,
            monitor_rect,
            work_rect,
            geometry: TaskbarGeometry {
                taskbar_rect,
                tray_rect,
                apps_right: None,
                is_secondary: !is_main,
                taskbar_hwnd: 0,
                monitor_rect,
                dpi_scale: scale,
            },
        }
    }
}

pub fn detect() -> Option<TaskbarGeometry> {
    let main_id = unsafe { CGMainDisplayID() };
    Some(build_geometry_for_display(main_id).geometry)
}

pub fn detect_all() -> Vec<MonitorTaskbarGeometry> {
    unsafe {
        let mut displays = [0u32; 16];
        let mut count = 0u32;
        if CGGetActiveDisplayList(16, displays.as_mut_ptr(), &mut count) == 0 && count > 0 {
            return displays[..count as usize]
                .iter()
                .map(|&d| build_geometry_for_display(d))
                .collect();
        }
    }
    detect()
        .map(|g| {
            vec![MonitorTaskbarGeometry {
                monitor_id: 0,
                is_primary: true,
                monitor_rect: g.monitor_rect,
                work_rect: g.monitor_rect,
                geometry: g,
            }]
        })
        .unwrap_or_default()
}

pub fn is_custom_rect_on_any_monitor(x: f32, y: f32, w: f32, h: f32) -> bool {
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
        return false;
    }
    if x == 0.0 && y == 0.0 {
        return false;
    }
    let rx = x.round() as i32;
    let ry = y.round() as i32;
    let rr = (x + w.max(40.0)).round() as i32;
    let rb = (y + h.max(20.0)).round() as i32;

    for mon in detect_all() {
        let m = mon.monitor_rect;
        if rr > m.left && rx < m.right && rb > m.top && ry < m.bottom {
            return true;
        }
    }
    false
}

pub fn dpi_scale_for_rect(rect: RECT) -> f32 {
    scale_for_physical_rect(rect)
}

pub fn apply_overlay_ex_style(hwnd_val: isize) {
    if hwnd_val == 0 {
        return;
    }
    run_on_main_thread(move || unsafe {
        let win = hwnd_val as *mut AnyObject;
        if win.is_null() {
            return;
        }
        let _: () = msg_send![win, setLevel: NS_STATUS_WINDOW_LEVEL];
        let behavior = NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES
            | NS_WINDOW_COLLECTION_BEHAVIOR_STATIONARY
            | NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE;
        let _: () = msg_send![win, setCollectionBehavior: behavior];
        let _: () = msg_send![win, setHasShadow: false];
        let _: () = msg_send![win, setOpaque: false];
        if let Some(ns_color_cls) = AnyClass::get(c"NSColor") {
            let clear: *mut AnyObject = msg_send![ns_color_cls, clearColor];
            let _: () = msg_send![win, setBackgroundColor: clear];
        }
    });
}

pub fn make_window_transparent(hwnd_val: isize) {
    if hwnd_val == 0 {
        return;
    }
    run_on_main_thread(move || unsafe {
        let win = hwnd_val as *mut AnyObject;
        if win.is_null() {
            return;
        }
        let _: () = msg_send![win, setOpaque: false];
        let _: () = msg_send![win, setHasShadow: false];
        if let Some(ns_color_cls) = AnyClass::get(c"NSColor") {
            let clear: *mut AnyObject = msg_send![ns_color_cls, clearColor];
            let _: () = msg_send![win, setBackgroundColor: clear];
        }
    });
}

pub fn ensure_window_above_taskbar(our_hwnd_val: isize, _tb_hwnd_val: isize) {
    if our_hwnd_val == 0 {
        return;
    }
    run_on_main_thread(move || unsafe {
        let win = our_hwnd_val as *mut AnyObject;
        if !win.is_null() {
            let _: () = msg_send![win, setLevel: NS_STATUS_WINDOW_LEVEL];
        }
    });
}

pub fn ensure_window_above_monitor_taskbar(our_hwnd_val: isize, _target_rect: RECT) {
    ensure_window_above_taskbar(our_hwnd_val, 0);
}

pub fn ensure_window_topmost_standalone(our_hwnd_val: isize) {
    if our_hwnd_val == 0 {
        return;
    }
    run_on_main_thread(move || unsafe {
        let win = our_hwnd_val as *mut AnyObject;
        if !win.is_null() {
            let _: () = msg_send![win, setLevel: NS_POPUP_MENU_WINDOW_LEVEL];
            let behavior = NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES
                | NS_WINDOW_COLLECTION_BEHAVIOR_STATIONARY
                | NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE
                | NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY;
            let _: () = msg_send![win, setCollectionBehavior: behavior];
        }
    });
}

pub fn get_active_foreground_monitor_info(
    fallback_rect: RECT,
    fallback_dpi: f32,
) -> (RECT, f32) {
    if let Some((cx, cy)) = get_cursor_physical_pos() {
        for mon in detect_all() {
            let m = mon.monitor_rect;
            if cx >= m.left && cx < m.right && cy >= m.top && cy < m.bottom {
                return (m, mon.geometry.dpi_scale);
            }
        }
    }
    (fallback_rect, fallback_dpi)
}

pub fn is_hotkey_currently_pressed(hotkey: &OverlayHotkey) -> bool {
    unsafe {
        let ctrl_ok = !hotkey.ctrl
            || CGEventSourceKeyState(K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE, 0x3B)
            || CGEventSourceKeyState(K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE, 0x3E);
        let shift_ok = !hotkey.shift
            || CGEventSourceKeyState(K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE, 0x38)
            || CGEventSourceKeyState(K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE, 0x3C);
        let alt_ok = !hotkey.alt
            || CGEventSourceKeyState(K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE, 0x3A)
            || CGEventSourceKeyState(K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE, 0x3D);

        if !(ctrl_ok && shift_ok && alt_ok) {
            return false;
        }

        let keycode: Option<u16> = match hotkey.vk_code {
            0x70 => Some(0x7A), // F1
            0x71 => Some(0x78), // F2
            0x72 => Some(0x63), // F3
            0x73 => Some(0x76), // F4
            0x74 => Some(0x60), // F5
            0x75 => Some(0x61), // F6
            0x76 => Some(0x62), // F7
            0x77 => Some(0x64), // F8
            0x78 => Some(0x65), // F9
            0x79 => Some(0x6D), // F10
            0x7A => Some(0x67), // F11
            0x7B => Some(0x6F), // F12
            0x42 => Some(0x0B), // B
            0x47 => Some(0x05), // G
            0x4F => Some(0x1F), // O
            _ => None,
        };

        keycode.map_or(false, |kc| {
            CGEventSourceKeyState(K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE, kc)
        })
    }
}

pub fn get_window_physical_rect(hwnd_val: isize) -> Option<RECT> {
    if hwnd_val == 0 {
        return None;
    }
    if let Ok(map) = rect_cache().lock() {
        if let Some(&r) = map.get(&hwnd_val) {
            return Some(r);
        }
    }
    None
}

pub fn set_window_physical_rect(hwnd_val: isize, x: i32, y: i32, w: i32, h: i32) {
    if hwnd_val == 0 || w <= 0 || h <= 0 {
        return;
    }
    let rect = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    if let Ok(mut map) = rect_cache().lock() {
        if map.get(&hwnd_val).copied() == Some(rect) {
            return;
        }
        map.insert(hwnd_val, rect);
    }

    let scale = scale_for_physical_rect(rect) as f64;
    let logical_x = x as f64 / scale;
    let logical_w = w as f64 / scale;
    let logical_h = h as f64 / scale;
    let logical_top_y = y as f64 / scale;
    let appkit_y = primary_screen_height_pts() - logical_top_y - logical_h;

    let ns_rect = CGRect {
        origin: CGPoint {
            x: logical_x,
            y: appkit_y,
        },
        size: CGSize {
            width: logical_w,
            height: logical_h,
        },
    };

    run_on_main_thread(move || unsafe {
        let win = hwnd_val as *mut AnyObject;
        if !win.is_null() {
            let _: () = msg_send![win, setFrame: ns_rect, display: true];
        }
    });
}

pub fn get_cursor_physical_pos() -> Option<(i32, i32)> {
    unsafe {
        let ev = CGEventCreate(std::ptr::null());
        if ev.is_null() {
            return None;
        }
        let pt = CGEventGetLocation(ev);
        CFRelease(ev);
        let scale = scale_for_logical_point(pt.x, pt.y) as f64;
        Some(((pt.x * scale).round() as i32, (pt.y * scale).round() as i32))
    }
}

pub fn set_window_physical_pos(hwnd_val: isize, x: i32, y: i32) {
    if hwnd_val == 0 {
        return;
    }
    let (w, h) = if let Some(r) = get_window_physical_rect(hwnd_val) {
        ((r.right - r.left).max(40), (r.bottom - r.top).max(20))
    } else {
        let s = display_scale(unsafe { CGMainDisplayID() });
        ((160.0 * s).round() as i32, (32.0 * s).round() as i32)
    };
    set_window_physical_rect(hwnd_val, x, y, w, h);
}

pub fn is_window_visible_win32(hwnd_val: isize) -> bool {
    if hwnd_val == 0 {
        return false;
    }
    visibility_cache()
        .lock()
        .ok()
        .and_then(|m| m.get(&hwnd_val).copied())
        .unwrap_or(true)
}

pub fn set_window_visible_noactivate(hwnd_val: isize, visible: bool) -> bool {
    if hwnd_val == 0 {
        return false;
    }
    let changed = if let Ok(mut map) = visibility_cache().lock() {
        let prev = map.get(&hwnd_val).copied().unwrap_or(true);
        map.insert(hwnd_val, visible);
        prev != visible
    } else {
        true
    };

    run_on_main_thread(move || unsafe {
        let win = hwnd_val as *mut AnyObject;
        if win.is_null() {
            return;
        }
        if visible {
            let _: () = msg_send![win, setAlphaValue: 1.0_f64];
            let _: () = msg_send![win, setIgnoresMouseEvents: false];
            let _: () = msg_send![win, orderFrontRegardless];
        } else {
            let _: () = msg_send![win, setAlphaValue: 0.0_f64];
            let _: () = msg_send![win, setIgnoresMouseEvents: true];
            let nil_obj: *mut AnyObject = std::ptr::null_mut();
            let _: () = msg_send![win, orderOut: nil_obj];
        }
    });
    changed
}

pub fn is_primary_mouse_button_down() -> bool {
    unsafe {
        CGEventSourceButtonState(
            K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE,
            K_CG_MOUSE_BUTTON_LEFT,
        )
    }
}

pub fn show_dock_context_menu(
    _hwnd_val: isize,
    _lang: Language,
) -> Option<DockContextMenuAction> {
    None
}
