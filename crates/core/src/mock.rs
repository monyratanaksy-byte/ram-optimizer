//! Fake but lively data, so the UI can be built and previewed on any OS.

use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use crate::{
    AppProcess, AppUsage, Battery, Locker, LockerSearch, MemorySnapshot, MemorySource, Priority, Signature,
    StartupEntry, SystemStats, GIB, MIB,
};

/// Demo apps that "hold" any file you check.
const MOCK_LOCKERS: [&str; 2] = ["Discord", "Explorer"];

/// Made-up GPU memory use per demo app, in MB.
fn demo_vram(app: &str) -> u64 {
    match app {
        "Chrome" => 420,
        "Discord" => 160,
        "Visual Studio Code" => 180,
        "Teams" => 120,
        "Steam" => 90,
        "Spotify" => 60,
        "Explorer" => 30,
        _ => 0,
    }
}

/// A stable, made-up process ID for an app's `index`th process (from 1).
fn mock_pid(app: &str, index: u32) -> u32 {
    let seed = app.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b.into()));
    1000 + seed % 9000 + index * 4
}

const DRIFT_INTERVAL: Duration = Duration::from_millis(900);
const PAGE_FILE: u64 = 8 * GIB;
/// Chrome "leaks" this fraction per tick so the leak detector has something to find.
const CHROME_LEAK: f64 = 0.0005;
/// Trimmed apps page memory back in as they run; this much of the gap per tick.
const REGROW: f64 = 0.01;

struct MockApp {
    usage: AppUsage,
    /// Underlying size; `usage.bytes` jitters around it so the numbers look live
    /// without random-walking away.
    base: f64,
    /// What the app settles back to after a trim.
    natural: f64,
    /// Typical CPU %, jittered like `base`.
    cpu: f32,
    /// Typical disk traffic in bytes per second, jittered too.
    disk: f64,
}

/// What a demo app is like beyond its memory.
struct DemoTraits {
    name: &'static str,
    has_window: bool,
    connections: u32,
    disk_kb: u64,
    not_responding: bool,
    gpu: f32,
    minutes_running: u64,
    /// Who signed it; empty for unsigned.
    signer: &'static str,
}

const DEMO_TRAITS: &[DemoTraits] = &[
    DemoTraits { name: "Chrome", has_window: true, connections: 38, disk_kb: 1_200, not_responding: false, gpu: 4.0, minutes_running: 185, signer: "Google LLC" },
    DemoTraits { name: "Steam", has_window: false, connections: 6, disk_kb: 40, not_responding: false, gpu: 0.5, minutes_running: 410, signer: "Valve Corp." },
    DemoTraits { name: "Discord", has_window: false, connections: 4, disk_kb: 15, not_responding: false, gpu: 1.5, minutes_running: 410, signer: "Discord Inc." },
    DemoTraits { name: "Visual Studio Code", has_window: true, connections: 3, disk_kb: 300, not_responding: false, gpu: 1.0, minutes_running: 95, signer: "Microsoft Corporation" },
    DemoTraits { name: "Teams", has_window: true, connections: 2, disk_kb: 5, not_responding: true, gpu: 0.0, minutes_running: 410, signer: "Microsoft Corporation" },
    DemoTraits { name: "Spotify", has_window: false, connections: 5, disk_kb: 80, not_responding: false, gpu: 0.3, minutes_running: 64, signer: "" },
    DemoTraits { name: "Explorer", has_window: true, connections: 0, disk_kb: 2, not_responding: false, gpu: 0.2, minutes_running: 2_880, signer: "Microsoft Windows" },
];

pub struct MockSource {
    total: u64,
    /// Kernel, drivers and everything not listed as an app.
    system: u64,
    compressed: u64,
    apps: Vec<MockApp>,
    low_priority: HashSet<String>,
    foreground: Option<String>,
    startup: Vec<StartupEntry>,
    rng: u64,
    last_drift: Instant,
    /// When the demo "PC" started, for uptime.
    booted: Instant,
}

impl Default for MockSource {
    fn default() -> Self {
        Self::new()
    }
}

