# CodexPeek – Codex Usage Monitor for Windows

**Languages:** [English (default)](README.md) · [한국어](docs/translations/README.ko.md) · [Español](docs/translations/README.es.md) · [Português (Brasil)](docs/translations/README.pt-BR.md) · [Bahasa Indonesia](docs/translations/README.id.md) · [日本語](docs/translations/README.ja.md) · [हिन्दी](docs/translations/README.hi.md) · [Deutsch](docs/translations/README.de.md) · [Français](docs/translations/README.fr.md) · [Tiếng Việt](docs/translations/README.vi.md) · [Türkçe](docs/translations/README.tr.md) · [العربية](docs/translations/README.ar.md)

Codex Usage Monitor is a small native Windows widget for checking your Codex usage at a glance.
It shows the primary and secondary rate-limit windows in the taskbar, a floating widget, and the system tray.

**Русский интерфейс.** Нажмите правой кнопкой мыши на значок CodexPeek в трее и
выберите **Language → Русский**. Для выбора языка по настройкам Windows
используйте **Язык → Автоматически**.

![Codex Usage Monitor taskbar widget](docs/images/taskbar-widget-en.png)

![Codex Usage Monitor context menu and profile selection](docs/images/context-menu-en.png)

## Highlights

- Shows primary and secondary Codex usage windows, including reset times.
- Shows up to 14 days of daily token usage as vertical bars when you hover the widget.
  Dates follow their bars; zero-token days show only the baseline.
- Estimates when each window may be exhausted from recent successful observations and shows the
  estimate in the usage details and taskbar tooltip.
- Keeps update checks inside the app: current, failed, and available-release results are shown in
  an owned dialog, and a newer release opens only after confirmation.
- Opens the Codex browser authorization flow reliably, including when the default account is
  logged out.
- Uses the installed Codex CLI's `app-server` interface instead of parsing authentication files.
- Lets you manually choose among as many as eight isolated usage profiles.
- Supports showing the widget on every taskbar or only on the primary monitor.
- Falls back safely to a floating widget and tray icon when taskbar attachment is unavailable.
- Shows each usage window's percentage, progress bar, and reset time together in a compact
  400-DIP hover panel, followed by usage pace, forecasts, and the daily token chart.
  The right-click menu and profile manager use system fonts, blue selection and action cues,
  and separate usage-status colors.
  Native menu keyboard/submenu behavior and the standard accessibility fallback remain available.
- Supports manual refresh, automatic refresh intervals, Windows startup, diagnostics, and localized UI.
- Checks for a newer release after startup and can apply a checksum-verified self-update in place.

### Release note: local usage forecasts

The monitor now keeps a small local history of successful usage observations so it can estimate
the exhaustion time for each profile and rate-limit window. The estimate is rounded to useful
time units, is never uploaded or synchronized, and is only an approximation; it does not promise
or change OpenAI's actual limit policy. Forecasting is enabled by default. Use the tray menu's
**Usage forecasting** submenu to disable it or choose **Clear usage forecast history**. The clear
action removes all stored samples; deleting a managed profile removes that profile's samples.

The widget's upper-left dot summarizes the displayed window's current usage pace: green means
comfortable, amber means moderate, and red means the current pace may exhaust the limit before
reset. Hover details explain the rating using recent observation time, usage increase, and
approximate hourly rate. Loading or unavailable measurements use gray; a refresh error keeps the
red exclamation mark.

### Release note: Windows integration fixes

CodexPeek 0.3.6 fixes two Windows-specific issues. Update checks now initialize the configured
native TLS provider and keep network failures in the normal localized error path instead of
terminating the app. Browser sign-in now initializes COM on the shell worker before opening the
authorization page, so the default account can start the normal login flow even when it is not
currently signed in.

## How it works

The monitor starts `codex app-server --stdio` as a local child process and exchanges JSONL messages over standard input and output.
The installed Codex CLI handles its own authentication and may contact OpenAI under its existing configuration and network policy.

