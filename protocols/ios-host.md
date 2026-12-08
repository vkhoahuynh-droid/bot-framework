# iOS host tooling (Windows, stock iPhone, preinstalled WDA) — on demand

Load when a Windows host drives iPhones: `managers/windows` iOS work, `windows-ios` bots, or `ios doctor`. Phone setup: `docs/ios-setup.md`. Plan: `docs/manager-plan.md` (Phase 5). Spike research, tool comparison, full command schemas, evidence and per-layer breakage: `docs/ios-spike-reference.md`. Nothing device-side is verified live yet (list in the reference, §D); the first live check must walk the §5 ladder and update both files.

## 1. Decision (pins)
| Item | Value |
| --- | --- |
| Primary tool | **go-ios v1.3.2** (`danielpaulus/go-ios`, MIT; commit and sizes in the reference) |
| Asset | `go-ios-win.zip` from the v1.3.2 release, SHA-256 `939c6bcaafed183a92afb9f79cc11b1f935fa6389bfc94d3902e3f52c4dff3fe` |
| Binary | `ios.exe` (unsigned), SHA-256 `c99b04f1d615fa716637efae457d5c554f32259f9d249375de0086e3cc1a1df5`; `ios version` → `{"version":"1.3.2"}` |
| Provisioning (§4.9) | **pymobiledevice3 11.70.0**, solely `provision list`, via optional `ios.provision_tool_path` |
| Forward exposure | `ios ui run wda` / `ios forward` bind `0.0.0.0`: accepted for Phase 5; user clicks **Cancel** at the Firewall prompt (§5) |
| WDA re-signing | **SideStore** on the phone. The manager never signs and never handles Apple credentials |
| WDA build | `.github/workflows/build-wda.yml` (manual): `appium-webdriveragent@17.2.1` → `50c11099e425c5f8c08a09d99c706767333fb5f1`, Xcode 16.4, unsigned IPA |
| Verified iOS ceiling | **27.0.x** (§8) |

## 2. Prerequisites and privilege
- Host: Apple Mobile Device Service (usbmuxd on `127.0.0.1:27015`, from iTunes/Apple Devices). Installing or starting it needs **admin/UAC** and is a user action the manager only reports.
- Phone steps (iOS 18+, trust, Developer Mode, SideStore, WDA): `docs/ios-setup.md`. First DDI mount per boot needs `deviceboxhq.com` (unless pre-seeded) and Apple TSS; no Apple credentials.
- **Apple Root CA** may be missing from the Windows store, so a cold DDI mount fails with `x509: certificate signed by unknown authority`. User step: import Apple's `AppleIncRootCertificate.cer` after checking SHA-256 `B0B1730ECBC7FF4505142C49F1295E6EDA6BCAED7E2C68C5BE91B5A11001F024` (`certutil -user -addstore Root`). The manager never imports it; `ios doctor` reports it.
- Every command the manager runs needs no admin. **Kernel-mode `ios tunnel start` (no `--userspace`) needs admin and WinTun and is forbidden.**

## 3. Invoking go-ios
- Install: download the pinned zip, verify zip and `ios.exe` SHA-256, store at a versioned path (`ios.tool_path`, e.g. `%LOCALAPPDATA%\BotFrameworkTools\go-ios\1.3.2\ios.exe`); refuse to run unless `ios version` reports exactly `1.3.2`.
- Stdout is one JSON document (data); stderr is slog JSON lines (`level`/`msg`), kept raw. Never parse `--nojson`. Some commands exit 0 on failure (`image auto`, partial-flag `runwda`, `devmode get`): always check the expected output signal too.
- Always pass `--udid=<UDID>` and, where a tunnel may be needed, `--tunnel-info-port=<P>`. The `WARN` "go-ios agent is not running" is harmless noise.
- **Never set `ENABLE_GO_IOS_AGENT`** (detached agent outside the watchdog).
- **Secrets:** `--pair-record-path` receives `selfIdentity.plist` (private key). Keep it under the manager data dir, exclude it from bundles, and never call or log `ios readpair`.
- Run with a fixed manager-owned cwd (`tunnel start` and `image auto` default to `.`-relative paths).

