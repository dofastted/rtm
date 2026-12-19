# Changelog

## Unreleased

Added
- **GPU device** column on the **Processes** and **Details** pages, showing which GPU each process is running on (right-click a column header to switch it on).
- **GPU 0**, **GPU 1**, … and **GPU 0 memory**, **GPU 1 memory**, … columns on the **Processes** page, splitting GPU usage and memory by GPU on PCs with several.

## 0.7.1

Fixed
- Fixed **Restart as administrator** keeping the existing non-elevated instance alive in the system tray when `Close to tray` is enabled (`Action::RestartElevated` now marks the app as quitting cleanly and widens single-instance handoff to 8 s so the elevated process always takes over).
- Fixed mixed-DPI multi-monitor freezes, `Win+Shift+Arrow` straddling the monitor seam, and `egui-wgpu` staging buffer panics when dragging across displays with different scaling factors (e.g. 4K + 1080p) by subclassing the root Win32 window to honor Windows' `WM_DPICHANGED` suggested rect, block re-entrant DPI loops, and clamp runaway swapchain dimensions.
- Aligned total **CPU** and **Disk** percentages with Windows Task Manager: CPU usage now reads PDH `% Processor Utility` / `% Privileged Utility` (decoupled from GPU monitoring, with seamless `NtQuerySystemInformation` fallback) so Turbo Boost and dynamic clock scaling match Task Manager, and overall Disk percentage averages all physical disks with performance counters consistently across the Processes header, navigation rail, and taskbar meter.
- Bundled the UTF-8 BOM Simplified Chinese translation (`ChineseSimplified.isl`) in the Inno Setup installer and added UTF-8 BOM to `rtm.iss` so Simplified Chinese is always available alongside English and Japanese during installation.

## 0.7.0

Added
- Customizable columns on the **Processes** page (14 available columns including PID, GPU memory, Threads, Handles, User name, Publisher, and Command line) with persistent column choices and right-click header menus (sort ascending/descending, hide column, select columns, reset default columns) on both Processes and Details.
- **Hold sort order on hover** (enabled by default, toggleable in Settings) and **Ctrl-hold live freeze** (`Frozen (Ctrl)` / `Sort paused` status indicators), plus a status-bar **Pause / Resume** toggle with **Refresh now** and a top-bar **Pin (Always on top)** toggle button.
- **Hide system processes** toggle on the Processes page (shows the hidden count while keeping header totals system-wide).
- **Export CSV…** on both Processes and Details pages using the native Windows Save As dialog, emitting UTF-8 BOM, RFC-4180 quoting, and spreadsheet formula-injection protection.
- **Restart Explorer** action in the context menu for `explorer.exe`, gracefully signaling the desktop shell to exit before forcing termination and avoiding duplicate Explorer windows.
- Expanded keyboard shortcuts and copy actions: `Ctrl+C` (copy selected name), `Ctrl+Shift+C` (copy full row details), `Ctrl+Tab` / `Ctrl+Shift+Tab` (next/previous page), `/` and direct type-to-filter on Processes, `Shift+Delete` (end selected task without confirmation), and right-click copy column value / row details.
- **Hardware acceleration** toggle and active **Graphics renderer** readout in Settings, plus a `--software` CLI flag to start in software (WARP) rendering mode.

Fixed
- Hardened Windows startup compatibility across Windows 10 (including 1507–1703 / LTSC 2016), Windows Server, Sandbox, VMs/RDP, DX11-only GPUs, and hybrid laptops: statically linked `libcmt.lib` + `libvcruntime.lib` (eliminating `VCRUNTIME140.dll` / `0xC0000135` startup errors), enforced `/DEPENDENTLOADFLAG:0x800` (`LOAD_LIBRARY_SEARCH_SYSTEM32`), declared Windows 8/8.1/10/11 support in the embedded manifest, and added a PE compatibility verification gate (`verify-compat.ps1`) to Windows packaging.
- Dynamically resolved OS-version-gated `kernel32.dll` imports (`IsWow64Process2` with `IsWow64Process` + `GetNativeSystemInfo` fallback, `GetProcessInformation`, `SetProcessInformation`) to prevent `0xC0000139` entry-point failures on older Windows 10 builds, and added `WINHTTP_ACCESS_TYPE_DEFAULT_PROXY` fallback in the self-updater.
- Added resilient multi-backend graphics initialization (DX12 with inbox FXC → DX12 WARP software fallback → Vulkan HW/SW → OpenGL) with clamped adapter limits, surface-compatibility probing, and startup diagnostics written to `%APPDATA%\RustTaskManager\startup.log`.
- Fixed cross-elevation single-instance detection (`CreateMutexExW` with `SYNCHRONIZATION_SYNCHRONIZE` and `WAIT_ABANDONED` handling) so launching as a standard user alongside an elevated instance no longer hits `ERROR_ACCESS_DENIED`.

