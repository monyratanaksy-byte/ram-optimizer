# Task manager rework and lag fix: design

## Why

Other AIs told the owner RAM Optimizer makes their PC lag, and they were
partly right. The Apps list also wasn't useful as a task manager: apps
flickered in and out, rows jumped around, Close didn't close tray apps,
startup toggles sometimes didn't stick, and there was no way to find what
keeps a file from being deleted.

## Goals

- Stop the app from causing lag by default, without removing any feature.
- A task manager people would actually use. Research pointed to what people
  reach for in Process Explorer, System Informer and PowerToys File Locksmith:
  apps with their processes, quick startup control, and "what's using this
  file?".
- Feel like one app: no second window, smooth motion.

## Non-goals

- Task Scheduler startup entries (they need COM or `schtasks` plus admin, and
  can't be tested from the Mac). This is a separate follow-up.
- A full process tree like Process Explorer. Apps are grouped with their
  processes, which is what most people need.

## Approaches considered

- **Lag:** A (picked by the owner, "don't remove anything"): keep every
  feature and make the defaults safe. B (rejected): remove trimming.
- **Task manager placement:**
  - A separate OS window (tried and rejected): two windows that follow each
    other lag and don't read as one app.
  - Picked: one see-through window holding two cards.

## Design

1. **Lag.** Auto-clear is off for new installs; saved settings are kept. The
   Windows scan caches each process's session instead of asking every second.
2. **Apps.** Each app gets its own icon (from its exe), RAM, CPU %, process
   count and status. A listed app stays until it drops under 15 MB, and rows
   re-sort only every 5 seconds. An app that exits stays dimmed for 5 seconds
   in the same spot. End kills all of an app's processes, after a confirm.
3. **Charts.** The stacked per-app graph was replaced: its bands were flat
   stripes, because app RAM barely moves. The task manager now shows live
   CPU and memory charts (one sample a second, up to 2 minutes) with the
   selected app's share drawn over them. They fill their width from the
   first seconds on.
4. **Task manager card** (⤢ in Top apps, or click any app row), 940 px wide,
   with the same red, yellow and green window buttons as the main card. The
   selected app's details are a third card under the main card, filling the
   space the cut-out panel leaves, bottoms level with the task manager.
   Features were picked from what people use in System Informer, Process
   Lasso and Process Explorer, and what they say Windows Task Manager lacks.
   - **Apps tab:**
     - A full-height list on the left, split into Apps (with a window) and
       Background processes. Columns: RAM, CPU and disk per second, plus one
       status chip (not responding, paused, growing, idle...).
     - The two charts run across the top. The details card (under the main
       card) shows the selected app:
       network connections, disk, path, priority (Low, Normal, High), Pause
       or Resume, End, Open location, Look it up, and its processes, each with
       End.
     - A banner flags apps that stopped responding, with End.
     - Search, and New task (Windows' Run box).
   - **Startup:** every startup entry with a switch, where it comes from,
     and its RAM now. Switching reads the setting back; Microsoft Store apps
     are included.
   - **Unlock a file:** a path, file picker or folder picker. The search runs
     in the background with the Restart Manager and lists the holders with
     End (Restart for File Explorer) and End all. An optional Explorer
     right-click entry opens just this card.
   - **Windows calls:** IsHungAppWindow, NtSuspendProcess/NtResumeProcess,
     SetPriorityClass (below/above normal), GetProcessIoCounters,
     GetExtendedTcpTable, GetSystemTimes and ShellExecute. Paused apps and
     changed priorities are restored when RAM Optimizer exits.
5. **Motion: a container transform** (Material), tuned with Apple's
   fluid-interface rules:
   - **Cut:** the Top apps panel becomes its own card (corners, shadow) while
     the main card closes up above it, leaving a gap.
   - **Morph:** the piece follows an arc (sideways first, then up) into the
     task manager's place. Old contents fade out over the first 30%; new ones
     fade in from 25% to 75%.
   - **Close:** plays backwards, and the piece slots back into the card.
   - Everything runs on one critically damped spring, Slint's `spring(0)`,
     so it's interruptible.
   - Card shadows are stacked translucent layers, not a blur. A blurred
     shadow is re-rendered at every size, and that held the animation at
     28-39 fps; with layers it measured 56-59 fps.
   - The contents are laid out once at their final size and revealed by the
     growing card, never re-laid-out per frame.
   - The window resizes only before opening and after closing. When there
     isn't room on the right, the window slides left first.

## Left to the builder

Exact spacing within the app-ui-design skill rules.
