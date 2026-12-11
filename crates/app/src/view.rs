//! Copies the state into the window's properties and lists.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use ram_core::auto::{AutoClear, SHORT_INTERVAL};
use ram_core::checkup::Level;
use ram_core::closing::CloseState;
use ram_core::history::{Peak, MINUTES_PER_DAY};
use ram_core::breakdown::{self, Caution, Group, SliceKind};
use ram_core::{format_size, to_gb, AppUsage, Pressure, Priority, Signature, GIB, MIB};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::state::{State, CHART_LEN, RECENT_LEN, RESORT_EVERY};
use crate::{
    AppRow, AppWindow, ChartSeries, FindingRow, GamingRow, HeatRow, LockerRow, MemorySlice, ProcessRow, StartupItem, StartupRow, TaskManager, TaskRow,
};

/// Sustained growth above this shows a "+X MB/min" chip.
const GROWTH_CHIP_PER_MIN: f64 = 20.0 * MIB as f64;
/// Sparkline drawing area; matches the Path size in widgets.slint.
const SPARK_W: f32 = 320.0;
const SPARK_H: f32 = 48.0;
/// Plot area of the task manager's `LiveChart`s, in pixels; the paths are
/// drawn on exactly this size (taskmanager.slint).
const CHART: (f32, f32) = (414.0, 72.0);
/// The charts' time ranges, in seconds (one sample a second).
const CHART_RANGES: [usize; 3] = [60, 300, CHART_LEN];
/// At most this many points across a chart; longer ranges average.
const CHART_POINTS: usize = 200;
/// Apps offered their own line on the charts.
const CHART_APPS: usize = 5;
/// The 24-hour graph averages every 10 minutes into one point.
const DAY_BUCKET: usize = 10;
/// How many apps the close-when-gaming list offers.
const GAMING_CHOICES: usize = 8;

pub fn render(ui: &AppWindow, state: &mut State) {
    render_summary(ui, state);
    render_apps(ui, state);
    render_history(ui, state);
    render_settings(ui, state);

    let (note, warn) = if state.game.is_active() {
        ("Paused while game mode is on.".to_string(), false)
    } else {
        auto_note(&state.auto, state.snap.used_ratio())
    };
    ui.set_auto_note(note.into());
    ui.set_auto_warn(warn);
    ui.set_game_mode(state.game.is_active());
    ui.set_status(state.current_status().into());
}

fn render_summary(ui: &AppWindow, state: &State) {
    let snap = &state.snap;
    let total = snap.total.max(1) as f32;
    let in_use = snap.used.saturating_sub(snap.compressed);

    ui.set_used_gb(format!("{:.1} GB", to_gb(snap.used)).into());
    ui.set_available_gb(format_size(snap.available()).into());
    ui.set_used_caption(
        format!("of {:.0} GB in use · {:.0}%", to_gb(snap.total), snap.used_ratio() * 100.0).into(),
    );
    let (pressure, high) = match snap.pressure() {
        Pressure::Healthy => ("Healthy", false),
        Pressure::Busy => ("Busy", false),
        Pressure::High => ("High", true),
    };
    ui.set_pressure_text(pressure.into());
    ui.set_pressure_high(high);

    ui.set_share_in_use(in_use as f32 / total);
    ui.set_share_compressed(snap.compressed as f32 / total);
    ui.set_share_cached(snap.cached as f32 / total);
    ui.set_legend_in_use(format_size(in_use).into());
    ui.set_legend_compressed(format_size(snap.compressed).into());
    ui.set_legend_cached(format_size(snap.cached).into());
    ui.set_legend_free(format_size(snap.free()).into());
}

fn render_apps(ui: &AppWindow, state: &State) {
    let now = Instant::now();
    let listed = state.listed_apps();
    let rows = listed
        .iter()
        .map(|&(app, gone)| {
            let growth = state
                .growth
                .rate_per_minute(&app.name)
                .filter(|rate| *rate >= GROWTH_CHIP_PER_MIN)
                .map(|rate| format!("+{:.0} MB/min", rate / MIB as f64))
                .unwrap_or_default();
            let closing = state.closing.state(&app.name, now);
            let limit = state.settings.limits.get(&app.name).copied();
            let (start, end) = limit_slider(app.bytes, limit, state.snap.total);
            let icon = state.icon(&app.name);
            // One chip per row: a frozen app outranks growth, paused outranks idle.
            let growth = if app.not_responding && !gone { "not responding".to_string() } else { growth };
            let idle = match (app.paused, app.idle_minutes) {
                (true, _) => "paused".to_string(),
                (false, Some(m)) => format!("idle {m}m"),
                (false, None) => String::new(),
            };
            AppRow {
                name: app.name.as_str().into(),
                letter: initial(&app.name).into(),
                size: format_size(app.bytes).into(),
                idle: idle.into(),
                growth: growth.into(),
                closing: !gone && closing == Some(CloseState::Closing),
                can_force: !gone && closing == Some(CloseState::CanForce),
                limit: limit.map(|bytes| format!("≤ {}", short_gb(bytes))).unwrap_or_default().into(),
                limited: limit.is_some(),
                limit_tenths: start.min(end),
                limit_max: end,
                detail: app_detail(app, starts_with_windows(state, &app.name)).into(),
                gone,
                has_icon: icon.is_some(),
                icon: icon.unwrap_or_default(),
            }
        })
        .collect();
    sync_rows(&state.app_rows, rows);
    ui.set_app_count(format!("{} running", state.apps.len()).into());
}

/// "4% CPU · 23 processes · startup" (it starts with Windows)
fn app_detail(app: &AppUsage, at_startup: bool) -> String {
    let cpu = format!("{} CPU", cpu_text(app.cpu));
    let processes = match app.processes {
        0 | 1 => String::new(),
        n => format!(" · {n} processes"),
    };
    let startup = if at_startup { " · startup" } else { "" };
    format!("{cpu}{processes}{startup}")
}

fn starts_with_windows(state: &State, app: &str) -> bool {
    state
        .startup
        .iter()
        .any(|e| e.enabled && (e.app.as_deref() == Some(app) || e.name.eq_ignore_ascii_case(app)))
}

/// SVG paths for a chart of `values` (oldest first) on a `width` x `height`
/// plot, `top` being the value at the top edge: the line and the area under
/// it. `span` is how many samples the width covers, newest at the right edge;
/// series shorter than that (an app that started recently) start part-way.
fn chart_paths(values: &[f32], span: usize, top: f32, (width, height): (f32, f32)) -> (String, String) {
    if values.len() < 2 || top <= 0.0 {
        return (String::new(), String::new());
    }
    let span = span.max(values.len());
    let step = width / (span - 1) as f32;
    let offset = span - values.len();
    let y = |v: f32| height - (v / top).clamp(0.0, 1.0) * (height - 2.0);
    let mut line = String::new();
    for (i, &value) in values.iter().enumerate() {
        let _ = write!(line, "{} {:.1} {:.1} ", if i == 0 { "M" } else { "L" }, (offset + i) as f32 * step, y(value));
    }
    let first_x = offset as f32 * step;
    let area = format!("{line}L {width} {height} L {first_x:.1} {height} Z");
    (line, area)
}

/// The RAM limit slider's start and end, in tenths of a GB: the current
/// limit, or a suggestion of three quarters of what the app uses now.
fn limit_slider(bytes: u64, limit: Option<u64>, total: u64) -> (i32, i32) {
    let start = limit.map_or(half_gb_steps(bytes * 3 / 4), half_gb_steps);
    let end = half_gb_steps(bytes.max(limit.unwrap_or(0)) * 2).max(40).min(half_gb_steps(total).max(5));
    (start.min(end), end)
}

