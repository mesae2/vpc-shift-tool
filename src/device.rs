use hidapi::{DeviceInfo, HidApi};
use log::{debug, error, trace, warn}; // Use log crate
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

// Represents a discovered VPC device
#[derive(Debug, PartialEq, PartialOrd, Ord, Eq, Hash, Clone)]
pub struct VpcDevice {
    pub full_name: String,    // Combined identifier
    pub name: Rc<String>,     // Product String
    pub firmware: Rc<String>, // Manufacturer String (often firmware version)
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial_number: String,
    pub usage: u16,   // HID usage page/id (less commonly needed for opening)
    pub active: bool, // Is the worker thread currently connected?
}

impl Default for VpcDevice {
    fn default() -> Self {
        Self {
            full_name: String::from(""),
            name: String::from("-NO CONNECTION (Select device from list)-").into(),
            firmware: String::from("").into(),
            vendor_id: 0,
            product_id: 0,
            serial_number: String::from(""),
            usage: 0,
            active: false,
        }
    }
}

// How the device is displayed in dropdowns
impl std::fmt::Display for VpcDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        if self.vendor_id == 0 && self.product_id == 0 {
            // Default/placeholder entry
            write!(f, "{}", self.name)
        } else {
            write!(
                f,
                "VID:{:04X} PID:{:04X} {} (SN:{} FW:{})", // More info
                self.vendor_id,
                self.product_id,
                self.name,
                if self.serial_number.is_empty() {
                    "N/A"
                } else {
                    &self.serial_number
                },
                if self.firmware.is_empty() {
                    "N/A"
                } else {
                    &self.firmware
                }
            )
        }
    }
}

// Data structure for saving selected devices in config
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedDevice {
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial_number: String,
    pub state_enabled: [bool; 8], // Which shift bits are active for this device
}

impl Default for SavedDevice {
    fn default() -> Self {
        Self {
            vendor_id: 0,
            product_id: 0,
            serial_number: String::from(""),
            state_enabled: [true; 8], // Default to all enabled
        }
    }
}

/// Finds the index in the `device_list` corresponding to the saved device data.
/// Returns 0 (default "No Connection") if not found or if saved_device is invalid.
pub(crate) fn find_device_index_for_saved(
    device_list: &[VpcDevice], // Pass device list explicitly
    saved_device: &SavedDevice,
) -> usize {
    if saved_device.vendor_id == 0 && saved_device.product_id == 0 {
        return 0; // Point to the default "No Connection" entry
    }
    device_list
        .iter()
        .position(|d| {
            d.vendor_id == saved_device.vendor_id
                && d.product_id == saved_device.product_id
                && d.serial_number == saved_device.serial_number
        })
        .unwrap_or(0) // Default to index 0 ("No Connection") if not found
}

// --- Device Management Functions ---

/// HID scan result that can cross threads. `VpcDevice` holds `Rc` strings, which cannot.
#[derive(Clone)]
struct ScannedDevice {
    full_name: String,
    name: String,
    firmware: String,
    vendor_id: u16,
    product_id: u16,
    serial_number: String,
    usage: u16,
}

impl ScannedDevice {
    fn into_vpc(self) -> VpcDevice {
        VpcDevice {
            full_name: self.full_name,
            name: Rc::new(self.name),
            firmware: Rc::new(self.firmware),
            vendor_id: self.vendor_id,
            product_id: self.product_id,
            serial_number: self.serial_number,
            usage: self.usage,
            active: false,
        }
    }
}

struct DeviceRefreshSlot {
    in_flight: AtomicBool,
    latest: Mutex<Option<Vec<ScannedDevice>>>,
    last_started: Mutex<Option<Instant>>,
}

fn device_refresh_slot() -> &'static DeviceRefreshSlot {
    static SLOT: OnceLock<DeviceRefreshSlot> = OnceLock::new();
    SLOT.get_or_init(|| DeviceRefreshSlot {
        in_flight: AtomicBool::new(false),
        latest: Mutex::new(None),
        last_started: Mutex::new(None),
    })
}

impl crate::ShiftTool {
    /// Refreshes the internal list of available HID devices on this thread.
    /// Used at startup and for the Refresh button. The per-frame path uses
    /// [`Self::poll_device_list`] so a slow `HidApi::new()` cannot block the UI.
    pub(crate) fn refresh_devices(&mut self) {
        if crate::session::exit_requested() {
            return;
        }
        trace!("Refreshing device list...");
        if let Some(devices) = enumerate_vpc_devices() {
            self.install_device_list(devices);
        }
    }

    /// Apply a finished background scan, and start another if none is running.
    /// `HidApi::new()` enumerates every HID device and can stall for seconds when
    /// the session is tearing USB down. Doing that on the UI thread makes KWin's
    /// ping time out, which is the "OpenVPC - Shift Tool is not responding" dialog.
    pub(crate) fn poll_device_list(&mut self) {
        if crate::session::exit_requested() {
            return;
        }
        let slot = device_refresh_slot();
        if let Ok(mut latest) = slot.latest.lock() {
            if let Some(devices) = latest.take() {
                self.install_device_list(devices);
            }
        }

        let recently_started = slot
            .last_started
            .lock()
            .ok()
            .and_then(|started| *started)
            .is_some_and(|started| started.elapsed() < Duration::from_millis(400));
        if recently_started {
            return;
        }
        if slot
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        if let Ok(mut started) = slot.last_started.lock() {
            *started = Some(Instant::now());
        }
        if thread::Builder::new()
            .name("hid-scan".to_string())
            .spawn(|| {
                let found = enumerate_vpc_devices();
                if let Some(devices) = found {
                    if let Ok(mut latest) = device_refresh_slot().latest.lock() {
                        *latest = Some(devices);
                    }
                }
                device_refresh_slot()
                    .in_flight
                    .store(false, Ordering::Release);
            })
            .is_err()
        {
            slot.in_flight.store(false, Ordering::Release);
        }
    }

