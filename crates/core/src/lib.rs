//! Memory stats and actions, independent of any UI.
//!
//! The UI talks to a [`MemorySource`]: [`win::WindowsSource`] reads and acts on
//! the real system, [`mock::MockSource`] provides demo data on any OS.

pub mod alerts;
pub mod auto;
pub mod breakdown;
pub mod checkup;
pub mod closing;
pub mod fixes;
pub mod game;
pub mod history;
pub mod limits;
pub mod mock;
pub mod settings;
pub mod smbios;
pub mod trend;
pub mod update;
#[cfg(windows)]
pub mod win;

use std::collections::BTreeMap;

pub const MIB: u64 = 1024 * 1024;
pub const GIB: u64 = 1024 * MIB;

#[derive(Clone, Debug)]
pub struct MemorySnapshot {
    /// Installed physical RAM.
    pub total: u64,
    /// Physical RAM in use, including `compressed` (excludes the standby cache).
    pub used: u64,
    /// RAM holding compressed pages; part of `used`.
    pub compressed: u64,
    /// Standby cache: file data kept around in case it's needed again.
    /// Windows hands it to apps instantly, so it is effectively free.
    pub cached: u64,
    /// Memory programs have reserved (Windows "commit charge").
    pub committed: u64,
    /// RAM plus page file: the most that can be committed.
    pub commit_limit: u64,
}

impl MemorySnapshot {
    /// RAM holding nothing at all.
    pub fn free(&self) -> u64 {
        self.total.saturating_sub(self.used).saturating_sub(self.cached)
    }

    /// RAM apps can get right now: free plus cache.
    pub fn available(&self) -> u64 {
        self.total.saturating_sub(self.used)
    }

    pub fn used_ratio(&self) -> f32 {
        ratio(self.used, self.total)
    }

    pub fn commit_ratio(&self) -> f32 {
        ratio(self.committed, self.commit_limit)
    }

    pub fn pressure(&self) -> Pressure {
        match self.used_ratio() {
            r if r >= 0.85 => Pressure::High,
            r if r >= 0.70 => Pressure::Busy,
            _ => Pressure::Healthy,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressure {
    Healthy,
    Busy,
    High,
}

/// One app, with all of its processes grouped together.
#[derive(Clone, Debug, Default)]
pub struct AppUsage {
    pub name: String,
    pub bytes: u64,
    /// Share of the whole PC's CPU since the previous scan, 0 to 100.
    pub cpu: f32,
    /// How many processes the app runs.
    pub processes: u32,
    /// Minutes since the app was last in the foreground, once it has been in
    /// the background long enough to count as idle; `None` otherwise.
    pub idle_minutes: Option<u32>,
    /// The app the user is currently using.
    pub foreground: bool,
    /// Bytes read from and written to disk per second since the previous scan.
    pub disk_per_sec: u64,
    /// Open network connections (established TCP): it's talking to the internet.
    pub connections: u32,
    /// Has a window on screen. Apps without one run in the background.
    pub has_window: bool,
    /// One of its windows has stopped responding (Windows' "Not responding").
    pub not_responding: bool,
    /// Paused by RAM Optimizer: it uses no CPU until resumed.
    pub paused: bool,
    pub priority: Priority,
    /// Share of the GPU it's using, 0 to 100.
    pub gpu: f32,
    /// In efficiency mode (Windows 11's green leaf): throttled to save power.
    pub efficient: bool,
    /// Seconds since its oldest process started.
    pub running_secs: u64,
    /// Part of Windows itself (services, `svchost`, `dwm`...): shown, never
    /// changed, since ending some of them crashes the PC.
    pub system: bool,
    /// Windows wouldn't let us read it (it runs as administrator or is
    /// protected), so its numbers are unknown.
    pub restricted: bool,
    /// Dedicated GPU memory (VRAM) it's using.
    pub vram: u64,
}

/// The whole PC's hardware readings. `None` means this PC doesn't report it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemStats {
    /// From Windows' own thermal sensor (ACPI thermal zone). On most PCs this
    /// reads the board near the CPU, not the chip itself: Windows has no safe
    /// way to read the CPU's own sensor without a kernel driver.
    pub cpu_temp: Option<f32>,
    /// Current and base clock speed.
    pub cpu_mhz: Option<u32>,
    pub cpu_base_mhz: Option<u32>,
    /// From the graphics driver, the same source Windows Task Manager uses.
    pub gpu_temp: Option<f32>,
    /// The temperature where the GPU starts slowing itself down.
    pub gpu_hot_at: Option<f32>,
    pub gpu_fan_rpm: Option<u32>,
    /// Whole-GPU use, 0 to 100.
    pub gpu_usage: f32,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    /// The Windows drive (C:).
    pub disk_free: Option<u64>,
    pub disk_total: Option<u64>,
    pub battery: Option<Battery>,
    /// Since Windows started.
    pub uptime_secs: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
    /// Time left on battery, when Windows knows it.
    pub minutes_left: Option<u32>,
}

/// Who published an app, from its executable's digital signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signature {
    /// Signed, and Windows trusts the signature: the publisher's name.
    Signed(String),
    /// Not signed (or the signature isn't valid). Not proof of malware, but
    /// worth a second look if you don't know the app.
    Unsigned,
}

/// How much CPU time Windows gives an app when the PC is busy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
}