/// Windows Task Manager's "Power usage" scale, from CPU, GPU and disk.
fn power_text(app: &AppUsage) -> &'static str {
    let score = app.cpu + app.gpu * 0.8 + app.disk_per_sec as f32 / MIB as f32 * 2.0;
    match score {
        s if s < 1.0 => "Very low",
        s if s < 5.0 => "Low",
        s if s < 15.0 => "Moderate",
        s if s < 30.0 => "High",
        _ => "Very high",
    }
}

/// "running 3 h", "running 12 min".
fn uptime_text(secs: u64) -> String {
    match secs {
        0 => String::new(),
        s if s < 60 => "just started".to_string(),
        s if s < 3600 => format!("running {} min", s / 60),
        s if s < 86_400 => format!("running {} h", s / 3600),
        s => format!("running {} days", s / 86_400),
    }
}

/// "1.2 MB/s", "300 KB/s", or "0" when idle.
fn disk_text(bytes_per_sec: u64) -> String {
    match bytes_per_sec {
        0..1024 => "0".to_string(),
        b if b < MIB => format!("{} KB/s", b / 1024),
        b => format!("{:.1} MB/s", b as f64 / MIB as f64),
    }
}

/// "last 40 sec", "last 3 min".
fn span_text(seconds: u64) -> String {
    match seconds {
        s if s < 60 => format!("last {s} sec"),
        s => format!("last {} min", s / 60),
    }
}

/// Fills the task manager card (all three tabs).
pub fn render_task_manager(ui: &AppWindow, state: &mut State) {
    let tm = ui.global::<TaskManager>();
    let now = Instant::now();
    let selected = tm.get_selected().to_string();
    render_charts(&tm, state, &selected);
    let count = |section: Section| state.all_apps.iter().filter(|a| section_of(a) == section).count();
    tm.set_count_text(
        format!(
            "{} apps, {} background and {} Windows processes. Click one for details.",
            count(Section::Apps),
            count(Section::Background),
            count(Section::Windows)
        )
        .into(),
    );
    let hung = state.apps.iter().find(|a| a.not_responding).map(|a| a.name.clone()).unwrap_or_default();
    tm.set_hung_app(hung.into());
    tm.set_status(state.current_status().into());
    render_performance_tab(&tm, state);
    render_memory_tab(&tm, state);
    render_startup_tab(&tm, state);
    render_unlock_tab(&tm, state);

    // Order: re-sorted when the sort or search changes, or every few
    // seconds, so rows don't jump around while you read them.
    let (column, descending) = (tm.get_sort_column(), tm.get_sort_desc());
    let filter = tm.get_filter().to_lowercase();
    // Everything running, plus apps that just exited (dimmed for a moment).
    let mut listed: Vec<(&AppUsage, bool)> = state.all_apps.iter().map(|a| (a, false)).collect();
    for (app, _) in &state.gone {
        if !state.all_apps.iter().any(|a| a.name == app.name) {
            listed.push((app, true));
        }
    }
    let matches = |name: &str| filter.is_empty() || name.to_lowercase().contains(&filter);
    let due = match &state.task_sorted {
        Some((at, c, d, f)) => *c != column || *d != descending || *f != filter || now.duration_since(*at) >= RESORT_EVERY,
        None => true,
    };
    let mut sorted_now = false;
    let current: Vec<&str> = listed.iter().map(|(a, _)| a.name.as_str()).filter(|n| matches(n)).collect();
    let mut order: Vec<String> = if due {
        let mut running: Vec<&AppUsage> = listed.iter().filter(|(_, gone)| !gone).map(|(a, _)| *a).filter(|a| matches(&a.name)).collect();
        running.sort_by(|a, b| {
            let ordering = match column {
                0 => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                2 => a.cpu.total_cmp(&b.cpu),
                3 => a.gpu.total_cmp(&b.gpu),
                4 => a.disk_per_sec.cmp(&b.disk_per_sec),
                _ => a.bytes.cmp(&b.bytes),
            };
            if descending { ordering.reverse() } else { ordering }
        });
        let mut order: Vec<String> = running.iter().map(|a| a.name.clone()).collect();
        // Apps that just exited keep their spot for a moment.
        for (index, name) in state.task_order.iter().enumerate() {
            if listed.iter().any(|(a, gone)| *gone && &a.name == name) && matches(name) {
                order.insert(index.min(order.len()), name.clone());
            }
        }
        sorted_now = true;
        order
    } else {
        let mut order: Vec<String> = state.task_order.iter().filter(|n| current.contains(&n.as_str())).cloned().collect();
        for name in &current {
            if !order.iter().any(|n| n == name) {
                order.push(name.to_string());
            }
        }
        order
    };
    order.dedup();

    let rows: Vec<TaskRow> = order
        .iter()
        .filter_map(|name| listed.iter().find(|(a, _)| &a.name == name))
        .map(|&(app, gone)| {
            let growth = state
                .growth
                .rate_per_minute(&app.name)
                .filter(|rate| *rate >= GROWTH_CHIP_PER_MIN)
                .map(|rate| format!("+{:.0} MB/min", rate / MIB as f64));
            let closing = !gone && state.closing.state(&app.name, now) == Some(CloseState::Closing);
            let (status, warn) = if gone {
                ("closed".to_string(), false)
            } else if closing {
                ("ending…".to_string(), false)
            } else if app.system {
                ("Windows".to_string(), false)
            } else if app.restricted {
                ("needs admin".to_string(), false)
            } else if app.not_responding {
                ("not responding".to_string(), true)
            } else if app.paused {
                ("paused".to_string(), false)
            } else if app.efficient {
                ("efficiency".to_string(), false)
            } else if let Some(growth) = growth {
                (growth, true)
            } else if let Some(limit) = state.settings.limits.get(&app.name) {
                (format!("≤ {}", short_gb(*limit)), false)
            } else if app.foreground {
                ("in use".to_string(), false)
            } else if let Some(minutes) = app.idle_minutes {
                (format!("idle {minutes}m"), false)
            } else if app.has_window {
                ("open".to_string(), false)
            } else {
                ("running".to_string(), false)
            };
            let icon = state.icon(&app.name);
            TaskRow {
                header: Default::default(),
                name: app.name.as_str().into(),
                letter: initial(&app.name).into(),
                has_icon: icon.is_some(),
                icon: icon.unwrap_or_default(),
                ram: known(app, format_size(app.bytes)).into(),
                cpu: known(app, cpu_text(app.cpu)).into(),
                gpu: known(app, cpu_text(app.gpu)).into(),
                disk: known(app, disk_text(app.disk_per_sec)).into(),
                power: known(app, power_text(app).to_string()).into(),
                status: status.into(),
                status_warn: warn,
                startup: starts_with_windows(state, &app.name),
                gone,
                closing,
                locked: app.system || app.restricted,
            }
        })
        .collect();
    let rows = with_sections(rows, |name| {
        listed.iter().find(|(a, _)| a.name == name).map_or(Section::Background, |(a, _)| section_of(a))
    });
    state.task_order = order;
    if sorted_now {
        state.task_sorted = Some((now, column, descending, filter));
    }
    sync_rows(&state.task_rows, rows);

    // The selected app's processes.
    let selected_app = state.all_apps.iter().find(|a| a.name == selected).cloned();
    match selected_app {
        Some(app) => {
            tm.set_selected_detail(match app.processes {
                1 => "1 process".to_string(),
                n => format!("{n} processes"),
            }.into());
            tm.set_selected_ram(known(&app, format_size(app.bytes)).into());
            tm.set_selected_cpu(known(&app, cpu_text(app.cpu)).into());
            tm.set_selected_disk(known(&app, disk_text(app.disk_per_sec)).into());
            // Why the controls are missing, for apps they can't touch.
            tm.set_selected_locked(
                if app.system {
                    "Part of Windows. RAM Optimizer shows it, but won't change or end it."
                } else if app.restricted {
                    "Runs as administrator. Turn on admin mode (Settings › General) to see and manage it."
                } else {
                    ""
                }
                .into(),
            );
            tm.set_selected_letter(initial(&app.name).into());
            let icon = state.icon(&app.name);
            tm.set_selected_has_icon(icon.is_some());
            tm.set_selected_icon(icon.unwrap_or_default());
            // One short line: what it's doing right now.
            let state_word = if app.not_responding {
                "Not responding"
            } else if app.paused {
                "Paused"
            } else if app.foreground {
                "In use"
            } else if app.has_window {
                "Open"
            } else {
                "In the background"
            };
            let online = if app.connections > 0 { " · online" } else { "" };
            let uptime = uptime_text(app.running_secs);
            let uptime = if uptime.is_empty() { uptime } else { format!(" · {uptime}") };
            tm.set_selected_activity(format!("{state_word}{online}{uptime}").into());
            tm.set_selected_gpu(known(&app, cpu_text(app.gpu)).into());
            tm.set_selected_vram(known(&app, if app.vram == 0 { "0".to_string() } else { format_size(app.vram) }).into());
            tm.set_selected_efficient(app.efficient);
            tm.set_selected_remembered(state.settings.rules.contains_key(&app.name));
            let limit = state.settings.limits.get(&app.name).copied();
            let (start, end) = limit_slider(app.bytes, limit, state.snap.total);
            tm.set_selected_limited(limit.is_some());
            tm.set_selected_limit_text(limit.map_or("None".to_string(), short_gb).into());
            tm.set_selected_limit_tenths(start);
            tm.set_selected_limit_max(end);
            let (publisher, signed) = match state.source.publisher(&app.name) {
                Some(Signature::Signed(name)) => (format!("✓ Signed by {name}"), true),
                Some(Signature::Unsigned) => ("Not signed. Make sure you know this app.".to_string(), false),
                None => (String::new(), true),
            };
            tm.set_selected_publisher(publisher.into());
            tm.set_selected_signed(signed);
            tm.set_selected_paused(app.paused);
            tm.set_selected_priority(match app.priority {
                Priority::Low => 0,
                Priority::Normal => 1,
                Priority::High => 2,
            });
            let processes = state
                .source
                .processes(&app.name)
                .into_iter()
                .map(|p| ProcessRow {
                    pid: p.pid as i32,
                    ram: format_size(p.bytes).into(),
                    cpu: cpu_text(p.cpu).into(),
                })
                .collect();
            sync_rows(&state.process_rows, processes);
        }
        None => {
            tm.set_selected_activity("".into());
            tm.set_selected_publisher("".into());
            tm.set_selected_locked("".into());
            tm.set_selected_paused(false);
            tm.set_selected_priority(1);
            tm.set_selected_detail(if selected.is_empty() { "" } else { "Not running" }.into());
            sync_rows(&state.process_rows, Vec::new());
        }
    }
}

