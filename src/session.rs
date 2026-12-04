//! Login launch and session-restore policy.
//!
//! "Start at login" is an XDG autostart file at
//! `~/.config/autostart/vpc-shift-tool.desktop`. Plasma session restore is a
//! second launcher: on logout, `plasma-fallback-session-save` rewrites
//! `~/.local/state/plasmasessionrestorestaterc` with one group per open window
//! (`appId=vpc-shift-tool.desktop` on Edward's machine). The next login starts
//! those desktop files.
//!
//! Off must not come back even if the window was open at shutdown. Two steps:
//!
//! 1. Keep `vpc-shift-tool.desktop` and `vpc-shift-tool` in `excludeApps` under
//!    `[General]` in `~/.config/ksmserverrc`. The save helper reads that list
//!    once, when logout begins, and skips matching windows. The entry has to
//!    be there before logout, so it is written at startup and when the
//!    checkbox changes. Other keys and other apps are left as they are.
//! 2. On startup and on exit, delete only the groups in
//!    `plasmasessionrestorestaterc` whose `appId` is this tool. That covers a
//!    snapshot Plasma already wrote. Group numbers are not rewritten, because
//!    the restore helper walks every group rather than a dense index.
//!
//! On uses the autostart file and the same exclusion, so session restore does
//! not start a second copy. A non-blocking file lock is a backstop if both
//! still launch. Plasma's restore helper also skips an app that already has an
//! autostart desktop file of the same id; the lock covers the case where that
//! skip does not.
//!
//! Limitations: exclusion is read when the save helper starts, so a logout that
//! races the first write can still record the window once; the state-file edit
//! then removes it if this process gets to exit. If Plasma stores an app id
//! other than the two strings above, the ignore list misses it and only an
//! `appId` line with one of those strings is removed. A kill -9 after the
//! snapshot and before this process exits can leave the entry until the next
//! run, which removes it again. The parent-process check (below) closes a
//! restore launch immediately when the checkbox is off, but only when the
//! parent command is the session-restore helper; a launch parented by systemd
//! still shows the window once. The ignored-applications entry is not removed
//! on uninstall.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use crate::SharedStateFlag;

pub const DESKTOP_FILE_NAME: &str = "vpc-shift-tool.desktop";
pub const APP_ID: &str = "vpc-shift-tool";
const AUTOSTART_MARKER: &str = "Managed by OpenVPC Shift Tool";
const EXCLUDE_IDS: &[&str] = &["vpc-shift-tool.desktop", "vpc-shift-tool"];

static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);
static WATCHDOG_ARMED: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_STARTED: AtomicBool = AtomicBool::new(false);
static WORKER: OnceLock<SharedStateFlag> = OnceLock::new();

pub fn exit_requested() -> bool {
    EXIT_REQUESTED.load(Ordering::SeqCst)
}

/// Ask the UI to close, and exit the process if it does not finish promptly.
pub fn request_exit() {
    EXIT_REQUESTED.store(true, Ordering::SeqCst);
    if WATCHDOG_ARMED.swap(true, Ordering::SeqCst) {
        return;
    }
    thread::Builder::new()
        .name("shutdown-watchdog".to_string())
        .spawn(|| {
            // KWin's "not responding" ping is about five seconds. Leave before that
            // if the UI thread is stuck inside a HID call and never reaches on_exit.
            thread::sleep(Duration::from_secs(3));
            log::warn!("Shift Tool did not finish exiting; forcing the process to quit.");
            stop_registered_worker();
            std::process::exit(0);
        })
        .ok();
}

/// Returns true when shutdown has already begun.
pub fn begin_shutdown() -> bool {
    SHUTDOWN_STARTED.swap(true, Ordering::SeqCst)
}

pub fn register_worker(flag: SharedStateFlag) {
    let _ = WORKER.set(flag);
}

pub fn stop_registered_worker() {
    let Some(flag) = WORKER.get() else {
        return;
    };
    let &(ref lock, ref cvar) = &**flag;
    match lock.lock() {
        Ok(mut started) => {
            *started = false;
        }
        Err(poisoned) => {
            *poisoned.into_inner() = false;
        }
    }
    cvar.notify_all();
}

