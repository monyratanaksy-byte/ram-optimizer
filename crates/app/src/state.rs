//! Everything the app knows and does, independent of drawing it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use ram_core::alerts::{Alert, AlertRules};
use ram_core::auto::AutoClear;
use ram_core::checkup::{self, Finding};
use ram_core::closing::{CloseState, CloseTracker};
use ram_core::fixes::{self, Action};
use ram_core::game::{Detection, GameDetector, GameMode};
use ram_core::history::LongHistory;
use ram_core::breakdown::{self, Caution};
use ram_core::settings::{AppRule, Settings};
use ram_core::trend::GrowthTracker;
use ram_core::{
    format_size, trim_background, trim_idle, AppUsage, Locker, MemorySnapshot, MemorySource, Priority, StartupEntry,
    SystemStats, MIB,
};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::{
    AppRow, ChartSeries, FindingRow, GamingRow, HeatRow, LockerRow, MemorySlice, ProcessRow, StartupItem, StartupRow, TaskRow,
};

/// Samples in the one-minute history (one per second).
pub const RECENT_LEN: usize = 60;
const AUTO_STATUS_MIN: u64 = 25 * MIB;
const STATUS_DURATION: Duration = Duration::from_secs(4);
const GROWTH_WINDOW: Duration = Duration::from_secs(60);
/// The app list keeps its order between re-sorts, so rows don't jump around.
pub const RESORT_EVERY: Duration = Duration::from_secs(5);
/// An app that exits stays in the list, dimmed, this long.
const GONE_FOR: Duration = Duration::from_secs(5);
/// Samples kept for the charts and trend lines: one a second, 2 minutes.
/// Thirty minutes, one sample a second: the charts' longest range.
pub const CHART_LEN: usize = 1800;

/// "2 apps are using it:", or that nothing is.
fn locker_summary(count: usize) -> String {
    match count {
        0 => "Nothing is using it now. Try deleting or moving it again.".into(),
        1 => "1 app is using it:".into(),
        n => format!("{n} apps are using it:"),
    }
}

/// A finished background check-up: its facts, and the messages from any
/// fixes it ran first.
type CheckupResult = (String, Vec<Result<String, String>>);

pub struct State {
    pub source: Box<dyn MemorySource>,
    pub settings: Settings,
    pub snap: MemorySnapshot,
    pub apps: Vec<AppUsage>,
    /// Everything running, for the task manager: `apps` plus small apps,
    /// Windows' own processes and ones we can't read.
    pub all_apps: Vec<AppUsage>,
    /// App names in the order the list shows them.
    order: Vec<String>,
    last_sort: Option<Instant>,
    /// Apps that just exited, still shown dimmed.
    pub gone: Vec<(AppUsage, Instant)>,
    /// For the charts and trend lines, one sample a second, oldest first:
    /// each app's RAM and CPU, and the whole PC's.
    pub app_history: HashMap<String, VecDeque<u64>>,
    pub app_cpu_history: HashMap<String, VecDeque<f32>>,
    pub cpu_history: VecDeque<f32>,
    /// Temperatures, clock, GPU memory, disk, battery; read once a second.
    pub stats: SystemStats,
    pub ram_history: VecDeque<u64>,
    pub growth: GrowthTracker,
    /// Used-RAM ratio, one sample per second, oldest first.
    pub recent: VecDeque<f32>,
    pub long: LongHistory,
    pub auto: AutoClear,
    pub game: GameMode,
    detector: GameDetector,
    pub closing: CloseTracker,
    /// Close-when-gaming apps to force quit if they ignore the close request.
    force_if_ignored: HashSet<String>,
    alerts: AlertRules,
    /// Limited apps Windows refused, so the message shows once.
    refused_limits: HashSet<String>,
    /// New alerts, waiting to be shown as notifications.
    pub pending_alerts: Vec<Alert>,
    pub startup: Vec<StartupEntry>,
    pub findings: Vec<Finding>,
    checkup: Option<Receiver<CheckupResult>>,
    pub status: Option<(String, Instant)>,