/// A number, or a dash for an app Windows won't let us read.
fn known(app: &AppUsage, value: String) -> String {
    if app.restricted { "—".to_string() } else { value }
}

/// The task manager's sections, in the order they're shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    Apps,
    Background,
    Windows,
}

fn section_of(app: &AppUsage) -> Section {
    if app.system {
        Section::Windows
    } else if app.has_window {
        Section::Apps
    } else {
        Section::Background
    }
}

/// Apps with a window, then background processes, then Windows' own, each
/// under a title.
fn with_sections(rows: Vec<TaskRow>, section: impl Fn(&str) -> Section) -> Vec<TaskRow> {
    let mut all = Vec::new();
    for (kind, title) in [
        (Section::Apps, "Apps"),
        (Section::Background, "Background processes"),
        (Section::Windows, "Windows processes"),
    ] {
        let rows: Vec<TaskRow> = rows.iter().filter(|r| section(&r.name) == kind).cloned().collect();
        if rows.is_empty() {
            continue;
        }
        all.push(TaskRow { header: format!("{title} ({})", rows.len()).into(), ..Default::default() });
        all.extend(rows);
    }
    all
}

/// The CPU and memory charts, with the selected app's part drawn on top.
/// A chart sample as a number.
trait Sample {
    fn to_f64(self) -> f64;
}
impl Sample for f32 {
    fn to_f64(self) -> f64 {
        self as f64
    }
}
impl Sample for u64 {
    fn to_f64(self) -> f64 {
        self as f64
    }
}

/// The last `count` values, averaged into points `bucket` samples wide
/// (lined up on the newest), each divided by `top`. Values recorded for
/// less than `count` are padded with zeros on the left, so every line has the
/// same points as the total.
fn chart_points<T: Copy + Sample>(values: &VecDeque<T>, count: usize, bucket: usize, top: f64) -> Vec<f32> {
    let skip = values.len().saturating_sub(count);
    let mut tail: Vec<f64> = values.iter().skip(skip).map(|v| v.to_f64()).collect();
    if tail.len() < count {
        let mut padded = vec![0.0; count - tail.len()];
        padded.append(&mut tail);
        tail = padded;
    }
    let mut points: Vec<f32> =
        tail.rchunks(bucket.max(1)).map(|c| (c.iter().sum::<f64>() / c.len() as f64 / top.max(1e-9)) as f32).collect();
    points.reverse();
    points
}

fn render_charts(tm: &TaskManager, state: &State, selected: &str) {
    // The range picked, or less while there isn't that much history yet;
    // the chart fills its width either way and labels how far back it goes.
    let range = CHART_RANGES[tm.get_chart_range().clamp(0, CHART_RANGES.len() as i32 - 1) as usize];
    let count = state.cpu_history.len().min(range).max(2);
    let bucket = count.div_ceil(CHART_POINTS);
    let total = state.snap.total as f64;

    let cpu = chart_points(&state.cpu_history, count, bucket, 100.0);
    let (line, area) = chart_paths(&cpu, cpu.len(), 1.0, CHART);
    tm.set_cpu_line(line.into());
    tm.set_cpu_area(area.into());
    tm.set_cpu_value(state.cpu_history.back().map_or("…".to_string(), |&v| format!("{v:.0}%")).into());
    tm.set_cpu_points(ModelRc::new(VecModel::from(cpu)));

    let ram = chart_points(&state.ram_history, count, bucket, total);
    let (line, area) = chart_paths(&ram, ram.len(), 1.0, CHART);
    tm.set_ram_line(line.into());
    tm.set_ram_area(area.into());
    tm.set_ram_value(format!("{:.1} GB of {:.0} GB", to_gb(state.snap.used), to_gb(state.snap.total)).into());
    tm.set_ram_scale(format!("{:.0} GB", to_gb(state.snap.total)).into());
    tm.set_ram_top(to_gb(state.snap.total) as f32);
    tm.set_ram_points(ModelRc::new(VecModel::from(ram)));

    tm.set_chart_step(bucket as i32);
    tm.set_chart_span(span_text(count as u64).into());
    tm.set_chart_since(format!("{} ago", span_text(count as u64).trim_start_matches("last ")).into());

    // The biggest apps get a line you can switch on; the selected app always
    // has one, so its part is easy to see.
    let mut names: Vec<&AppUsage> = state.apps.iter().filter(|a| !a.system).collect();
    names.sort_by_key(|a| std::cmp::Reverse(a.bytes));
    let mut picked: Vec<String> = names.iter().take(CHART_APPS).map(|a| a.name.clone()).collect();
    if !selected.is_empty() && !picked.iter().any(|n| n == selected) && state.app_history.contains_key(selected) {
        picked.pop();
        picked.push(selected.to_string());
    }
    let series: Vec<ChartSeries> = picked
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let cpu = state.app_cpu_history.get(name).map_or_else(Vec::new, |h| chart_points(h, count, bucket, 100.0));
            let ram = state.app_history.get(name).map_or_else(Vec::new, |h| chart_points(h, count, bucket, total));
            ChartSeries {
                name: name.as_str().into(),
                color: i as i32,
                on: name == selected || state.chart_pins.contains(name),
                selected: name == selected,
                cpu_line: chart_paths(&cpu, cpu.len(), 1.0, CHART).0.into(),
                ram_line: chart_paths(&ram, ram.len(), 1.0, CHART).0.into(),
                cpu: ModelRc::new(VecModel::from(cpu)),
                ram: ModelRc::new(VecModel::from(ram)),
            }
        })
        .collect();
    // Updated in place, so the chips keep their hover state.
    sync_rows(&state.chart_series, series);
}