The monitor requests the signed-in state and usage windows needed for display.
If you enable local session monitoring, it can also request the latest turn status.
It does not start a Codex task or call `codex exec`.

## Local sessions (optional)

Right-click the widget or tray icon and open **Settings → Sessions → Monitor sessions (read-only local Codex DB)**.
Monitoring and names are off by default. Enabling monitoring adds an active count where the
taskbar has room. Hover for 2–5 entries, active first or newest first. Turn on **Show session
and project names** to group sessions under a shared project heading, repeat the project
on each row, or hide project names. A projectless session uses just its session name.

**Settings → Tooltip sections** controls limits and reset times, pace and forecast details,
and the last 7 or 14 days of token usage with optional dates and a total. These options affect
the tooltip independently of the existing usage poller.

The session worker checks the system Codex home's local database change counters every two
seconds. It uses the latest turn of up to 64 recently updated, unarchived interactive sessions
from the local `vscode` source. This can include an IDE using the same source. Active entries
age out after 30 minutes without updates. Completed, failed and interrupted entries are shown
for 15 minutes if enabled. A task waiting for input or approval can still appear in progress.
An abrupt exit may leave a stale record. Counts are local to this PC, independent of the
selected usage profile. No hooks are installed. See [data handling](SECURITY.md#data-handling--데이터-처리).

After a conversation is reverted, Codex may store new turns under a separate rollout ID.
The worker uses the ID in the indexed filename to find the current turn. It keeps the
original conversation ID for session names, projects and CLI requests.

Session monitoring never submits a prompt or starts a model turn. Its only CLI query
after initialization is `thread/turns/list` for one turn per session without message items.
After two consecutive failed checks, the worker waits for a session update before
retrying. A missing or unsupported CLI pauses all session rechecks for five minutes.
Local status checks continue during that pause.

When a newer user activity timestamp has no matching turn in local history, the worker
asks the local Codex CLI for the latest turn status of just those sessions. It batches up
to four sessions, gives usage polling priority and caches confirmed endings. A follow-up
message attached to the current running turn keeps its status. If a separate CLI reports
an interruption with no end time, the actual state is uncertain. The tooltip shows
**Updated** for the first five minutes after the last update and **Unknown** thereafter.
Neither label counts toward the active badge. Elapsed time describes the latest update
or confirmed end, not how long the task has been running.

The tooltip shows a status icon and elapsed time for each session. The two limits share
one row when space permits. Pace and token totals follow the selected tooltip options.

The database schema is internal to Codex. If it is unavailable, locked or incompatible,
the session section can show an unavailable state and retry while normal usage polling continues.
Disabling monitoring releases both connections and stops the timer. New session and tooltip
controls use English when the UI language is not Korean.

## Usage profiles

The non-removable **Default Codex account** system profile uses the Codex home inherited when
CodexPeek starts, or the CLI default when `CODEX_HOME` is not set. You can add managed
profiles, each with a separate Codex home under
`%APPDATA%\CodexPeek\profiles`. The limit is eight profiles in total, including
the system profile.

Profile labels are names you provide. The profile manager shows the login email returned by
Codex CLI's `account/read` below each profile name. Email stays in memory only and is never
written to settings, history, or logs. Missing, stale, or failed account information shows `—`;
login and logout clear the previous email until a successful usage refresh. Confirm the intended
ChatGPT account in the browser when signing in. Selecting a profile changes only the usage that
CodexPeek polls and displays. It
does not change sign-in for terminals, IDEs, the Codex app, WSL, Remote SSH, or Dev
Containers.

Selection is always manual. CodexPeek does not rotate profiles automatically, select one
from its remaining limit, or route Codex work through a profile. Deleting a managed
profile permanently removes its local profile data, including the separate CLI
credentials stored there; check the confirmation carefully.

See [Account and credential storage](docs/ACCOUNT_STORAGE.md) for the exact on-disk layout,
legacy-path migration rules, deletion behavior, and security limitations.

### Profile manager

You may rename the system profile, but you cannot log it out or delete it. A custom
system-profile label changes only what CodexPeek displays; it is not an account identity.
Only the profile manager marks that profile as the default account.

The **Usage profiles** tray submenu lets you select a profile and open **Manage usage
profiles**; it has no add command. Add profiles only with the `+` below the manager list.
There is no bottom Close or Add button: use the window `X` or Escape to close the manager.

## Requirements

- Windows 10 or Windows 11, x64.
- A signed-in [Codex CLI](https://github.com/openai/codex) with support for `account/read` and `account/rateLimits/read`.

## Download and run

First verify that Codex CLI is installed and signed in:

```powershell
codex --version
codex login status
```

### Installer (recommended)

1. Download `CodexPeek-Setup-v<version>-x64.exe` from the
   [latest GitHub Release](https://github.com/lch5518/CodexPeek/releases/latest).
2. Run setup and follow the prompts. Administrator access is not required.
3. Start **Codex Usage Monitor** from the Start Menu.

### Portable

1. Download `codex-peek-v<version>-windows-x86_64-portable.zip` from the
   latest release.
2. Extract the ZIP completely to a writable folder.
3. Run `codex-peek.exe` from the extracted folder.

### Build from source

This option requires Rust 1.85 or later, Visual Studio 2022 C++ Build Tools, and a
Windows SDK. It runs the app from the cloned repository and does not create a Start
Menu shortcut or an uninstaller.

```powershell
git clone https://github.com/lch5518/CodexPeek.git
Set-Location .\CodexPeek
.\scripts\build-release.ps1
.\target\release\codex-peek.exe
```

In PowerShell, run the script from the repository root. Use `-Clean` for a full rebuild or
`-Run` to launch the freshly built executable:

```powershell
.\scripts\build-release.ps1
.\scripts\build-release.ps1 -Clean -Run
```

If PowerShell blocks local scripts, invoke it explicitly:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-release.ps1
```

From Command Prompt, or by double-clicking from File Explorer, use the `.cmd` wrapper:

```bat
scripts\build-release.cmd
scripts\build-release.cmd -Clean -Run
```

The wrapper builds `target\release\codex-peek.exe`; `-Run` starts that executable after a
successful build. Close any running CodexPeek instance before using `-Clean`.

To check the build and Codex CLI connection without opening the UI:

```powershell
.\target\release\codex-peek.exe --diagnose
```

### Ask Codex to install it

Copy the prompt below into Codex. It prefers the verified Installer and falls back to a
source build only when compatible Release assets are unavailable.

```text
Install CodexPeek on this Windows x64 computer and complete the verification for me.

1. Confirm that this is Windows x64, then run `codex --version` and `codex login status`.
2. Use only the official repository and its Releases:
   https://github.com/lch5518/CodexPeek
3. Prefer the latest `CodexPeek-Setup-v<version>-x64.exe`. Download it together with
   `SHA256SUMS.txt`, find the exact Installer entry in that file, calculate the
   Installer's SHA-256, and continue only if the hashes match. Do not disable security
   controls or run a file whose checksum is missing or different.
4. Install it for the current user without requesting administrator access. Preserve
   existing CodexPeek settings and do not stop a running app or unrelated process;
   tell me if I need to close the app myself.
5. Only if compatible Release assets are unavailable, clone the official repository
   into a new user-writable directory and run `cargo build --release`. If Git, Rust
   1.85+, Visual Studio 2022 C++ Build Tools, or a Windows SDK must be installed, first
   explain exactly what will change and ask for my approval.
6. Never read or print the contents of `%USERPROFILE%\.codex\auth.json`. Authentication
   must be handled only through the installed Codex CLI.
7. After installation or build, run the resulting `codex-peek.exe --diagnose`. If it
   succeeds, launch CodexPeek.
8. Report the selected installation method, installed version, executable location,
   checksum result, and diagnostic result. If anything fails, stop safely and explain
   the exact blocker without exposing sensitive information.
```

The Installer and Portable editions use `%APPDATA%\CodexPeek\settings.json`, so
settings are shared if you switch between them. The installer adds a Start Menu shortcut
but does not enable Windows startup by default.

The top of the right-click menu shows the running app version, such as `CodexPeek v0.4.8`.

After the app starts—whether launched manually or with Windows—official builds check for a newer
GitHub Release. While running, they check again every 24 hours and retry failed checks after
15 minutes, including when the widget is hidden. If one is available, CodexPeek opens normally
before asking whether to update.
Choosing **Skip this version** suppresses that prompt for the same release; a later release is
offered again. Choosing **Update now** downloads the release's raw Windows x64 executable and
`SHA256SUMS.txt`, verifies the executable's SHA-256, replaces the executable at its current path,
and restarts CodexPeek. The update does not modify `%APPDATA%\CodexPeek`, so existing settings and
profiles remain in place. If verification or replacement fails, the existing executable is kept
and the release can be installed manually.

The helper keeps a rollback copy until the exact relaunched child process has created its tray and
initial windows. If readiness fails, the helper restores and relaunches the previous executable
only after that child is confirmed stopped. If termination cannot be confirmed, it preserves the
backup and performs no rollback or second relaunch. `--startup` launches remain preserved. For
Installer editions, Windows Apps & Features continues to
show the installer version until a newer Setup package is installed; after a self-update, use the
running app's version as the authoritative version.

Executables built locally from source are not marked as official release builds, so in-app
updates are disabled for them. CodexPeek shows a warning once per app version: replacing a local
build with an official release would omit locally compiled changes. Pull and rebuild the source,
or install an official release manually, to update such a build.

If the new data root does not exist, CodexPeek moves an existing
`%APPDATA%\CodexUsageMonitor` directory to `%APPDATA%\CodexPeek` without opening or copying
the profile authentication files. If both roots already exist, the new root wins and no
automatic merge is attempted.

Initial releases, including the raw self-update executable, are not code-signed and may trigger
Microsoft Defender SmartScreen. The checksum verifies the downloaded bytes against the release
manifest but is not a substitute for an Authenticode publisher signature. Use only official
GitHub Releases and verify manually when the automatic check cannot complete.

See the [detailed installation guide (Korean)](docs/INSTALL.md) for hash verification,
updates, uninstall behavior, diagnostics, and troubleshooting.

## Using the monitor

Use the tray menu to refresh usage, choose a 1/5/10/15/30-minute refresh interval, and show or hide the widget.
It also provides Windows startup, startup view, authentication refresh, automatic authentication refresh, language, and diagnostics settings.
Choose **Widget: all monitors** or **Widget: primary monitor only** to control multi-monitor placement; the selection is remembered across restarts.

By default, the UI language follows the Windows locale when it matches a supported language. You can also choose a language manually from the tray menu. Supported languages are Korean, English, Spanish, Brazilian Portuguese, Indonesian, Japanese, Hindi, German, French, Vietnamese, Turkish, Arabic, and Russian (Русский).

The taskbar widget uses the Windows light/dark system theme for its text and lets the native taskbar material show through its background.

Only one usage request runs at a time. Failed requests retry with increasing delays while the last successful values remain visible.

When forecasting is enabled, successful polls are recorded locally in
`%APPDATA%\CodexPeek\usage-history.json`. The details and taskbar tooltip show a forecast only
after enough recent data from the same profile, window, and reset cycle is available. New or
stale data is labelled as collecting or stale rather than presented as a current estimate.
The hover details include a vertical daily token usage bar chart when the installed Codex
app-server provides daily buckets, capped at the latest 14 days.

If the taskbar widget cannot be attached after an Explorer restart or taskbar layout change, the tray icon remains available and the monitor retries safely.

## Privacy and security

The monitor never reads or parses the contents of `%USERPROFILE%\.codex\auth.json`.
Diagnostics check only whether that path exists.

Raw RPC responses are processed only long enough to extract the login type and the displayed rate-limit fields.
Tokens, account IDs, authentication-file contents, and proxy values are not retained or logged.
Login email is kept only in memory for the profile manager, redacted in debug output, and never
written to settings, usage history, or logs.

CodexPeek never reads, parses, or copies any profile's `auth.json`. For a managed profile,
only the corresponding child `codex app-server` process receives its isolated
`CODEX_HOME` and the file credential-store override. Windows environment variables, the
system profile, CLI/IDE configuration, and default authentication files are not changed.
Diagnostics report aggregate profile counts and result categories only; they do not
include labels, internal profile IDs, paths, or account details.

Settings are stored in `%APPDATA%\CodexPeek\settings.json`.
A bounded diagnostic log is stored in `%TEMP%\codex-peek.log`.

Forecast history is a separate local JSON file at
`%APPDATA%\CodexPeek\usage-history.json`. It contains only the internal profile ID, `Primary` or
`Secondary`, usage percent, an optional reset timestamp, and the timestamp of a successful
observation. It does not contain email, account ID, profile label or root path, tokens,
authentication-file contents, conversation or prompt text, proxy settings, or raw RPC payloads.
The history is never sent to a server or synchronized. Samples are retained for at most 30 days
and 1,000 samples per profile/window; repeated values and observations less than five minutes
apart are skipped to limit disk writes. A corrupt history file is quarantined or reset without
preventing normal usage display.

The **Usage forecasting** tray setting can disable both recording and display. **Clear usage
forecast history** asks for confirmation and deletes every stored sample. Removing a managed
profile also removes its forecast history. Installer and Portable uninstall preserve the entire
`%APPDATA%\CodexPeek` directory, so history may remain after the application is removed; use the
tray action before uninstall or delete that file/folder manually when a complete cleanup is
needed.

For the full data-handling and vulnerability-reporting guidance, see [SECURITY.md](SECURITY.md).

## Troubleshooting

| Problem | What to do |
| --- | --- |
| Codex CLI is not found | Run `codex --version` and `where.exe codex`, then ensure Codex CLI is on `PATH`. |
| The CLI is unsupported | Update Codex CLI. Required RPC support matters more than the displayed version number. |
| Logged out or authentication expired | Complete the normal login flow in Codex CLI, then choose **Refresh authentication** in the tray menu. On CodexPeek 0.3.6 and later, signing in from the tray opens the browser authorization flow even for the logged-out default account. |
| A managed usage profile needs login | Open **Usage profiles**, choose the profile, and start login again. Confirm the intended account in the browser. Cancelling leaves the profile available for retry or explicit deletion. |
| Update check closes or shows no result | Update to CodexPeek 0.3.6 or later, then use **Check for updates** again. The result appears in a single owned dialog; an available release opens only after you confirm. |
| One profile cannot refresh | Select another profile if needed. Each profile keeps independent last-good usage and retry state, so one failure does not clear the others. |
| The taskbar widget is on the wrong monitor | Choose **Widget: all monitors** or **Widget: primary monitor only** from the tray menu. |
| The taskbar widget is missing | Use the floating widget or tray icon, restart Explorer if needed, and select the preferred widget monitor mode. |
| More detail is needed | Run `--diagnose` or open **Diagnostics** from the tray menu. |

## Development

Source builds require Rust 1.85 or later, Visual Studio 2022 C++ Build Tools, and a
Windows SDK. Build and validate from the repository root:

```powershell
git clone https://github.com/lch5518/CodexPeek.git
Set-Location .\CodexPeek
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
cargo build --release
```

Automated checks do not replace the Windows, DPI, multi-monitor, and Explorer recovery scenarios in the [release checklist](docs/RELEASE_CHECKLIST.md).

## ❤️ Support

If CodexPeek saves you time, consider supporting its development.

- ⭐ Star this repository
- ❤️ [Sponsor on GitHub](https://github.com/sponsors/lch5518)

Every sponsorship helps keep the project actively maintained.

## License

This project is available under the [MIT License](LICENSE).
See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for third-party notices.