    fn install_device_list(&mut self, mut devices: Vec<ScannedDevice>) {
        devices.sort_by(|a, b| a.name.cmp(&b.name));
        let mut vpc_devices: Vec<VpcDevice> =
            devices.into_iter().map(ScannedDevice::into_vpc).collect();
        vpc_devices.insert(0, VpcDevice::default());
        self.device_list = vpc_devices;
        debug!(
            "Device list refresh complete. Found {} unique devices.",
            self.device_list.len() - 1 // Exclude default entry
        );
        self.validate_selected_devices();
    }

    /// Generic helper to find a device index based on SavedDevice data.
    fn find_device_index_for_saved(&self, saved_device: &SavedDevice) -> usize {
        if saved_device.vendor_id == 0 && saved_device.product_id == 0 {
            return 0; // Point to the default "No Connection" entry
        }
        self.device_list
            .iter()
            .position(|d| {
                d.vendor_id == saved_device.vendor_id && d.product_id == saved_device.product_id
                // && d.serial_number == saved_device.serial_number
            })
            .unwrap_or(0) // Default to index 0 ("No Connection") if not found
    }

    /// Checks if saved source/receiver devices still exist in the refreshed list.
    /// Resets the config entry to default if the device is gone.
    fn validate_selected_devices(&mut self) {
        for i in 0..self.config.data.sources.len() {
            let idx = self.find_device_index_for_saved(&self.config.data.sources[i]);
            // Check if device *was* configured but is *not* found (idx 0 is default/not found)
            if idx == 0
                && (self.config.data.sources[i].vendor_id != 0
                    || self.config.data.sources[i].product_id != 0)
            {
                // Log that the configured device is currently missing, but DO NOT reset config
                warn!(
                    "validate_selected_devices: Configured source device {} (VID={:04X}, PID={:04X}) not found in refreshed list. Keeping configuration.",
                    i + 1, self.config.data.sources[i].vendor_id, self.config.data.sources[i].product_id
                );
            }
        }
        for i in 0..self.config.data.receivers.len() {
            let idx = self.find_device_index_for_saved(&self.config.data.receivers[i]);
            if idx == 0
                && (self.config.data.receivers[i].vendor_id != 0
                    || self.config.data.receivers[i].product_id != 0)
            {
                warn!(
                    "validate_selected_devices: Configured receiver device {} (VID={:04X}, PID={:04X}) not found in refreshed list. Keeping configuration.",
                    i + 1, self.config.data.receivers[i].vendor_id, self.config.data.receivers[i].product_id
                );
            }
        }
    }
}

/// Returns None when hidapi itself cannot be opened, leaving the previous list in place.
fn enumerate_vpc_devices() -> Option<Vec<ScannedDevice>> {
    let hidapi = match HidApi::new() {
        Ok(hidapi) => hidapi,
        Err(err) => {
            error!("Failed to create HidApi for device refresh: {}", err);
            return None;
        }
    };

    let mut current_devices: Vec<ScannedDevice> = Vec::new();
    let mut seen_devices = HashSet::new();
    for device_info in hidapi.device_list() {
        if device_info.vendor_id() != crate::hid_worker::VENDOR_ID_FILTER {
            continue;
        }
        let Some(vpc_device) = create_vpc_device_from_info(device_info) else {
            continue;
        };
        let device_key = (
            vpc_device.vendor_id,
            vpc_device.product_id,
            vpc_device.serial_number.clone(),
        );
        if !seen_devices.insert(device_key) {
            trace!("Skipping duplicate device entry: {}", vpc_device);
            continue;
        }
        if crate::util::is_supported(vpc_device.firmware.to_string()) {
            debug!("Found supported device: {}", vpc_device);
            current_devices.push(ScannedDevice {
                full_name: vpc_device.full_name,
                name: (*vpc_device.name).clone(),
                firmware: (*vpc_device.firmware).clone(),
                vendor_id: vpc_device.vendor_id,
                product_id: vpc_device.product_id,
                serial_number: vpc_device.serial_number,
                usage: vpc_device.usage,
            });
        } else {
            warn!("Found unsupported device (firmware?): {}", vpc_device);
        }
    }
    Some(current_devices)
}

/// Creates a VpcDevice from HidApi's DeviceInfo.
fn create_vpc_device_from_info(device_info: &DeviceInfo) -> Option<VpcDevice> {
    // ... (same as before)
    let vendor_id = device_info.vendor_id();
    let product_id = device_info.product_id();
    let name = device_info
        .product_string()
        .unwrap_or("Unknown Product")
        .to_string();
    let firmware = device_info
        .manufacturer_string()
        .unwrap_or("Unknown Firmware")
        .to_string();
    let serial_number = device_info.serial_number().unwrap_or("").to_string();
    let usage = device_info.usage();

    if vendor_id == 0 || product_id == 0 || name == "Unknown Product" {
        return None;
    }

    let full_name = format!(
        "{:04X}:{:04X}:{}",
        vendor_id,
        product_id,
        if serial_number.is_empty() {
            "no_sn"
        } else {
            &serial_number
        }
    );

    Some(VpcDevice {
        full_name,
        name: name.into(),
        firmware: firmware.into(),
        vendor_id,
        product_id,
        serial_number,
        usage,
        active: false,
    })
}