/// How much heat an app is making: its share of the CPU and GPU load.
fn heat_score(app: &AppUsage) -> f32 {
    app.cpu + app.gpu * 0.8
}

/// 0 cool, 1 warm, 2 hot, for coloring a temperature.
fn temp_level(celsius: f32, hot_at: f32) -> i32 {
    if celsius >= hot_at {
        2
    } else if celsius >= hot_at - 15.0 {
        1
    } else {
        0
    }
}

fn ghz(mhz: u32) -> String {
    format!("{:.1} GHz", mhz as f32 / 1000.0)
}

/// "2 days 5 h", "3 h 10 min", "12 min".
fn duration_text(secs: u64) -> String {
    let (days, hours, minutes) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60);
    match (days, hours) {
        (0, 0) => format!("{minutes} min"),
        (0, h) => format!("{h} h {minutes} min"),
        (d, h) => format!("{d} day{} {h} h", if d == 1 { "" } else { "s" }),
    }
}

/// The Performance tab: hardware tiles, and which apps make the most heat.
fn render_performance_tab(tm: &TaskManager, state: &State) {
    let stats = &state.stats;
    let cpu_now = state.cpu_history.back().copied().unwrap_or(0.0);
    tm.set_cpu_tile_value(format!("{cpu_now:.0}%").into());
    tm.set_cpu_tile_detail(
        match (stats.cpu_mhz, stats.cpu_base_mhz) {
            (Some(now), Some(base)) => format!("{} · base {}", ghz(now), ghz(base)),
            (Some(now), None) => ghz(now),
            _ => "Speed not reported".to_string(),
        }
        .into(),
    );
    tm.set_cpu_temp(stats.cpu_temp.map_or(String::new(), |t| format!("{t:.0}°C")).into());
    tm.set_cpu_temp_level(stats.cpu_temp.map_or(0, |t| temp_level(t, 85.0)));

    tm.set_gpu_tile_value(format!("{:.0}%", stats.gpu_usage).into());
    tm.set_gpu_tile_detail(
        stats.gpu_fan_rpm.map_or("Fan speed not reported".to_string(), |rpm| format!("Fan {rpm} RPM")).into(),
    );
    tm.set_gpu_temp(stats.gpu_temp.map_or(String::new(), |t| format!("{t:.0}°C")).into());
    tm.set_gpu_temp_level(stats.gpu_temp.map_or(0, |t| temp_level(t, stats.gpu_hot_at.unwrap_or(85.0))));

    let snap = &state.snap;
    tm.set_memory_tile_value(format!("{:.1} GB", to_gb(snap.used)).into());
    tm.set_memory_tile_detail(format!("of {:.0} GB · {:.0}% in use", to_gb(snap.total), snap.used_ratio() * 100.0).into());

    match (stats.vram_used, stats.vram_total) {
        (Some(used), Some(total)) => {
            tm.set_vram_tile_value(format_size(used).into());
            tm.set_vram_tile_detail(format!("of {}", format_size(total)).into());
        }
        (Some(used), None) => {
            tm.set_vram_tile_value(format_size(used).into());
            tm.set_vram_tile_detail("in use".into());
        }
        _ => {
            tm.set_vram_tile_value("—".into());
            tm.set_vram_tile_detail("Not reported by this GPU".into());
        }
    }

    match (stats.disk_free, stats.disk_total) {
        (Some(free), Some(total)) => {
            tm.set_disk_tile_value(format!("{} free", format_size(free)).into());
            tm.set_disk_tile_detail(format!("of {} on the Windows drive", format_size(total)).into());
        }
        _ => {
            tm.set_disk_tile_value("—".into());
            tm.set_disk_tile_detail("Couldn't read the Windows drive".into());
        }
    }

    // Laptops: the battery. Desktops: how long Windows has been running.
    match stats.battery {
        Some(battery) => {
            tm.set_power_tile_title("Battery".into());
            tm.set_power_tile_value(format!("{}%", battery.percent).into());
            tm.set_power_tile_detail(
                match (battery.charging, battery.minutes_left) {
                    (true, _) => "Charging".to_string(),
                    (false, Some(minutes)) => format!("{} left · up {}", duration_text(minutes as u64 * 60), duration_text(stats.uptime_secs)),
                    (false, None) => format!("On battery · up {}", duration_text(stats.uptime_secs)),
                }
                .into(),
            );
        }
        None => {
            tm.set_power_tile_title("Running for".into());
            tm.set_power_tile_value(duration_text(stats.uptime_secs).into());
            tm.set_power_tile_detail("since Windows started".into());
        }
    }

    // What's heating the PC: apps by share of the CPU and GPU load.
    let mut hot: Vec<&AppUsage> = state.all_apps.iter().filter(|a| heat_score(a) > 0.05).collect();
    hot.sort_by(|a, b| heat_score(b).total_cmp(&heat_score(a)));
    let total: f32 = state.all_apps.iter().map(heat_score).sum::<f32>().max(0.01);
    let rows: Vec<HeatRow> = hot
        .iter()
        .take(5)
        .map(|app| {
            let share = heat_score(app) / total;
            let icon = state.icon(&app.name);
            HeatRow {
                name: app.name.as_str().into(),
                letter: initial(&app.name).into(),
                has_icon: icon.is_some(),
                icon: icon.unwrap_or_default(),
                share,
                percent: format!("{:.0}%", share * 100.0).into(),
                detail: format!("CPU {} · GPU {}", cpu_text(app.cpu), cpu_text(app.gpu)).into(),
            }
        })
        .collect();
    sync_rows(&state.heat_rows, rows);

    let warmest = [stats.cpu_temp, stats.gpu_temp].into_iter().flatten().reduce(f32::max);
    tm.set_heat_summary(
        match (hot.first(), warmest) {
            (Some(app), Some(t)) => format!(
                "{} is making the most heat right now ({:.0}% of the load). Warmest sensor: {t:.0}°C.",
                app.name,
                heat_score(app) / total * 100.0
            ),
            (Some(app), None) => format!("{} is making the most heat right now.", app.name),
            (None, _) => "Your PC is barely working right now.".to_string(),
        }
        .into(),
    );
}

