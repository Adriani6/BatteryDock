use super::audio_headsets::AudioHeadsetCollector;
#[cfg(windows)]
use super::bluetooth::BluetoothBatteryCollector;
use super::dualsense::DualSenseCollector;
use super::generic_hid::GenericHidCollector;
use super::history::BatteryHistoryStore;
use super::intelligence::BatteryIntelligence;
use super::logitech_hidpp::LogitechHidppCollector;
#[cfg(target_os = "macos")]
use super::macos_iokit::AppleIokitCollector;
use super::nintendo::NintendoCollector;
use super::razer::RazerCollector;
#[cfg(windows)]
use super::xinput::XInputCollector;
use super::{BatteryCollector, DeviceBattery};
use crate::config::AppConfig;
use crate::notifications::NotificationManager;
use crossbeam_channel::{Receiver, Sender};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Clone)]
pub struct BatteryEngine {
    update_receiver: Receiver<Vec<DeviceBattery>>,
    refresh_sender: Sender<()>,
    latest_devices: Arc<Mutex<Vec<DeviceBattery>>>,
    _is_running: Arc<AtomicBool>,
}

impl BatteryEngine {
    pub fn start(poll_interval: Duration) -> Self {
        Self::start_with_notifications(poll_interval, false)
    }

    pub fn start_with_notifications(poll_interval: Duration, enable_notifications: bool) -> Self {
        let (update_sender, update_receiver) = crossbeam_channel::bounded(1);
        let (refresh_sender, refresh_receiver) = crossbeam_channel::bounded(1);
        let latest_devices = Arc::new(Mutex::new(Vec::new()));
        let latest_clone = latest_devices.clone();
        let is_running = Arc::new(AtomicBool::new(true));
        let running_clone = is_running.clone();
        let receiver_drain = update_receiver.clone();

        thread::spawn(move || {
            #[allow(unused_mut)]
            let mut collectors: Vec<Box<dyn BatteryCollector>> = vec![
                Box::new(LogitechHidppCollector::new()),
                Box::new(RazerCollector::new()),
                Box::new(GenericHidCollector::new()),
                Box::new(AudioHeadsetCollector::new()),
                #[cfg(windows)]
                Box::new(XInputCollector::new()),
                Box::new(DualSenseCollector::new()),
                Box::new(NintendoCollector::new()),
                #[cfg(windows)]
                Box::new(BluetoothBatteryCollector::new()),
                #[cfg(target_os = "macos")]
                Box::new(AppleIokitCollector::new()),
            ];
            let mut notification_mgr = NotificationManager::new();
            let mut intelligence = BatteryIntelligence::new();
            let mut history_store = if enable_notifications {
                BatteryHistoryStore::load()
            } else {
                BatteryHistoryStore::default()
            };
            let mut last_cfg = AppConfig::try_load().unwrap_or_default();
            let mut current_interval = poll_interval;
            let mut device_cache: std::collections::HashMap<String, (DeviceBattery, u16)> =
                std::collections::HashMap::new();

            let poll_and_dispatch =
                |notify_mgr: &mut NotificationManager,
                 intel: &mut BatteryIntelligence,
                 hist: &mut BatteryHistoryStore,
                 cfg_cache: &mut AppConfig,
                 interval_out: &mut Duration,
                 cache: &mut std::collections::HashMap<String, (DeviceBattery, u16)>| {
                    let mut devices = Self::collect_all(&collectors);
                    Self::apply_disconnect_debounce(&mut devices, cache);

                    if let Some(fresh_cfg) = AppConfig::try_load() {
                        *interval_out =
                            Duration::from_secs(fresh_cfg.poll_interval_secs.max(1));
                        *cfg_cache = fresh_cfg;
                    }

                    intel.process(&mut devices, cfg_cache);

                    if enable_notifications {
                        let now_secs = BatteryHistoryStore::now_unix_secs();
                        if hist.record_snapshot(&devices, now_secs) {
                            hist.save();
                        }
                    }

                    if let Ok(mut guard) = latest_clone.lock() {
                        *guard = devices.clone();
                    }

                    if enable_notifications {
                        notify_mgr.check_and_notify(&devices, cfg_cache);
                    }

                    // Keep channel bounded to 1 latest snapshot even when UI window is SW_HIDE
                    while receiver_drain.try_recv().is_ok() {}
                    let _ = update_sender.try_send(devices);
                };

            // Initial poll immediately
            poll_and_dispatch(
                &mut notification_mgr,
                &mut intelligence,
                &mut history_store,
                &mut last_cfg,
                &mut current_interval,
                &mut device_cache,
            );

            while running_clone.load(Ordering::Relaxed) {
                let wait_dur = current_interval;
                // Wait for either the timer or a manual refresh signal
                crossbeam_channel::select! {
                    recv(refresh_receiver) -> _ => {
                        poll_and_dispatch(
                            &mut notification_mgr,
                            &mut intelligence,
                            &mut history_store,
                            &mut last_cfg,
                            &mut current_interval,
                            &mut device_cache,
                        );
                    }
                    default(wait_dur) => {
                        poll_and_dispatch(
                            &mut notification_mgr,
                            &mut intelligence,
                            &mut history_store,
                            &mut last_cfg,
                            &mut current_interval,
                            &mut device_cache,
                        );
                    }
                }
            }
        });

        Self {
            update_receiver,
            refresh_sender,
            latest_devices,
            _is_running: is_running,
        }
    }