impl Priority {
    /// Name used in the settings file.
    pub fn key(self) -> &'static str {
        match self {
            Priority::Low => "low",
            Priority::Normal => "normal",
            Priority::High => "high",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "low" => Some(Priority::Low),
            "normal" => Some(Priority::Normal),
            "high" => Some(Priority::High),
            _ => None,
        }
    }
}

/// An app's icon: 8-bit RGBA pixels, row by row from the top.
#[derive(Clone, Debug, PartialEq)]
pub struct Icon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Icon {
    /// From Windows' BGRA bitmap bytes. Old icons have no alpha channel at
    /// all (every alpha byte 0), so those are made opaque.
    pub fn from_bgra(width: u32, height: u32, mut pixels: Vec<u8>) -> Option<Self> {
        if width == 0 || height == 0 || pixels.len() != (width * height * 4) as usize {
            return None;
        }
        let has_alpha = pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
            if !has_alpha {
                pixel[3] = 255;
            }
        }
        Some(Self { width, height, rgba: pixels })
    }
}

/// One process of an app.
#[derive(Clone, Debug, PartialEq)]
pub struct AppProcess {
    pub pid: u32,
    pub bytes: u64,
    /// Share of the whole PC's CPU, 0 to 100.
    pub cpu: f32,
}

/// A process holding a file open, so it can't be deleted or moved.
#[derive(Clone, Debug, PartialEq)]
pub struct Locker {
    pub pid: u32,
    /// App name, matching [`AppUsage::name`] where possible.
    pub app: String,
    /// It's the Windows shell (File Explorer): it can't just be ended, since
    /// it runs the taskbar, but restarting it lets go of the file.
    pub restart: bool,
    /// Part of Windows itself: shown so you know, but never ended.
    pub system: bool,
}

/// Finds the IDs of processes holding any of these files or folders open.
/// A plain function, so it can run on a background thread: a big folder
/// takes a while.
pub type LockerSearch = fn(&[String]) -> Result<Vec<u32>, String>;

/// A program set to launch when Windows starts.
#[derive(Clone, Debug, PartialEq)]
pub struct StartupEntry {
    /// Opaque handle for [`MemorySource::set_startup_enabled`].
    pub id: String,
    pub name: String,
    pub enabled: bool,
    /// The app it launches, matching [`AppUsage::name`], to show its RAM use.
    pub app: Option<String>,
    /// Where Windows keeps it, in a few words: "Registry", "Startup folder"...
    pub location: String,
}