/// Apps with their own slice in the RAM pie (one per app color).
const PIE_APPS: usize = 5;
/// Slices when a group is opened, and processes in the inner ring.
const PIE_GROUP_MAX: usize = 10;
const PIE_PROCESSES_MAX: usize = 8;
/// The pie's size, center and rings, in pixels (taskmanager.slint).
const PIE_CENTER: f32 = 130.0;
const PIE_OUTER: (f32, f32) = (80.0, 122.0);
const PIE_INNER: (f32, f32) = (60.0, 75.0);

fn slice_key(kind: &SliceKind) -> String {
    match kind {
        SliceKind::App(name) => format!("app:{name}"),
        SliceKind::OtherApps(_) => "other".into(),
        SliceKind::WindowsProcesses => "windows".into(),
        SliceKind::WindowsKernel => "kernel".into(),
        SliceKind::Compressed => "compressed".into(),
        SliceKind::Cache => "cache".into(),
        SliceKind::Free => "free".into(),
        SliceKind::More(_) => "more".into(),
    }
}

/// Index into `Palette.slices`: the app colors in order, then fixed ones.
fn slice_color(kind: &SliceKind, app_index: usize) -> i32 {
    match kind {
        SliceKind::App(_) => (app_index % PIE_APPS) as i32,
        SliceKind::OtherApps(_) | SliceKind::More(_) => 5,
        SliceKind::WindowsProcesses => 6,
        SliceKind::WindowsKernel => 7,
        SliceKind::Compressed => 8,
        SliceKind::Cache => 9,
        SliceKind::Free => 10,
    }
}

fn slice_label(kind: &SliceKind) -> String {
    match kind {
        SliceKind::App(name) => name.clone(),
        SliceKind::OtherApps(1) => "1 other app".into(),
        SliceKind::OtherApps(n) => format!("{n} other apps"),
        SliceKind::WindowsProcesses => "Windows processes".into(),
        SliceKind::WindowsKernel => "Windows and drivers".into(),
        SliceKind::Compressed => "Compressed".into(),
        SliceKind::Cache => "Cache (reusable)".into(),
        SliceKind::Free => "Free".into(),
        SliceKind::More(n) => format!("{n} more"),
    }
}

/// SVG path of a ring slice from `start` to `end` (fractions of a turn,
/// clockwise from the top), between radii `inner` and `outer`.
fn donut_slice(start: f64, end: f64, (inner, outer): (f32, f32)) -> String {
    // A whole ring can't be one arc: draw it as two halves.
    if end - start >= 0.9999 {
        return format!("{} {}", donut_slice(0.0, 0.5, (inner, outer)), donut_slice(0.5, 1.0, (inner, outer)));
    }
    // A hair of space between slices so neighbors read as separate.
    let gap = if end - start > 0.004 { 0.0015 } else { 0.0 };
    let (a0, a1) = ((start + gap) * std::f64::consts::TAU, (end - gap) * std::f64::consts::TAU);
    let c = PIE_CENTER as f64;
    let point = |r: f32, a: f64| (c + r as f64 * a.sin(), c - r as f64 * a.cos());
    let large = if a1 - a0 > std::f64::consts::PI { 1 } else { 0 };
    let (o0, o1, i1, i0) = (point(outer, a0), point(outer, a1), point(inner, a1), point(inner, a0));
    format!(
        "M {:.2} {:.2} A {outer} {outer} 0 {large} 1 {:.2} {:.2} L {:.2} {:.2} A {inner} {inner} 0 {large} 0 {:.2} {:.2} Z",
        o0.0, o0.1, o1.0, o1.1, i1.0, i1.1, i0.0, i0.1,
    )
}

fn percent_text(share: f64) -> String {
    if share < 0.005 { "<1%".into() } else { format!("{:.0}%", share * 100.0) }
}

/// The ring's slices as rows: `bytes` of each, laid around a full turn in
/// proportion to `whole`; `percent` is of all of RAM.
fn ring_rows(
    slices: &[(String, String, u64, i32, f32)],
    whole: u64,
    total: u64,
    selected: &str,
    radii: (f32, f32),
) -> Vec<MemorySlice> {
    let mut at = 0.0;
    slices
        .iter()
        .map(|(key, label, bytes, color, shade)| {
            let share = *bytes as f64 / whole.max(1) as f64;
            let mid = (at + share / 2.0) * std::f64::consts::TAU;
            let row = MemorySlice {
                key: key.as_str().into(),
                label: label.as_str().into(),
                size: format_size(*bytes).into(),
                percent: percent_text(*bytes as f64 / total.max(1) as f64).into(),
                color: *color,
                shade: *shade,
                commands: donut_slice(at, at + share, radii).into(),
                start: at as f32,
                end: (at + share) as f32,
                dx: mid.sin() as f32,
                dy: -mid.cos() as f32,
                selected: key == selected,
            };
            at += share;
            row
        })
        .collect()
}

/// Which slice is under the pointer: `ring` 1 is the outer ring, 2 the inner
/// one; `fraction` of a turn clockwise from the top. Returns its key, size
/// and label for the pie's center.
pub fn memory_hover(state: &State, ring: i32, fraction: f32) -> Option<(String, String, String)> {
    let rows = match ring {
        1 => &state.memory_slices,
        2 => &state.memory_processes,
        _ => return None,
    };
    rows.iter().find(|r| fraction >= r.start && fraction < r.end).map(|r| {
        (r.key.to_string(), r.size.to_string(), format!("{} · {}", r.label, r.percent))
    })
}

