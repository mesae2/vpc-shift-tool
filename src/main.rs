#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // hide console window on Windows in release

// Declare modules
mod about;
mod config;
mod device;
mod hid_worker;
mod session;
mod state;
mod ui;
mod util;

use std::process::exit;
// External Crate Imports (only those needed directly in main.rs)
use clap::Parser;
use eframe::{egui, glow};
use fast_config::Config;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

// Internal Module Imports
use config::ConfigData;
use device::VpcDevice;
use state::State; // Import the State enum

// Constants
const PROGRAM_TITLE: &str = "OpenVPC - Shift Tool";
const INITIAL_WIDTH: f32 = 740.0;

// Type aliases for shared state can make signatures cleaner
pub type SharedStateFlag = Arc<(Mutex<bool>, Condvar)>;
pub type SharedDeviceState = Arc<Mutex<u16>>; // Assuming Condvar isn't strictly needed here

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Args {
    #[arg(short, long, default_value_t = false)]
    skip_firmware: bool,
}

// The main application struct
pub struct ShiftTool {
    // State
    state: State,
    thread_state: SharedStateFlag, // Is the worker thread running?

    // Device Data
    device_list: Vec<VpcDevice>, // List of discovered compatible devices

    // Shared state between UI and Worker Thread
    source_states: Vec<SharedDeviceState>, // Current reported state per source
    receiver_states: Vec<SharedDeviceState>, // Current reported state per receiver
    shift_state: SharedDeviceState,        // Combined/calculated shift state

    // Configuration
    config: Config<ConfigData>,
}

fn load_config() -> Config<ConfigData> {
    let config_dir = dirs::config_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".".to_string());
    let config_path = format!("{}/shift_tool.json", config_dir);
    match Config::new(&config_path, ConfigData::default()) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("Error creating config file at {}: {}", config_path, err);
            exit(1)
        }
    }
}

impl ShiftTool {
    fn from_config(config: Config<ConfigData>) -> Self {
        let app = Self {
            state: State::Initialising,
            device_list: vec![],
            source_states: vec![],
            receiver_states: vec![],
            shift_state: Arc::new(Mutex::new(0)),
            thread_state: Arc::new((Mutex::new(false), Condvar::new())),
            config,
        };
        session::register_worker(app.thread_state.clone());
        app
    }
}

// Implementations specific to App lifecycle and top-level control
impl ShiftTool {
    // Initialization logic called once at the start
    fn init(&mut self) {
        // Load config and populate initial sources/receivers based on config
        // The config is already loaded in Default::default()
        let num_sources = self.config.data.sources.len();
        let num_receivers = self.config.data.receivers.len();

        for _ in 0..num_sources {
            self.add_source_state(); // Add state tracking
        }
        for _ in 0..num_receivers {
            self.add_receiver_state(); // Add state tracking
        }

        // Initial device scan
        self.refresh_devices(); // Now calls the method defined in device.rs

        self.state = State::Running;
        log::info!("Initialization complete. State set to Running.");
    }

    // Helper to add state tracking for a new source
    fn add_source_state(&mut self) {
        self.source_states.push(Arc::new(Mutex::new(0)));
    }

    // Helper to add state tracking for a new receiver
    fn add_receiver_state(&mut self) {
        self.receiver_states.push(Arc::new(Mutex::new(0)));
    }

    // Helper to get thread status (could be in ui.rs or main.rs)
    fn get_thread_status(&self) -> bool {
        match self.thread_state.0.lock() {
            Ok(guard) => *guard,
            Err(poisoned) => {
                log::error!("Thread state mutex poisoned!");
                **poisoned.get_ref() // Still try to get the value
            }
        }
    }

    fn remember_window_size(&mut self, ctx: &egui::Context) {
        let Some(rect) = ctx.input(|input| input.viewport().inner_rect) else {
            return;
        };
        let width = rect.width();
        let height = rect.height();
        if width.is_finite()
            && height.is_finite()
            && width >= config::MIN_WINDOW_WIDTH
            && height >= config::MIN_WINDOW_HEIGHT
            && width <= 8192.0
            && height <= 8192.0
        {
            self.config.data.window_width = width;
            self.config.data.window_height = height;
        }
    }