pub fn install_signal_handler() {
    #[cfg(unix)]
    {
        if let Err(err) = install_unix_signal_handler() {
            log::error!("Could not listen for SIGTERM/SIGINT: {err}");
        }
    }
}

#[cfg(unix)]
fn install_unix_signal_handler() -> io::Result<()> {
    use signal_hook::consts::{SIGINT, SIGTERM};
    use signal_hook::iterator::Signals;

    let mut signals = Signals::new([SIGTERM, SIGINT])?;
    thread::Builder::new()
        .name("shutdown-signal".to_string())
        .spawn(move || {
            for sig in signals.forever() {
                log::info!("Received signal {sig}; closing the Shift Tool.");
                request_exit();
                break;
            }
        })?;
    Ok(())
}

pub enum InstanceAcquire {
    /// This process holds the lock until the value is dropped.
    Primary(InstanceLock),
    AlreadyRunning,
}

pub struct InstanceLock {
    _file: Option<fs::File>,
}

impl InstanceLock {
    pub fn try_acquire() -> io::Result<InstanceAcquire> {
        Self::try_acquire_at(&default_lock_path())
    }

    pub fn try_acquire_at(path: &Path) -> io::Result<InstanceAcquire> {
        #[cfg(unix)]
        {
            try_acquire_unix(path)
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Ok(InstanceAcquire::Primary(InstanceLock { _file: None }))
        }
    }
}

#[cfg(unix)]
fn try_acquire_unix(path: &Path) -> io::Result<InstanceAcquire> {
    use std::os::unix::io::AsRawFd;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::WouldBlock {
            return Ok(InstanceAcquire::AlreadyRunning);
        }
        return Err(err);
    }
    file.set_len(0)?;
    writeln!(file, "{}", std::process::id())?;
    Ok(InstanceAcquire::Primary(InstanceLock { _file: Some(file) }))
}

fn default_lock_path() -> PathBuf {
    if let Some(runtime) = dirs::runtime_dir() {
        return runtime.join("vpc-shift-tool.lock");
    }
    #[cfg(unix)]
    let name = {
        let uid = unsafe { libc::getuid() };
        format!("vpc-shift-tool-{uid}.lock")
    };
    #[cfg(not(unix))]
    let name = "vpc-shift-tool.lock".to_string();
    std::env::temp_dir().join(name)
}

/// True when a parent process is Plasma's fallback session restore (or ksmserver).
/// Linux `comm` is truncated to 15 characters, so `plasma-fallback-session-restore`
/// shows up as `plasma-fallback`.
pub fn launched_by_plasma_session_restore() -> bool {
    #[cfg(target_os = "linux")]
    {
        launched_by_plasma_session_restore_linux()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

#[cfg(target_os = "linux")]
fn launched_by_plasma_session_restore_linux() -> bool {
    let mut pid = std::os::unix::process::parent_id();
    for _ in 0..4 {
        if pid <= 1 {
            return false;
        }
        if fs::read_to_string(format!("/proc/{pid}/comm"))
            .ok()
            .is_some_and(|comm| command_is_session_restore(&comm))
        {
            return true;
        }
        pid = parent_pid(pid).unwrap_or(1);
    }
    false
}

#[cfg(target_os = "linux")]
fn parent_pid(pid: u32) -> Option<u32> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("PPid:") {
            return rest.trim().parse().ok();
        }
    }
    None
}

fn command_is_session_restore(comm: &str) -> bool {
    let comm = comm.trim();
    comm.starts_with("plasma-fallbac") || comm.starts_with("plasmasession") || comm == "ksmserver"
}

/// Create or remove the autostart file, keep this app in Plasma's ignored list,
/// and drop this app from the saved session. Other applications are not touched.
pub fn apply_start_at_login(enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        apply_start_at_login_linux(enabled)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = enabled;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn apply_start_at_login_linux(enabled: bool) -> Result<(), String> {
    if let Some(path) = autostart_path() {
        sync_autostart(&path, enabled)?;
    }
    if let Some(path) = ksmserverrc_path() {
        sync_exclude_apps(&path)?;
    }
    if let Some(path) = session_restore_path() {
        sync_session_restore(&path)?;
    }
    Ok(())
}

fn autostart_path() -> Option<PathBuf> {
    Some(
        dirs::config_dir()?
            .join("autostart")
            .join(DESKTOP_FILE_NAME),
    )
}

fn ksmserverrc_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("ksmserverrc"))
}