/// The Memory tab: every byte of RAM as a pie, and the selected slice.
fn render_memory_tab(tm: &TaskManager, state: &mut State) {
    let snap = state.snap.clone();
    let total = snap.total;
    let selected = tm.get_mem_selected().to_string();
    let drill = tm.get_mem_drill().to_string();
    let group = match drill.as_str() {
        "other" => Some(Group::OtherApps),
        "windows" => Some(Group::WindowsProcesses),
        _ => None,
    };
    let whole = breakdown::breakdown(&snap, &state.all_apps, PIE_APPS);
    let slices = match group {
        Some(group) => breakdown::inside(&snap, &state.all_apps, PIE_APPS, group, PIE_GROUP_MAX),
        None => whole.clone(),
    };
    // An opened group that has emptied out goes back to the whole pie.
    if group.is_some() && slices.is_empty() {
        tm.set_mem_drill("".into());
    }
    let ring_total: u64 = slices.iter().map(|s| s.bytes).sum();

    let mut app_index = 0;
    let outer: Vec<(String, String, u64, i32, f32)> = slices
        .iter()
        .map(|slice| {
            let color = slice_color(&slice.kind, app_index);
            if matches!(slice.kind, SliceKind::App(_)) {
                app_index += 1;
            }
            (slice_key(&slice.kind), slice_label(&slice.kind), slice.bytes, color, 1.0)
        })
        .collect();
    let outer_rows = ring_rows(&outer, ring_total, total, &selected, PIE_OUTER);
    sync_rows(&state.memory_slices, outer_rows);

    // The center: the group's size when one is open, else RAM in use.
    match group.and_then(|g| {
        whole.iter().find(|s| match g {
            Group::OtherApps => matches!(s.kind, SliceKind::OtherApps(_)),
            Group::WindowsProcesses => s.kind == SliceKind::WindowsProcesses,
        })
    }) {
        Some(slice) => {
            tm.set_mem_center_value(format_size(slice.bytes).into());
            tm.set_mem_center_detail(slice_label(&slice.kind).into());
            tm.set_mem_drill_title(format!("Inside {}", slice_label(&slice.kind).to_lowercase()).into());
        }
        None => {
            tm.set_mem_center_value(format!("{:.1} GB", to_gb(snap.used)).into());
            tm.set_mem_center_detail(format!("in use of {:.0} GB", to_gb(total)).into());
            tm.set_mem_drill_title("".into());
        }
    }
    let biggest = whole.iter().find(|s| matches!(s.kind, SliceKind::App(_)));
    tm.set_mem_summary(
        match biggest {
            Some(slice) => format!(
                "{} uses the most RAM: {}. Hover the pie for details, click a slice for what you can do.",
                slice_label(&slice.kind),
                format_size(slice.bytes)
            ),
            None => "Hover the pie for details, click a slice for what you can do.".to_string(),
        }
        .into(),
    );

    // The selected slice: what it is, how careful to be, what can be done.
    let picked = slices.iter().position(|s| slice_key(&s.kind) == selected);
    let Some(index) = picked else {
        if !selected.is_empty() {
            tm.set_mem_selected("".into());
        }
        sync_rows(&state.memory_processes, Vec::new());
        return;
    };
    let slice = &slices[index];
    let share = slice.bytes as f64 / total.max(1) as f64 * 100.0;
    tm.set_mem_title(format!("{} · {}", slice_label(&slice.kind), format_size(slice.bytes)).into());

    // The selected app's processes, as the inner ring.
    let mut processes = Vec::new();
    if let SliceKind::App(name) = &slice.kind {
        let mut list = state.source.processes(name);
        list.sort_by_key(|p| std::cmp::Reverse(p.bytes));
        let sum: u64 = list.iter().map(|p| p.bytes).sum();
        if list.len() > 1 && sum > 0 {
            let color = outer[index].3;
            let own = if list.len() > PIE_PROCESSES_MAX { PIE_PROCESSES_MAX - 1 } else { list.len() };
            // Scaled to the app's slice, so the rings agree.
            let scale = |b: u64| (b as u128 * slice.bytes as u128 / sum as u128) as u64;
            for (i, p) in list[..own].iter().enumerate() {
                let shade = 1.0 - 0.5 * i as f32 / own as f32;
                processes.push((format!("pid:{}", p.pid), format!("Process {}", p.pid), scale(p.bytes), color, shade));
            }
            if list.len() > own {
                let rest: u64 = list[own..].iter().map(|p| scale(p.bytes)).sum();
                processes.push(("pid:more".into(), format!("{} more processes", list.len() - own), rest, color, 0.35));
            }
        }
    }
    let process_total: u64 = processes.iter().map(|p| p.2).sum();
    sync_rows(&state.memory_processes, ring_rows(&processes, process_total, total, "", PIE_INNER));

    let (explain, caution, level, action) = match &slice.kind {
        SliceKind::App(name) => {
            let app = state.all_apps.iter().find(|a| &a.name == name);
            let count = app.map_or(0, |a| a.processes);
            let explain = format!(
                "{share:.1}% of your RAM, across {count} process{}{}. Ending it gives this memory back right away.",
                if count == 1 { "" } else { "es" },
                if processes.is_empty() { "" } else { " (the inner ring)" },
            );
            match app.map(breakdown::caution) {
                Some(Caution::Blocked(why)) => (explain, why.to_string(), 2, String::new()),
                Some(Caution::RestartOnly(why)) => (explain, why.to_string(), 1, format!("Restart {name}")),
                Some(Caution::Warn(why)) => (explain, why.to_string(), 1, format!("End {name}")),
                _ => (explain, "Anything unsaved in it is lost.".to_string(), 0, format!("End {name}")),
            }
        }
        SliceKind::OtherApps(_) => (
            "Apps too small for their own slice. Open it to see each one and how much it uses.".into(),
            String::new(),
            0,
            "Show these apps".into(),
        ),
        SliceKind::More(_) => (
            "The smallest ones, together. Each is in the Apps tab, where you can see and end it.".into(),
            String::new(),
            0,
            "See them in Apps".into(),
        ),
        SliceKind::WindowsProcesses => (
            "Windows' own background programs: services, the desktop, search and security. Open it to see each one."
                .into(),
            "These keep Windows running. Ending them can crash the PC, so RAM Optimizer won't.".into(),
            2,
            "Show what's inside".into(),
        ),
        SliceKind::WindowsKernel => (
            "Memory no single app owns: the Windows kernel, hardware drivers, and memory apps share.".into(),
            "Windows manages this itself and gives it back when apps close.".into(),
            2,
            String::new(),
        ),
        SliceKind::Compressed => (
            "Memory Windows squeezed to make room, instead of writing it to the slower disk. That's a good thing.".into(),
            String::new(),
            0,
            String::new(),
        ),
        SliceKind::Cache => (
            "Files Windows kept in case they're needed again. Apps get this memory back instantly, so it's as good as free.".into(),
            "Clearing it doesn't speed anything up: files load from disk again, so apps may feel slower for a bit. Needs admin mode.".into(),
            1,
            "Clear the cache".into(),
        ),
        SliceKind::Free => (
            "Not used for anything yet. Windows hands it out the moment an app asks.".into(),
            String::new(),
            0,
            String::new(),
        ),
    };
    tm.set_mem_explain(explain.into());
    tm.set_mem_caution(caution.into());
    tm.set_mem_caution_level(level);
    tm.set_mem_action(action.into());
}

fn render_startup_tab(tm: &TaskManager, state: &State) {
    // Alphabetical, so a row stays put when you switch it.
    let mut entries: Vec<_> = state.startup.iter().collect();
    entries.sort_by_key(|e| e.name.to_lowercase());
    let items: Vec<StartupItem> = entries
        .into_iter()
        .map(|entry| {
            let app_name = entry.app.clone().unwrap_or_else(|| entry.name.clone());
            let running = state.apps.iter().find(|a| a.name == app_name || a.name.eq_ignore_ascii_case(&entry.name));
            let icon = running.and_then(|a| state.icon(&a.name));
            StartupItem {
                id: entry.id.as_str().into(),
                name: entry.name.as_str().into(),
                letter: initial(&entry.name).into(),
                has_icon: icon.is_some(),
                icon: icon.unwrap_or_default(),
                location: entry.location.as_str().into(),
                detail: running.map_or("not running".to_string(), |a| format!("using {} now", format_size(a.bytes))).into(),
                enabled: entry.enabled,
            }
        })
        .collect();
    sync_rows(&state.startup_items, items);
    let on = state.startup.iter().filter(|e| e.enabled).count();
    tm.set_startup_summary(
        format!(
            "{on} of {} apps open by themselves when Windows starts. Fewer means a faster start.",
            state.startup.len()
        )
        .into(),
    );
}

fn render_unlock_tab(tm: &TaskManager, state: &State) {
    let rows: Vec<LockerRow> = state
        .lockers
        .iter()
        .map(|locker| {
            let icon = state.icon(&locker.app);
            LockerRow {
                pid: locker.pid as i32,
                restart: locker.restart,
                system: locker.system,
                name: locker.app.as_str().into(),
                letter: initial(&locker.app).into(),
                has_icon: icon.is_some(),
                icon: icon.unwrap_or_default(),
            }
        })
        .collect();
    sync_rows(&state.locker_rows, rows);
    tm.set_unlock_message(state.unlock_message.as_str().into());
}

