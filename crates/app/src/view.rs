//! Copies the state into the window's properties and lists.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use ram_core::auto::{AutoClear, SHORT_INTERVAL};
use ram_core::checkup::Level;
use ram_core::closing::CloseState;
use ram_core::history::{Peak, MINUTES_PER_DAY};
use ram_core::{format_size, to_gb, AppUsage, Pressure, Priority, GIB, MIB};
use slint::{ComponentHandle, Model, VecModel};

use crate::state::{State, CHART_LEN, RECENT_LEN, RESORT_EVERY};
use crate::{
    AppRow, AppWindow, FindingRow, GamingRow, LockerRow, ProcessRow, StartupItem, StartupRow, TaskManager, TaskRow,
};

/// Sustained growth above this shows a "+X MB/min" chip.
const GROWTH_CHIP_PER_MIN: f64 = 20.0 * MIB as f64;
/// Sparkline drawing area; matches the Path size in widgets.slint.
const SPARK_W: f32 = 320.0;
const SPARK_H: f32 = 48.0;
/// Plot area of the task manager's `LiveChart`s, in pixels; the paths are
/// drawn on exactly this size (taskmanager.slint).
const CHART: (f32, f32) = (414.0, 40.0);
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
            // Suggest three quarters of what it uses now.
            let start = limit.map_or(half_gb_steps(app.bytes * 3 / 4), half_gb_steps);
            let end = half_gb_steps(app.bytes.max(limit.unwrap_or(0)) * 2)
                .max(40)
                .min(half_gb_steps(state.snap.total).max(5));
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
    let windowed = state.apps.iter().filter(|a| a.has_window).count();
    tm.set_count_text(
        format!(
            "{windowed} apps and {} background processes. Click one for details.",
            state.apps.len() - windowed
        )
        .into(),
    );
    let hung = state.apps.iter().find(|a| a.not_responding).map(|a| a.name.clone()).unwrap_or_default();
    tm.set_hung_app(hung.into());
    tm.set_status(state.current_status().into());
    render_startup_tab(&tm, state);
    render_unlock_tab(&tm, state);

    // Order: re-sorted when the sort or search changes, or every few
    // seconds, so rows don't jump around while you read them.
    let (column, descending) = (tm.get_sort_column(), tm.get_sort_desc());
    let filter = tm.get_filter().to_lowercase();
    let listed = state.listed_apps();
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
                3 => a.disk_per_sec.cmp(&b.disk_per_sec),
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
            } else if app.not_responding {
                ("not responding".to_string(), true)
            } else if app.paused {
                ("paused".to_string(), false)
            } else if let Some(growth) = growth {
                (growth, true)
            } else if app.foreground {
                ("in use".to_string(), false)
            } else if let Some(minutes) = app.idle_minutes {
                (format!("idle {minutes}m"), false)
            } else {
                ("open".to_string(), false)
            };
            let icon = state.icon(&app.name);
            TaskRow {
                header: Default::default(),
                name: app.name.as_str().into(),
                letter: initial(&app.name).into(),
                has_icon: icon.is_some(),
                icon: icon.unwrap_or_default(),
                ram: format_size(app.bytes).into(),
                cpu: cpu_text(app.cpu).into(),
                disk: disk_text(app.disk_per_sec).into(),
                status: status.into(),
                status_warn: warn,
                startup: starts_with_windows(state, &app.name),
                gone,
                closing,
            }
        })
        .collect();
    let rows = with_sections(rows, |name| listed.iter().any(|(a, _)| a.name == name && a.has_window));
    state.task_order = order;
    if sorted_now {
        state.task_sorted = Some((now, column, descending, filter));
    }
    sync_rows(&state.task_rows, rows);

    // The selected app's processes.
    let selected_app = state.apps.iter().find(|a| a.name == selected).cloned();
    match selected_app {
        Some(app) => {
            tm.set_selected_detail(match app.processes {
                1 => "1 process".to_string(),
                n => format!("{n} processes"),
            }.into());
            tm.set_selected_ram(format_size(app.bytes).into());
            tm.set_selected_cpu(cpu_text(app.cpu).into());
            tm.set_selected_disk(disk_text(app.disk_per_sec).into());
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
            tm.set_selected_activity(format!("{state_word}{online}").into());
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
            tm.set_selected_paused(false);
            tm.set_selected_priority(1);
            tm.set_selected_detail(if selected.is_empty() { "" } else { "Not running" }.into());
            sync_rows(&state.process_rows, Vec::new());
        }
    }
}

/// Apps with a window first, then background processes, each under a title.
fn with_sections(rows: Vec<TaskRow>, has_window: impl Fn(&str) -> bool) -> Vec<TaskRow> {
    let (apps, background): (Vec<TaskRow>, Vec<TaskRow>) = rows.into_iter().partition(|r| has_window(&r.name));
    let section = |title: &str, rows: Vec<TaskRow>| -> Vec<TaskRow> {
        if rows.is_empty() {
            return rows;
        }
        let header = TaskRow { header: format!("{title} ({})", rows.len()).into(), ..Default::default() };
        std::iter::once(header).chain(rows).collect()
    };
    let mut all = section("Apps", apps);
    all.extend(section("Background processes", background));
    all
}

/// The CPU and memory charts, with the selected app's part drawn on top.
fn render_charts(tm: &TaskManager, state: &State, selected: &str) {
    // The charts fill their width from the start and cover up to CHART_LEN
    // seconds; the caption says how long.
    let span = state.cpu_history.len().clamp(2, CHART_LEN);
    let cpu: Vec<f32> = state.cpu_history.iter().copied().collect();
    let (line, area) = chart_paths(&cpu, span, 100.0, CHART);
    tm.set_cpu_line(line.into());
    tm.set_cpu_area(area.into());
    tm.set_cpu_value(cpu.last().map_or("…".to_string(), |&v| format!("{v:.0}%")).into());

    let total = state.snap.total as f32;
    let ram: Vec<f32> = state.ram_history.iter().map(|&b| b as f32).collect();
    let (line, area) = chart_paths(&ram, span, total, CHART);
    tm.set_ram_line(line.into());
    tm.set_ram_area(area.into());
    tm.set_ram_value(format!("{:.1} GB of {:.0} GB", to_gb(state.snap.used), to_gb(state.snap.total)).into());
    tm.set_ram_scale(format!("{:.0} GB", to_gb(state.snap.total)).into());

    let cpu_overlay = state.app_cpu_history.get(selected).map(|h| h.iter().copied().collect::<Vec<f32>>());
    tm.set_cpu_overlay(cpu_overlay.map_or(String::new(), |v| chart_paths(&v, span, 100.0, CHART).1).into());
    let ram_overlay = state.app_history.get(selected).map(|h| h.iter().map(|&b| b as f32).collect::<Vec<f32>>());
    tm.set_ram_overlay(ram_overlay.map_or(String::new(), |v| chart_paths(&v, span, total, CHART).1).into());

    // One sample a second.
    tm.set_chart_span(span_text(state.cpu_history.len() as u64).into());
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
    use ram_core::mock::MockSource;
    use ram_core::settings::Settings;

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
        let rows = with_sections(vec![row("Steam"), row("Chrome"), row("Spotify")], |n| n == "Chrome");
        let titles: Vec<String> = rows.iter().map(|r| if r.header.is_empty() { r.name.to_string() } else { r.header.to_string() }).collect();
        assert_eq!(titles, ["Apps (1)", "Chrome", "Background processes (2)", "Steam", "Spotify"]);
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