impl MockSource {
    pub fn new() -> Self {
        let app = |name: &str, mib: u64, idle_minutes: Option<u32>, cpu: f32, processes: u32| MockApp {
            usage: {
                let traits = DEMO_TRAITS.iter().find(|t| t.name == name);
                AppUsage {
                    name: name.to_string(),
                    bytes: mib * MIB,
                    cpu,
                    processes,
                    idle_minutes,
                    has_window: traits.is_none_or(|t| t.has_window),
                    connections: traits.map_or(0, |t| t.connections),
                    disk_per_sec: traits.map_or(0, |t| t.disk_kb * 1024),
                    not_responding: traits.is_some_and(|t| t.not_responding),
                    gpu: traits.map_or(0.0, |t| t.gpu),
                    running_secs: traits.map_or(0, |t| t.minutes_running * 60),
                    vram: demo_vram(name) * MIB,
                    ..Default::default()
                }
            },
            base: (mib * MIB) as f64,
            natural: (mib * MIB) as f64,
            cpu,
            disk: DEMO_TRAITS.iter().find(|t| t.name == name).map_or(0.0, |t| (t.disk_kb * 1024) as f64),
        };
        Self {
            total: 32 * GIB,
            system: 9 * GIB,
            compressed: 620 * MIB,
            apps: vec![
                app("Chrome", 2_150, None, 6.0, 23),
                app("Steam", 940, Some(17), 0.4, 6),
                app("Discord", 860, Some(42), 1.2, 7),
                app("Visual Studio Code", 780, None, 3.5, 11),
                app("Teams", 690, Some(128), 0.8, 5),
                app("Spotify", 410, Some(65), 1.5, 4),
                app("Explorer", 160, None, 0.3, 1),
            ],
            low_priority: HashSet::new(),
            foreground: None,
            startup: [
                ("Discord", true, Some("Discord")),
                ("Steam", true, Some("Steam")),
                ("Spotify", false, Some("Spotify")),
                ("Microsoft OneDrive", true, None),
                ("Teams", true, Some("Teams")),
            ]
            .into_iter()
            .map(|(name, enabled, app)| StartupEntry {
                id: name.to_string(),
                name: name.to_string(),
                enabled,
                app: app.map(str::to_string),
                location: if name == "Spotify" { "Store app" } else { "Registry" }.to_string(),
            })
            .collect(),
            rng: 0x2545_F491_4F6C_DD1D,
            last_drift: Instant::now(),
            booted: Instant::now() - Duration::from_secs(2 * 86_400 + 5 * 3600),
        }
    }

    /// Pretends the user switched to `app` (tests only; the demo has none in front).
    pub fn set_foreground(&mut self, app: Option<&str>) {
        self.foreground = app.map(str::to_string);
    }

    pub fn is_low_priority(&self, app: &str) -> bool {
        self.low_priority.contains(app)
    }

    fn index(&self, app: &str) -> Result<usize, String> {
        self.apps
            .iter()
            .position(|a| a.usage.name == app)
            .ok_or_else(|| format!("{app} isn't running"))
    }

    /// xorshift64, mapped to [0, 1).
    fn next_unit(&mut self) -> f64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 11) as f64 / (1u64 << 53) as f64
    }

    fn drift(&mut self) {
        if self.last_drift.elapsed() < DRIFT_INTERVAL {
            return;
        }
        self.last_drift = Instant::now();
        for i in 0..self.apps.len() {
            let jitter = (self.next_unit() - 0.5) * 0.01;
            let app = &mut self.apps[i];
            if app.usage.name == "Chrome" {
                app.natural *= 1.0 + CHROME_LEAK;
            }
            app.base += (app.natural - app.base) * REGROW;
            app.usage.bytes = (app.base * (1.0 + jitter)) as u64;
            app.usage.running_secs += 1;
            if app.usage.paused {
                app.usage.cpu = 0.0;
                app.usage.disk_per_sec = 0;
            } else if app.usage.efficient {
                // Throttled: a fraction of its usual CPU.
                app.usage.cpu = app.cpu * 0.2;
                app.usage.disk_per_sec = (app.disk * 0.5) as u64;
            } else {
                app.usage.cpu = (app.cpu * (1.0 + jitter as f32 * 60.0)).max(0.0);
                app.usage.disk_per_sec = (app.disk * (1.0 + jitter * 80.0)).max(0.0) as u64;
            }
        }
    }
}

impl MemorySource for MockSource {
    fn snapshot(&mut self) -> MemorySnapshot {
        self.drift();
        let apps: u64 = self.apps.iter().map(|a| a.usage.bytes).sum();
        let used = (self.system + self.compressed + apps).min(self.total);
        MemorySnapshot {
            total: self.total,
            used,
            compressed: self.compressed,
            // Windows keeps a little over half the remaining RAM as standby cache.
            cached: (self.total - used) * 11 / 20,
            committed: used + used / 3 + 2 * GIB,
            commit_limit: self.total + PAGE_FILE,
        }
    }

