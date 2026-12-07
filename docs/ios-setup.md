# iPhone setup for `windows-ios` bots (Windows + SideStore + WebDriverAgent)

This guide prepares a Windows PC and a stock iPhone so that `bot-manager` can run vision-only bots through a preinstalled WebDriverAgent (WDA). Nothing is jailbroken and no Mac is needed. It was written against SideStore's official documentation as of 2026-12-07 (docs.sidestore.io, which now installs SideStore with **iloader** and uses the **LocalDevVPN** on-device VPN). Host details, pinned versions and known breakage are in `protocols/ios-host.md`.

**The boundary.** Your Apple Account is typed only into iloader (on the PC) and SideStore (on the phone). `bot-manager` never asks for, stores or handles Apple credentials, and it never signs or re-signs anything. Keeping WDA signed is SideStore's job (a daily automation, step 7). If a refresh is missed, the manager warns 24 h before WDA's signature expires. On expiry it pauses that phone and opens a `needs-human` issue. Expiry is not a bot failure.

## 0. What you need

- A Windows 10/11 **x64** PC (Windows 10 on Arm and 32-bit Windows are not supported by iloader).
- The iPhone with a passcode, a data USB cable (USB-C for the iPhone 16e), and Wi-Fi. SideStore installs and refreshes need Wi-Fi plus LocalDevVPN; mobile data alone does not work.
- A free Apple Account. A secondary account is a good idea: free accounts have the limits in step 8, and SideStore signs in to Apple's developer services with it.
- iOS: see "iOS version" at the end. In short, iOS 18 or later is required. At the time of writing, the manager's verified ceiling is **iOS 27.0.x**, and newer versions get an `ios doctor` warning until a live check raises the ceiling.

## 1. Windows host prerequisites

1. **Apple Mobile Device Service.** Install iTunes **from Apple's website** (SideStore recommends this over the Microsoft Store build), or the Apple Devices app if iTunes does not work. This is a one-time **admin (UAC)** install that you do yourself. Check that the service runs:
   ```powershell
   Get-Service 'Apple Mobile Device Service'   # Status must be Running
   ```