fn cpu_text(cpu: f32) -> String {
    match cpu {
        c if c < 0.1 => "0%".to_string(),
        c if c < 10.0 => format!("{c:.1}%"),
        c => format!("{c:.0}%"),
    }
}

fn render_history(ui: &AppWindow, state: &State) {
    let (values, capacity, caption, minutes) = match ui.get_history_range() {
        1 => (state.long.averages(60), 60, "Last hour", 60),
        2 => {
            let day: Vec<f32> = state
                .long
                .averages(MINUTES_PER_DAY)
                .chunks(DAY_BUCKET)
                .map(|chunk| chunk.iter().sum::<f32>() / chunk.len() as f32)
                .collect();
            (day, MINUTES_PER_DAY / DAY_BUCKET, "Last 24 hours", MINUTES_PER_DAY)
        }
        _ => (state.recent.iter().copied().collect(), RECENT_LEN, "Last 60 seconds", 0),
    };

    let filling = values.len() < capacity && minutes > 0;
    ui.set_history_caption(if filling { format!("{caption} · filling in") } else { caption.to_string() }.into());

    match sparkline(&values, capacity) {
        Some((line, area)) => {
            ui.set_history_line(line.into());
            ui.set_history_area(area.into());
        }
        None => {
            ui.set_history_line("M 0 44 L 320 44".into());
            ui.set_history_area("M 0 44 L 320 44 L 320 48 L 0 48 Z".into());
        }
    }

    let peak = if minutes == 0 {
        values.iter().copied().reduce(f32::max).map(|ratio| Peak {
            ratio,
            minutes_ago: 0,
            top_app: None,
        })
    } else {
        state.long.peak(minutes)
    };
    ui.set_history_peak(peak.as_ref().map_or(String::new(), |p| format!("peak {:.0}%", p.ratio * 100.0)).into());

    let detail = match &peak {
        Some(peak) if minutes > 0 => {
            let biggest = peak
                .top_app
                .as_ref()
                .map(|(name, bytes)| format!("\nBiggest app then: {name} ({})", format_size(*bytes)))
                .unwrap_or_default();
            format!("Highest was {:.0}% {}{biggest}", peak.ratio * 100.0, minutes_ago(peak.minutes_ago))
        }
        None if minutes > 0 => "Keep the app running to build up history.\nIt keeps the last 24 hours.".into(),
        _ => String::new(),
    };
    ui.set_history_detail(detail.into());
}

fn render_settings(ui: &AppWindow, state: &mut State) {
    // Close-when-gaming choices: the picked apps first, then other big apps.
    let picked = &state.settings.close_when_gaming;
    let mut gaming: Vec<GamingRow> = picked
        .iter()
        .map(|name| GamingRow { name: name.as_str().into(), checked: true })
        .collect();
    for app in &state.apps {
        if gaming.len() >= GAMING_CHOICES.max(picked.len()) {
            break;
        }
        if !picked.contains(&app.name) {
            gaming.push(GamingRow { name: app.name.as_str().into(), checked: false });
        }
    }
    sync_rows(&state.gaming_rows, gaming);

    let startup = state
        .startup
        .iter()
        .map(|entry| {
            let running = entry
                .app
                .as_ref()
                .and_then(|app| state.apps.iter().find(|a| &a.name == app))
                .or_else(|| state.apps.iter().find(|a| a.name.eq_ignore_ascii_case(&entry.name)));
            let detail = match (entry.enabled, running) {
                (_, Some(app)) => format!("Using {} now", format_size(app.bytes)),
                (true, None) => "Not running right now".to_string(),
                (false, None) => "Off".to_string(),
            };
            StartupRow {
                id: entry.id.as_str().into(),
                name: entry.name.as_str().into(),
                letter: initial(&entry.name).into(),
                detail: detail.into(),
                enabled: entry.enabled,
            }
        })
        .collect();
    sync_rows(&state.startup_rows, startup);
    ui.set_startup_note(
        if state.startup.is_empty() {
            "No startup apps found."
        } else {
            "Turning one off doesn't uninstall it. It just won't launch when Windows starts."
        }
        .into(),
    );

    let findings: Vec<FindingRow> = state
        .findings
        .iter()
        .map(|f| FindingRow {
            level: match f.level {
                Level::Good => 0,
                Level::Info => 1,
                Level::Warning => 2,
            },
            title: f.title.as_str().into(),
            detail: f.detail.as_str().into(),
            action: f.action.as_ref().map_or("", |a| a.label()).into(),
            action_id: f.action.as_ref().map(|a| a.id()).unwrap_or_default().into(),
        })
        .collect();
    let warnings = state.findings.iter().filter(|f| f.level == Level::Warning).count();
    if !state.findings.is_empty() {
        ui.set_checkup_summary(
            match warnings {
                0 => "Everything looks good.".to_string(),
                1 => "1 thing worth fixing.".to_string(),
                n => format!("{n} things worth fixing."),
            }
            .into(),
        );
    }
    sync_rows(&state.finding_rows, findings);
    ui.set_checkup_running(state.checkup_running());
    ui.set_fixable_count(state.fixable().len() as i32);
}

/// Explains what auto-clear will do next; `true` means the setting needs attention.
fn auto_note(auto: &AutoClear, used_ratio: f32) -> (String, bool) {
    let percent = used_ratio * 100.0;
    if !auto.enabled {
        return ("Off. Turn it on to free idle apps automatically.".into(), false);
    }
    let short = auto.cooldown < SHORT_INTERVAL;
    if used_ratio >= auto.threshold {
        let tip = if short { "A longer gap is easier on your PC." } else { "Raise the limit if apps feel slow." };
        return (
            format!("RAM is at {percent:.0}%, so this runs every {}. {tip}", every(auto.cooldown)),
            true,
        );
    }
    let tip = if short { " Short gaps can make idle apps slow to wake." } else { "" };
    match auto.last_run() {
        Some((at, freed)) => (
            format!("Last run {} ago, freed {}.{tip}", ago(at.elapsed()), format_size(freed)),
            false,
        ),
        None => (format!("Waiting. RAM is at {percent:.0}%.{tip}"), false),
    }
}

/// "15 sec" or "5 min".
fn every(gap: Duration) -> String {
    match gap.as_secs() {
        s if s < 60 => format!("{s} sec"),
        s => format!("{} min", s / 60),
    }
}

fn ago(elapsed: Duration) -> String {
    match elapsed.as_secs() {
        s if s < 60 => format!("{s}s"),
        s => format!("{} min", s / 60),
    }
}

fn minutes_ago(minutes: usize) -> String {
    match minutes {
        0 => "in the last minute".to_string(),
        m if m < 60 => format!("{m} min ago"),
        m => format!("{} h {} min ago", m / 60, m % 60),
    }
}

/// Bytes as tenths of a GB, rounded to the nearest half GB (at least 0.5).
fn half_gb_steps(bytes: u64) -> i32 {
    let halves = (bytes as f64 / GIB as f64 * 2.0).round().max(1.0);
    (halves * 5.0) as i32
}

/// "2 GB" or "2.5 GB".
pub fn short_gb(bytes: u64) -> String {
    let gb = to_gb(bytes);
    if (gb - gb.round()).abs() < 0.05 {
        format!("{:.0} GB", gb)
    } else {
        format!("{gb:.1} GB")
    }
}

fn initial(name: &str) -> String {
    name.chars().take(1).flat_map(char::to_uppercase).collect()
}