    fn apps(&mut self) -> Vec<AppUsage> {
        let mut apps: Vec<AppUsage> = self
            .apps
            .iter()
            .map(|a| AppUsage {
                foreground: self.foreground.as_deref() == Some(a.usage.name.as_str()),
                ..a.usage.clone()
            })
            .collect();
        apps.sort_by_key(|a| std::cmp::Reverse(a.bytes));
        apps
    }

    /// The demo apps plus what a real PC also runs: small tray apps, an app
    /// running as administrator, and Windows' own processes.
    fn all_apps(&mut self) -> Vec<AppUsage> {
        let extra = |name: &str, mib: u64, processes: u32, has_window: bool, system: bool, restricted: bool| AppUsage {
            name: name.to_string(),
            bytes: if restricted { 0 } else { mib * MIB },
            processes,
            has_window,
            system,
            restricted,
            ..Default::default()
        };
        let mut all = self.apps();
        all.extend([
            extra("OneDrive", 22, 1, false, false, false),
            extra("NVIDIA Container", 18, 2, false, false, false),
            extra("Logitech G Hub", 12, 3, false, false, false),
            extra("Razer Synapse", 0, 2, false, false, true),
            extra("Service Host", 410, 64, false, true, false),
            extra("Desktop Window Manager", 140, 1, false, true, false),
            extra("Search", 85, 1, false, true, false),
            extra("Runtime Broker", 31, 6, false, true, false),
            extra("Antimalware Service", 0, 1, false, true, true),
        ]);
        all.sort_by_key(|a| std::cmp::Reverse(a.bytes));
        all
    }

    fn trim(&mut self, name: &str) -> Result<u64, String> {
        let app = self
            .apps
            .iter_mut()
            .find(|a| a.usage.name == name)
            .ok_or_else(|| format!("{name} isn't running"))?;
        let freed = app.usage.bytes * 45 / 100;
        app.base *= 0.55;
        app.usage.bytes -= freed;
        Ok(freed)
    }

    fn set_background_priority(&mut self, app: &str, low: bool) -> Result<(), String> {
        if !self.apps.iter().any(|a| a.usage.name == app) {
            return Err(format!("{app} isn't running"));
        }
        if low {
            self.low_priority.insert(app.to_string());
        } else {
            self.low_priority.remove(app);
        }
        Ok(())
    }