    // Models the UI's lists are bound to.
    pub app_rows: Rc<VecModel<AppRow>>,
    // The full task manager window.
    pub task_rows: Rc<VecModel<TaskRow>>,
    pub process_rows: Rc<VecModel<ProcessRow>>,
    pub startup_items: Rc<VecModel<StartupItem>>,
    pub locker_rows: Rc<VecModel<LockerRow>>,
    pub heat_rows: Rc<VecModel<HeatRow>>,
    pub memory_slices: Rc<VecModel<MemorySlice>>,
    /// The selected app's processes: the pie's inner ring.
    pub memory_processes: Rc<VecModel<MemorySlice>>,
    /// Apps whose own line is shown on the charts.
    pub chart_pins: HashSet<String>,
    pub chart_series: Rc<VecModel<ChartSeries>>,
    /// Latest "what's using this file?" search: what it found, and a line
    /// saying so (or why it couldn't look).
    pub lockers: Vec<Locker>,
    pub unlock_paths: Vec<String>,
    pub unlock_message: String,
    /// A search running in the background; big folders take a while.
    unlock_job: Option<Receiver<Result<Vec<u32>, String>>>,
    /// The task manager's row order, and when and how it was last sorted.
    pub task_order: Vec<String>,
    pub task_sorted: Option<(Instant, i32, bool, String)>,
    /// Each app's own icon, loaded once (`None`: it has none).
    pub icons: HashMap<String, Option<Image>>,
    /// Running apps whose remembered settings were already applied this run.
    ruled: HashSet<String>,
    pub startup_rows: Rc<VecModel<StartupRow>>,
    pub gaming_rows: Rc<VecModel<GamingRow>>,
    pub finding_rows: Rc<VecModel<FindingRow>>,
}

impl State {
    pub fn new(mut source: Box<dyn MemorySource>, settings: Settings) -> Self {
        let mut auto = AutoClear::new(
            settings.auto_threshold as f32 / 100.0,
            Duration::from_secs(settings.auto_interval.into()),
        );
        auto.enabled = settings.auto_clear;
        let mut state = Self {
            snap: source.snapshot(),
            apps: source.apps(),
            all_apps: Vec::new(),
            order: Vec::new(),
            last_sort: None,
            gone: Vec::new(),
            app_history: HashMap::new(),
            app_cpu_history: HashMap::new(),
            cpu_history: VecDeque::with_capacity(CHART_LEN),
            stats: SystemStats::default(),
            ram_history: VecDeque::with_capacity(CHART_LEN),
            // Read now so app rows can say which apps start with Windows.
            startup: source.startup_entries(),
            source,
            settings,
            growth: GrowthTracker::new(GROWTH_WINDOW),
            recent: VecDeque::with_capacity(RECENT_LEN),
            long: LongHistory::default(),
            auto,
            game: GameMode::default(),
            detector: GameDetector::default(),
            closing: CloseTracker::default(),
            force_if_ignored: HashSet::new(),
            alerts: AlertRules::default(),
            refused_limits: HashSet::new(),
            pending_alerts: Vec::new(),
            findings: Vec::new(),
            checkup: None,
            status: None,
            app_rows: Rc::new(VecModel::default()),
            task_rows: Rc::new(VecModel::default()),
            process_rows: Rc::new(VecModel::default()),
            startup_items: Rc::new(VecModel::default()),
            locker_rows: Rc::new(VecModel::default()),
            heat_rows: Rc::new(VecModel::default()),
            memory_slices: Rc::new(VecModel::default()),
            memory_processes: Rc::new(VecModel::default()),
            chart_pins: HashSet::new(),
            chart_series: Rc::new(VecModel::default()),
            lockers: Vec::new(),
            unlock_paths: Vec::new(),
            unlock_message: String::new(),
            unlock_job: None,
            task_order: Vec::new(),
            task_sorted: None,
            icons: HashMap::new(),
            ruled: HashSet::new(),
            startup_rows: Rc::new(VecModel::default()),
            gaming_rows: Rc::new(VecModel::default()),
            finding_rows: Rc::new(VecModel::default()),
        };
        state.update_order(Vec::new(), Instant::now());
        state.load_icons();
        state
    }