## 4. Capabilities (summary; schemas in the reference, §C)
- **4.1 Devices/pairing:** poll `ios list` (~5 s). Never use `list --details` for discovery (one unpaired device aborts it). Probe trust with `ios lockdown get --udid=U` (exit 0 = paired and trusted). `ios pair` shows the Trust dialog for the user. USB devices only.
- **4.2 Developer Mode:** `ios devmode get` reports errors as `false`; trust `false` only after a successful §4.1 probe in the same cycle. Never `devmode enable`; enabling is a user step.
- **4.3 DDI:** pre-seed `ddi-17E5179g.zip` (11,508,236 bytes, SHA-256 `b74e5d038df88fcf954f2a503bcbeb94a3fb78ad508a557665ac6bf325bece1a`) into `--basedir`, then `ios image auto`. Download failure exits 0, so always confirm with `ios image list` (stderr). Reboots unmount it; re-check before each WDA start. A changed archive means a new spike.
- **4.4 Tunnel:** one supervised `ios tunnel start --userspace --udid=U --tunnel-info-port=P --pair-record-path=<data>\ios\pair` per device (iOS > 17.4.0); HTTP API on `127.0.0.1:P` (reference §C.4). Listener ports are `P+n`, incrementing on every tunnel creation without reuse: reserve a block per device (e.g. 16) and restart the agent before it is exhausted. Default info port 60105 (help's 28100 is stale). `tunnel stopagent` ignores `--tunnel-info-port`: stop with `/shutdown` or a kill.
- **4.5 Forward:** `ios forward <H> 8100 --udid=U` (usbmuxd, no tunnel) listens on `0.0.0.0`.
- **4.6 WDA:** `ios ui run wda --udid=U --tunnel-info-port=P --bundleid=<id> --host-port=<H>`; needs tunnel, DDI and a trusted unexpired runner. `runwda` needs all three bundle flags or none (a partial set exits 0 without running). **Never assume the runner id:** SideStore makes it `com.facebook.WebDriverAgentRunner.xctrunner.<TEAMID>`; discover the `User` app whose id contains `WebDriverAgentRunner.xctrunner` and require it to equal `ios.wda_bundle_id` exactly; re-discover after an Apple Account change or iloader import. Ready means `GET http://127.0.0.1:H/status` 200 with `value.ready == true`. Stop by process-tree kill.
- **4.7 Apps:** parse `ios apps --udid=U` JSON (never `--list`), keys optional; compare `CFBundleVersion` as an exact string to `bundleVersions`.
- **4.8 Launch:** WDA app endpoints inside the bot; `ios launch|kill` (tunnel + DDI) for manager pre-run and recovery.
- **4.9 Signing expiry:** go-ios cannot list provisioning profiles. Run only `pymobiledevice3 provision list --udid=U` (venv `==11.70.0`; never other subcommands, its tunnel, `remote` or `lockdown`). Unset path → "expiry not monitored", reactive `signing_expired`. Dates are naive **UTC**. Never key on `UUID`/`Name` (they rotate): match `ProvisionedDevices` ∋ UDID and `application-identifier` equal to or wildcard-covering `<TeamIdentifier[0]>.<runner id>`, take the latest `ExpirationDate`; no match = expired. Revocation surfaces only as `signing_expired`. Warn under 24 h; on expiry pause the phone, open a `needs-human` issue (neutral `device` outcome). Only the user re-signs (SideStore).

## 5. Caveats and recovery
- `0.0.0.0` forward: WDA is unauthenticated device control. The user clicks **Cancel** at the Firewall prompt (never "Allow"); the manager connects only to `127.0.0.1:<H>`. If a firewall is off or the rule was allowed, revisit with a manager-owned `127.0.0.1` forwarder.
- Keep the phone unlocked for Trust, Developer Mode and runner launch; Auto-Lock Never during runs. Reboot drops DDI and tunnel; "Reset Location & Privacy" requires re-pairing.
- Free Apple ID: 7-day profiles, 3 sideloaded apps including SideStore, 10 new App IDs per 7 days.
- **Recovery ladder per device** (each step gated on the previous; restarts back off 2 s → 60 s cap; an exhausted step is reported in `ios doctor`):
  1. usbmuxd reachable (refused on 27015 → user starts Apple Mobile Device Service).
  2. Device in `ios list`.
  3. Pairing probe (§4.1).
  4. Developer Mode (§4.2).
  5. Tunnel `/health`, `/ready`, `/tunnel/<udid>` 200; on failure `tunnel refresh`, then agent restart (also on port-block exhaustion).
  6. DDI mounted (§4.3); `x509` in stderr → report "Apple Root CA not trusted for TSS" (§2), no retry.
  7. Runner installed (§4.6/§4.7) and profile valid (§4.9).
  8. `ui run wda` then `/status` ready; on exit restart; 3 failures in 10 min → device degraded until the next scheduled run.
  - On USB disconnect stop that device's WDA, forward and agent, and resume from step 2.

## 8. Verified iOS ceiling: 27.0.x
- `ios doctor` **warns** (does not block) when `ProductVersion` (major, minor) > (27, 0). Floor iOS 18.0; below it report "unsupported".
- Raise it only after the §5 ladder passes live on the target phone (through WDA tap/screenshot, SideStore refresh and WDA relaunch); record the exact build.
- Do not update bot phones past 27.0.x until raised; a phone already above proceeds with the warning, and its first run is the verification run. A newer go-ios (expected for 27.2) means a new spike and new §1 hashes, never a local patch. SideStore sign-in can break on any iOS: rely on the 24 h warning and iloader "Import IPA", never manager-held credentials.
- **Re-spike triggers:** a new go-ios release; iOS 27.3 or 28.x on a bot phone; a SideStore or LocalDevVPN major change; a new WDA tag in `build-wda.yml`.