fn session_restore_path() -> Option<PathBuf> {
    Some(dirs::state_dir()?.join("plasmasessionrestorestaterc"))
}

fn sync_autostart(path: &Path, enabled: bool) -> Result<(), String> {
    if enabled {
        let exe =
            std::env::current_exe().map_err(|err| format!("finding this executable: {err}"))?;
        let contents = autostart_desktop_contents(&exe);
        match fs::read_to_string(path) {
            Ok(existing) if existing == contents => Ok(()),
            _ => replace_file(path, &contents),
        }
    } else if path.exists() {
        match fs::read_to_string(path) {
            Ok(existing) if autostart_is_managed(&existing) => {
                fs::remove_file(path).map_err(|err| format!("removing {}: {err}", path.display()))
            }
            Ok(_) => {
                log::warn!(
                    "Left {} in place because it was not written by Shift Tool.",
                    path.display()
                );
                Ok(())
            }
            Err(err) => Err(format!("reading {}: {err}", path.display())),
        }
    } else {
        Ok(())
    }
}

fn sync_exclude_apps(path: &Path) -> Result<(), String> {
    let existing = if path.exists() {
        fs::read_to_string(path).map_err(|err| format!("reading {}: {err}", path.display()))?
    } else {
        String::new()
    };
    let updated = with_session_restore_excluded(&existing);
    if updated != existing {
        replace_file(path, &updated)?;
    }
    Ok(())
}

fn sync_session_restore(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let existing =
        fs::read_to_string(path).map_err(|err| format!("reading {}: {err}", path.display()))?;
    let updated = strip_session_restore(&existing);
    if updated != existing {
        replace_file(path, &updated)?;
    }
    Ok(())
}