/// Updates rows in place so list items aren't rebuilt (and lose hover or
/// press state) on every refresh.
fn sync_rows<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    if model.row_count() != rows.len() {
        model.set_vec(rows);
        return;
    }
    for (i, row) in rows.into_iter().enumerate() {
        if model.row_data(i).as_ref() != Some(&row) {
            model.set_row_data(i, row);
        }
    }
}

/// SVG path data for a history line and the shaded area under it. Values
/// fill from the right, so the newest is always at the right edge.
fn sparkline(values: &[f32], capacity: usize) -> Option<(String, String)> {
    if values.len() < 2 {
        return None;
    }
    let peak = values.iter().copied().reduce(f32::max)?;
    let low = values.iter().copied().reduce(f32::min)?;
    // Show at least a 10-point band so small wiggles don't look dramatic.
    let mid = (low + peak) / 2.0;
    let half = ((peak - low) / 2.0).max(0.05);
    let (lo, hi) = (mid - half, mid + half);

    let capacity = capacity.max(values.len());
    let step = SPARK_W / (capacity - 1) as f32;
    let offset = capacity - values.len();
    let mut line = String::new();
    for (i, value) in values.iter().enumerate() {
        let x = (offset + i) as f32 * step;
        let y = 4.0 + (1.0 - (value - lo) / (hi - lo)) * (SPARK_H - 8.0);
        let _ = write!(line, "{} {x:.1} {y:.1} ", if i == 0 { "M" } else { "L" });
    }
    let first_x = offset as f32 * step;
    let area = format!("{line}L {SPARK_W} {SPARK_H} L {first_x:.1} {SPARK_H} Z");
    Some((line, area))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charts_fill_from_the_right_on_the_plot() {
        let (line, area) = chart_paths(&[0.0, 50.0, 100.0], 5, 100.0, (40.0, 10.0));
        // A span of 5 samples, 10 px apart; a newer series of 3 starts at x = 20.
        assert_eq!(line.trim(), "M 20.0 10.0 L 30.0 6.0 L 40.0 2.0");
        assert!(area.ends_with("L 40 10 L 20.0 10 Z"), "{area}");
        // A span as long as the data fills the whole width.
        assert!(chart_paths(&[0.0, 50.0, 100.0], 3, 100.0, (40.0, 10.0)).0.starts_with("M 0.0 10.0"));
        assert_eq!(chart_paths(&[1.0], 5, 100.0, (40.0, 10.0)).0, "", "one value draws nothing");
    }

    #[test]
    fn sections_put_apps_before_background() {
        let row = |name: &str| TaskRow { name: name.into(), ..Default::default() };
        let section = |n: &str| match n {
            "Chrome" => Section::Apps,
            "Service Host" => Section::Windows,
            _ => Section::Background,
        };
        let rows = with_sections(vec![row("Service Host"), row("Steam"), row("Chrome"), row("Spotify")], section);
        let titles: Vec<String> = rows.iter().map(|r| if r.header.is_empty() { r.name.to_string() } else { r.header.to_string() }).collect();
        assert_eq!(
            titles,
            ["Apps (1)", "Chrome", "Background processes (2)", "Steam", "Spotify", "Windows processes (1)", "Service Host"]
        );
    }

    #[test]
    fn power_usage_follows_task_manager_scale() {
        let app = |cpu: f32, gpu: f32, disk: u64| AppUsage { cpu, gpu, disk_per_sec: disk, ..Default::default() };
        assert_eq!(power_text(&app(0.2, 0.0, 0)), "Very low");
        assert_eq!(power_text(&app(3.0, 0.0, 0)), "Low");
        assert_eq!(power_text(&app(5.0, 10.0, 0)), "Moderate");
        assert_eq!(power_text(&app(40.0, 0.0, 0)), "Very high");
    }

    #[test]
    fn uptime_reads_naturally() {
        assert_eq!(uptime_text(0), "");
        assert_eq!(uptime_text(30), "just started");
        assert_eq!(uptime_text(185 * 60), "running 3 h");
        assert_eq!(uptime_text(3 * 86_400), "running 3 days");
    }

    #[test]
    fn temperatures_get_a_level() {
        assert_eq!(temp_level(50.0, 85.0), 0);
        assert_eq!(temp_level(72.0, 85.0), 1);
        assert_eq!(temp_level(90.0, 85.0), 2);
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(duration_text(12 * 60), "12 min");
        assert_eq!(duration_text(3 * 3600 + 10 * 60), "3 h 10 min");
        assert_eq!(duration_text(86_400 + 5 * 3600), "1 day 5 h");
        assert_eq!(duration_text(2 * 86_400), "2 days 0 h");
    }

    #[test]
    fn chart_points_average_and_line_up_on_the_newest() {
        let values: VecDeque<f32> = (1..=10).map(|v| v as f32).collect();
        // Buckets of 4 from the newest: [7..10], [3..6], [1, 2].
        assert_eq!(chart_points(&values, 10, 4, 1.0), vec![1.5, 4.5, 8.5]);
        // Shorter history is padded with zeros on the left.
        assert_eq!(chart_points(&values, 12, 1, 10.0)[..3], [0.0, 0.0, 0.1]);
        assert_eq!(chart_points(&values, 3, 1, 10.0), vec![0.8, 0.9, 1.0]);
    }

    #[test]
    fn hover_finds_the_slice_drawn_there() {
        let mut state = State::new(Box::new(ram_core::mock::MockSource::new()), ram_core::settings::Settings::default());
        state.poll(false);
        let slices = breakdown::breakdown(&state.snap, &state.all_apps, PIE_APPS);
        let rows: Vec<(String, String, u64, i32, f32)> =
            slices.iter().map(|s| (slice_key(&s.kind), slice_label(&s.kind), s.bytes, 0, 1.0)).collect();
        sync_rows(&state.memory_slices, ring_rows(&rows, state.snap.total, state.snap.total, "", PIE_OUTER));
        // The biggest app is drawn first, from the top; free memory is last.
        assert_eq!(memory_hover(&state, 1, 0.001).map(|h| h.0).as_deref(), Some("app:Chrome"));
        assert_eq!(memory_hover(&state, 1, 0.9999).map(|h| h.0).as_deref(), Some("free"));
        assert_eq!(memory_hover(&state, 0, 0.5), None, "outside the rings");
        for step in 0..100 {
            assert!(memory_hover(&state, 1, step as f32 / 100.0).is_some(), "no gaps at {step}%");
        }
    }

    #[test]
    fn donut_slices_are_well_formed() {
        let quarter = donut_slice(0.0, 0.25, PIE_OUTER);
        assert!(quarter.starts_with("M ") && quarter.ends_with(" Z"));
        assert!(quarter.contains(" 0 0 1 "), "a quarter is a small arc: {quarter}");
        assert!(donut_slice(0.0, 0.75, PIE_OUTER).contains(" 0 1 1 "), "three quarters is a large arc");
        // A whole ring is drawn as two halves, so it still renders.
        assert_eq!(donut_slice(0.0, 1.0, PIE_OUTER).matches('M').count(), 2);
    }

    #[test]
    fn disk_text_is_short() {
        assert_eq!(disk_text(500), "0");
        assert_eq!(disk_text(300 * 1024), "300 KB/s");
        assert_eq!(disk_text(3 * MIB / 2), "1.5 MB/s");
    }

    #[test]
    fn cpu_text_is_short() {
        assert_eq!(cpu_text(0.04), "0%");
        assert_eq!(cpu_text(4.26), "4.3%");
        assert_eq!(cpu_text(42.6), "43%");
    }
}