## 0.6.2

Added
- Independent customization for **Bold font** (default: same as regular font) and **Bold font weight** (default: Auto, or explicit `300–700`) alongside **Regular font** and **Regular font weight**, applied live across the main interface, taskbar status bar, and Settings preview.

Fixed
- Fixed mixed Latin/CJK font weight mismatches across the Performance page and UI: weight-suffixed font sub-families (e.g. `HarmonyOS Sans Light`, `MiSans-Regular`) now resolve against their base family variants cleanly, and CJK/Segoe fallback faces (`msyhl.ttc` / `msyh.ttc` / `msyhbd.ttc`) dynamically match the actual regular and bold weight tiers.
- Fixed `.ttc` font collection index selection so `Microsoft YaHei UI` loads face index `1` consistently between the main UI and taskbar overlay.

## 0.6.1

Fixed
- Fixed the taskbar status bar freezing on its initial frame instead of refreshing live metrics every tick (`UpdateLayeredWindow` now always supplies `psize` and `pptDst` alongside `hdcSrc` so DWM commits every updated frame without flicker).
- Switching `Update speed` (or unpausing) now recomputes the sampler wait deadline immediately so both the main window and taskbar status bar inherit the new cadence right away.

## 0.6.0

Added
- Bottom-right status bar version indicator with one-click GitHub Release update check.
- Built-in Windows WinHTTP self-updater (respects system proxy automatically, zero extra crate dependencies): streams the architecture-matching installer (`windows-x64-setup.exe` / `windows-arm64-setup.exe`) with live progress and cancellation, verifies SHA-256 against `SHA256SUMS.txt`, and launches the installer while cleanly closing the running instance.

## 0.5.1

Added
- Taskbar dock position option (`Right` / `Left`) in both Settings and the taskbar right-click menu, allowing the status bar to dock flush against the far right (beside the system tray) or the far left edge of the taskbar while keeping horizontal drag fine-tuning and one-click reset.

Changed
- Tightened the right-side taskbar dock margin and metric spacing so the status bar hugs closely against the system tray without excess trailing gap.

## 0.5.0

Added
- Font customization in Settings: pick any installed Windows TrueType font (defaulting to Microsoft YaHei UI), font weight (`Light 300` through `Bold 700`), and taskbar font size (`10–15 px`), with instant live preview and hot-reload across both the taskbar status bar and main window.
- Single-click / double-click open mode option (`Open RTM with`) for both the taskbar status bar and tray icon while preserving horizontal drag repositioning.

Changed
- Default Windows typeface switched to Microsoft YaHei UI (`msyh.ttc`) across the taskbar overlay, hover card, and main interface for crisp unified CJK and Latin rendering.

Fixed
- Fixed blurry/bloated taskbar and tooltip text on light Windows taskbars by switching to ClearType hinting with polarity-aware black-on-white / white-on-black DIB rasterization and fringe-free grayscale coverage blending.
- Matched `eframe` viewport clear color to the active theme's window fill to prevent dark flash frames in light mode.

## 0.4.0

Added
- Live animated Windows taskbar status bar (`Sparkline graphs` and `Level bars`) with selectable metrics (Network, CPU, GPU, Memory, Disk), horizontal drag repositioning, hover detail card, right-click menu, automatic light/dark taskbar theme matching, and fullscreen auto-hide.
- Live taskbar preview in Settings rendered directly from the taskbar overlay's own pixel pipeline, updating immediately with style, metrics, live readings, and hover state.