fn replace_file(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("creating {}: {err}", parent.display()))?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("shift-tool");
    let tmp = path.with_file_name(format!(".{file_name}.tmp"));
    fs::write(&tmp, contents).map_err(|err| format!("writing {}: {err}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|err| format!("replacing {}: {err}", path.display()))?;
    Ok(())
}

pub fn autostart_desktop_contents(exe: &Path) -> String {
    let exec = desktop_quote(exe);
    let try_exec = if exe.to_string_lossy().contains([' ', '\t', '\n', '"']) {
        String::new()
    } else {
        format!("TryExec={}\n", exe.display())
    };
    format!(
        "[Desktop Entry]\n\
         # {AUTOSTART_MARKER}. The Start at login checkbox rewrites this file.\n\
         Type=Application\n\
         Version=1.0\n\
         Name=OpenVPC - Shift Tool\n\
         Comment=Start OpenVPC Shift Tool when you log in\n\
         Exec={exec}\n\
         {try_exec}\
         Terminal=false\n\
         StartupNotify=false\n\
         Categories=Utility;\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

fn desktop_quote(path: &Path) -> String {
    let text = path.to_string_lossy();
    if text.contains([' ', '\t', '\n', '"', '\\', '\'']) {
        format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        text.into_owned()
    }
}

pub fn autostart_is_managed(contents: &str) -> bool {
    contents.contains(AUTOSTART_MARKER) || contents.contains("shift_tool")
}

/// Add this tool's desktop ids to `excludeApps` without changing other entries or groups.
pub fn with_session_restore_excluded(contents: &str) -> String {
    let mut lines = split_lines_keep(contents);
    let mut general_at: Option<usize> = None;
    let mut exclude_at: Option<usize> = None;
    let mut in_general = false;
    for (index, line) in lines.iter().enumerate() {
        if is_group_header(line) {
            in_general = is_general_group(line);
            if in_general {
                general_at = Some(index);
            }
            continue;
        }
        if in_general {
            if let Some(tokens) = exclude_apps_tokens(line) {
                exclude_at = Some(index);
                if EXCLUDE_IDS
                    .iter()
                    .all(|id| tokens.iter().any(|token| token == id))
                {
                    return contents.to_string();
                }
            }
        }
    }

    if let Some(index) = exclude_at {
        let mut tokens = exclude_apps_tokens(&lines[index]).unwrap_or_default();
        for id in EXCLUDE_IDS {
            if !tokens.iter().any(|token| token == id) {
                tokens.push((*id).to_string());
            }
        }
        let separator = exclude_separator(&lines[index]);
        let ending = line_ending(&lines[index]);
        lines[index] = format!("excludeApps={}{ending}", tokens.join(separator));
        return lines.concat();
    }

    let ending = preferred_ending(contents);
    let entry = format!("excludeApps={}{ending}", EXCLUDE_IDS.join(":"));
    if let Some(index) = general_at {
        lines.insert(index + 1, entry);
        return lines.concat();
    }

    let mut out = contents.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("[General]");
    out.push_str(ending);
    out.push_str(&entry);
    out
}

fn exclude_separator(line: &str) -> &'static str {
    let has_comma = line.contains(',');
    let has_colon = line.contains(':');
    if has_comma && !has_colon {
        ","
    } else {
        ":"
    }
}

/// Remove groups that belong to this tool. Every other group is copied through unchanged.
pub fn strip_session_restore(contents: &str) -> String {
    let lines = split_lines_keep(contents);
    let mut kept: Vec<String> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut drop_current = false;

    let flush = |kept: &mut Vec<String>, current: &mut Vec<String>, drop_current: bool| {
        if !drop_current {
            kept.append(current);
        } else {
            current.clear();
        }
    };

    for line in lines {
        if is_group_header(&line) {
            flush(&mut kept, &mut current, drop_current);
            drop_current = false;
        } else if app_id_line_is_ours(&line) {
            drop_current = true;
        }
        current.push(line);
    }
    flush(&mut kept, &mut current, drop_current);
    kept.concat()
}

fn app_id_line_is_ours(line: &str) -> bool {
    let Some(value) = app_id_value(line) else {
        return false;
    };
    is_our_app_id(value)
}

fn app_id_value(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("appId")?;
    let rest = if let Some(after_bracket) = rest.trim_start().strip_prefix('[') {
        after_bracket.split_once(']')?.1
    } else {
        rest
    };
    let rest = rest.trim_start().strip_prefix('=')?;
    Some(rest.trim())
}

fn is_our_app_id(value: &str) -> bool {
    let value = value.trim().trim_matches('"');
    let base = value.rsplit(['/', '\\']).next().unwrap_or(value);
    base == "vpc-shift-tool.desktop" || base == "vpc-shift-tool"
}

fn is_group_header(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() > 2
}

fn is_general_group(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed == "[General]" || trimmed.starts_with("[General]")
}

fn exclude_apps_tokens(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("excludeApps")?;
    let rest = if let Some(after_bracket) = rest.strip_prefix('[') {
        after_bracket.split_once(']')?.1
    } else {
        rest
    };
    let value = rest.trim_start().strip_prefix('=')?.trim();
    if value.is_empty() {
        return Some(Vec::new());
    }
    Some(
        value
            .split([',', ':'])
            .map(|token| token.trim().to_string())
            .filter(|token| !token.is_empty())
            .collect(),
    )
}

fn split_lines_keep(contents: &str) -> Vec<String> {
    if contents.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut rest = contents;
    while let Some(index) = rest.find('\n') {
        let (line, tail) = rest.split_at(index + 1);
        lines.push(line.to_string());
        rest = tail;
    }
    if !rest.is_empty() {
        lines.push(rest.to_string());
    }
    lines
}

fn line_ending(line: &str) -> &'static str {
    if line.ends_with("\r\n") {
        "\r\n"
    } else if line.ends_with('\n') {
        "\n"
    } else {
        ""
    }
}

fn preferred_ending(contents: &str) -> &'static str {
    if contents.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_removes_only_this_app() {
        let input = "\
[0]
appId=org.kde.dolphin

[1]
appId=vpc-shift-tool.desktop

[2]
appId=firefox.desktop
";
        let output = strip_session_restore(input);
        assert!(output.contains("appId=org.kde.dolphin"));
        assert!(output.contains("appId=firefox.desktop"));
        assert!(!output.contains("vpc-shift-tool"));
        assert!(output.contains("[0]"));
        assert!(output.contains("[2]"));
        assert!(!output.contains("[1]"));
    }

    #[test]
    fn strip_matches_app_id_without_desktop_suffix_and_leaves_others() {
        let input = "[3]\nappId=vpc-shift-tool\n\n[4]\nappId=org.kde.konsole\n";
        let output = strip_session_restore(input);
        assert_eq!(output, "[4]\nappId=org.kde.konsole\n");
    }

    #[test]
    fn strip_is_unchanged_when_this_app_is_absent() {
        let input = "[0]\nappId=org.kde.dolphin\n";
        assert_eq!(strip_session_restore(input), input);
    }

    #[test]
    fn exclude_apps_keeps_existing_entries_and_groups() {
        let input = "\
[General]
confirmLogout=true
excludeApps=org.kde.kate.desktop:xterm
loginMode=restorePreviousLogout

[SubSession]
count=1
";
        let output = with_session_restore_excluded(input);
        assert!(output.contains("confirmLogout=true"));
        assert!(output.contains("loginMode=restorePreviousLogout"));
        assert!(output.contains("[SubSession]"));
        assert!(output.contains("count=1"));
        assert!(output.contains("org.kde.kate.desktop"));
        assert!(output.contains("xterm"));
        assert!(output.contains("vpc-shift-tool.desktop"));
        assert!(output.contains("vpc-shift-tool"));
        let again = with_session_restore_excluded(&output);
        assert_eq!(again, output);
    }

    #[test]
    fn exclude_apps_appends_general_group_without_dropping_legacy() {
        let input = "[LegacySession]\nfoo=1\n";
        let output = with_session_restore_excluded(input);
        assert!(output.starts_with(input));
        assert!(output.contains("[General]\nexcludeApps=vpc-shift-tool.desktop:vpc-shift-tool\n"));
    }

    #[test]
    fn exclude_apps_uses_commas_when_the_existing_list_does() {
        let input = "[General]\nexcludeApps=kate,xterm\n";
        let output = with_session_restore_excluded(input);
        assert_eq!(
            output,
            "[General]\nexcludeApps=kate,xterm,vpc-shift-tool.desktop,vpc-shift-tool\n"
        );
    }

    #[test]
    fn autostart_entry_points_at_the_executable() {
        let contents = autostart_desktop_contents(Path::new("/usr/local/bin/shift_tool"));
        assert!(contents.contains(AUTOSTART_MARKER));
        assert!(contents.contains("Exec=/usr/local/bin/shift_tool\n"));
        assert!(contents.contains("X-GNOME-Autostart-enabled=true"));
        assert!(autostart_is_managed(&contents));
        assert!(!autostart_is_managed(
            "[Desktop Entry]\nExec=/usr/bin/dolphin\n"
        ));
    }

    #[test]
    fn session_restore_command_names_match_truncated_comm() {
        assert!(command_is_session_restore("plasma-fallback"));
        assert!(command_is_session_restore("plasmasessionr"));
        assert!(command_is_session_restore("ksmserver"));
        assert!(!command_is_session_restore("plasmashell"));
        assert!(!command_is_session_restore("systemd"));
    }

    #[test]
    fn second_lock_is_refused_while_the_first_is_held() {
        let dir = std::env::temp_dir().join(format!(
            "shift-tool-lock-{}-{}",
            std::process::id(),
            "session"
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("instance.lock");
        let first = InstanceLock::try_acquire_at(&path).unwrap();
        assert!(matches!(first, InstanceAcquire::Primary(_)));
        let second = InstanceLock::try_acquire_at(&path).unwrap();
        assert!(matches!(second, InstanceAcquire::AlreadyRunning));
        drop(first);
        let third = InstanceLock::try_acquire_at(&path).unwrap();
        assert!(matches!(third, InstanceAcquire::Primary(_)));
        drop(third);
        let _ = fs::remove_dir_all(&dir);
    }
}