    /// Loads the icon of every app seen for the first time.
    fn load_icons(&mut self) {
        for app in &self.apps {
            if self.icons.contains_key(&app.name) {
                continue;
            }
            let icon = self.source.icon(&app.name).map(|icon| {
                let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&icon.rgba, icon.width, icon.height);
                Image::from_rgba8(pixels)
            });
            self.icons.insert(app.name.clone(), icon);
        }
    }

    pub fn icon(&self, app: &str) -> Option<Image> {
        self.icons.get(app).cloned().flatten()
    }

    /// Re-reads memory. Only the once-a-second tick records history, so
    /// clicks don't skew it.
    pub fn poll(&mut self, record: bool) {
        let now = Instant::now();
        self.snap = self.source.snapshot();
        let previous = std::mem::replace(&mut self.apps, self.source.apps());
        self.all_apps = self.source.all_apps();
        if self.all_apps.is_empty() {
            self.all_apps = self.apps.clone();
        }
        self.update_order(previous, now);
        self.load_icons();
        self.apply_rules();
        if record {
            self.record_charts();
            self.stats = self.source.system_stats();
        }
        for (name, bytes) in self.closing.update(&self.apps, now) {
            self.force_if_ignored.remove(&name);
            self.set_status(format!("Closed {name}: {} freed", format_size(bytes)));
        }
        if record {
            if self.recent.len() == RECENT_LEN {
                self.recent.pop_front();
            }
            self.recent.push_back(self.snap.used_ratio());
            self.growth.record(&self.apps);
            self.long.record(self.snap.used_ratio(), &self.apps);
        }
    }

    /// Keeps the list order steady: re-sorted by RAM every few seconds, new
    /// apps added at the end in between. Apps that exited are kept briefly.
    fn update_order(&mut self, previous: Vec<AppUsage>, now: Instant) {
        let running: HashSet<&str> = self.apps.iter().map(|a| a.name.as_str()).collect();
        for app in previous {
            if !running.contains(app.name.as_str()) && self.order.contains(&app.name) {
                self.gone.push((app, now));
            }
        }
        self.gone
            .retain(|(app, at)| now.duration_since(*at) < GONE_FOR && !running.contains(app.name.as_str()));

        let gone: HashSet<&str> = self.gone.iter().map(|(app, _)| app.name.as_str()).collect();
        if self.last_sort.is_none_or(|at| now.duration_since(at) >= RESORT_EVERY) {
            // `apps` comes sorted largest first. Apps that just exited keep
            // their spot, so the dimmed row shows where the app was.
            let mut order: Vec<String> = self.apps.iter().map(|a| a.name.clone()).collect();
            for (index, name) in self.order.iter().enumerate() {
                if gone.contains(name.as_str()) {
                    order.insert(index.min(order.len()), name.clone());
                }
            }
            self.order = order;
            self.last_sort = Some(now);
        } else {
            self.order.retain(|name| running.contains(name.as_str()) || gone.contains(name.as_str()));
            for app in &self.apps {
                if !self.order.contains(&app.name) {
                    self.order.push(app.name.clone());
                }
            }
        }
    }

    /// One sample a second for the charts and trend lines.
    fn record_charts(&mut self) {
        fn push<T>(samples: &mut VecDeque<T>, value: T) {
            if samples.len() == CHART_LEN {
                samples.pop_front();
            }
            samples.push_back(value);
        }
        push(&mut self.cpu_history, self.source.cpu_usage());
        push(&mut self.ram_history, self.snap.used);
        let running: HashSet<&str> = self.apps.iter().map(|a| a.name.as_str()).collect();
        self.app_history.retain(|name, _| running.contains(name.as_str()));
        self.app_cpu_history.retain(|name, _| running.contains(name.as_str()));
        for app in &self.apps {
            push(self.app_history.entry(app.name.clone()).or_default(), app.bytes);
            push(self.app_cpu_history.entry(app.name.clone()).or_default(), app.cpu);
        }
    }

    /// Apps in list order; `true` marks one that just exited.
    pub fn listed_apps(&self) -> Vec<(&AppUsage, bool)> {
        self.order
            .iter()
            .filter_map(|name| match self.apps.iter().find(|a| &a.name == name) {
                Some(app) => Some((app, false)),
                None => self.gone.iter().find(|(app, _)| &app.name == name).map(|(app, _)| (app, true)),
            })
            .collect()
    }

    /// Everything that happens once a second.
    pub fn tick(&mut self) {
        self.poll(true);
        self.enforce_limits();
        self.update_auto_game();
        self.tick_game_mode();
        self.force_ignored_closes();
        self.run_auto_clear();
        self.check_alerts();
        self.poll_checkup();
    }

    pub fn set_status(&mut self, message: impl Into<String>) {
        self.status = Some((message.into(), Instant::now()));
    }

    /// The status line, cleared once it has been shown for a few seconds.
    pub fn current_status(&mut self) -> &str {
        if self.status.as_ref().is_some_and(|(_, at)| at.elapsed() >= STATUS_DURATION) {
            self.status = None;
        }
        self.status.as_ref().map_or("", |(message, _)| message.as_str())
    }

    pub fn optimize(&mut self) {
        let (freed, count) = trim_background(self.source.as_mut(), &self.apps);
        self.set_status(format!("Freed {} from {count} background apps", format_size(freed)));
    }

    /// Runs auto-clear if usage is over the threshold and the cooldown has
    /// passed. Paused during game mode, which manages memory itself.
    fn run_auto_clear(&mut self) {
        let ratio = self.snap.used_ratio();
        let now = Instant::now();
        if self.game.is_active() || !self.auto.is_due(ratio, now) {
            return;
        }
        let (freed, _) = trim_idle(self.source.as_mut(), &self.apps);
        self.auto.record_run(now, freed);
        // Short intervals run constantly; only mention runs that did something.
        if freed >= AUTO_STATUS_MIN {
            self.set_status(format!("Auto-cleared {} at {:.0}%", format_size(freed), ratio * 100.0));
        }
        self.poll(false);
    }

    fn check_alerts(&mut self) {
        if !self.settings.alerts {
            return;
        }
        let alerts = self.alerts.check(&self.snap, &self.apps, &self.long, Instant::now());
        self.pending_alerts.extend(alerts);
    }

    fn update_auto_game(&mut self) {
        if !self.settings.auto_game_mode {
            return;
        }
        let game = self.source.foreground_game();
        let Self { source, detector, game: mode, .. } = self;
        let detection = detector.update(
            game.as_deref(),
            |name| source.is_running(name),
            mode.is_active(),
            Instant::now(),
        );
        match detection {
            Some(Detection::Start(name)) => {
                let summary = self.start_game_mode();
                self.set_status(format!("{name} detected. {summary}"));
            }
            Some(Detection::Stop(name)) => {
                let restored = self.game.stop(self.source.as_mut());
                self.set_status(format!("{name} closed. Game mode off, {restored} apps back to normal"));
            }
            None => {}
        }
    }

    fn tick_game_mode(&mut self) {
        let freed = self
            .game
            .tick(self.source.as_mut(), &self.apps, &self.snap, Instant::now());
        if let Some(freed) = freed {
            self.set_status(format!("RAM was tight: game mode freed {}", format_size(freed)));
            self.poll(false);
        }
    }

    /// Turns game mode on or off by hand.
    pub fn set_game_mode(&mut self, on: bool) {
        if on {
            let summary = self.start_game_mode();
            self.set_status(summary);
        } else {
            let restored = self.game.stop(self.source.as_mut());
            self.set_status(format!("Game mode off: {restored} apps back to normal"));
        }
    }

    /// Starts game mode, including closing the apps picked for it. Returns a
    /// short summary for the status line.
    fn start_game_mode(&mut self) -> String {
        let report = self.game.start(self.source.as_mut(), &self.apps);
        let now = Instant::now();
        let mut closed = 0;
        for name in self.settings.close_when_gaming.clone() {
            let Some(app) = self.apps.iter().find(|a| a.name == name && !a.foreground).cloned() else {
                continue;
            };
            if let Ok(asked_window) = self.source.close(&name) {
                self.closing.requested(&app, asked_window, now);
                self.force_if_ignored.insert(name);
                closed += 1;
            }
        }
        let cache = if report.cache_cleared { " + cache" } else { "" };
        let closing = if closed > 0 { format!(", closing {closed}") } else { String::new() };
        format!(
            "Game mode: {} lowered, {}{cache} freed{closing}",
            report.lowered,
            format_size(report.freed)
        )
    }

    /// Apps the user picked for closing during game mode get force quit if
    /// they ignore the close request (most tray apps do).
    fn force_ignored_closes(&mut self) {
        let now = Instant::now();
        for name in self.force_if_ignored.clone() {
            match self.closing.state(&name, now) {
                Some(CloseState::CanForce) => {
                    if self.source.force_quit(&name).is_ok() {
                        self.closing.forced(&name, now);
                    }
                }
                Some(CloseState::Closing) => {}
                None => {
                    self.force_if_ignored.remove(&name);
                }
            }
        }
    }

    /// Ends the app and all its processes right away, like Task Manager's
    /// "End task". Asking politely isn't enough: apps like Discord and Steam
    /// just hide in the tray and keep running.
    pub fn close(&mut self, name: &str) {
        let Some(app) = self.apps.iter().find(|a| a.name == name).cloned() else {
            return;
        };
        let now = Instant::now();
        match self.source.force_quit(name) {
            Ok(()) => {
                self.closing.requested(&app, true, now);
                self.closing.forced(name, now);
                self.set_status(format!("Ending {name}"));
                self.poll(false);
            }
            Err(err) => self.set_status(err),
        }
    }

    pub fn force_quit(&mut self, name: &str) {
        match self.source.force_quit(name) {
            Ok(()) => self.closing.forced(name, Instant::now()),
            Err(err) => self.set_status(err),
        }
    }

    /// Pauses an app (it keeps its work but uses no CPU) or resumes it.
    pub fn set_paused(&mut self, name: &str, paused: bool) {
        match self.source.set_paused(name, paused) {
            Ok(()) if paused => self.set_status(format!("Paused {name}. Resume it any time.")),
            Ok(()) => self.set_status(format!("{name} is running again")),
            Err(err) => self.set_status(err),
        }
        self.poll(false);
    }

    pub fn set_priority(&mut self, name: &str, priority: Priority) {
        match self.source.set_priority(name, priority) {
            Ok(()) => {
                self.set_status(match priority {
                    Priority::Low => format!("{name} now gives way to other apps"),
                    Priority::Normal => format!("{name} is back to normal priority"),
                    Priority::High => format!("{name} now goes first when the PC is busy"),
                });
                self.update_rule(name, |rule| rule.priority = priority);
            }
            Err(err) => self.set_status(err),
        }
        self.poll(false);
    }

    /// Efficiency mode: the app keeps running, throttled to save power.
    pub fn set_efficiency(&mut self, name: &str, on: bool) {
        match self.source.set_efficiency(name, on) {
            Ok(()) => {
                self.set_status(if on {
                    format!("{name} is in efficiency mode")
                } else {
                    format!("{name} runs at full speed again")
                });
                self.update_rule(name, |rule| rule.efficient = on);
            }
            Err(err) => self.set_status(err),
        }
        self.poll(false);
    }

    /// The Memory tab's button for a slice. Safety is checked again here, not
    /// just on screen: Windows' own parts are never ended, and File Explorer
    /// is only ever restarted.
    pub fn memory_action(&mut self, key: &str) {
        if key == "cache" {
            match self.source.clear_standby() {
                Ok(()) => self.set_status("Cleared the cache. Apps may load a little slower for a bit."),
                Err(err) => self.set_status(err),
            }
            self.poll(false);
            return;
        }
        let Some(name) = key.strip_prefix("app:") else { return };
        let Some(app) = self.all_apps.iter().find(|a| a.name == name).cloned() else {
            self.set_status(format!("{name} isn't running anymore"));
            return;
        };
        match breakdown::caution(&app) {
            Caution::Blocked(reason) => self.set_status(reason),
            Caution::RestartOnly(_) => self.restart(name),
            Caution::Warn(_) | Caution::Normal => self.close(name),
        }
    }

    /// Ends the app and starts it again.
    pub fn restart(&mut self, name: &str) {
        match self.source.restart(name) {
            Ok(()) => self.set_status(format!("Restarted {name}")),
            Err(err) => self.set_status(err),
        }
        self.ruled.remove(name);
        self.poll(false);
    }

    /// "Remember for this app": keep its priority and efficiency mode, and
    /// apply them every time it starts. Off forgets them.
    pub fn set_remembered(&mut self, name: &str, remember: bool) {
        if remember {
            let app = self.apps.iter().find(|a| a.name == name);
            let rule = AppRule {
                priority: app.map_or(Priority::Normal, |a| a.priority),
                efficient: app.is_some_and(|a| a.efficient),
            };
            self.settings.rules.insert(name.to_string(), rule);
            self.ruled.insert(name.to_string());
            self.set_status(format!("{name} keeps these settings from now on"));
        } else {
            self.settings.rules.remove(name);
            self.set_status(format!("{name}'s settings won't be kept"));
        }
        self.save_settings();
    }

    /// Changes the remembered settings of an app, if it has any.
    fn update_rule(&mut self, name: &str, change: impl FnOnce(&mut AppRule)) {
        if let Some(rule) = self.settings.rules.get_mut(name) {
            change(rule);
            self.save_settings();
        }
    }

    /// Applies remembered settings to apps that just started.
    fn apply_rules(&mut self) {
        let running: HashSet<String> = self.apps.iter().map(|a| a.name.clone()).collect();
        self.ruled.retain(|name| running.contains(name));
        let due: Vec<(String, AppRule)> = self
            .settings
            .rules
            .iter()
            .filter(|(name, _)| running.contains(*name) && !self.ruled.contains(*name))
            .map(|(name, rule)| (name.clone(), *rule))
            .collect();
        for (name, rule) in due {
            // Marked applied even if Windows refuses, so it isn't retried
            // every second; the next start tries again.
            self.ruled.insert(name.clone());
            let priority_set = rule.priority != Priority::Normal && self.source.set_priority(&name, rule.priority).is_ok();
            let efficiency_set = rule.efficient && self.source.set_efficiency(&name, true).is_ok();
            // The lists were read just before; show the change now, not next second.
            for app in self.apps.iter_mut().chain(self.all_apps.iter_mut()).filter(|a| a.name == name) {
                if priority_set {
                    app.priority = rule.priority;
                }
                if efficiency_set {
                    app.efficient = true;
                }
            }
        }
    }

    /// Starts a program, folder, document or website. True when it started.
    pub fn run(&mut self, command: &str) -> bool {
        match self.source.run(command) {
            Ok(()) => {
                self.set_status(format!("Started {}", command.trim()));
                true
            }
            Err(err) => {
                self.set_status(err);
                false
            }
        }
    }

    /// Keeps an app under `cap` bytes, or lifts its limit with `None`.
    pub fn set_limit(&mut self, name: &str, cap: Option<u64>) {
        self.refused_limits.remove(name);
        match cap {
            Some(bytes) => {
                self.settings.limits.insert(name.to_string(), bytes);
                self.set_status(format!("{name} now stays under {}", crate::view::short_gb(bytes)));
            }
            None => {
                self.settings.limits.remove(name);
                self.set_status(format!("{name} has no limit now"));
            }
        }
        self.save_settings();
        self.enforce_limits();
    }

    fn enforce_limits(&mut self) {
        for name in self.source.enforce_limits(&self.settings.limits) {
            if self.refused_limits.insert(name.clone()) {
                self.set_status(format!("Windows didn't allow limiting {name}"));
            }
        }
    }

    pub fn refresh_startup(&mut self) {
        self.startup = self.source.startup_entries();
    }

    pub fn set_startup(&mut self, id: &str, enabled: bool) {
        let name = self
            .startup
            .iter()
            .find(|e| e.id == id)
            .map_or(id.to_string(), |e| e.name.clone());
        let result = self.source.set_startup_enabled(id, enabled);
        self.refresh_startup();
        // Read it back, so the switch never claims a change Windows didn't keep.
        let took = self.startup.iter().find(|e| e.id == id).is_some_and(|e| e.enabled == enabled);
        match result {
            Err(err) => self.set_status(err),
            Ok(()) if !took => self.set_status(format!("Windows didn't keep the change to {name}")),
            Ok(()) if enabled => self.set_status(format!("{name} will start with Windows")),
            Ok(()) => self.set_status(format!("{name} won't start with Windows")),
        }
    }

    /// Starts looking for the apps holding these files or folders open. The
    /// answer arrives through [`State::poll_unlock`].
    pub fn find_lockers(&mut self, paths: Vec<String>) {
        let paths: Vec<String> = paths
            .into_iter()
            .map(|p| p.trim().trim_matches('"').to_string())
            .filter(|p| !p.is_empty())
            .collect();
        self.lockers.clear();
        if paths.is_empty() {
            self.unlock_message = "Pick a file or folder first.".into();
            return;
        }
        let Some(search) = self.source.locker_search() else {
            self.unlock_message = "Finding what's using a file only works on Windows.".into();
            return;
        };
        // A newer search replaces one still running; its answer is dropped.
        let (sender, receiver) = mpsc::channel();
        let job_paths = paths.clone();
        std::thread::spawn(move || {
            let _ = sender.send(search(&job_paths));
        });
        self.unlock_paths = paths;
        self.unlock_job = Some(receiver);
        self.unlock_message = "Looking for apps using it…".into();
    }

    pub fn unlock_busy(&self) -> bool {
        self.unlock_job.is_some()
    }

    /// Picks up a finished search; `true` when one just finished.
    pub fn poll_unlock(&mut self) -> bool {
        let Some(receiver) = &self.unlock_job else { return false };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("The search stopped unexpectedly. Try again.".into()),
        };
        self.unlock_job = None;
        match result {
            Ok(pids) => {
                let own = std::process::id();
                self.lockers = pids.into_iter().filter(|&pid| pid != own).map(|pid| self.source.locker(pid)).collect();
                self.unlock_message = locker_summary(self.lockers.len());
            }
            Err(err) => self.unlock_message = err,
        }
        true
    }

    /// Ends one process (File Explorer is restarted instead), and takes it
    /// off the "using this file" list.
    pub fn end_process(&mut self, pid: u32) {
        match self.source.end_process(pid) {
            Ok(message) => {
                self.set_status(message);
                if self.lockers.iter().any(|l| l.pid == pid) {
                    self.lockers.retain(|l| l.pid != pid);
                    self.unlock_message = locker_summary(self.lockers.len());
                }
            }
            Err(err) => self.set_status(err),
        }
        self.poll(false);
    }

    /// Ends every app holding the file. The ones Windows refused stay listed.
    pub fn end_all_lockers(&mut self) {
        let mut errors = Vec::new();
        let lockers = std::mem::take(&mut self.lockers);
        for locker in lockers {
            // Windows' own processes stay; they're listed so you know.
            if locker.system {
                self.lockers.push(locker);
                continue;
            }
            if let Err(err) = self.source.end_process(locker.pid) {
                errors.push(err);
                self.lockers.push(locker);
            }
        }
        self.set_status(match errors.as_slice() {
            [] => "Done. Try the file again.".to_string(),
            [only] => only.clone(),
            [first, rest @ ..] => format!("{first} (and {} more)", rest.len()),
        });
        self.unlock_message = locker_summary(self.lockers.len());
        self.poll(false);
    }

    pub fn set_close_when_gaming(&mut self, name: &str, close: bool) {
        let list = &mut self.settings.close_when_gaming;
        list.retain(|n| n != name);
        if close {
            list.push(name.to_string());
        }
        self.save_settings();
    }

    pub fn save_settings(&mut self) {
        if let Err(err) = self.settings.save() {
            self.set_status(format!("Couldn't save settings: {err}"));
        }
    }

    /// Runs the check-up in the background; results arrive via `tick`.
    pub fn start_checkup(&mut self) {
        self.run_actions(Vec::new());
    }

    /// Runs check-up buttons (fix, undo, open), then checks again so the
    /// list shows the result. In the background: changing the screen's
    /// refresh rate takes a moment.
    pub fn run_actions(&mut self, actions: Vec<Action>) {
        if self.checkup.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let results = actions.iter().map(fixes::run).collect();
            let _ = sender.send((checkup::gather_facts(), results));
        });
        self.checkup = Some(receiver);
    }

    /// Every Fix button in the current findings.
    pub fn fixable(&self) -> Vec<Action> {
        self.findings
            .iter()
            .filter_map(|f| f.action.clone())
            .filter(|action| matches!(action, Action::Fix(_)))
            .collect()
    }

    pub fn checkup_running(&self) -> bool {
        self.checkup.is_some()
    }

    fn poll_checkup(&mut self) {
        let Some(receiver) = &self.checkup else { return };
        match receiver.try_recv() {
            Ok((facts, results)) => {
                self.findings = checkup::evaluate(&facts, &self.snap);
                self.checkup = None;
                let failed: Vec<String> = results.iter().filter_map(|r| r.clone().err()).collect();
                match (results.len(), failed.first()) {
                    (0, _) => {}
                    (_, Some(err)) => self.set_status(err.clone()),
                    (1, None) => self.set_status(results[0].clone().unwrap_or_default()),
                    (n, None) => self.set_status(format!("Fixed {n} things")),
                }
            }
            Err(TryRecvError::Disconnected) => self.checkup = None,
            Err(TryRecvError::Empty) => {}
        }
    }

    /// Puts every app's priority back; call before exiting.
    pub fn shut_down(&mut self) {
        self.game.stop(self.source.as_mut());
        self.source.restore_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ram_core::mock::MockSource;

    fn state() -> State {
        State::new(Box::new(MockSource::new()), Settings::default())
    }

    fn names(state: &State) -> Vec<(String, bool)> {
        state.listed_apps().into_iter().map(|(a, gone)| (a.name.clone(), gone)).collect()
    }

    #[test]
    fn lists_biggest_first_and_keeps_an_ended_app_in_place() {
        let mut state = state();
        let before = names(&state);
        assert_eq!(before[0].0, "Chrome");
        let steam = before.iter().position(|(n, _)| n == "Steam").unwrap();

        state.close("Steam");
        let after = names(&state);
        // Same spot, now marked as gone; nothing else moved.
        assert_eq!(after[steam], ("Steam".to_string(), true));
        assert_eq!(after.len(), before.len());
    }

    /// Waits for the background search, like the UI's timer does.
    fn finish_search(state: &mut State) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !state.poll_unlock() {
            assert!(Instant::now() < deadline, "search never finished");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn finds_lockers_in_the_background() {
        let mut state = state();
        state.find_lockers(vec!["  \"C:\\\\report.docx\" ".into()]);
        assert!(state.unlock_busy());
        assert_eq!(state.unlock_paths, vec!["C:\\\\report.docx".to_string()], "quotes and spaces are trimmed");
        finish_search(&mut state);
        assert!(!state.unlock_busy());
        let found: Vec<(&str, bool)> = state.lockers.iter().map(|l| (l.app.as_str(), l.restart)).collect();
        assert_eq!(found, vec![("Discord", false), ("Explorer", true)]);
        assert_eq!(state.unlock_message, "2 apps are using it:");
    }

    #[test]
    fn pauses_resumes_and_reprioritizes() {
        let mut state = state();
        state.set_paused("Chrome", true);
        let chrome = state.apps.iter().find(|a| a.name == "Chrome").unwrap();
        assert!(chrome.paused && chrome.cpu == 0.0, "a paused app uses no CPU");
        state.set_paused("Chrome", false);
        assert!(!state.apps.iter().find(|a| a.name == "Chrome").unwrap().paused);

        state.set_priority("Discord", Priority::Low);
        assert_eq!(state.apps.iter().find(|a| a.name == "Discord").unwrap().priority, Priority::Low);
        assert!(state.status.as_ref().is_some_and(|(m, _)| m == "Discord now gives way to other apps"));
    }

    #[test]
    fn remembered_settings_come_back_when_the_app_starts() {
        let mut state = state();
        state.set_efficiency("Chrome", true);
        state.set_remembered("Chrome", true);
        state.set_priority("Chrome", Priority::Low);
        let rule = state.settings.rules["Chrome"];
        assert_eq!((rule.priority, rule.efficient), (Priority::Low, true), "changes update the rule");

        // Restarting resets the app; the rule puts the settings back.
        state.restart("Chrome");
        state.set_efficiency("Chrome", false);
        state.update_rule("Chrome", |r| r.efficient = true);
        state.ruled.clear();
        state.poll(false);
        assert!(state.apps.iter().find(|a| a.name == "Chrome").unwrap().efficient);

        state.set_remembered("Chrome", false);
        assert!(!state.settings.rules.contains_key("Chrome"));
    }

    #[test]
    fn the_task_manager_sees_everything_but_only_apps_are_acted_on() {
        let mut state = state();
        state.poll(false);
        let has = |list: &[AppUsage], f: fn(&AppUsage) -> bool| list.iter().any(f);
        assert!(has(&state.all_apps, |a| a.system), "Windows processes are listed");
        assert!(has(&state.all_apps, |a| a.restricted), "admin-only apps are listed");
        assert!(has(&state.all_apps, |a| a.bytes < 25 * MIB && !a.restricted), "small apps are listed");
        assert!(!has(&state.apps, |a| a.system || a.restricted), "nothing system or unreadable is acted on");
    }

    #[test]
    fn the_memory_tab_never_ends_windows_or_explorer() {
        let mut state = state();
        state.poll(false);
        let running = |state: &State, name: &str| state.all_apps.iter().any(|a| a.name == name);

        state.memory_action("app:Service Host");
        assert!(running(&state, "Service Host"), "Windows processes are never ended");
        assert!(state.status.as_ref().is_some_and(|(m, _)| m.contains("crash")));

        state.memory_action("app:Explorer");
        assert!(running(&state, "Explorer"), "Explorer is restarted, not ended");

        state.memory_action("app:Spotify");
        assert!(!running(&state, "Spotify"), "an ordinary app is ended");

        state.memory_action("app:Not Running");
        assert!(state.status.as_ref().is_some_and(|(m, _)| m.contains("isn't running")));
    }

    #[test]
    fn runs_a_task_or_says_why_not() {
        let mut state = state();
        assert!(!state.run("   "));
        assert!(state.run("notepad"));
        assert!(state.status.as_ref().is_some_and(|(m, _)| m == "Started notepad"));
    }

    #[test]
    fn charts_get_one_sample_a_second() {
        let mut state = state();
        state.poll(true);
        state.poll(false);
        assert_eq!(state.cpu_history.len(), 1, "only recording polls add samples");
        assert_eq!(state.app_cpu_history.get("Chrome").map(|h| h.len()), Some(1));
    }

    #[test]
    fn an_empty_path_asks_for_one() {
        let mut state = state();
        state.find_lockers(vec!["   ".into()]);
        assert!(!state.unlock_busy());
        assert_eq!(state.unlock_message, "Pick a file or folder first.");
    }

    #[test]
    fn ending_a_locker_takes_it_off_the_list() {
        let mut state = state();
        state.find_lockers(vec!["C:\\\\report.docx".into()]);
        finish_search(&mut state);
        let discord = state.lockers[0].pid;
        state.end_process(discord);
        assert_eq!(state.lockers.len(), 1);
        assert_eq!(state.unlock_message, "1 app is using it:");
        assert!(state.status.as_ref().is_some_and(|(m, _)| m == "Ended Discord"));

        state.end_all_lockers();
        assert!(state.lockers.is_empty());
        assert!(state.status.as_ref().is_some_and(|(m, _)| m == "Done. Try the file again."));
    }
}
