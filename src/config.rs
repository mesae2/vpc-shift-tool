use serde::{Deserialize, Serialize};
use std::ops::{Index, IndexMut};

/// Built-in window size used when the config has never stored one.
pub const DEFAULT_WINDOW_WIDTH: f32 = 740.0;
pub const DEFAULT_WINDOW_HEIGHT: f32 = 260.0;
/// Smallest size that still leaves a usable device list and button column.
pub const MIN_WINDOW_WIDTH: f32 = 560.0;
pub const MIN_WINDOW_HEIGHT: f32 = 240.0;

fn default_window_width() -> f32 {
    DEFAULT_WINDOW_WIDTH
}

fn default_window_height() -> f32 {
    DEFAULT_WINDOW_HEIGHT
}

// Configuration data saved to JSON
#[derive(Debug, Serialize, Deserialize)]
pub struct ConfigData {
    #[serde(default)] // Ensure field exists even if missing in JSON
    pub sources: Vec<crate::device::SavedDevice>,
    #[serde(default)]
    pub receivers: Vec<crate::device::SavedDevice>,
    #[serde(default)] // Use default if missing
    pub shift_modifiers: ModifiersArray,
    /// When true, write an XDG autostart entry so the tool launches at login.
    /// Missing in older config files, which means off.
    #[serde(default)]
    pub start_at_login: bool,
    /// Last window inner size, in logical points. Missing keys keep the built-in default.
    #[serde(default = "default_window_width")]
    pub window_width: f32,
    #[serde(default = "default_window_height")]
    pub window_height: f32,
}

impl ConfigData {
    /// Size to open the window at. Ignores missing, zero, or non-finite values from old files.
    pub fn restored_window_size(&self) -> [f32; 2] {
        [
            sanitize_window_extent(self.window_width, DEFAULT_WINDOW_WIDTH, MIN_WINDOW_WIDTH),
            sanitize_window_extent(self.window_height, DEFAULT_WINDOW_HEIGHT, MIN_WINDOW_HEIGHT),
        ]
    }
}

fn sanitize_window_extent(value: f32, fallback: f32, min: f32) -> f32 {
    if value.is_finite() && value >= min {
        value.min(8192.0)
    } else {
        fallback
    }
}

// Default values for a new configuration
impl Default for ConfigData {
    fn default() -> Self {
        Self {
            sources: vec![], // Start with no sources configured
            receivers: vec![],
            shift_modifiers: ModifiersArray::default(), // Defaults to all OR
            start_at_login: false,
            window_width: DEFAULT_WINDOW_WIDTH,
            window_height: DEFAULT_WINDOW_HEIGHT,
        }
    }
}

// Enum for shift modifier logic
#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ShiftModifiers {
    OR = 0,
    AND = 1,
    XOR = 2,
}

// How the modifier is displayed in the UI
impl std::fmt::Display for ShiftModifiers {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            ShiftModifiers::OR => write!(f, "OR"),
            ShiftModifiers::AND => write!(f, "AND"),
            ShiftModifiers::XOR => write!(f, "XOR"),
        }
    }
}

// Wrapper for the array of modifiers to implement Default and Indexing
#[derive(Debug, Copy, Clone, Serialize, Deserialize)]
pub struct ModifiersArray {
    data: [ShiftModifiers; 8],
}

impl Default for ModifiersArray {
    fn default() -> Self {
        Self {
            data: [ShiftModifiers::OR; 8], // Default to OR for all 8 bits
        }
    }
}

// Allow indexing like `modifiers_array[i]`
impl Index<usize> for ModifiersArray {
    type Output = ShiftModifiers;

    fn index(&self, index: usize) -> &ShiftModifiers {
        &self.data[index]
    }
}

// Allow mutable indexing like `modifiers_array[i] = ...`
impl IndexMut<usize> for ModifiersArray {
    fn index_mut(&mut self, index: usize) -> &mut ShiftModifiers {
        &mut self.data[index]
    }
}