    /// Keeps a recently-seen device visible for up to 3 consecutive missed polls
    /// so transient HID++/Bluetooth read timeouts do not cause UI flickering.
    /// Logitech wireless devices that stop answering (asleep) stay visible longer,
    /// with their last reading marked stale (`is_asleep`), until they answer again.
    /// A device reported with `is_connected == false` (switched off) is removed at once.
    fn apply_disconnect_debounce(
        devices: &mut Vec<DeviceBattery>,
        cache: &mut std::collections::HashMap<String, (DeviceBattery, u16)>,
    ) {
        const MAX_CONSECUTIVE_MISSES: u16 = 3;
        // ~12 hours at the default 4 s poll interval: a wireless mouse in deep sleep stops
        // answering until it is moved, so keep showing its last reading (greyed) meanwhile
        const MAX_STALE_MISSES: u16 = 10_800;

        let switched_off: Vec<String> = devices
            .iter()
            .filter(|d| !d.is_connected)
            .map(|d| d.id.clone())
            .collect();
        devices.retain(|d| d.is_connected);
        for id in &switched_off {
            cache.remove(id);
        }

        let present_ids: std::collections::HashSet<String> =
            devices.iter().map(|d| d.id.clone()).collect();

        for dev in devices.iter() {
            cache.insert(dev.id.clone(), (dev.clone(), 0));
        }

        let mut expired = Vec::new();
        for (id, (cached_dev, misses)) in cache.iter_mut() {
            if !present_ids.contains(id) {
                *misses = misses.saturating_add(1);
                let keeps_stale = cached_dev.source == super::BatterySource::LogitechHidpp;
                if *misses <= MAX_CONSECUTIVE_MISSES {
                    devices.push(cached_dev.clone());
                } else if keeps_stale && *misses <= MAX_STALE_MISSES {
                    let mut stale = cached_dev.clone();
                    stale.is_asleep = true;
                    devices.push(stale);
                } else {
                    expired.push(id.clone());
                }
            }
        }
        for id in expired {
            cache.remove(&id);
        }
    }

    fn collect_all(collectors: &[Box<dyn BatteryCollector>]) -> Vec<DeviceBattery> {
        let mut all_devices: Vec<DeviceBattery> = Vec::new();
        let mut seen_ids = std::collections::HashSet::new();

        for collector in collectors {
            let devices = collector.poll_devices();
            for dev in devices {
                if !seen_ids.contains(&dev.id) {
                    seen_ids.insert(dev.id.clone());
                    all_devices.push(dev);
                }
            }
        }
        all_devices
    }

    #[cfg(test)]
    fn execute_poll(
        collectors: &[Box<dyn BatteryCollector>],
        sender: &Sender<Vec<DeviceBattery>>,
        latest_devices: &Mutex<Vec<DeviceBattery>>,
    ) {
        let mut all_devices = Self::collect_all(collectors);
        let mut intel = BatteryIntelligence::new();
        let cfg = AppConfig::default();
        intel.process(&mut all_devices, &cfg);
        if let Ok(mut guard) = latest_devices.lock() {
            *guard = all_devices.clone();
        }
        let _ = sender.send(all_devices);
    }