pub trait MemorySource {
    fn snapshot(&mut self) -> MemorySnapshot;
    /// Apps sorted largest first: the ones worth acting on, without Windows'
    /// own processes, tiny ones, or ones we can't read.
    fn apps(&mut self) -> Vec<AppUsage>;
    /// Everything the latest [`MemorySource::apps`] scan found, for the task
    /// manager: small apps, Windows processes and unreadable ones included.
    fn all_apps(&mut self) -> Vec<AppUsage> {
        Vec::new()
    }
    /// Pushes an app's memory out of RAM; returns the bytes freed. Windows
    /// pages it back in when the app needs it again.
    fn trim(&mut self, app: &str) -> Result<u64, String>;
    /// `low` tells Windows to page this app out first when RAM gets tight;
    /// `false` restores the priority it had before.
    fn set_background_priority(&mut self, app: &str, low: bool) -> Result<(), String>;
    /// Empties the standby cache. Needs administrator rights on Windows.
    fn clear_standby(&mut self) -> Result<(), String>;
    /// Asks the app to close its windows, as if the user clicked their close
    /// buttons, so it can still offer to save work. Returns `false` if the app
    /// has no window to close (typical for apps living in the tray).
    fn close(&mut self, app: &str) -> Result<bool, String>;
    /// Ends the app immediately, like Task Manager's "End task".
    fn force_quit(&mut self, app: &str) -> Result<(), String>;
    /// Undoes every priority change, so nothing stays lowered after exit.
    fn restore_all(&mut self) {}
    /// The app in front, if it looks like a game.
    fn foreground_game(&mut self) -> Option<String> {
        None
    }
    /// Whether any process of this app is running, including ones too small
    /// or too protected to be listed.
    fn is_running(&mut self, app: &str) -> bool {
        self.apps().iter().any(|a| a.name == app)
    }
    fn startup_entries(&mut self) -> Vec<StartupEntry> {
        Vec::new()
    }
    /// The app's own icon, if it has one.
    fn icon(&mut self, _app: &str) -> Option<Icon> {
        None
    }
    /// The app's processes from the latest scan, largest first.
    fn processes(&mut self, _app: &str) -> Vec<AppProcess> {
        Vec::new()
    }
    /// Pauses (suspends) every process of the app, or resumes them. A paused
    /// app keeps its memory and work but uses no CPU.
    fn set_paused(&mut self, _app: &str, _paused: bool) -> Result<(), String> {
        Err("Pausing apps only works on Windows".into())
    }
    fn set_priority(&mut self, _app: &str, _priority: Priority) -> Result<(), String> {
        Err("Changing priority only works on Windows".into())
    }
    /// Efficiency mode: Windows throttles the app (lower CPU speed, lowest
    /// priority) so it saves power and stays out of the way, but keeps running.
    fn set_efficiency(&mut self, _app: &str, _on: bool) -> Result<(), String> {
        Err("Efficiency mode only works on Windows".into())
    }
    /// Who signed the app's executable. `None` when it can't be checked.
    fn publisher(&mut self, _app: &str) -> Option<Signature> {
        None
    }
    /// Ends the app and starts it again from the same executable.
    fn restart(&mut self, _app: &str) -> Result<(), String> {
        Err("Restarting apps only works on Windows".into())
    }
    /// Temperatures, clock speed, GPU memory, disk space, battery, uptime.
    fn system_stats(&mut self) -> SystemStats {
        SystemStats::default()
    }
    /// The whole PC's CPU use since the previous call, 0 to 100.
    fn cpu_usage(&mut self) -> f32 {
        0.0
    }
    /// Opens a program, folder, document or website, like Windows' Run box.
    fn run(&mut self, _command: &str) -> Result<(), String> {
        Err("Running programs only works on Windows".into())
    }
    /// Full path of the app's executable.
    fn app_path(&mut self, _app: &str) -> Option<String> {
        None
    }
    /// How to find processes holding files open: the reason Windows says
    /// "the file is open in another program". `None` where unsupported.
    fn locker_search(&self) -> Option<LockerSearch> {
        None
    }
    /// Names a process the search found.
    fn locker(&mut self, pid: u32) -> Locker {
        Locker { pid, app: format!("Process {pid}"), restart: false, system: false }
    }
    /// Ends one process, not the whole app (File Explorer is restarted
    /// instead). Returns what happened, for the status line.
    fn end_process(&mut self, _pid: u32) -> Result<String, String> {
        Err("Ending a process only works on Windows".into())
    }
    /// Turns a startup entry on or off the same way Task Manager does.
    fn set_startup_enabled(&mut self, _id: &str, _enabled: bool) -> Result<(), String> {
        Err("Startup apps can only be changed on Windows".into())
    }
    /// Keeps each app in `caps` under its cap in bytes (see [`limits`]) and
    /// lifts the limits of apps no longer listed. Call it every second, so
    /// new processes get limited too. Returns the apps Windows wouldn't limit.
    fn enforce_limits(&mut self, _caps: &BTreeMap<String, u64>) -> Vec<String> {
        Vec::new()
    }
}

