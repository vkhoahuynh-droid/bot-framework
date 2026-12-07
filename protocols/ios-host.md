# iOS host tooling (Windows, stock iPhone, preinstalled WDA) — on demand

Load this when a Windows host drives iPhones: `managers/windows` iOS work, `windows-ios` bots, or `ios doctor`. It records the Phase 5 spike (order P5-1, 2026-12-07), and the decisions and iOS compatibility research added in order P5-4 (2026-12-07). The phone-side setup is in `docs/ios-setup.md`. Decisions and scope are in `docs/manager-plan.md` (the iOS row and Phase 5). Every statement below is marked as **verified on this host**, **from source** (read at the pinned tag), or **unverified live** (needs a connected iPhone).

## 1. Decision

| Item | Value |
| --- | --- |
| Primary tool | **go-ios**, `danielpaulus/go-ios`, MIT |
| Pinned version | **v1.3.2** (released 2026-08-11, tag commit `2fb34682ef12db97c9fafdf99f1dd1d3522604ad`) |
| Release asset | `https://github.com/danielpaulus/go-ios/releases/download/v1.3.2/go-ios-win.zip`, 8,824,605 bytes |
| Asset SHA-256 | `939c6bcaafed183a92afb9f79cc11b1f935fa6389bfc94d3902e3f52c4dff3fe` (matches GitHub's published digest) |
| Binary | `ios.exe`, 23,691,264 bytes, SHA-256 `c99b04f1d615fa716637efae457d5c554f32259f9d249375de0086e3cc1a1df5`, Authenticode **not signed** |
| Version probe | `ios version` prints `{"version":"1.3.2"}` on stdout (verified) |
| Covers | Capabilities 1–8 in §4 |
| Capability 9 | **Finalized (P5-4):** go-ios v1.3.2 does not expose provisioning profiles. **pymobiledevice3 11.70.0** is approved **solely** for `pymobiledevice3 provision list --udid=U`, through the optional config `ios.provision_tool_path` (§4.9). |
| Forward exposure | **Finalized (P5-4):** `ios ui run wda` / `ios forward` (`0.0.0.0`) accepted for Phase 5. The user clicks **Cancel** at the Firewall prompt (§5). |
| WDA re-signing | **SideStore** on the phone (daily "Refresh All Apps" Shortcuts automation). The manager never signs and never handles Apple credentials (`docs/ios-setup.md`). |
| WDA build | `.github/workflows/build-wda.yml` (manual only). Source **`appium/appium-ios`**, sub-path `packages/webdriveragent`, tag **`appium-webdriveragent@17.2.1`** → commit **`50c11099e425c5f8c08a09d99c706767333fb5f1`**. Runner `macos-15`, Xcode 16.4. Output: unsigned `WebDriverAgentRunner-17.2.1-unsigned.ipa` plus `SHA256SUMS.txt` |
| Verified iOS ceiling | **27.0.x**. `ios doctor` warns on any iOS above 27.0.x (§8) |

### Why go-ios

| Criterion | go-ios 1.3.2 | pymobiledevice3 11.70.0 | appium-ios-remotexpc 6.2.1 |
| --- | --- | --- | --- |
| License | MIT | GPL-3.0-or-later | Apache-2.0 |
| Runtime footprint | One 23.7 MB exe, no runtime (verified) | Python plus 93 packages; a wheels-only venv on Python 3.14.10 took 42 s and 250 MB (verified) | Node `^22.22.2 \|\| ^24.15.0 \|\| >=26`, plus npm deps including the native `appium-ios-tuntap` (registry metadata) |
| iOS 17.4+ tunnel without admin | Yes. `ios tunnel start --userspace` ran unelevated as a long-lived agent with an HTTP API (verified, no device) | Yes, but only **per command, in-process** (`--userspace`). `remote tunneld` and `lockdown start-tunnel` are marked `sudo_required` (from source) | TUN interface through `appium-ios-tuntap` (WinTun on Windows, so admin). Inferred from metadata, not verified |
| Release cadence and pinning | Tagged GitHub releases with published SHA-256 digests | Very frequent (11.70.0 was published 2026-12-06). Pinning means pinning ~93 transitive packages | npm semver ranges. Same transitive-pinning issue |
| WDA launch | `runwda`, `ui run wda` | `developer dvt xcuitest`, `developer wda launch` | Yes (Appium driver use) |
| Provisioning profiles | **No CLI** | `provision list` returns JSON with `ExpirationDate` (source and `--help` verified) | Not evaluated |
| Fit with the Rust manager | Subprocess with JSON stdout | Subprocess with JSON stdout | Needs Node and Appium-style APIs, and Appium must not be a runtime requirement |

Also noted: the Rust crate `idevice` (`jkcoxson/idevice`, MIT, 0.1.68) implements usbmuxd, lockdown and misagent natively. It was not evaluated in depth and is listed only as an option for §4.9.

## 2. Windows prerequisites and privilege map

**Host (verified on this machine, 2026-12-07):**
- Apple Mobile Device Support **18.0.0.45** (`Apple Mobile Device Service`, running), from iTunes 12.13.6.1. Its usbmuxd listens on `127.0.0.1:27015`. go-ios has no driver of its own and needs this service. Installing iTunes or the Apple Devices app is a one-time **admin/UAC** step for the user, outside the manager. If the service is stopped, starting it also needs admin.
- Bonjour 3.1.0.1 (not needed by go-ios).
- `wintun.sys` 0.14 from Tailscale is present. It is irrelevant: userspace mode never loads WinTun, and the manager must never use kernel mode.
- Not installed: `ios`/go-ios, `go`, `choco`, `pymobiledevice3` (a scratch venv only), `appium`. Present: Python 3.14.10, Node 26.14.0, winget.

**Phone (user steps, documented in `docs/ios-setup.md`):**
- iOS 18+, at or below the §8 ceiling.
- The host trusted (Trust dialog plus passcode).
- Developer Mode on (Settings → Privacy & Security, then a restart).
- SideStore installed with iloader, with LocalDevVPN.
- WDA sideloaded through SideStore with a free Apple ID, and the developer trusted in Settings → General → VPN & Device Management.

**Network on first DDI mount per boot:** `deviceboxhq.com` for the DDI archive, unless the archive is pre-seeded (§4.3), and Apple's TSS signing server for personalization. No Apple credentials are involved.

**Apple Root CA (verified on this host, 2026-12-07).** The TLS chain to `gs.apple.com` (TSS) ends at Apple Root CA, SHA-256 `B0B1730ECBC7FF4505142C49F1295E6EDA6BCAED7E2C68C5BE91B5A11001F024`, SHA-1 `611E5B662C593A08FF58D14AE22452D198DF6C60`. Windows reports `RemoteCertificateChainErrors`, and that root is not in `LocalMachine\Root`. go-ios v1.3.2 uses the system store, so a cold DDI mount fails with `x509: certificate signed by unknown authority` (go-ios PR #847, §8).
- **Interim fix:** the user imports Apple's published `AppleIncRootCertificate.cer` into the **CurrentUser** root store after checking the hash: `certutil -user -addstore Root`. No admin is needed, but Windows shows a confirmation dialog.
- The manager must not do this import itself; it only reports the failure in `ios doctor`. That go-ios on Windows honours the CurrentUser store for this call is unverified live.

| Operation | Admin/UAC | WinTun | Notes |
| --- | --- | --- | --- |
| `ios list`, `version`, `apps`, `lockdown get`, `devmode get`, `image list/auto/mount` | No | No | usbmuxd plus lockdown over USB |
| `ios tunnel start --userspace` | **No** (verified unelevated: agent up, `/health` 200, `/ready` 200, listener `127.0.0.1` only) | No | gVisor netstack in-process |
| `ios tunnel start` (kernel mode, no `--userspace`) | **Yes**. It refused unelevated with `this program needs elevated privileges. Run as administrator.` (verified) | Yes, plus `netsh` | **Forbidden for the manager** |
| `ios forward`, `ios ui run wda` | No | No | Binds `0.0.0.0`, so the first listen may raise a Windows Defender Firewall prompt (§5) |
| `runwda`, `launch`, `kill`, `ps`, `screenshot` | No | No | Need the tunnel agent and a mounted DDI on iOS 17+ |
| Installing or starting Apple Mobile Device Service | **Yes** | No | User action. The manager reports it and never attempts it |

## 3. How `managers/windows` invokes go-ios

- **Install:** download the pinned zip, verify the asset SHA-256, extract `ios.exe`, and verify its SHA-256. Store it at a versioned path such as `%LOCALAPPDATA%\BotFrameworkTools\go-ios\1.3.2\ios.exe`, set by config `ios.tool_path`. At startup, refuse to run unless `ios version` reports exactly `1.3.2`.
- **Streams:** command results go to **stdout** as one JSON document (compact unless `--pretty`). All logging goes to **stderr** as slog JSON lines `{"time","level","msg",...extra}` (from source, `cli_setup.go`). Parse stdout as data. Read stderr for `level`/`msg`, and keep it raw for diagnostics. Never use `--nojson` for parsing.
- **Exit codes:** fatal paths exit 1 through `logFatal`, and success exits 0. Several commands exit 0 on failure (see §5), so always check the expected stdout or stderr signal as well.
- **Always pass** `--udid=<UDID>` and, for anything that may need the tunnel, `--tunnel-info-port=<P>` of that device's agent. Equivalent environment variables are `GO_IOS_UDID` and `GO_IOS_AGENT_PORT`.
- **Noise:** each invocation runs a 200 ms `/health` probe on the default agent port, and prints a `WARN` "go-ios agent is not running" when nothing listens there (verified). It is harmless and must not be treated as an error.
- **Never set `ENABLE_GO_IOS_AGENT`.** It spawns a detached agent (`CREATE_NEW_PROCESS_GROUP`, released) outside the manager's watchdog.
- **Secrets on disk:** the tunnel's `--pair-record-path` directory receives `selfIdentity.plist`, the host identity with a private key (verified: created on first agent start). `ios readpair` prints the lockdown pair record, private keys included. Keep the directory under the manager's data dir, exclude it from diagnostic bundles, and never call or log `readpair`.
- **Working directory:** run every command with a fixed manager-owned cwd. `tunnel start` defaults `--pair-record-path` to `.`, and `image auto` defaults `--basedir` to `./devimages`.

## 4. Capability reference (v1.3.2)

### 4.1 Device list and pairing status
- `ios list` → stdout `{"deviceList":["<udid>",...]}`. Verified with no device: `{"deviceList":[]}`, exit 0. It needs no pairing.
- `ios list --details` → `{"deviceList":[{"Udid","ProductName","ProductType","ProductVersion","ConnectionType"}]}` (from source). **It aborts the whole command if any listed device is unpaired**, because a lockdown session is needed per device. Don't use it for discovery.
- **Pairing and trust probe:** `ios lockdown get --udid=U` prints all lockdown values as a JSON object, including `DeviceName`, `ProductVersion`, `ProductType`, `UniqueDeviceID` and `ActivationState`. `ios lockdown get ProductVersion --udid=U` prints a JSON string such as `"18.5"`. Exit 0 means paired, trusted and session OK. Exit 1 with stderr msg `failed connecting to lockdown` means unpaired, untrusted, or a locked device during first trust (from source). The exact error text per cause is unverified live.
- **Pairing action:** `ios pair --udid=U` triggers the Trust dialog. The user must accept it on the unlocked phone. Success is INFO `Successfully paired <udid>`.
- Use USB devices only. The tunnel manager skips `ConnectionType == "Network"`.
- **Hot-plug:** `ios listen` keeps a stream open. Its output schema was not inspected, so poll `ios list` (for example every 5 s) as the baseline.

### 4.2 Developer Mode
- `ios devmode get --udid=U` → `{"DeveloperModeEnabled":true|false}` (from source). **Errors are swallowed and reported as `false`.** Trust `false` only after the §4.1 probe succeeded in the same cycle.
- `ios devmode reveal` shows the toggle in Settings. `ios devmode enable` only works on passcode-less devices. The manager must not try it; enabling is a user step.

### 4.3 Developer Disk Image (iOS 17+ personalized)
- **Status:** `ios image list --udid=U` prints **nothing on stdout**. stderr carries msg `none` when nothing is mounted, or one msg `image signature` with attribute `signature` (hex) per mounted image (from source). It works over lockdown and needs no tunnel.
- **Mount:** `ios image auto --udid=U --basedir=<manager-cache>\devimages`.
  - For iOS 17+ it uses a universal personalized DDI, `ddi-17E5179g.zip`, from `https://deviceboxhq.com/`, a third-party mirror. Its `version.plist` names `github.com/doronz88/DeveloperDiskImage` as the source. go-ios then gets a per-device signature from Apple TSS, or reuses an existing device-side manifest.
  - Pinned archive (verified 2026-12-07): 11,508,236 bytes, SHA-256 `b74e5d038df88fcf954f2a503bcbeb94a3fb78ad508a557665ac6bf325bece1a`. It contains `Restore/022-21627-023.dmg`, `Restore/BuildManifest.plist`, `Restore/Firmware/022-21627-023.dmg.trustcache` and `version.plist` (`ProductBuildVersion` 17E5179g).
  - **Pre-seed it.** The manager downloads and verifies the archive itself and places it in `--basedir`, where go-ios reuses an existing `ddi-17E5179g.zip` or extracted `Restore/` before downloading.
- **Outcomes and traps (from source):**
  - A download failure logs ERROR `failed downloading image` and **exits 0**.
  - A mount failure logs ERROR `error mounting image` and exits 1.
  - If an image is already mounted, it logs WARN `there is already a developer image mounted...`, then INFO `success mounting image`, and exits 0.
  - **Always confirm with `ios image list` afterwards.**
- The DDI unmounts on every phone reboot. Re-check before each WDA start.

### 4.4 iOS 17+ RemoteXPC tunnel (userspace)
- **Start one agent per device**, long-running and supervised by the manager. Arguments: `ios tunnel start --userspace --udid=U --tunnel-info-port=P --pair-record-path=<data>\ios\pair`.
  - `--udid` restricts the agent to that device, so phones fail and restart independently.
  - Verified unelevated with no device. Stderr showed INFO `Using userspace networking`, then `Tunnel server started`. Listeners were `127.0.0.1:P` only.
- **HTTP API on `127.0.0.1:P`** (from source, partly verified):
  - `GET /health` returns 200 (verified).
  - `GET /ready` returns 200 after the first device scan, else 503 (verified 200).
  - `GET /tunnels` returns a JSON array (verified `[]`).
  - `GET /tunnel/<udid>` returns 200 with one object, or 404.
  - `DELETE /tunnel/<udid>` returns 204, or 404.
  - `GET /shutdown` closes all tunnels and exits after 1 s.
- **Tunnel object:** `{"address":"<device IPv6>","rsdPort":<int>,"udid":"<udid>","userspaceTun":true,"userspaceTunPort":<int>}`.
- **CLI equivalents:** `ios tunnel ls --tunnel-info-port=P` (verified, prints `[]`), `ios tunnel stop --udid=U --tunnel-info-port=P`, and `ios tunnel refresh --udid=U --tunnel-info-port=P` (stop, then wait up to 30 s for re-creation).
  - `ios tunnel stopagent` **ignores `--tunnel-info-port`** and uses `GO_IOS_AGENT_PORT` or 60105. Stop a per-device agent with `GET /shutdown` or a process kill.
- **Ports:**
  - The default info port in code is **60105**. The per-command help's "default 28100" is stale.
  - Userspace listener ports are `P + n`, where n starts at 1 and **increments on every tunnel creation** for the agent's life, with no reuse. All are bound to `localhost`.
  - Reserve a block per device (for example 16 ports: P, then P+1…P+15). Restart the agent before the block is exhausted.
  - Device commands find the tunnel through `GET /tunnel/<udid>` on the `--tunnel-info-port` they are given.
- **Version gate:** userspace mode requires iOS **> 17.4.0**. Exactly 17.4.0 and 17.0–17.3 are rejected. Not a concern for iOS 18+.
- **Built-in recovery:** the agent rescans every 1 s. It backs off failed devices for 30 s, 60 s, 120 s, 240 s, then 300 s max, tears tunnels down on USB disconnect, and recreates them on reconnect.

### 4.5 Port forwarding (host TCP → device WDA 8100)
- `ios forward <hostPort> 8100 --udid=U`, or several with `--port=H:D` repeated. It is long-running until killed, and uses usbmuxd `Connect`, so it **needs no tunnel**.
- **It listens on `0.0.0.0:<hostPort>`** (from source, `ios/forward/forward.go`). See §5.
- `hostPort` must be ≥ 1. If the port is in use, it fails with `failed to forward port` and exit 1.

### 4.6 Launching the preinstalled WDA runner
- **Recommended, one process per device:** `ios ui run wda --udid=U --tunnel-info-port=P --bundleid=<runnerId> --host-port=<H> [--log-output=<file>]`.
  - It starts the runner through testmanagerd (`com.apple.dt.testmanagerd.remote` over RSD on iOS 17+), forwards `H` to device port 8100 (again `0.0.0.0`), and polls `http://127.0.0.1:H/status` for up to 120 s. It logs INFO `ui run ready` when WDA answers.
  - It exits 1 when the runner fails or ends, and stays up otherwise.
  - Optional overrides: `--test-runner-bundleid` (defaults to `--bundleid`) and `--xctest-config` (default `WebDriverAgentRunner.xctest`).
- **Equivalent split form:** `ios runwda --udid=U --tunnel-info-port=P --bundleid=<runnerId> --testrunnerbundleid=<runnerId> --xctestconfig=WebDriverAgentRunner.xctest [--env=K=V]... [--log-output=<file>]`, plus `ios forward` (§4.5).
  - The flag spellings differ from `ui run`.
  - Pass **all three or none** of the bundle flags. None falls back to `com.facebook.WebDriverAgentRunner.xctrunner`. A partial set logs ERROR and **exits 0 without running** (from source).
- **Both need:** the tunnel agent ready for U, a mounted DDI, and an installed, trusted, unexpired runner.
- **Runner bundle id:** never assume it.
  - SideStore normally rewrites bundle ids to `<original>.<TEAMID>` (from SideStore source). The installed runner is then expected to be `com.facebook.WebDriverAgentRunner.xctrunner.<TEAMID>`, so the id **does not end with `.xctrunner`**.
  - Discover it from §4.7: a `User` app whose `CFBundleIdentifier` **contains `WebDriverAgentRunner.xctrunner`**.
  - Require it to equal config `ios.wda_bundle_id` exactly. Pass that exact id to `--bundleid` (and to the `runwda` trio).
  - The id changes if the user switches Apple Accounts (new team) or installs through iloader's "Import IPA". Re-discover it after either.
  - Unverified live: whether SideStore also signs the nested `PlugIns/WebDriverAgentRunner.xctest` correctly for testmanagerd. That is the first live check.
- **Readiness:** the manager polls `GET http://127.0.0.1:H/status` itself and requires HTTP 200 with JSON `value.ready == true`. That shape is WDA's, unverified live against this build.
- **Stop:** process-tree kill, as the existing runner already does. The device-side runner ends when the testmanagerd connection drops (unverified live).

### 4.7 App list and installed versions
- `ios apps --udid=U` → stdout JSON array of installation_proxy dictionaries for user apps, including launch-prohibited ones. Keys include `CFBundleIdentifier`, `CFBundleVersion`, `CFBundleShortVersionString`, `CFBundleName`, `CFBundleDisplayName`, `CFBundleExecutable`, `ApplicationType` (`User`), `Path` and `Entitlements`. All attributes are returned and none are filtered, so treat any key as optional. Over lockdown, with no tunnel.
- `--all` adds system and hidden apps. **Do not parse `--list`.** It prints plain text `id name shortVersion` without `CFBundleVersion`.
- The version gate compares `CFBundleVersion` **as an exact string** against the manifest's `bundleVersions`.

### 4.8 App launch by bundle id
- **Host:** `ios launch <bundleId> --udid=U --tunnel-info-port=P [--kill-existing]`. It needs the tunnel and the DDI (instruments process control). Stdout is empty; stderr has INFO `Process launched` with `pid`, exit 0. On failure: ERROR `launch app command failed`, exit 1.
  - `ios kill <bundleId> --udid=U --tunnel-info-port=P` → INFO `killed`, exit 0. If not running, `process not found`, exit 1.
- **Via WDA, inside the bot:** standard WDA endpoints. `POST /session/{id}/wda/apps/launch` with `{"bundleId":...}`, `/wda/apps/terminate`, `/wda/apps/state`, and `GET /wda/activeAppInfo` for the foreground app.
- Prefer WDA inside `IosWdaDevice`. Use `ios launch` for manager pre-run steps and recovery.

### 4.9 Provisioning profile and signing expiry — **finalized (P5-4)**
- **go-ios v1.3.2 cannot do this.**
  - `ios/misagent/misagent.go` sends `CopyAll` (`ProfileType: Provisioning`) and checks `Status`, but discards the profiles. No CLI command calls it.
  - `ios profile list` lists *configuration* profiles (MCInstall), not provisioning profiles.
- **Decision: pymobiledevice3 11.70.0 is approved solely for `pymobiledevice3 provision list --udid=U`.**
  - Its path comes from the **optional** config `ios.provision_tool_path`, which points to `pymobiledevice3.exe` in a user-created or manager-owned venv pinned to `==11.70.0`. It needs no admin.
  - The manager runs no other pymobiledevice3 subcommand, and never its tunnel, `remote` or `lockdown` commands.
  - If the path is unset, the expiry check is skipped: `ios doctor` reports "expiry not monitored" and falls back to the reactive `signing_expired` classification of WDA launch failures.
  - The tool uses lockdown `com.apple.misagent` over usbmux, so **no tunnel and no Apple credentials** (source and `--help` verified).
- **Output:** stdout is a JSON array of profile dictionaries (`json.dumps`, `sort_keys`, indent 4). `bytes` are encoded as `{"$hex": "..."}`, and datetimes as ISO 8601 **without an offset**. These are plistlib naive datetimes, which are **UTC**: parse them as UTC, never as local time.
- **Keys used** (standard mobileprovision keys; presence unverified live): `UUID`, `Name`, `AppIDName`, `TeamIdentifier[]`, `CreationDate`, `ExpirationDate`, `TimeToLive` (7 for free accounts), `ProvisionedDevices[]`, and `Entitlements["application-identifier"]` (`<TEAMID>.<bundle id>`, possibly a wildcard). Treat every key as optional. A profile missing `ExpirationDate` or `ProvisionedDevices` is ignored.
- **Reading a SideStore-signed profile:**
  - SideStore requests a fresh 7-day profile from Apple on each refresh and installs it. The **profile `UUID` may rotate on every refresh**, and old profiles can linger on the device until iOS removes them. **Never key on `UUID` or `Name`.**
  - **Match** profiles where:
    1. `ProvisionedDevices` contains the device UDID; and
    2. `Entitlements["application-identifier"]` equals `<TeamIdentifier[0]>.<installed runner id>`, using the exact id from §4.6 (including SideStore's `.<TEAMID>` suffix), or is a wildcard `<TEAMID>.*` / prefix wildcard that covers it.
  - Of the matches, take the **latest `ExpirationDate`** (UTC). That is WDA's effective expiry.
  - No match means "no valid profile" and is reported like expiry.
  - Certificate revocation (for example "revoke and create new certificate" in SideStore or iloader) is **not visible** in profiles. It surfaces only as a launch failure, so classify it reactively as `signing_expired`.
- **Policy:** warn when less than 24 h remain. On expiry, pause that phone and open a `needs-human` issue, with the neutral `device` outcome. The manager never re-signs; the user fixes it with SideStore's refresh (`docs/ios-setup.md` §7).
- Startup is about 1.3 s for `version` (verified). Not live-tested with a device.
- **Rejected for Phase 5 (possible later):** a manager-native misagent client (Rust: usbmuxd `ReadPairRecord`, lockdown `StartSession`, TLS, `StartService com.apple.misagent`, `CopyAll`, CMS plist extraction; hand-written or the `idevice` crate). It would remove Python, but adds a new TLS and protocol surface.

## 5. Known caveats (iOS 18 / Windows) and recovery

- **The forward binds `0.0.0.0` — decision finalized (P5-4): accepted for Phase 5.**
  - `ios ui run wda` / `ios forward` are used as they are.
  - WDA is unauthenticated full device control, so a LAN listener is a real exposure.
  - The first listen by the unsigned `ios.exe` may raise a Windows Defender Firewall dialog. The documented user action is **Cancel**: no inbound rule is created, so `127.0.0.1` keeps working and the LAN stays blocked. "Allow" needs admin and is never recommended (`docs/ios-setup.md` §9).
  - The manager connects only to `127.0.0.1:<H>`.
  - Revisit (a manager-owned usbmuxd `Connect` forwarder bound to `127.0.0.1`) if a host's firewall is disabled or a user allowed the rule.
  - Unverified live, because it needs a device.
- **Help text drift.** The per-command help says the tunnel-info default is 28100 (code: 60105), and the main usage mentions `--enabletun` and "needs admin" for `tunnel start`. The flag parser uses `--userspace`, and the code is authoritative.
- **Exit 0 on failure:** `image auto` (download failure), `runwda` (partial bundle flags), and `devmode get` (any error reads as `false`). `list --details` aborts on one unpaired device.
- **Unsigned binary.** SmartScreen may warn only if the zip is browser-downloaded (Mark of the Web). The manager downloads it itself and verifies SHA-256 instead.
- **Third-party DDI host.** Pin the archive hash (§4.3). A changed archive means a new spike.
- **Device state (unverified live; general iOS behaviour):**
  - The phone must be unlocked for the first Trust and Developer Mode prompts, and typically while launching the runner.
  - Set Auto-Lock to Never during runs.
  - A reboot drops the DDI and the tunnel. Re-pairing is needed if the user taps "Reset Location & Privacy".
- **Free Apple ID limits:**
  - 7-day profiles.
  - 3 active sideloaded apps, **SideStore included**: SideStore + WDA leaves one slot.
  - 10 new App IDs per rolling 7 days. Refreshes reuse existing IDs.
  - A refresh may rotate the profile UUID (§4.9). A new team or an iloader import changes the bundle-id suffix (§4.6).
- **Recovery ladder per device.** Each step is gated on the previous one; restarts back off exponentially from 2 s to a 60 s cap, and an exhausted step reports it in `ios doctor`:
  1. usbmuxd reachable. Connection refused on 27015 → "start Apple Mobile Device Service". This is a user/admin action.
  2. Device in `ios list`.
  3. Pairing probe (§4.1).
  4. Developer Mode (§4.2).
  5. Tunnel agent `/health`, then `/ready`, then `/tunnel/<udid>` 200. On failure: `tunnel refresh`, then agent restart. On port-block exhaustion: agent restart.
  6. DDI mounted (§4.3). If stderr contains `x509: certificate signed by unknown authority`, report "Apple Root CA not trusted for TSS" (§2) as a user action. Do not retry it.
  7. Runner installed (§4.7, id per §4.6) and profile valid (§4.9).
  8. `ui run wda`, then WDA `/status` ready. On exit: restart. After 3 failures in 10 min: mark the device degraded and stop retrying until the next scheduled run.
  - On USB disconnect, stop that device's WDA, forward and agent children, and resume from step 2.

## 6. Not verified live (no iPhone connected during P5-1)

Everything that touches a device:
- the pairing, Developer Mode and DDI outputs on iOS 18;
- tunnel creation and `userspaceTunPort` assignment;
- `ui run wda` / `runwda` with a free-Apple-ID-signed runner and its real bundle id;
- the WDA `/status` shape;
- `apps` keys for a sideloaded runner;
- `launch` / `kill`;
- `provision list` output and key presence;
- the Windows Firewall prompt on `forward`;
- behaviour with a locked screen;
- whether a SideStore-signed runner (nested `.xctest`, `.<TEAMID>` id) launches through testmanagerd;
- go-ios v1.3.2 on iOS 27.1+ (§8);
- the CurrentUser Apple Root CA workaround with go-ios (§2).

The first live check in Phase 5 or 6 must walk the §5 ladder and update this file.

## 7. Spike evidence (2026-12-07, unelevated PowerShell, no device)

- Host inventory: Apple Mobile Device Service running; `127.0.0.1:27015` listening; versions as in §2.
- go-ios v1.3.2: release digests read from the GitHub API, the zip downloaded and its SHA-256 matched, and `ios.exe` hashed.
  - `ios --help` and per-command `--help` were captured. `ios version` → `{"version":"1.3.2"}`; `ios list` and `list --details` → `{"deviceList":[]}`.
  - `ios tunnel ls` with no agent → exit 1 (connection refused on 60105).
  - `tunnel start --userspace --tunnel-info-port=61105`: running, `/health` 200, `/ready` 200, `/tunnels` `[]`, listener `127.0.0.1:61105`, `selfIdentity.plist` written. The kernel-mode `tunnel start` refused unelevated.
- Source read at tag v1.3.2 for every schema and trap marked "from source".
- DDI archive: HEAD, then download, SHA-256 and entry list.
- pymobiledevice3 11.70.0: wheel inspected (`cli/provision.py`, `cli/cli_common.py`, `remote.py`, `lockdown.py`). A wheels-only venv was installed in a temp dir; `version` and `provision list --help` ran.
- Spike artifacts stayed outside the repository. Nothing was installed system-wide, and nothing was run elevated.
- P5-4 (2026-12-07, no device):
  - Read the official SideStore documentation repository and the SideStore, go-ios and appium-ios issue trackers, release lists and source at the cited tags.
  - Read the pinned DDI `BuildManifest.plist` from the archive.
  - Checked the `gs.apple.com` TLS chain and the `LocalMachine\Root` store, and hash-checked Apple's root certificate.
  - Checked `build-wda.yml` with actionlint v1.7.12 (exit 0). The workflow was **not run**.

## 8. Latest iOS compatibility & verified version ceiling (researched 2026-12-07)

**Where iOS is.**
- iOS 27.2 was released 2026-10-26, and 27.2.1 is in users' hands (cited in SideStore #1745). 27.3 is expected mid-December 2026.
- iOS 26.x still gets security backports.
- The target iPhone 16e (A18, ApChipID 0x8140, USB-C; 2532×1170 px, 390×844 pt @3x) shipped with 18.3 and is likely on 27.x.

**Verified ceiling for `ios doctor`: iOS 27.0.x.**
- `ios doctor` **warns** (it does not block) when `ProductVersion` parsed as (major, minor) is **greater than (27, 0)**, i.e. 27.1 and later, including today's 27.2 / 27.2.1.
- Floor: iOS 18.0. Below 18, report "unsupported" (userspace tunnel needs > 17.4.0, and the plan targets 18+).
- Raise the ceiling only after a live run of the §5 ladder passes on the 16e: pair → DDI → tunnel → `ui run wda` → `/status` ready → a WDA tap/screenshot → SideStore "Refresh All Apps" → WDA relaunch. Record the exact build here.

**Why 27.0.x:** it is the newest version for which every layer has upstream evidence of working, and nothing newer is verified for go-ios v1.3.2.

| Layer | Pinned | Evidence for the latest iOS | Known breakage |
| --- | --- | --- | --- |
| go-ios | **v1.3.2** (2026-08-11; still the latest release, with `main` 55 commits ahead) | DDI `17E5179g` matching and the TSS status-94 fix for iOS 27.0 shipped in v1.3.x (#785). Users report 1.3.2 working on iOS 27.0.1 and 26.4.1 apart from the issues on the right. **No upstream verification of v1.3.2 on iOS 27.2.** | **#847** (open PR): cold DDI mount on Windows fails with `x509` because Apple Root CA is not in the Windows store; reproduced on 27.0.1 and 26.4.1; **confirmed on this host** (§2). **#875** (open): `image auto` failures on 26.7.1 / 27.0. **#891** (open): cryptex DDI install hang on 27.0.1, `main` only. **#885 / #886** (merged to `main` 2026-10-30 / 11-03): iOS 27.2 changed the RSD host handshake (large replies; one handshake per tunnel). v1.3.2 sends no host handshake, so it predates both. Whether 27.2 still accepts that is **unknown**. **#881** (open): iPhone 18 (ChipID 0x8160) missing from the DDI manifest; fixed on `main` by the cryptexd mounter (#865), unreleased. |
| DDI | `ddi-17E5179g.zip` (§4.3) | Its BuildManifest covers **ApChipID 0x8140** (A18: iPhone 16 / 16 Plus / **16e**), board IDs 0x04, 0x08, 0x0A, 0x0C, 0x0E (verified from the archive). | No 0x8160 (iPhone 18 family): such phones need a go-ios release containing #865. |
| WDA | **`appium-webdriveragent@17.2.1`** (2026-12-02), commit `50c11099…5f1`, built on `macos-15` with Xcode 16.4 | Upstream builds real-device WDA with Xcode 16.4 (build script note: avoid Xcode 26.4+; 26.3 appears to work). The 17.x changelog contains iOS 27 fixes (lock button; the iOS 27.2 simulator hinge). On iOS/tvOS 27+, Appium's own launcher uses RemoteXPC instead of `devicectl`, which matches go-ios testmanagerd over RSD. | `appium/WebDriverAgent` is now download-only (last tag v16.15.3, `02cb92f0…`), and source moved to `appium/appium-ios`. WDA built with Xcode 16.4 runs on iOS 27 as an XCTest bundle against the device DDI's XCTest. That combination is used upstream but is **unverified live here** with a SideStore-signed runner. |
| SideStore + VPN | SideStore stable **0.6.4** (2026-09-09; 0.7.0-alpha 2026-09-15 fixes a sign-in 503), installed with **iloader** (v2.4.3), VPN **LocalDevVPN** (App Store) | The official docs target iOS 18+ with LocalDevVPN and a pairing file from iloader (or idevice_pair). | **#1745** (open): Apple Account sign-in HTTP 503 since 2026-11-20 (Apple GSA change), seen on 27.2.1. **#1693**: 27.2 sign-in error. **#1723** (open): the Shortcuts refresh fails while the phone is **locked** on 27.2 (RemotePairing 1016 "not been unlocked recently"). **#1790**: LocalDevVPN 1.3.0+ subnet change, `DeviceEndpointNotInitialized`. **#1724**: ExtensionKit bundle-id mismatch on iOS 27 (not relevant to WDA, which has no `.appex`). **History:** AltServer + Jitterbug pairing → StosVPN / WireGuard → now **LocalDevVPN + iloader**; the docs mark the older routes as outdated. |

**Operational consequences:**
- **Do not update bot phones past 27.0.x** until the ceiling is raised. If a phone is already on 27.2.x (likely for the 16e), proceed with the `ios doctor` warning and treat the first live run as the verification run.
- **Plan for 27.2 to need a newer go-ios.** If the tunnel or `ui run wda` fails there, the expected fix is a go-ios release that includes #885/#886 (and #847/#865). That needs a new spike, new hashes in §1, and an update to this table, not a local patch.
- **SideStore sign-in can break regardless of iOS version.** The manager's 24 h warning (§4.9) and the iloader "Import IPA" fallback (`docs/ios-setup.md` §5) are the mitigations. Neither involves the manager handling credentials.
- **Re-spike triggers:** a new go-ios release; iOS 27.3 or 28.x on a bot phone; a SideStore or LocalDevVPN major change; a new WDA tag adopted in `build-wda.yml`.