2. **go-ios v1.3.2.** `bot-manager` downloads the pinned `go-ios-win.zip`, checks its SHA-256 and the SHA-256 of `ios.exe`, and stores it under `%LOCALAPPDATA%\BotFrameworkTools\go-ios\1.3.2\`. The hashes are in `protocols/ios-host.md` §1. If you place it by hand, verify both hashes first, then check:
   ```powershell
   & "$env:LOCALAPPDATA\BotFrameworkTools\go-ios\1.3.2\ios.exe" version   # {"version":"1.3.2"}
   ```
3. **Optional: pymobiledevice3 11.70.0, for the signing-expiry warning.** Without it, the manager only notices expiry when WDA fails to launch, with no warning 24 h ahead. It needs no admin and no Apple credentials, and it reads only the installed provisioning profiles:
   ```powershell
   $venv = "$env:LOCALAPPDATA\BotFrameworkTools\pymobiledevice3\11.70.0"
   py -3 -m venv $venv
   & "$venv\Scripts\python.exe" -m pip install "pymobiledevice3==11.70.0"
   ```
   Then set `ios.provision_tool_path` in `manager.json` to `$venv\Scripts\pymobiledevice3.exe`. The manager runs it only as `pymobiledevice3 provision list --udid=<UDID>`.
4. **Apple Root CA, for the developer disk image (interim, user-consented).** Before each WDA start after a phone reboot, go-ios must ask Apple's signing server (`gs.apple.com`) to personalize the developer disk image. Windows does not trust that server's root, Apple Root CA, by default; this was checked on this host on 2026-12-07. With go-ios v1.3.2 the mount then fails with `x509: certificate signed by unknown authority`. Until a go-ios release embeds the root for that call (upstream PR #847), add Apple's root to **your user's** trust store once. This needs no admin, and Windows asks you to confirm:
   1. Download `AppleIncRootCertificate.cer` from Apple's certificate authority page (apple.com/certificateauthority).
   2. Check it before installing:
      ```powershell
      (Get-FileHash .\AppleIncRootCertificate.cer -Algorithm SHA256).Hash
      # must be B0B1730ECBC7FF4505142C49F1295E6EDA6BCAED7E2C68C5BE91B5A11001F024
      certutil -user -addstore Root .\AppleIncRootCertificate.cer
      ```
   3. The Windows Security Warning dialog shows a SHA-1 thumbprint. Click **Yes** only if it reads `611E5B66 2C593A08 FF58D14A E22452D1 98DF6C60`.

   `ios doctor` reports the DDI step as failed if this is missing. Remove it later with `certmgr.msc` (Current User → Trusted Root Certification Authorities) once the manager pins a go-ios release that does not need it.

## 2. Prepare the iPhone

1. Set a passcode if there is none.
2. Connect the iPhone by USB and unlock it. Tap **Trust** and enter the passcode.
3. Install **LocalDevVPN** from the App Store. Open it and tap **Connect**; allow the VPN configuration when asked. It is an on-device VPN with no remote server. SideStore needs it on whenever it installs or refreshes apps.
4. For a dedicated bot phone, set Settings → Display & Brightness → **Auto-Lock → Never** and keep it charging. Runs and the daily refresh (step 7) both need the phone unlocked.

## 3. Install SideStore once, from Windows (iloader)

Use only the official iloader downloads: iloader.app or its GitHub releases. Older routes are outdated, and SideStore's docs now say to switch away from them:
- AltServer with a Jitterbug-made pairing file;
- WireGuard or StosVPN as the on-device VPN.

1. Install iloader for Windows (MSI recommended) and open it.
2. With the iPhone connected and unlocked, sign in to your Apple Account **in iloader**. The address is case-sensitive.
3. Select the iPhone, then **Install SideStore (Stable)**. iloader downloads SideStore, signs and installs it, and places the pairing file SideStore needs. That pairing file is what lets SideStore refresh apps on its own later.
4. On the iPhone (iOS 18 and later):
   1. Settings → General → **VPN & Device Management** → under *Developer App*, tap your Apple Account → **Trust** → **Allow & Restart**, then enter the passcode.
   2. Settings → Privacy & Security → **Developer Mode** → on. The phone restarts; confirm **Turn On** afterwards. WDA needs Developer Mode as well.
   3. Open LocalDevVPN → **Connect**.
   4. Open SideStore and sign in with the same Apple Account.
   5. Go to **My Apps** and tap the **7 DAYS** counter next to SideStore to refresh it. If asked to revoke or create a signing certificate, tap **Yes** / **Refresh Now**. Do this before installing anything else.

If SideStore later reports an invalid or missing pairing file (common after an iOS update or reset), replace it with iloader: **Delete Stored Pairing** → select the device → **Trust** on the phone → **Manage Pairing File** → **Place** next to SideStore. Then run `bot-manager ios doctor` again, because re-pairing can change the host pairing record.

## 4. Get the unsigned WDA IPA

The IPA is built by this repository's workflow `.github/workflows/build-wda.yml`. It runs only when started by hand and publishes to a release of this private repository.

1. On GitHub: **Actions → Build unsigned WDA IPA → Run workflow**, with the defaults. The defaults build the pinned WebDriverAgent tag (`appium-webdriveragent@17.2.1`) and create release `wda-17.2.1`. Set `draft` if you want to review it first.
2. When it finishes, the release holds `WebDriverAgentRunner-17.2.1-unsigned.ipa` and `SHA256SUMS.txt`. Download both, then verify on Windows:
   ```powershell
   gh release download wda-17.2.1 --pattern '*.ipa' --pattern 'SHA256SUMS.txt'
   $want, $file = (Get-Content SHA256SUMS.txt) -split '\s+', 2
   $got = (Get-FileHash $file.TrimStart('*') -Algorithm SHA256).Hash.ToLower()
   if ($got -eq $want) { "OK $file" } else { "MISMATCH: do not install" }
   ```
   If you download it on the iPhone in Safari instead, compare the hash shown in the release notes with the one in `SHA256SUMS.txt` on the PC.

The IPA is unsigned on purpose. It contains `Payload/WebDriverAgentRunner-Runner.app` with its top-level `Frameworks/` emptied, as Appium's real-device packaging does. The runner then loads XCTest from the iPhone's developer disk image, which the manager mounts.

## 5. Sideload WDA with SideStore

1. Put the IPA on the iPhone's **Files** app, for example by downloading it from the release in Safari (sign in to GitHub on the phone) or through iCloud Drive for Windows.
2. Connect LocalDevVPN and use Wi-Fi.
3. SideStore → **My Apps** → **+** → pick `WebDriverAgentRunner-17.2.1-unsigned.ipa`. SideStore signs it with your account and installs it.
4. Check **My Apps**: SideStore and WebDriverAgentRunner, each with a day counter. Your developer profile is already trusted from step 3.

**Fallback:** iloader's **Import IPA** can sign and install the same IPA from the PC, for example while SideStore cannot sign in. Install it through SideStore again afterwards, so that SideStore's daily refresh covers it.

## 6. Tell the manager the installed WDA bundle id

SideStore normally appends your team id to the bundle id: `com.facebook.WebDriverAgentRunner.xctrunner` becomes `com.facebook.WebDriverAgentRunner.xctrunner.<TEAMID>`. Never guess it; read it from the phone:

```powershell
$ios = "$env:LOCALAPPDATA\BotFrameworkTools\go-ios\1.3.2\ios.exe"
& $ios list                                   # {"deviceList":["<UDID>"]}
& $ios apps --udid=<UDID> | ConvertFrom-Json |
  Where-Object CFBundleIdentifier -like '*WebDriverAgentRunner*' |
  Select-Object CFBundleIdentifier, CFBundleVersion