Changed
- Replaced the dynamic tray meter icon with a crisp static brand icon in the notification area while moving live metrics to the taskbar status bar.

Fixed
- Eliminated brief black flashes on the taskbar overlay and hover tooltip during hover, drag, Z-order changes, and style/metric switches by disabling DWM window transitions/NC rendering, intercepting layered paint/erase messages, and reusing persistent DIB surfaces with atomic `UpdateLayeredWindow` updates.
- Fixed misalignment in the Settings "Displayed metrics" row and improved taskbar network arrow/value alignment across DPI scales.
- Rebuilt the Processes table before resolving selections so toolbar actions and keyboard shortcuts stay consistent after snapshot reordering.

## 0.3.0

Added
- Languages: English, Simplified Chinese (简体中文) and Japanese (日本語). Follows the Windows
  display language, or choose one in Settings; the switch is immediate. Terms match Windows' own
  Task Manager. Setup and error messages are translated too.
- A release workflow that builds with the standard toolchain, signs `rtm.exe` when signing is
  configured, and publishes a SHA-256 checksum and a build attestation with every release.
- `docs/windows-security-warnings.md`: what each Windows warning means, how to check a download,
  what the program does and does not do, and how to get releases signed.

- Settings, redone: short labels with switches and choices in five groups (General, Taskbar
  meter, Behavior, Advanced, About). Explanations moved behind a "?" or were removed.
- One clear way to make it the Task Manager: **Use as my Task Manager**, on the first-run card
  and at the top of Settings, showing what is done and what is left, with **Undo** afterwards.
  A single dismissible reminder appears from the second start on; "Not now" ends it for good.
- Taking over or giving back Ctrl+Shift+Esc no longer needs a restart as administrator: Windows
  asks for permission once and a short helper (`rtm --taskmgr=use|restore`) changes the one
  registry value.

Changed
- Uninstalling no longer starts a hidden command prompt to delete the program folder. The
  program moves its own file out of the way and removes the folder itself. That script was the
  kind of thing security software is right to distrust.
- Complete version information (publisher, copyright, description) in the executable, and an
  application manifest that carries the real version.
- System fonts are mapped into memory instead of being read, so a Chinese or Japanese font no
  longer adds tens of megabytes to the program's own memory. Bold text uses the bold face of
  those fonts.
- Send / receive rates on the Performance page are shown with arrows.

## 0.2.0

Added
- Live meter in the notification area: one icon with bars for CPU, memory, GPU and disk, or one
  history graph per resource. Tooltip with the numbers, menu with Open / Performance /
  Run new task / Start with Windows / Exit.
- Runs in the background: closing the window keeps the meter (optional), `--tray` starts hidden,
  "Start with Windows" for the current user. Starting the program again, or pressing
  Ctrl+Shift+Esc once it is the Task Manager, reopens the running instance instantly.
- Built-in setup: `rtm --install` copies the program to Program Files, adds a Start menu shortcut
  and an "Installed apps" entry, and registers it in place of Windows Task Manager.
  `rtm --uninstall` reverses all of it. Both are also buttons in Settings.
- Welcome card on first run, keyboard shortcuts (F1 lists them), Ctrl+1..7 to switch pages,
  Ctrl+N, Ctrl+Q.
- Hover a process name to see what it is: publisher, location, owner, start time, command line.
- Ending a Windows system process always asks first, with a plain warning.
- Chinese, Japanese and Korean names are drawn correctly; the font is loaded only when needed.
- "Nothing matches" state with a Clear filter button.
- `crash.log` plus a message box when the program hits an internal error.

Changed
- No frames are drawn while the window is hidden or minimized, and its memory is handed back to
  Windows when it is closed to the tray.
- A second instance can no longer hang on a frozen first instance.

## 0.1.0

- First version: Processes, Performance, App history, Startup apps, Users, Details, Services,
  Settings, Run new task, replacing Task Manager from Settings.