    pub fn receiver(&self) -> &Receiver<Vec<DeviceBattery>> {
        &self.update_receiver
    }

    pub fn latest_snapshot(&self) -> Vec<DeviceBattery> {
        self.latest_devices
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn trigger_refresh(&self) {
        let _ = self.refresh_sender.try_send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_battery_engine_polls_devices() {
        let collectors: Vec<Box<dyn BatteryCollector>> = vec![
            Box::new(LogitechHidppCollector::new()),
            #[cfg(windows)]
            Box::new(XInputCollector::new()),
            Box::new(DualSenseCollector::new()),
            #[cfg(windows)]
            Box::new(BluetoothBatteryCollector::new()),
            #[cfg(target_os = "macos")]
            Box::new(AppleIokitCollector::new()),
        ];
        let (sender, receiver) = crossbeam_channel::unbounded();
        let latest = Mutex::new(Vec::new());
        BatteryEngine::execute_poll(&collectors, &sender, &latest);
        let devices = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("Failed to poll");
        assert_eq!(*latest.lock().unwrap(), devices);
        println!("=== Detected devices count: {} ===", devices.len());
        for d in &devices {
            println!(
                "Detected Device: {} ({}%) [charging: {}]",
                d.name, d.percentage, d.is_charging
            );
        }
    }

    #[test]
    fn test_disconnect_debounce_prevents_transient_flicker() {
        use crate::battery::{BatterySource, DeviceType};

        let mut cache = std::collections::HashMap::new();
        let dev = DeviceBattery::new(
            "bt_headset",
            "Sony WH-1000XM5",
            DeviceType::Headset,
            80,
            false,
            true,
            BatterySource::BluetoothGatt,
        );

        let mut poll1 = vec![dev.clone()];
        BatteryEngine::apply_disconnect_debounce(&mut poll1, &mut cache);
        assert_eq!(poll1.len(), 1);

        // 3 consecutive missed polls should retain the cached device
        for _ in 0..3 {
            let mut missed = Vec::new();
            BatteryEngine::apply_disconnect_debounce(&mut missed, &mut cache);
            assert_eq!(missed.len(), 1);
        }

        // 4th consecutive missed poll expires the device
        let mut expired = Vec::new();
        BatteryEngine::apply_disconnect_debounce(&mut expired, &mut cache);
        assert!(expired.is_empty());
    }

    #[test]
    fn test_sleeping_logitech_device_stays_as_stale_and_switched_off_is_removed() {
        use crate::battery::{BatterySource, DeviceType};

        let mut cache = std::collections::HashMap::new();
        let mouse = DeviceBattery::new(
            "logi_hid_c54d_1",
            "Logitech PRO X SUPERLIGHT 2",
            DeviceType::Mouse,
            64,
            false,
            true,
            BatterySource::LogitechHidpp,
        );
        let mut poll = vec![mouse.clone()];
        BatteryEngine::apply_disconnect_debounce(&mut poll, &mut cache);

        for i in 0..10 {
            let mut missed = Vec::new();
            BatteryEngine::apply_disconnect_debounce(&mut missed, &mut cache);
            assert_eq!(missed.len(), 1, "sleeping mouse must stay visible");
            assert_eq!(missed[0].percentage, 64);
            assert_eq!(missed[0].is_asleep, i >= 3, "stale after the short debounce");
        }

        // Answers again: fresh reading, not stale
        let mut back = vec![mouse.clone()];
        BatteryEngine::apply_disconnect_debounce(&mut back, &mut cache);
        assert_eq!(back.len(), 1);
        assert!(!back[0].is_asleep);

        // Switched off: removed at once, and not resurrected from the cache
        let mut off_dev = mouse.clone();
        off_dev.is_connected = false;
        let mut off = vec![off_dev];
        BatteryEngine::apply_disconnect_debounce(&mut off, &mut cache);
        assert!(off.is_empty());
        let mut after = Vec::new();
        BatteryEngine::apply_disconnect_debounce(&mut after, &mut cache);
        assert!(after.is_empty());
    }
}