```

Put that exact `CFBundleIdentifier` into `manager.json` as `ios.wda_bundle_id`. Check it again after reinstalling WDA, signing in with another Apple Account, or using iloader's Import IPA.

## 7. Daily automatic refresh (iOS Shortcuts)

Free-account signatures last **7 days**. SideStore's **Refresh All Apps** action re-signs SideStore and WDA with fresh 7-day profiles and reuses their existing App IDs. Run it every day so that WDA never gets close to expiry:

1. Open **Shortcuts → Automation → New Automation → Time of Day**. Choose **Daily** at a time when the phone is unlocked (with Auto-Lock Never, any time; avoid the middle of a long bot run).
2. Select **Run Immediately**. Turn off *Notify When Run* if you like.
3. Optional, if LocalDevVPN is not always on: add **Set VPN → Connect → LocalDevVPN** first.
4. Add the action **SideStore → Refresh All Apps**.
5. Save it. Test it once with the play button and check that SideStore's counters return to 7 days.

Known issue (SideStore #1723, iOS 27.2): the automation fails with *"The device has not been unlocked recently"* when it fires while the phone is locked. Keep the phone unlocked (Auto-Lock Never) or schedule the automation for a time you use the phone.

After a refresh, iOS may stop or reinstall WDA. The manager relaunches the runner once when `/status` fails before treating it as a device problem.

## 8. Free Apple Account limits

| Limit | Value | What it means here |
| --- | --- | --- |
| Signature lifetime | **7 days** | Refresh daily (step 7). The manager warns at less than 24 h and pauses the phone on expiry. |
| Active sideloaded apps | **3**, including **SideStore itself** | SideStore + WDA leaves **one** free slot. |
| New App IDs | **10 per rolling 7 days** | Refreshes reuse existing App IDs. Only new installs (or reinstalls under a new id) use more. |

Revoking or recreating the development certificate (a SideStore prompt, or iloader's certificate list) invalidates every app signed with it at once. Run **Refresh All Apps** right afterwards.

## 9. Windows Defender Firewall prompt

The first time the manager starts WDA's port forward, Windows may ask whether `ios.exe` may accept connections. go-ios listens on all interfaces (`0.0.0.0`), and WDA has no authentication. Click **Cancel**: the manager still reaches WDA on `127.0.0.1`, and other computers on your network stay blocked. Clicking *Allow* needs admin and exposes the phone to your network, so don't do it.

## 10. Verify with `ios doctor`

```powershell
bot-manager ios doctor
```

The command arrives with the Windows manager's iOS support. For each iPhone, in order, it checks:
1. Apple Mobile Device Service;
2. that the device is listed and paired;
3. Developer Mode;
4. the userspace tunnel;
5. the developer disk image;
6. that WDA is installed under `ios.wda_bundle_id`;
7. signing expiry, if `ios.provision_tool_path` is set;
8. that WDA answers `/status` with `ready: true`.

It also warns when the iPhone's iOS version is above the verified ceiling. Fix the first failing item and run it again; `protocols/ios-host.md` §5 has the recovery steps.

## Troubleshooting

- **SideStore cannot sign in (HTTP 503 and similar).** Since 2026-11-20, Apple-side changes have broken sign-in for many SideStore users (SideStore issues #1745 and #1790). Apps already installed keep working until their counters run out. Follow SideStore's current guidance (anisette server choice, updating SideStore). If WDA is about to expire, re-sign it from the PC with iloader's **Import IPA** (step 5 fallback).
- **"No Wi-Fi or VPN connection" / `DeviceEndpointNotInitialized`.** Use Wi-Fi, reconnect LocalDevVPN, restart SideStore, and finally replace the pairing file (step 3).
- **WDA installed but not starting.** Check that the developer profile is still trusted (step 3.4.1), that Developer Mode is on, and that the bundle id in `manager.json` matches step 6. Then run `ios doctor`.

## iOS version

iOS 18 or later is required. The manager's **verified ceiling is iOS 27.0.x**: go-ios v1.3.2 was released for iOS 27.0, and iOS 27.2 changed the developer services it talks to. Above the ceiling, `ios doctor` warns but does not block. The ceiling rises only after a live check on a real phone passes; see `protocols/ios-host.md` §8. Before updating a bot phone to a new major iOS version, check that section first.