    fn should_quit(&self, ctx: &egui::Context) -> bool {
        session::exit_requested() || ctx.input(|input| input.viewport().close_requested())
    }

    // Stop the worker and save. A running worker gets 100ms to zero receiver
    // LEDs. Anything longer on this thread is what made logout look hung.
    fn shutdown_app(&mut self) {
        if session::begin_shutdown() {
            return;
        }
        log::info!("Shutdown requested.");
        let worker_was_running = self.get_thread_status();
        session::stop_registered_worker();

        if let Err(err) = self.config.save() {
            log::error!("Failed to save configuration on exit: {}", err);
        } else {
            log::info!("Configuration saved.");
        }
        if let Err(err) = session::apply_start_at_login(self.config.data.start_at_login) {
            log::error!("Failed to update login/session files on exit: {}", err);
        }
        // The worker checks the stop flag once per pass, then sleeps 100ms. This
        // covers that sleep so it can zero receiver LEDs. It does not wait out a
        // stalled HID call; the watchdog exits if this thread never gets here.
        if worker_was_running {
            std::thread::sleep(Duration::from_millis(100));
        }
        log::info!("Shutdown complete.");
    }
}

// Main eframe application loop
impl eframe::App for ShiftTool {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        log::debug!("Update Called.");
        self.remember_window_size(ctx);
        if self.should_quit(ctx) {
            session::request_exit();
            self.shutdown_app();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        // Request repaint ensures GUI updates even if worker is slow,
        // and so a SIGTERM flag is noticed within one frame.
        ctx.request_repaint_after(Duration::from_millis(50));

        egui::CentralPanel::default().show(ctx, |ui| match self.state {
            State::Initialising => {
                ui.centered_and_justified(|ui| {
                    ui.label("Initialising...");
                });
                self.init();
            }
            State::About => {
                ui::draw_about_screen(self, ui);
            }
            State::Running => {
                ui::draw_running_state(self, ui, ctx);
            }
        });
    }

    // Called when the application is about to close
    fn on_exit(&mut self, _gl: Option<&glow::Context>) {
        self.shutdown_app();
    }
}

// Application Entry Point
fn main() -> eframe::Result<()> {
    env_logger::init();
    session::install_signal_handler();

    let _instance_lock = match session::InstanceLock::try_acquire() {
        Ok(session::InstanceAcquire::Primary(lock)) => Some(lock),
        Ok(session::InstanceAcquire::AlreadyRunning) => {
            log::info!("Another OpenVPC Shift Tool is already running; exiting.");
            exit(0);
        }
        Err(err) => {
            log::warn!("Single-instance lock unavailable ({err}); continuing.");
            None
        }
    };

    log::info!("Starting {}", PROGRAM_TITLE);
    let config = load_config();
    // Plasma already started this process from the saved session. With the
    // checkbox off, close before a window exists so this login does not keep it open.
    if !config.data.start_at_login && session::launched_by_plasma_session_restore() {
        log::info!("Start at login is off; closing a Plasma session-restore launch.");
        if let Err(err) = session::apply_start_at_login(false) {
            log::error!("Failed to clear session restore state: {err}");
        }
        exit(0);
    }
    if let Err(err) = session::apply_start_at_login(config.data.start_at_login) {
        log::error!("Failed to apply start-at-login setting: {err}");
    }

    let [width, height] = config.data.restored_window_size();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([width, height])
            .with_min_inner_size([config::MIN_WINDOW_WIDTH, config::MIN_WINDOW_HEIGHT])
            .with_app_id(session::APP_ID)
            .with_title(PROGRAM_TITLE),
        // Size lives in shift_tool.json. eframe's own window file also stores
        // position, which Wayland does not report reliably, and it would override
        // the size set above.
        persist_window: false,
        window_builder: Some(Box::new(move |mut viewport| {
            viewport.inner_size = Some(egui::vec2(width, height));
            viewport.position = None;
            viewport
        })),
        ..Default::default()
    };

    eframe::run_native(
        PROGRAM_TITLE,
        options,
        Box::new(move |_cc| Ok(Box::new(ShiftTool::from_config(config)))),
    )
}
