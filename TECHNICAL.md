# OpenVPC Shift Tool - Technical Documentation

This document provides technical details about the OpenVPC Shift Tool application, its architecture, and how it works internally.

## Architecture Overview

The application is built using Rust with the following main components:

1. **GUI Layer**: Uses the `eframe` crate (egui) for cross-platform GUI
2. **HID Communication**: Uses the `hidapi` crate to communicate with VirPil devices
3. **Configuration Management**: Uses the `fast_config` crate for saving/loading settings
4. **Worker Thread**: Background thread that handles device communication

## Core Components

### Main Application Structure

The main application is represented by the `ShiftTool` struct in `src/main.rs`, which contains:

- State management
- Device list
- Shared state between UI and worker thread
- Configuration data

### Modules

- **about.rs**: Contains application information and about screen text
- **config.rs**: Configuration data structures and serialization
- **device.rs**: Device representation and management
- **hid_worker.rs**: Background worker thread for HID communication
- **state.rs**: Application state enum
- **ui.rs**: User interface drawing and event handling
- **util.rs**: Utility functions and constants

## Data Flow

1. The application scans for VirPil devices (vendor ID 0x3344)
2. User selects source and receiver devices in the UI
3. When "Start" is clicked, a worker thread is spawned
4. The worker thread:
   - Opens connections to all configured devices
   - Reads input from source devices
   - Applies logical operations based on configuration
   - Writes the resulting shift state to receiver devices
5. Shared state (protected by mutexes) is used to communicate between the UI and worker thread

## Device Communication

### Device Detection

Devices are detected using the HID API, filtering for VirPil's vendor ID (0x3344). The application creates `VpcDevice` objects for each detected device, which include:

- Vendor ID and Product ID
- Device name and firmware version
- Serial number
- Usage page/ID

### HID Protocol

The application supports different report formats based on device firmware versions. The worker thread:

1. Reads HID reports from source devices
2. Extracts button states from the reports
3. Applies logical operations (OR, AND, XOR) to combine states
4. Formats the combined state into HID reports
5. Sends the reports to receiver devices

## Configuration

Configuration is stored in JSON format using the `fast_config` crate. The configuration includes:

- Source devices (vendor ID, product ID, serial number, enabled bits)
- Receiver devices (vendor ID, product ID, serial number, enabled bits)
- Shift modifiers (logical operations for each bit)
- `start_at_login` (bool, default false)
- `window_width` and `window_height` (logical points, default 740 by 260)

New keys use serde defaults, so a config written by an older build still loads.

## Shutdown

Closing the window, or SIGTERM/SIGINT, stops the HID worker, saves the config, and waits 100ms so the worker can finish the pass it is already in and zero receiver LEDs. It does not wait longer than that. Device enumeration runs on a background thread because `HidApi::new()` on the UI thread can stall long enough for KWin to show "OpenVPC - Shift Tool is not responding" during logout. If the UI thread is already stuck inside a HID call, a watchdog exits the process after three seconds. A second copy exits immediately if the first still holds the runtime lock.

## Start at login and Plasma session restore

The checkbox is in the right-hand button column.

- **On.** The running binary is written to `~/.config/autostart/vpc-shift-tool.desktop`, so it starts at every login. The file is marked as managed by this tool.
- **Off.** That autostart file is removed if this tool wrote it (or if its `Exec` line contains `shift_tool`). A file with the same name that is neither is left alone.

Plasma 6 also relaunches windows that were open at logout. `plasma-fallback-session-save` rewrites `~/.local/state/plasmasessionrestorestaterc` with one `appId=` group per window (on the machine this was written for, `appId=vpc-shift-tool.desktop`) **before** it asks those windows to close. There is no Shift Tool entry under `~/.config/autostart` unless the checkbox is on; session restore is what was opening it.

The off state defeats that in two places, and only for this app:

1. `vpc-shift-tool.desktop` and `vpc-shift-tool` are added to `excludeApps` in `~/.config/ksmserverrc` (`[General]`). The save helper reads that list when logout starts and does not record a matching window. Other keys and other applications stay as they are. The entry is written at startup, so it is already on disk at the next logout. Startup puts it back if it was removed. It is not deleted on uninstall; System Settings → Session → Desktop Session → Ignored Applications can remove it, and it only affects this desktop id.
2. On startup and on exit, groups in `plasmasessionrestorestaterc` whose `appId` is one of those two ids are deleted. Other groups are copied through unchanged, including their original group numbers.

The same exclusion is applied when the checkbox is on, so session restore does not start a second process next to autostart. Plasma also skips restoring an app that already has an autostart file of the same id. A file lock under `$XDG_RUNTIME_DIR/vpc-shift-tool.lock` makes a second process exit if both still start.

If the checkbox is off and the parent command is the session-restore helper (`plasma-fallback…`, truncated to 15 characters in `/proc`, or `ksmserver`), the process updates those files and exits before creating a window.

Limitations:

- `excludeApps` is read once, when the save helper starts. The first logout after installing this build can still record the window if that write has not happened yet. The state-file edit removes the entry if this process exits afterward.
- If Plasma stores some other app id, the ignore list and the state-file edit both miss it.
- `kill -9` after the snapshot and before this process exits can leave the entry until the next time the tool runs, which removes it again.
- A restore launch whose parent is `systemd` (or anything other than the helper) is not detected, so the window can appear for that login. The following logout omits it once `excludeApps` is in place.
- Login launch is implemented for Linux. On other systems the checkbox is still saved and has no autostart side effect.

## Window size

The device list is the window's central panel, not a fixed 612 by 260 `egui::Resize`. Widening or tallening the window enlarges that scroll area; the button column stays a fixed width. The inner size is written to `window_width` and `window_height` when the config is saved (exit, and when the checkbox changes) and restored on the next launch. Position is not stored; Wayland does not provide a reliable one, and eframe's own window-position file is turned off so it cannot override this size.

## Threading Model

The application uses a main UI thread and a separate worker thread:

1. **Main Thread**: Handles UI rendering and user input
2. **Worker Thread**: Performs HID communication in the background

Thread synchronization is achieved using:
- `Arc<Mutex<T>>` for shared state
- `Arc<(Mutex<bool>, Condvar)>` for signaling thread termination

## Linux-Specific Features

On Linux, the application requires udev rules to access HID devices without root privileges. The rule is installed to `/etc/udev/rules.d/70-vpc.rules` and contains:

```
# Virpil Control devices
SUBSYSTEM=="usb", ATTRS{idVendor}=="3344", TAG+="uaccess", GROUP:="input"
```

## Building and Deployment

The application can be built using Cargo:

```bash
cargo build --release
```

A Makefile is provided for easier installation on Linux, which:
1. Builds the application
2. Installs the binary to `/usr/local/bin`
3. Installs udev rules to `/etc/udev/rules.d/`

## Future Development

Potential areas for enhancement:
- Support for additional device types
- More complex logical operations
- Custom button mapping
- Profile management
- Integration with game APIs