    fn clear_standby(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn close(&mut self, app: &str) -> Result<bool, String> {
        let index = self.index(app)?;
        match app {
            // Like the real apps, these hide in the tray instead of quitting...
            "Discord" | "Spotify" => Ok(true),
            // ...and this one has no window open at all.
            "Steam" => Ok(false),
            _ => {
                self.apps.remove(index);
                Ok(true)
            }
        }
    }

    fn force_quit(&mut self, app: &str) -> Result<(), String> {
        let index = self.index(app)?;
        self.apps.remove(index);
        Ok(())
    }

    fn startup_entries(&mut self) -> Vec<StartupEntry> {
        self.startup.clone()
    }

    fn app_path(&mut self, app: &str) -> Option<String> {
        self.apps
            .iter()
            .any(|a| a.usage.name == app)
            .then(|| format!(r"C:\Program Files\{app}\{}.exe", app.to_lowercase().replace(' ', "")))
    }

    fn set_paused(&mut self, app: &str, paused: bool) -> Result<(), String> {
        let index = self.index(app)?;
        let usage = &mut self.apps[index].usage;
        usage.paused = paused;
        if paused {
            usage.cpu = 0.0;
            usage.disk_per_sec = 0;
        }
        Ok(())
    }

    fn set_efficiency(&mut self, app: &str, on: bool) -> Result<(), String> {
        let index = self.index(app)?;
        self.apps[index].usage.efficient = on;
        Ok(())
    }

    fn publisher(&mut self, app: &str) -> Option<Signature> {
        let signer = DEMO_TRAITS.iter().find(|t| t.name == app)?.signer;
        Some(if signer.is_empty() { Signature::Unsigned } else { Signature::Signed(signer.to_string()) })
    }

    /// Like a real restart: the app starts over, fresh.
    fn restart(&mut self, app: &str) -> Result<(), String> {
        let index = self.index(app)?;
        let restarted = &mut self.apps[index];
        restarted.usage.running_secs = 0;
        restarted.usage.paused = false;
        restarted.base = restarted.natural * 0.6;
        Ok(())
    }

    fn set_priority(&mut self, app: &str, priority: Priority) -> Result<(), String> {
        let index = self.index(app)?;
        self.apps[index].usage.priority = priority;
        Ok(())
    }

    /// The apps' CPU plus a little for Windows itself.
    /// Readings that move with the load, like a real PC's.
    fn system_stats(&mut self) -> SystemStats {
        let cpu: f32 = self.apps.iter().map(|a| a.usage.cpu).sum();
        let gpu: f32 = self.apps.iter().map(|a| a.usage.gpu).sum::<f32>().min(100.0);
        let wobble = self.next_unit() as f32;
        SystemStats {
            cpu_temp: Some(41.0 + cpu * 0.6 + wobble),
            cpu_mhz: Some(3_150 + (cpu * 20.0) as u32),
            cpu_base_mhz: Some(2_900),
            gpu_temp: Some(46.0 + gpu * 1.5 + wobble),
            gpu_hot_at: Some(83.0),
            gpu_fan_rpm: Some(1_180 + (gpu * 40.0) as u32),
            gpu_usage: gpu,
            vram_used: Some(self.apps.iter().map(|a| a.usage.vram).sum::<u64>() + 600 * MIB),
            vram_total: Some(8 * GIB),
            disk_free: Some(212 * GIB),
            disk_total: Some(476 * GIB),
            battery: Some(Battery { percent: 76, charging: false, minutes_left: Some(190) }),
            uptime_secs: self.booted.elapsed().as_secs(),
        }
    }

    fn cpu_usage(&mut self) -> f32 {
        let apps: f32 = self.apps.iter().map(|a| a.usage.cpu).sum();
        let system = 3.0 + self.next_unit() as f32 * 4.0;
        (apps + system).min(100.0)
    }

    fn run(&mut self, command: &str) -> Result<(), String> {
        if command.trim().is_empty() {
            return Err("Type a program, folder or website first".into());
        }
        Ok(())
    }

    /// Pretends Discord's and Explorer's main processes hold whatever you
    /// ask about.
    fn locker_search(&self) -> Option<LockerSearch> {
        Some(|_paths| Ok(MOCK_LOCKERS.iter().map(|name| mock_pid(name, 1)).collect()))
    }

    fn locker(&mut self, pid: u32) -> Locker {
        let names: Vec<String> = self.apps.iter().map(|a| a.usage.name.clone()).collect();
        let app = names
            .into_iter()
            .find(|name| self.processes(name).iter().any(|p| p.pid == pid))
            .unwrap_or_else(|| format!("Process {pid}"));
        Locker { pid, restart: app == "Explorer", system: false, app }
    }

    fn end_process(&mut self, pid: u32) -> Result<String, String> {
        let names: Vec<String> = self.apps.iter().map(|a| a.usage.name.clone()).collect();
        for name in names {
            if self.processes(&name).iter().any(|p| p.pid == pid) {
                if name == "Explorer" {
                    // Like the real shell: it comes straight back.
                    return Ok("Restarted Explorer".into());
                }
                self.force_quit(&name)?;
                return Ok(format!("Ended {name}"));
            }
        }
        Err(format!("Process {pid} isn't running"))
    }

    /// Splits the app over its processes: the main one biggest, then smaller.
    fn processes(&mut self, app: &str) -> Vec<AppProcess> {
        let Some(app) = self.apps.iter().find(|a| a.usage.name == app) else {
            return Vec::new();
        };
        let count = app.usage.processes.max(1);
        // Weights 1, 1/2, 1/3...; normalized below.
        let total_weight: f64 = (1..=count).map(|i| 1.0 / i as f64).sum();
        (1..=count)
            .map(|i| {
                let share = 1.0 / i as f64 / total_weight;
                AppProcess {
                    pid: mock_pid(&app.usage.name, i),
                    bytes: (app.usage.bytes as f64 * share) as u64,
                    cpu: app.usage.cpu * share as f32,
                }
            })
            .collect()
    }

    fn set_startup_enabled(&mut self, id: &str, enabled: bool) -> Result<(), String> {
        let entry = self
            .startup
            .iter_mut()
            .find(|e| e.id == id)
            .ok_or_else(|| format!("{id} isn't a startup app"))?;
        entry.enabled = enabled;
        Ok(())
    }

    fn restore_all(&mut self) {
        self.low_priority.clear();
    }

    fn enforce_limits(&mut self, caps: &BTreeMap<String, u64>) -> Vec<String> {
        for app in &mut self.apps {
            let Some(&cap) = caps.get(&app.usage.name) else { continue };
            // Like the real limit, the app settles just under its cap.
            let ceiling = cap as f64 * 0.97;
            if app.base > ceiling {
                app.base = ceiling;
                app.usage.bytes = app.usage.bytes.min(ceiling as u64);
            }
        }
        Vec::new()
    }
}
