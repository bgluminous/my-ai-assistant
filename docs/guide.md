**English** | [简体中文](guide.zh-CN.md) · [Project overview](../README.md)

# User and developer guide

## Installation

Download the package for your operating system from
[GitHub Releases](https://github.com/bgluminous/my-ai-assistant/releases).
Linux x86_64 packages use Ubuntu 22.04 as their build baseline.

| Linux package | Installation |
| --- | --- |
| AppImage | Keep the file in a writable folder, grant execute permission with `chmod +x`, and open it on a desktop with FUSE support. |
| deb | On Ubuntu or Debian, run `sudo apt install ./my-ai-assistant_<version>_amd64.deb`. |
| RPM | On Fedora, run `sudo dnf install ./my-ai-assistant-<version>-1.x86_64.rpm`. |

**About → Check for updates** verifies a signed update in the installed format. For deb and RPM,
approve the desktop system authorization prompt. After a failed update, retry or open Releases.
Windows and macOS installers do not carry an operating-system code signature.
Windows requires [WebView2](https://developer.microsoft.com/microsoft-edge/webview2/). On macOS,
drag the app out of the DMG into a writable Applications folder to enable in-app updates.

Installed copies can update from **About**, which also shows release notes. Automatic checks can be
turned off in **Settings**. For the portable Windows build, download the next version from Releases.

## Interface language

In **Settings → General → Interface language**, choose **Follow system**, **简体中文** or
**English**. Fresh installs and upgrades use the first supported system language, falling back
to English. The main window and tray switch immediately. A full backup includes this preference.

PNG snapshots, CSV column names and readable dates use the selected language. CSV column order,
millisecond timestamps and numeric values are stable across languages. Scripts that read headers
by name should use the matching language. Audit details and release notes retain their original
text.

### Edit or add a language

Choose **Open language folder** in **Settings → General**. The `templates` folder contains
the bundled JSON files by app version. Copy a template into the top-level `locales` folder.
For a wording change, keep the original filename and locale. For another language, use a
language tag as the filename and matching `locale`, then set `name` to the name shown in Settings.
For example, save this file as `fr.json` and restart the app to select **Français**.

```json
{
  "locale": "fr",
  "name": "Français",
  "messages": { "tray.quit": "Quitter", "time.minutesAgo": "il y a {0} min" }
}
```

Keep the message keys and numbered placeholders. You can supply just the entries you want to
change. Missing entries use the bundled translation for that language, or English for a new
language. Reference copies are grouped by app version.

## Account Management

Open **Accounts** and select **+** to add a provider. Each row shows the plan, remaining quota, and
last refresh. Drag a row by its handle to reorder it in both the main window and the tray.

| Provider        | How to add an account                                         | Where usage comes from                                                |
| --------------- | ------------------------------------------------------------- | --------------------------------------------------------------------- |
| Cursor          | Local login or `WorkosCursorSessionToken`                     | Per-account usage events and charges                                  |
| ChatGPT / Codex | Local login, token, or `auth.json` from a file or pasted JSON | Codex session logs under `~/.codex/sessions` by default               |
| Claude          | Browser OAuth, local login, or token                          | Claude Code logs under `~/.claude/projects` by default                |
| OpenCode        | Import a V2 workspace or authorize with OAuth                 | Official requests for the whole workspace, with Owner or Admin access |

A ChatGPT `auth.json` file or pasted JSON must contain `tokens.access_token`.
Use the switch button on a row to change the local login. Cursor launches its client. For
GPT / Codex, Claude, and OpenCode, choose **CLI only**, **Desktop only**, or **Both**.
Existing CLI sessions keep running. Save open work before switching a desktop client. Clients that
share a credential store may pick up the new login the next time they read it. The success dialog
closes after three seconds.

OpenCode reuses the selected workspace's local login when available. If the client has no
matching login, the assistant verifies its saved authorization and stores the credentials in
the selected client. Browser sign-in is needed only when neither has a saved login.

On first use, bind Claude Desktop to the selected account by signing in to the official client when
prompted. Completing or cancelling the binding restores the previous Desktop login. If binding is
interrupted, save your work in Claude Desktop, then select **Restore original login** in the
account editor or switch dialog. Recovery closes Claude Desktop.

Refresh one account or all accounts on demand, or set a schedule globally or per account. Automatic
token renewal can be turned off individually for ChatGPT, Claude, and OpenCode. For OpenCode plan
coverage, authorization, and archive history, see the
[integration guide](opencode-integration.md).

## Usage Statistics

Select one or more sources in **Usage**. Choose a day, week, month, all time, or a custom range.
Choose **Custom**, set both local dates and times on the same row, then click **Run query** or
press Enter. Both times fall on the hour. A range from 09:00 to 11:00 includes 09:00 and 10:00.
Click a field to choose a date and hour, or type directly. Alt+Down opens the picker.
The **Today** and **Yesterday** shortcuts fill in both endpoints for a full day.
**Current hour** fills only the field you are editing. At 16:37, it enters 16:00 on today's date.
For a full day, choose 00:00 on that day through 00:00 the next day. Today includes usage so far.
Ranges up to 48 hours show hourly bars. Longer ranges show daily bars limited to the chosen hours
on the first and last days.
The charts break down tokens and costs by model, source, and token type.

- **ChatGPT devices** can be selected individually, together, or alongside other sources.
  Choose **ChatGPT · All devices** to include every device. Charts and bills count a record
  collected by multiple selected devices once under **Shared across devices**.
- Model details show median (P50) ChatGPT time to first token in seconds for each model and tier
  across the selected dates and devices. Hover for the mean latency and number of measured turns.
  Each turn excludes timed context compaction before the first token. Overlaps count once.
  Rescanning retained logs backfills the adjusted times and syncs them to other devices.
  The first output speed estimates all generated tokens, including reasoning, text and tool
  arguments, from the first to last output of each response. The second divides final reply text
  tokens by their output time. Both exclude tool execution and waits between requests. Hover over
  either line for its sample count. A dash indicates missing timing for that line.
- **OpenCode workspaces** show P50 first-token latency and average output speed for successful
  streaming requests. Speed uses the time between the first and last tokens. If either timestamp
  is missing, it uses total request time minus first-token latency. An ≈ marks a rate that
  includes estimates. Hover to see how many requests contributed and how many were estimated.
- ChatGPT usage distinguishes Standard, Fast and Ultrafast for each model. The first scan
  backfills the tier from local Codex logs. A request’s sampling log supersedes its thread default
  when it arrives. Unresolved usage is priced at the standard rate. Devices and sync servers that
  support sampling updates can also correct the cost of previously uploaded usage.
- **Equivalent API cost** applies model prices per million tokens. The plan multiple divides that
  cost for the selected period by the full monthly fees of known plans. Models without a price
  still contribute to the token count.
- **Raw bills** show individual Cursor charges or OpenCode request costs. Filter by model and
  export matching rows as CSV. Use the official wallet records to check actual OpenCode Go charges.
  You can also save a PNG usage snapshot for one Cursor account. Turning on **Exclude API quota
  usage** for Cursor removes matching local events and filters future syncs.
- **Pricing** is available in the top-right corner. Apply an online update or edit a model's rate.
  Your rates take precedence over online and bundled prices. For default USD rates and the limits
  of long-context, time-based, and multimodal estimates, see the
  [bundled pricing table](../src-tauri/resources/pricing.default.json).

### Find clients on Windows

Open **Settings → Clients** and select **Find automatically** beside Cursor, ChatGPT / Codex,
Claude Desktop / Claude Code, or OpenCode V2. For custom installs, select **Search all drives**.

The search checks local fixed drives one folder level at a time. It skips inaccessible folders
and reparse points. The dialog shows the current drive, depth, and folder count.
**Cancel search** and Esc keep the paths already found. The search stops when it finds both
the desktop app and standalone CLI. Cursor only needs the desktop app. Select **Find next**
to look for another copy. Review the paths and click **Done** in Settings to save.

### Local clients on Linux

In **Settings**, use automatic detection or enter the absolute path to the desktop executable or
AppImage. Set the CLI path separately if it is installed outside your desktop session's PATH.
Client data follows the XDG directories and the client's own configuration.

Cursor and Claude Desktop open a separate local profile for each account. On the first switch,
sign in to the selected account in the official client, then confirm in the assistant. Cancelling
reopens the previous profile if it was running. These desktop profiles stay on this machine.
Codex uses its configured credential store. Unlock the desktop keyring for an import or switch
when using Secret Service. Background login monitoring on Linux watches the file store.
OpenCode V2 uses its own CLI to manage workspace logins.

## System Tray

Click the tray icon to check quotas, switch accounts, or see today's usage.
The deb and RPM packages include **AI Assistant Tray** for GNOME 50 (Ubuntu 26.04).
Each user who wants direct left-click access enables it once in **Extensions**.
If it is missing from the list just after installation, enable it after your next sign-in.
Until then, choose **Account panel** from the top bar menu. On systems using only the AppImage,
install the extension separately for direct left-click access on GNOME.
The extension displays the application's original full-color icon
with a transparent background and opens GNOME's native menu on right-click.
Click to open the account panel beside the icon, click again or outside to dismiss it,
or double-click to open the main window. The panel uses
the icon's monitor and display scale. X11 desktops with an XEmbed tray also support direct clicks.
On Wayland with a registered StatusNotifier host, GTK keeps its normal display backend.
The application honors an explicit `GDK_BACKEND` setting.
On desktops with only AppIndicator, choose **Account panel**, **Show main window**, or **Quit**
from the tray menu. Without a tray host, silent autostart shows the main window. Close it to exit.
Use the header to switch between **Overview** and **Accounts** or choose a day. The overview shows
total tokens and equivalent cost, followed by hourly usage and breakdowns by model and source.
The model table lists the five leading models by each metric and groups the rest under **Other**.
The **Speed** column shows the day's OpenCode workspace output speed, plus estimated model output
and reply text speeds from Codex across all devices. Hover for sample counts. Models with only
timing samples also appear.
Use the footer to refresh or open the main window. During a sync, the action and counts take the
place of the update time. Hover for details. Windows and macOS also support double-click to open
the main window.
Closing the main window leaves scheduled refresh running.
Choose **Quit** from the tray menu to exit.

## Configuration and Data

- **Local storage.** Data lives in `%USERPROFILE%\.xilore\myaiassistant\` on Windows and
  `~/.xilore/myaiassistant/` on Linux and macOS. `settings.json` holds accounts and settings.
  Cursor and Claude tokens are plain text. The app encrypts ChatGPT's full Auth and independent
  OpenCode credentials with an embedded key. Protect this directory, account exports, and backups
  as you would your login credentials.
- **GPT usage database upgrade.** Devices with an existing database must complete the storage
  upgrade before using the new version. After a silent launch, open the main window or click
  the tray icon to see the wizard. It shows the previous size, new size, and space saved.
  “Save history and optimize” saves the entire pre-upgrade data folder in a standard ZIP
  containing account credentials. To roll back, quit the app, set the current folder aside,
  extract the ZIP into the original data folder, and open it with the older version.
  The restored data reflects the time of export.
- **Backups.** Export a full backup from Settings with an optional password. Restoring merges
  accounts by identity and applies the backed-up settings. Deleting a Cursor account keeps its
  statistics by default. Full backups include those records and OpenCode archives. Refresh active
  Cursor accounts to rebuild their archives. Deleting an OpenCode account removes its local archive.
  Claude Desktop bindings stay on the machine where they were created.
- **GPT usage sync.** Usage stays local by default. To share it across devices, open **Settings**
  and select **GPT usage sync**. Enter your HTTPS server and sync key, test the connection, then
  select **Done**. The server receives model and tier data, times, token counts and record IDs.
  Compatible peers also sync first-token and final text timings. Servers supporting model output
  speed receive each response’s output token count and estimated generation time. Use **Copy
  prompt** on the same page for instructions to host a compatible server.

  - On the Usage page, sources have the full row. Use the plus count under **Usage source** to
    expand options beyond two rows. Selected options stay visible. When sync is enabled, the button
    next to **Refresh** shows its idle status or the current stage. The action and counts appear
    alongside it during a sync. Hover over the status button to see the full track and the last
    successful sync. You can move into the card to read it. Move away or press Esc to dismiss it.
    You can also focus the button with Tab or tap it on a touchscreen.
    The same track in sync settings and the tray follows **Collect locally**, **Save locally**,
    **Sync devices** and **Complete**. Uploads, downloads and reconnection share **Sync devices**.
    Uploads count confirmed records. Downloads update after each saved page, showing processed and
    total counts when available, or saved records and pages on older servers. When local usage is
    filtered, processed changes include skipped records. Only received records count as downloaded.
    The tray hides the progress display five seconds after a successful sync.

  - The first sync downloads your full history. Compatible servers can return up to 2,500 usage
    changes or 5,000 tier or performance entries per page. Pages may end earlier to stay within
    1 MiB of uncompressed data. Older servers keep the 500-entry limit. Interrupted downloads
    resume from the last saved page.

  - If the sync account is disabled, automatic sync pauses. After the administrator re-enables the
    account, select **Refresh** on the **Usage** page to resume syncing.
  - If the administrator resets the sync key, enter the new key on every device using that sync
    account. Test the connection and select **Done** on each device. The server keeps the account's
    usage history.
  - Deleting a device permanently stops that ID from syncing with the account. On their next
    sync, other devices running MAA 2.5.0 remove usage unique to that device and keep shared
    records. MAA 2.4.0 can keep syncing with the same key. It retains downloaded history and
    may fetch active usage again after the first deletion. Local totals may differ from the
    server's. Legacy downloads still accept the shared key. To revoke access with that key,
    the administrator must also rotate it.
  - Under **Local collection**, select **Generate new ID** and confirm to start from zero.
    This clears GPT statistics shared by all local sync profiles, including unsent records,
    downloaded copies and sync progress. It keeps the old device and history on the server,
    raw logs, sign-ins, sync settings and usage for other products. Only usage dated after
    confirmation counts. Records with unknown timestamps are skipped. With no new usage,
    rescanning or syncing for the first time leaves the count at zero.
- **Network and audit.** Account queries go to each provider. App updates and default price
  updates come from GitHub. The proxy test uses `inf.xil.to`. Choose the system proxy, a direct
  connection, or a custom HTTP or SOCKS proxy. The audit log records refresh failures, account
  switches, and data exports.

## Build and Release

The frontend lives in `src/` and the Tauri 2 Rust backend in `src-tauri/`.
To run from source, install Node.js 20.19+ and Rust. On Windows, install Visual Studio Build Tools
with **Desktop development with C++** and the Windows SDK. On macOS, run `xcode-select --install`.

For a Linux x86_64 build on Ubuntu 22.04, install the desktop and bundling dependencies first.

```bash
sudo apt install build-essential pkg-config libwebkit2gtk-4.1-dev libayatana-appindicator3-dev \
  librsvg2-dev libdbus-1-dev libssl-dev libxdo-dev patchelf file rpm xdg-utils
```

```bash
npm install
npm run tauri dev
```

`npm run tauri build` creates an installer for the current platform. On Windows,
`npm run release:windows` collects installers and the portable build under `release/`. It clears
`src-tauri/target` after a successful build by default. For cache and archive options, see the
[Windows packaging script](../scripts/build-release-windows.ps1).

Pushing a `Release-X.Y.Z` branch publishes a release. A manual Actions run builds the packages.
Updater signing requires the `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`
secrets. Publishing also requires `RELEASE_REGISTRY_TOKEN`. Setup and retry instructions accompany
the [release workflow](../.github/workflows/release.yml). Changes by version are in the
[release notes](releases).

## License and Disclaimer

Licensed under GNU GPLv3. When referencing or building on this work, credit BGLuminous and the
[original project](https://github.com/bgluminous/my-ai-assistant). For redistribution terms,
see the [license](../LICENSE).

This project is independent of the providers. It uses some non-public APIs whose fields and
availability can change. Use it with your own accounts in accordance with each provider's terms.
Users are responsible for the consequences of API changes, account restrictions, and conflicts
with service terms.