/// Trims apps that have been in the background long enough to count as idle.
/// Returns bytes freed and how many apps were trimmed.
pub fn trim_idle(source: &mut dyn MemorySource, apps: &[AppUsage]) -> (u64, usize) {
    trim_where(source, apps, |a| a.idle_minutes.is_some() && !a.foreground)
}

/// Trims every app except the one in front. For explicit user requests.
pub fn trim_background(source: &mut dyn MemorySource, apps: &[AppUsage]) -> (u64, usize) {
    trim_where(source, apps, |a| !a.foreground)
}

fn trim_where(
    source: &mut dyn MemorySource,
    apps: &[AppUsage],
    pick: impl Fn(&AppUsage) -> bool,
) -> (u64, usize) {
    apps.iter()
        .filter(|a| pick(a))
        .filter_map(|a| source.trim(&a.name).ok())
        .fold((0, 0), |(freed, count), bytes| (freed + bytes, count + 1))
}

pub fn to_gb(bytes: u64) -> f64 {
    bytes as f64 / GIB as f64
}

pub fn format_size(bytes: u64) -> String {
    if bytes >= GIB {
        format!("{:.1} GB", to_gb(bytes))
    } else {
        format!("{:.0} MB", bytes as f64 / MIB as f64)
    }
}

fn ratio(part: u64, whole: u64) -> f32 {
    if whole == 0 {
        0.0
    } else {
        (part as f64 / whole as f64) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(used: u64, cached: u64) -> MemorySnapshot {
        MemorySnapshot {
            total: 32 * GIB,
            used,
            compressed: 0,
            cached,
            committed: 0,
            commit_limit: 0,
        }
    }

    #[test]
    fn icons_turn_bgra_into_rgba() {
        let icon = Icon::from_bgra(1, 1, vec![1, 2, 3, 200]).unwrap();
        assert_eq!(icon.rgba, vec![3, 2, 1, 200]);
        // No alpha anywhere: an old-style icon, shown opaque.
        let old = Icon::from_bgra(1, 1, vec![1, 2, 3, 0]).unwrap();
        assert_eq!(old.rgba, vec![3, 2, 1, 255]);
        assert!(Icon::from_bgra(2, 2, vec![0; 4]).is_none());
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(format_size(860 * MIB), "860 MB");
        assert_eq!(format_size(2 * GIB + 100 * MIB), "2.1 GB");
    }

    #[test]
    fn ratios_handle_zero() {
        let snap = MemorySnapshot {
            total: 0,
            used: 0,
            compressed: 0,
            cached: 0,
            committed: 0,
            commit_limit: 0,
        };
        assert_eq!(snap.used_ratio(), 0.0);
        assert_eq!(snap.commit_ratio(), 0.0);
    }

    #[test]
    fn cache_counts_as_available_not_free() {
        let snap = snapshot(12 * GIB, 10 * GIB);
        assert_eq!(snap.free(), 10 * GIB);
        assert_eq!(snap.available(), 20 * GIB);
    }

    #[test]
    fn pressure_levels() {
        assert_eq!(snapshot(16 * GIB, 0).pressure(), Pressure::Healthy);
        assert_eq!(snapshot(24 * GIB, 0).pressure(), Pressure::Busy);
        assert_eq!(snapshot(28 * GIB, 0).pressure(), Pressure::High);
    }
}
