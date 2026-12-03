# Nifty Hub Workforce (Windows and Mac desktop agent)

A small system-tray app that clocks employees on and off in Nifty Hub and, while they are clocked
on, records which applications and websites are used and takes frequent screenshots
(interval set by the Nifty Hub policy; 30 seconds from December 2026). It talks only to `https://niftyhub.ai/functions/workforceAgent`.

## Getting the installer

Every push to `main` builds `NiftyHubWorkforce-Setup-<version>.exe` on GitHub's Windows machines:
**Actions → Build installers (Windows and Mac) → latest run → Artifacts**. Tagging a commit `v1.0.0` (and
so on) also attaches the installer to a GitHub Release. The build fails if the installer reaches
50 MB, the Nifty Hub upload limit.

To release a new version, bump `version` in `src-tauri/tauri.conf.json` and `Cargo.toml`.

## Install guides for staff

Step-by-step guides for staff: [Windows](INSTALL-WINDOWS.md) and [Mac](INSTALL-MAC.md).

## How it is built

| Part | Where | Notes |
|---|---|---|
| Agent logic | `crates/agent-core` | Policy, sessions, heartbeats, segments, screenshots schedule, offline queue, clock-drift correction. Platform independent, fully tested. |
| Windows layer | `src-tauri/src/win` | Foreground app (GetForegroundWindow, QueryFullProcessImageNameW), idle (GetLastInputInfo), lock / UAC detection (OpenInputDesktop + WTS notifications), browser domain (UI Automation on the address bar only), screen capture (GDI, cursor monitor), Credential Manager, DPAPI. |
| Tray app | `src-tauri/src/app.rs` | Tauri 2. Tray menu, enrolment / policy / quit windows (`ui/`), sleep and shutdown handling. |
| Installer | Tauri NSIS, per-user | No admin password. `src-tauri/windows/hooks.nsh` removes all local data on uninstall. |

### Privacy guarantees in the code

- Window titles are never read (there is no `GetWindowText` call in the program).
- Browser addresses are read only from the address bar control itself (Chromium `OmniboxViewViews`,
  Firefox `urlbar-input`), never while the employee is typing in it, and are reduced to the
  registrable domain with the Public Suffix List before leaving the sampler. Anything that is not
  clearly an http(s) address with a known suffix records the browser only.
- No keyboard hooks, clipboard access, microphone, camera or page content.
- The foreground window is not even looked at while clocked off or on a break.
- Screenshots: all screens in one image, only while clocked on, active, inside working hours,
  unlocked, not on a secure desktop, and not when an excluded app, an excluded domain or an
  unconfirmed browser site is in front. Staff are told by the accepted policy, a notice at every
  clock-on and the always-visible tray icon (green while recording); there is no pop-up per screenshot.
- Device token: Windows Credential Manager only. Offline queue: SQLite with every record sealed
  with AES-256-GCM; the key is wrapped with DPAPI for the signed-in Windows user.
- The local log records only operational events (no titles, URLs, domains, tokens or content).

### Local data

`%LOCALAPPDATA%\ai.niftyhub.workforce\` holds `queue.db` (encrypted), `queue.key` (DPAPI) and
`logs\agent.log`. The token is the Credential Manager entry `NiftyHubWorkforce/device_token`.
Uninstall removes all of it plus the launch-at-sign-in entry.

## Developing

```bash
cargo test -p agent-core          # any OS: 40 tests incl. the brief's acceptance scenarios
npm ci && npx tauri build         # Windows only: builds the installer
cargo test -p nifty-hub-workforce # Windows only: capture, DPAPI, Credential Manager checks
```

Open questions for the Nifty Hub side are tracked in [docs/open-questions.md](docs/open-questions.md).
